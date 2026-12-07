//! CPU profiler: build (release + debuginfo) -> run with the injected sampler (LD_PRELOAD / DYLD_INSERT_LIBRARIES) -> symbolize -> flame graph.
use crate::cargo_build::{self, BuildMsg};
use crate::debug::BuildSpec;
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub(crate) const PRELOAD_SO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rusted_prof.lib"));

#[cfg(target_os = "macos")]
const PRELOAD_VAR: &str = "DYLD_INSERT_LIBRARIES";
#[cfg(target_os = "macos")]
const PRELOAD_FILE: &str = "librusted_prof.dylib";
#[cfg(not(target_os = "macos"))]
const PRELOAD_VAR: &str = "LD_PRELOAD";
#[cfg(not(target_os = "macos"))]
const PRELOAD_FILE: &str = "librusted_prof.so";

pub fn available() -> bool {
    !PRELOAD_SO.is_empty()
}

// ---------------- raw data from the sampler ----------------

pub struct RawMap {
    pub start: u64,
    pub end: u64,
    pub off: u64,
    pub path: String,
}

#[derive(Default)]
pub struct Raw {
    pub hz: u32,
    pub maps: Vec<RawMap>,
    pub threads: Vec<(u32, String)>,
    /// (thread id, return addresses innermost first)
    pub samples: Vec<(u32, Vec<u64>)>,
    /// symbol names the sampler resolved itself, by probe address (macOS shared-cache libraries)
    pub syms: HashMap<u64, String>,
}

pub fn parse_raw(text: &str) -> Raw {
    let mut raw = Raw { hz: 997, ..Default::default() };
    for line in text.lines() {
        let mut it = line.splitn(2, ' ');
        let (tag, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
        match tag {
            "HZ" => raw.hz = rest.trim().parse().unwrap_or(997),
            "M" => {
                let mut p = rest.splitn(4, ' ');
                let hex = |s: Option<&str>| u64::from_str_radix(s.unwrap_or("0"), 16).unwrap_or(0);
                let (start, end, off) = (hex(p.next()), hex(p.next()), hex(p.next()));
                if let Some(path) = p.next() {
                    raw.maps.push(RawMap { start, end, off, path: path.trim().to_string() });
                }
            }
            "Y" => {
                let mut p = rest.splitn(2, ' ');
                if let (Some(a), Some(n)) = (p.next().and_then(|a| u64::from_str_radix(a, 16).ok()), p.next()) {
                    raw.syms.insert(a, n.trim().to_string());
                }
            }
            "T" => {
                let mut p = rest.splitn(2, ' ');
                if let Some(tid) = p.next().and_then(|t| t.parse().ok()) {
                    raw.threads.push((tid, p.next().unwrap_or("").to_string()));
                }
            }
            "S" => {
                let mut p = rest.split(' ');
                let Some(tid) = p.next().and_then(|t| t.parse().ok()) else { continue };
                let ips: Vec<u64> = p.filter_map(|h| u64::from_str_radix(h, 16).ok()).collect();
                if !ips.is_empty() {
                    raw.samples.push((tid, ips));
                }
            }
            _ => {}
        }
    }
    raw
}

// ---------------- symbolized profile ----------------

#[derive(Clone, Debug)]
pub struct FrameInfo {
    pub func: String,
    pub module: String,
    pub file: Option<String>,
    pub line: u32,
}

pub struct Profile {
    pub hz: u32,
    pub frames: Vec<FrameInfo>,
    /// (thread id, frame ids root-first)
    pub samples: Vec<(u32, Vec<u32>)>,
    pub threads: Vec<(u32, String)>,
}

struct Module {
    loader: Option<addr2line::Loader>,
    /// (file offset, length, virtual address) of loadable segments
    segs: Vec<(u64, u64, u64)>,
}

fn load_module(path: &str) -> Module {
    use object::{Object, ObjectSegment};
    let loader = addr2line::Loader::new(path).ok();
    let segs = std::fs::read(path)
        .ok()
        .and_then(|data| {
            let f = object::File::parse(&*data).ok()?;
            Some(f.segments().map(|s| (s.file_range().0, s.file_range().1, s.address())).collect())
        })
        .unwrap_or_default();
    Module { loader, segs }
}

pub const TRUNCATED: &str = "[deeper frames omitted]";

pub fn symbolize(raw: Raw) -> Profile {
    let mut modules: HashMap<String, Module> = HashMap::new();
    let mut frames: Vec<FrameInfo> = vec![];
    let mut intern: HashMap<(String, String), u32> = HashMap::new();
    let mut cache: HashMap<(u64, bool), Vec<u32>> = HashMap::new();

    let mut id_of = |func: String, module: &str, file: Option<String>, line: u32, frames: &mut Vec<FrameInfo>| -> u32 {
        *intern.entry((func.clone(), module.to_string())).or_insert_with(|| {
            frames.push(FrameInfo { func, module: module.to_string(), file, line });
            (frames.len() - 1) as u32
        })
    };
    let trunc_id = id_of(TRUNCATED.into(), "", None, 0, &mut frames);

    let mut samples = Vec::with_capacity(raw.samples.len());
    for (tid, ips) in &raw.samples {
        let mut stack: Vec<u32> = Vec::with_capacity(ips.len() + 2);
        for (i, &ip) in ips.iter().enumerate() {
            let leaf = i == 0;
            if let Some(ids) = cache.get(&(ip, leaf)) {
                stack.extend(ids);
                continue;
            }
            let probe_ip = if leaf { ip } else { ip.saturating_sub(1) }; // a return address points past the call
            let mut ids = vec![];
            let map = raw.maps.iter().find(|m| probe_ip >= m.start && probe_ip < m.end);
            match map {
                None => ids.push(id_of(format!("[unknown 0x{ip:x}]"), "", None, 0, &mut frames)),
                Some(m) if raw.syms.contains_key(&probe_ip) && !Path::new(&m.path).exists() => {
                    let mod_name = Path::new(&m.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ids.push(id_of(format!("{:#}", rustc_demangle::demangle(&raw.syms[&probe_ip])), &mod_name, None, 0, &mut frames));
                }
                Some(m) => {
                    let module = modules.entry(m.path.clone()).or_insert_with(|| load_module(&m.path));
                    let file_off = probe_ip - m.start + m.off;
                    let svma = module
                        .segs
                        .iter()
                        .find(|(o, l, _)| file_off >= *o && file_off < o + l)
                        .map(|(o, _, v)| file_off - o + v)
                        .unwrap_or(file_off);
                    let mod_name = Path::new(&m.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if let Some(loader) = &module.loader {
                        if let Ok(mut it) = loader.find_frames(svma) {
                            while let Ok(Some(f)) = it.next() {
                                let name = f.function.as_ref().and_then(|n| n.demangle().ok().map(|c| c.into_owned()));
                                let (file, line) = f.location.as_ref().map(|l| (l.file.map(str::to_owned), l.line.unwrap_or(0))).unwrap_or((None, 0));
                                if let Some(name) = name {
                                    ids.push(id_of(name, &mod_name, file, line, &mut frames));
                                }
                            }
                        }
                        if ids.is_empty() {
                            if let Some(sym) = loader.find_symbol(svma) {
                                ids.push(id_of(format!("{:#}", rustc_demangle::demangle(sym)), &mod_name, None, 0, &mut frames));
                            }
                        }
                    }
                    if ids.is_empty() {
                        ids.push(id_of(format!("{mod_name}+0x{svma:x}"), &mod_name, None, 0, &mut frames));
                    }
                }
            }
            stack.extend(&ids);
            cache.insert((ip, leaf), ids);
        }
        if ips.len() >= 158 {
            stack.push(trunc_id); // the unwinder gave up: outer frames are missing
        }
        stack.reverse();
        samples.push((*tid, stack));
    }
    Profile { hz: raw.hz, frames, samples, threads: raw.threads }
}

// ---------------- aggregation ----------------

pub struct Node {
    /// `u32::MAX` for the synthetic root
    pub frame: u32,
    pub total: u32,
    pub selfc: u32,
    pub children: Vec<Node>,
}

pub struct Hot {
    pub frame: u32,
    pub selfc: u32,
    pub total: u32,
}

/// Frames that are the same in every program (process startup, the Rust runtime, our own sampler).
pub fn is_runtime(f: &FrameInfo) -> bool {
    const PREFIXES: [&str; 17] = [
        "__libc_start",
        "_start",
        "_dl_",
        "on_prof",
        "__restore_rt",
        "std::rt::",
        "std::panicking::",
        "std::panic::",
        "std::sys::",
        "std::thread::Builder::spawn_unchecked_",
        "core::ops::function::FnOnce::call_once",
        "<&dyn core::ops::function::Fn",
        "<fn() as core::ops::function::FnOnce",
        "<alloc::boxed::Box<F,A> as core::ops::function::FnOnce",
        "<alloc::boxed::Box<dyn core::ops::function::FnOnce",
        "core::ops::function::FnOnce<",
        "thread_main",
    ];
    f.module.contains("rusted_prof")
        || f.func == "main" // the C entry point the Rust runtime installs
        || matches!(f.func.as_str(), "start" | "thread_start" | "_pthread_start") // macOS process / thread startup
        || (f.module.starts_with("libc.so") && f.func.contains("+0x")) // unnamed libc internals
        || (f.module.starts_with("ld-linux") && f.func.contains("+0x"))
        || ((f.module.starts_with("libdyld") || f.module == "dyld") && f.func.contains("+0x"))
        || PREFIXES.iter().any(|p| f.func.starts_with(p))
}

impl Profile {
    pub fn frame_name(&self, id: u32) -> &str {
        self.frames.get(id as usize).map_or("all", |f| f.func.as_str())
    }

    fn filtered<'a>(&'a self, thread: Option<u32>) -> impl Iterator<Item = &'a (u32, Vec<u32>)> + 'a {
        self.samples.iter().filter(move |s| thread.is_none_or(|t| s.0 == t))
    }

    pub fn sample_count(&self, thread: Option<u32>) -> usize {
        self.filtered(thread).count()
    }

    pub fn tree(&self, thread: Option<u32>, hide: &dyn Fn(&FrameInfo) -> bool) -> Node {
        struct B {
            frame: u32,
            total: u32,
            selfc: u32,
            kids: HashMap<u32, usize>,
        }
        let mut arena = vec![B { frame: u32::MAX, total: 0, selfc: 0, kids: HashMap::new() }];
        for (_, stack) in self.filtered(thread) {
            let mut cur = 0;
            arena[0].total += 1;
            for &f in stack {
                if hide(&self.frames[f as usize]) {
                    continue;
                }
                let next = match arena[cur].kids.get(&f) {
                    Some(&n) => n,
                    None => {
                        arena.push(B { frame: f, total: 0, selfc: 0, kids: HashMap::new() });
                        let n = arena.len() - 1;
                        arena[cur].kids.insert(f, n);
                        n
                    }
                };
                arena[next].total += 1;
                cur = next;
            }
            arena[cur].selfc += 1;
        }
        fn build(arena: &[B], i: usize) -> Node {
            let b = &arena[i];
            let mut children: Vec<Node> = b.kids.values().map(|&k| build(arena, k)).collect();
            children.sort_by(|a, b| b.total.cmp(&a.total).then(a.frame.cmp(&b.frame)));
            Node { frame: b.frame, total: b.total, selfc: b.selfc, children }
        }
        build(&arena, 0)
    }

    pub fn hot(&self, thread: Option<u32>, hide: &dyn Fn(&FrameInfo) -> bool) -> Vec<Hot> {
        let mut m: HashMap<u32, (u32, u32)> = HashMap::new();
        for (_, stack) in self.filtered(thread) {
            let visible: Vec<u32> = stack.iter().copied().filter(|&f| !hide(&self.frames[f as usize])).collect();
            let mut seen: Vec<u32> = vec![];
            for &f in &visible {
                if !seen.contains(&f) {
                    seen.push(f);
                    m.entry(f).or_default().1 += 1;
                }
            }
            if let Some(&leaf) = visible.last() {
                m.entry(leaf).or_default().0 += 1;
            }
        }
        let mut v: Vec<Hot> = m.into_iter().map(|(frame, (selfc, total))| Hot { frame, selfc, total }).collect();
        v.sort_by(|a, b| b.selfc.cmp(&a.selfc).then(b.total.cmp(&a.total)).then(a.frame.cmp(&b.frame)));
        v
    }
}

fn depth(n: &Node) -> usize {
    1 + n.children.iter().map(depth).max().unwrap_or(0)
}

fn find<'a>(n: &'a Node, path: &[u32]) -> Option<&'a Node> {
    match path.split_first() {
        None => Some(n),
        Some((f, rest)) => n.children.iter().find(|c| c.frame == *f).and_then(|c| find(c, rest)),
    }
}

// ---------------- running a profile ----------------

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum RunPhase {
    Idle,
    Building,
    Running,
    Symbolizing,
    Done,
    Failed,
}

pub struct ProfileRun {
    pub phase: RunPhase,
    ctx: egui::Context,
    build_rx: Option<mpsc::Receiver<BuildMsg>>,
    build_cancel: Option<Arc<AtomicBool>>,
    out_rx: Option<mpsc::Receiver<String>>,
    exit_rx: Option<mpsc::Receiver<Option<i32>>>,
    sym_rx: Option<mpsc::Receiver<Result<Profile, String>>>,
    pid: Option<i32>,
    out_path: PathBuf,
    stopping: Option<Instant>,
    pub console: Vec<String>,
    pub profile: Option<Profile>,
    pub title: String,
    spec: Option<BuildSpec>,
    pub started: Instant,
    pub error: Option<String>,
}

impl ProfileRun {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            phase: RunPhase::Idle,
            ctx: ctx.clone(),
            build_rx: None,
            build_cancel: None,
            out_rx: None,
            exit_rx: None,
            sym_rx: None,
            pid: None,
            out_path: PathBuf::new(),
            stopping: None,
            console: vec![],
            profile: None,
            title: String::new(),
            spec: None,
            started: Instant::now(),
            error: None,
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self.phase, RunPhase::Building | RunPhase::Running | RunPhase::Symbolizing)
    }

    pub fn start(&mut self, spec: BuildSpec, title: &str) {
        self.cancel();
        if !available() {
            self.fail("the sampler library could not be compiled at build time (no C compiler?)");
            return;
        }
        self.console.clear();
        self.profile = None;
        self.error = None;
        self.title = title.to_string();
        self.started = Instant::now();
        self.phase = RunPhase::Building;
        let mut label = String::from("cargo");
        for a in &spec.cargo_args {
            label.push(' ');
            label.push_str(&cargo_build::shell_quote(a));
        }
        self.console.push(format!("$ {label}"));
        let mut env = spec.env.clone();
        env.push(("CARGO_PROFILE_RELEASE_DEBUG".into(), "true".into())); // symbols and inline info for the flame graph
        let (rx, cancel) = cargo_build::spawn(&self.ctx, &spec.cwd, &spec.cargo_args, &env);
        self.build_rx = Some(rx);
        self.build_cancel = Some(cancel);
        self.spec = Some(spec);
    }

    fn fail(&mut self, msg: &str) {
        self.phase = RunPhase::Failed;
        self.error = Some(msg.to_string());
        self.console.push(msg.to_string());
    }

    pub fn cancel(&mut self) {
        if let Some(c) = self.build_cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        if let Some(pid) = self.pid.take() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        self.build_rx = None;
        self.out_rx = None;
        self.exit_rx = None;
        self.sym_rx = None;
        self.stopping = None;
        if self.busy() {
            self.phase = RunPhase::Idle;
        }
    }

    /// Ask the sampler for a snapshot of a still-running program, then stop it.
    pub fn stop_and_show(&mut self) {
        if let (RunPhase::Running, Some(pid)) = (self.phase, self.pid) {
            unsafe { libc::kill(pid, libc::SIGUSR1) };
            self.stopping = Some(Instant::now());
        }
    }

    fn launch(&mut self, exe: PathBuf) {
        let Some(spec) = &self.spec else { return };
        let dir = std::env::temp_dir().join(format!("rusted-prof-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let so = dir.join(PRELOAD_FILE);
        if std::fs::write(&so, PRELOAD_SO).is_err() {
            self.fail("cannot write the sampler library to the temp directory");
            return;
        }
        self.out_path = dir.join(format!("{}.prof", self.started.elapsed().as_nanos()));
        let _ = std::fs::remove_file(&self.out_path);
        let preload = match std::env::var(PRELOAD_VAR) {
            Ok(old) if !old.is_empty() => format!("{}:{old}", so.display()),
            _ => so.display().to_string(),
        };
        let child = Command::new(&exe)
            .args(&spec.run_args)
            .current_dir(&spec.cwd)
            .envs(spec.env.iter().cloned())
            .env(PRELOAD_VAR, preload)
            .env("RUSTED_PROF_OUT", &self.out_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                self.fail(&format!("cannot run {}: {e}", exe.display()));
                return;
            }
        };
        self.pid = Some(child.id() as i32);
        let (tx, rx) = mpsc::channel();
        for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>)]
            .into_iter()
            .flatten()
        {
            let (tx, ctx) = (tx.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                for l in BufReader::new(stream).lines().map_while(Result::ok) {
                    let _ = tx.send(l);
                    ctx.request_repaint();
                }
            });
        }
        let (etx, erx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code());
            let _ = etx.send(code);
            ctx.request_repaint();
        });
        self.out_rx = Some(rx);
        self.exit_rx = Some(erx);
        self.phase = RunPhase::Running;
        self.console.push(format!("running {} under the sampler…", exe.display()));
    }

    fn symbolize_file(&mut self) {
        let path = self.out_path.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = match std::fs::read_to_string(&path) {
                Ok(text) => {
                    let raw = parse_raw(&text);
                    if raw.samples.is_empty() {
                        Err("no samples were recorded — the program ran too briefly (under ~10 ms of CPU time)".to_string())
                    } else {
                        Ok(symbolize(raw))
                    }
                }
                Err(_) => Err("no profile was written — the program crashed or ended with _exit()".to_string()),
            };
            let _ = std::fs::remove_file(&path);
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.sym_rx = Some(rx);
        self.phase = RunPhase::Symbolizing;
    }

    pub fn poll(&mut self) {
        let mut build_done = None;
        if let Some(rx) = &self.build_rx {
            while let Ok(m) = rx.try_recv() {
                match m {
                    BuildMsg::Line(l) => self.console.push(l),
                    BuildMsg::Done { ok, exe } => build_done = Some((ok, exe)),
                }
            }
        }
        if let Some((ok, exe)) = build_done {
            self.build_rx = None;
            self.build_cancel = None;
            match (ok, exe) {
                (true, Some(exe)) => self.launch(exe),
                (true, None) => self.fail("build succeeded but produced no executable"),
                _ => self.fail("build failed"),
            }
        }
        if let Some(rx) = &self.out_rx {
            while let Ok(l) = rx.try_recv() {
                self.console.push(l);
            }
        }
        // snapshot requested: once the file appears, stop the program
        if let Some(t) = self.stopping {
            if self.out_path.exists() || t.elapsed() > Duration::from_secs(5) {
                if let Some(pid) = self.pid.take() {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
                self.stopping = None;
                self.exit_rx = None;
                self.symbolize_file();
            }
        }
        let mut exited = false;
        if let Some(rx) = &self.exit_rx {
            if let Ok(code) = rx.try_recv() {
                exited = true;
                self.console.push(format!("process exited ({})", code.map_or("signal".into(), |c| format!("code {c}"))));
            }
        }
        if exited {
            self.pid = None;
            self.exit_rx = None;
            self.symbolize_file();
        }
        if let Some(rx) = &self.sym_rx {
            if let Ok(r) = rx.try_recv() {
                self.sym_rx = None;
                match r {
                    Ok(p) => {
                        self.console.push(format!("{} samples at {} Hz", p.samples.len(), p.hz));
                        self.profile = Some(p);
                        self.phase = RunPhase::Done;
                    }
                    Err(e) => self.fail(&e),
                }
            }
        }
    }
}

// ---------------- view ----------------

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Tab {
    Flame,
    Hot,
    Output,
}

pub struct ProfileView {
    pub tab: Tab,
    pub thread: Option<u32>,
    pub only_project: bool,
    pub hide_runtime: bool,
    focus: Vec<u32>,
    cache: Option<((usize, Option<u32>, bool, bool), Node, Vec<Hot>)>,
}

impl Default for ProfileView {
    fn default() -> Self {
        Self { tab: Tab::Flame, thread: None, only_project: false, hide_runtime: true, focus: vec![], cache: None }
    }
}

fn color_for(name: &str, project: bool) -> Color32 {
    let key = name.split("::").next().unwrap_or(name);
    let mut h: u32 = 2166136261;
    for b in key.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    let hue = (h % 360) as f32;
    let (s, v) = if project { (0.62, 0.86) } else { (0.28, 0.62) };
    hsv(hue, s, v)
}

fn hsv(h: f32, s: f32, v: f32) -> Color32 {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color32::from_rgb(((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8)
}

impl ProfileView {
    /// Draw the results. Returns a source location (file, 0-based line) when one was activated.
    pub fn ui(&mut self, ui: &mut Ui, p: &Profile, project_root: &Path, console: &[String]) -> Option<(PathBuf, usize)> {
        let mut jump = None;
        let root_s = project_root.to_string_lossy().into_owned();
        let is_project = |f: &FrameInfo| f.file.as_deref().is_some_and(|x| x.starts_with(&root_s) && !x.contains("/.cargo/") && !x.contains("/rustlib/"));
        let (only_project, hide_runtime) = (self.only_project, self.hide_runtime);
        let hide = move |f: &FrameInfo| (hide_runtime && is_runtime(f)) || (only_project && !is_project(f));
        let key = (p.samples.len(), self.thread, only_project, hide_runtime);
        if self.cache.as_ref().map(|c| c.0) != Some(key) {
            self.cache = Some((key, p.tree(self.thread, &hide), p.hot(self.thread, &hide)));
            self.focus.clear();
        }
        let n = p.sample_count(self.thread).max(1);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Flame, "🔥 Flame graph");
            ui.selectable_value(&mut self.tab, Tab::Hot, "📋 Hot spots");
            ui.selectable_value(&mut self.tab, Tab::Output, "Output");
            ui.separator();
            let label = match self.thread {
                None => "all threads".to_string(),
                Some(t) => p.threads.iter().find(|x| x.0 == t).map_or(format!("thread {t}"), |x| format!("{} ({t})", x.1)),
            };
            egui::ComboBox::from_id_salt("prof_thread").selected_text(label).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.thread, None, "all threads");
                for (t, name) in &p.threads {
                    ui.selectable_value(&mut self.thread, Some(*t), format!("{name} ({t})"));
                }
            });
            ui.checkbox(&mut self.only_project, "only my code").on_hover_text("hide std, libc and dependency frames");
            ui.checkbox(&mut self.hide_runtime, "hide runtime").on_hover_text("hide process startup and Rust runtime frames");
            ui.label(RichText::new(format!("{n} samples ≈ {:.2}s CPU", n as f64 / p.hz as f64)).weak());
        });
        ui.separator();
        let (_, tree, hot) = self.cache.as_ref().unwrap();
        match self.tab {
            Tab::Output => {
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        for l in console {
                            ui.label(RichText::new(l).monospace().size(12.0));
                        }
                    });
                });
            }
            Tab::Hot => {
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    egui::Grid::new("hot_grid").striped(true).num_columns(5).show(ui, |ui| {
                        for h in ["self", "self ms", "total", "function", "location"] {
                            ui.label(RichText::new(h).weak().small());
                        }
                        ui.end_row();
                        for r in hot.iter().take(400) {
                            let f = &p.frames[r.frame as usize];
                            ui.label(format!("{:.1}%", r.selfc as f64 * 100.0 / n as f64));
                            ui.label(format!("{:.0}", r.selfc as f64 * 1000.0 / p.hz as f64));
                            ui.label(format!("{:.1}%", r.total as f64 * 100.0 / n as f64));
                            let short: String = f.func.chars().take(90).collect();
                            let loc = f.file.as_ref().map(|x| format!("{}:{}", x.rsplit('/').next().unwrap_or(x), f.line)).unwrap_or_else(|| f.module.clone());
                            let resp = ui.selectable_label(false, RichText::new(short).monospace().size(12.0)).on_hover_text(&f.func);
                            ui.label(RichText::new(&loc).weak().small());
                            if resp.clicked() {
                                if let Some(file) = f.file.as_ref().filter(|x| Path::new(x).exists()) {
                                    jump = Some((PathBuf::from(file), (f.line as usize).saturating_sub(1)));
                                }
                            }
                            ui.end_row();
                        }
                    });
                });
            }
            Tab::Flame => {
                let focus = self.focus.clone();
                let Some(root) = find(tree, &focus) else {
                    self.focus.clear();
                    return None;
                };
                ui.horizontal(|ui| {
                    if ui.add_enabled(!focus.is_empty(), egui::Button::new("⟲ reset zoom")).clicked() {
                        self.focus.clear();
                    }
                    let crumb = if focus.is_empty() { "all".to_string() } else { p.frame_name(*focus.last().unwrap()).chars().take(80).collect() };
                    ui.label(RichText::new(format!("{crumb}   ·   click to zoom, double-click to open source")).weak().small());
                });
                let row_h = 20.0;
                let rows = depth(root);
                let mut new_focus = None;
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    let w = ui.available_width().max(100.0);
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * row_h + 4.0), Sense::click());
                    let painter = ui.painter_at(rect);
                    let total = root.total.max(1) as f32;
                    // paint
                    fn paint(
                        painter: &egui::Painter,
                        p: &Profile,
                        n: &Node,
                        x: f32,
                        width: f32,
                        d: usize,
                        top: f32,
                        row_h: f32,
                        is_project: &dyn Fn(&FrameInfo) -> bool,
                        px_per_sample: f32,
                    ) {
                        if width < 0.8 {
                            return;
                        }
                        let r = Rect::from_min_size(Pos2::new(x, top + d as f32 * row_h), Vec2::new(width, row_h - 1.0));
                        let (name, col) = match p.frames.get(n.frame as usize) {
                            Some(f) => (f.func.as_str(), color_for(&f.func, is_project(f))),
                            None => ("all", crate::theme::tk(0x41, 0x48, 0x68)),
                        };
                        painter.rect_filled(r, 1.5, col);
                        if width > 34.0 {
                            let text: String = name.chars().take(((width / 6.5) as usize).max(1)).collect();
                            painter.with_clip_rect(r).text(Pos2::new(r.min.x + 3.0, r.center().y), Align2::LEFT_CENTER, text, FontId::monospace(11.0), crate::theme::tk(0x12, 0x13, 0x1c));
                        }
                        let mut cx = x;
                        for c in &n.children {
                            let cw = c.total as f32 * px_per_sample;
                            paint(painter, p, c, cx, cw, d + 1, top, row_h, is_project, px_per_sample);
                            cx += cw;
                        }
                    }
                    paint(&painter, p, root, rect.min.x, w, 0, rect.min.y + 2.0, row_h, &is_project, w / total);
                    // hit test
                    if let Some(pos) = resp.hover_pos() {
                        let d = ((pos.y - rect.min.y - 2.0) / row_h).floor().max(0.0) as usize;
                        let (mut node, mut x, mut path) = (root, rect.min.x, focus.clone());
                        let mut cur_d = 0;
                        let mut hit = Some((node, path.clone()));
                        while cur_d < d {
                            let mut found = None;
                            let mut cx = x;
                            for c in &node.children {
                                let cw = c.total as f32 * (w / total);
                                if pos.x >= cx && pos.x < cx + cw {
                                    found = Some((c, cx));
                                    break;
                                }
                                cx += cw;
                            }
                            match found {
                                Some((c, cx)) => {
                                    node = c;
                                    x = cx;
                                    path.push(c.frame);
                                    cur_d += 1;
                                    hit = Some((node, path.clone()));
                                }
                                None => {
                                    hit = None;
                                    break;
                                }
                            }
                        }
                        if let Some((h, hpath)) = hit {
                            if let Some(f) = p.frames.get(h.frame as usize) {
                                resp.clone().on_hover_ui_at_pointer(|ui| {
                                    ui.label(RichText::new(&f.func).monospace().strong());
                                    ui.label(RichText::new(format!(
                                        "{:.1}% total ({} samples, {:.0} ms)   {:.1}% self",
                                        h.total as f64 * 100.0 / n as f64,
                                        h.total,
                                        h.total as f64 * 1000.0 / p.hz as f64,
                                        h.selfc as f64 * 100.0 / n as f64
                                    )));
                                    if let Some(file) = &f.file {
                                        ui.label(RichText::new(format!("{file}:{}", f.line)).weak().small());
                                    } else {
                                        ui.label(RichText::new(&f.module).weak().small());
                                    }
                                });
                                if resp.double_clicked() {
                                    if let Some(file) = f.file.as_ref().filter(|x| Path::new(x).exists()) {
                                        jump = Some((PathBuf::from(file), (f.line as usize).saturating_sub(1)));
                                    }
                                } else if resp.clicked() && !hpath.is_empty() {
                                    new_focus = Some(hpath);
                                }
                            }
                        }
                    }
                    let _ = Stroke::NONE;
                });
                if let Some(f) = new_focus {
                    self.focus = f;
                }
            }
        }
        jump
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::lsp::Runnable;

    fn fi(name: &str, module: &str, file: Option<&str>) -> FrameInfo {
        FrameInfo { func: name.into(), module: module.into(), file: file.map(str::to_owned), line: 1 }
    }

    fn sample_profile() -> Profile {
        // 0 main, 1 work, 2 inner, 3 startup, 4 libc memcpy
        let frames = vec![fi("app::main", "app", Some("/p/src/main.rs")), fi("app::work", "app", Some("/p/src/lib.rs")), fi("app::inner", "app", Some("/p/src/lib.rs")), fi("std::rt::lang_start", "app", None), fi("memcpy", "libc.so.6", None)];
        let s = |tid, st: &[u32]| (tid, st.to_vec());
        Profile {
            hz: 1000,
            frames,
            samples: vec![s(1, &[3, 0, 1, 2]), s(1, &[3, 0, 1, 2]), s(1, &[3, 0, 1, 4]), s(1, &[3, 0]), s(2, &[0, 1, 2])],
            threads: vec![(1, "main".into()), (2, "worker".into())],
        }
    }

    #[test]
    fn tree_totals_and_self() {
        let p = sample_profile();
        let t = p.tree(None, &|f| is_runtime(f));
        assert_eq!(t.total, 5);
        let main = &t.children[0];
        assert_eq!(p.frame_name(main.frame), "app::main");
        assert_eq!((main.total, main.selfc), (5, 1));
        let work = &main.children[0];
        assert_eq!((work.total, work.selfc), (4, 0));
        assert_eq!(work.children[0].total, 3); // inner, hottest child first
        assert_eq!(work.children[1].total, 1); // memcpy
        // one thread only
        let t2 = p.tree(Some(2), &|_| false);
        assert_eq!(t2.total, 1);
    }

    #[test]
    fn hot_list_counts_self_and_inclusive_once() {
        let p = sample_profile();
        let hot = p.hot(None, &|f| is_runtime(f));
        assert_eq!(p.frame_name(hot[0].frame), "app::inner");
        assert_eq!((hot[0].selfc, hot[0].total), (3, 3));
        let main = hot.iter().find(|h| p.frame_name(h.frame) == "app::main").unwrap();
        assert_eq!((main.selfc, main.total), (1, 5));
        // library frames can be folded away: memcpy's time moves to its caller
        let mine = p.hot(None, &|f| f.module != "app" || is_runtime(f));
        let work = mine.iter().find(|h| p.frame_name(h.frame) == "app::work").unwrap();
        assert_eq!(work.selfc, 1);
    }

    #[test]
    fn runtime_filter_hides_plumbing_but_not_user_code() {
        let rt = |f: &str, m: &str| is_runtime(&fi(f, m, None));
        for name in [
            "std::panicking::catch_unwind::<i32, &dyn core::ops::function::Fn<()>>",
            "std::panicking::catch_unwind::do_call::<std::rt::lang_start_internal::{closure#0}, isize>",
            "<&dyn core::ops::function::Fn<()> as core::ops::function::FnOnce<()>>::call_once",
            "<fn() as core::ops::function::FnOnce<()>>::call_once",
            "std::rt::lang_start_internal",
            "main",
            "__libc_start_main_impl",
        ] {
            assert!(rt(name, "heavy"), "{name} should be hidden");
        }
        assert!(rt("libc.so.6+0x27c8d", "libc.so.6"));
        assert!(!rt("heavy::main", "heavy"), "the user's own main stays visible");
        assert!(!rt("heavy::fib", "heavy"));
        assert!(!rt("std::collections::hash::map::HashMap<K,V,S>::insert", "heavy"), "std data-structure work is real work");
    }

    #[test]
    fn raw_format_parses() {
        let r = parse_raw("HZ 500\nM 1000 2000 0 /bin/x\nT 7 main\nS 7 1a 2b 3c\nS 8 ff\nbogus line\n");
        assert_eq!((r.hz, r.maps.len(), r.threads.len(), r.samples.len()), (500, 1, 1, 2));
        assert_eq!(r.maps[0].path, "/bin/x");
        assert_eq!(r.samples[0], (7, vec![0x1a, 0x2b, 0x3c]));
    }

    #[test]
    fn runnables_build_in_release() {
        let r = Runnable { cargo_args: vec!["test".into(), "--package".into(), "x".into()], is_test: true, ..Default::default() };
        let b = r.profile_args();
        assert_eq!(&b[..3], ["test", "--no-run", "--release"]);
        let r = Runnable { cargo_args: vec!["run".into(), "--bin".into(), "x".into(), "--release".into()], ..Default::default() };
        assert_eq!(r.profile_args().iter().filter(|a| *a == "--release").count(), 1);
    }

    /// Builds a CPU-bound program, runs it under the real sampler and checks the answer is sensible.
    /// Needs cargo and a C compiler; slow. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn profiles_a_real_program() {
        assert!(available(), "sampler library missing");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/prof-e2e");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname=\"heavy\"\nversion=\"0.1.0\"\nedition=\"2021\"\n").unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            "fn fib(n: u32) -> u64 { if n < 2 { n as u64 } else { fib(n - 1) + fib(n - 2) } }\n\
             #[inline(never)]\nfn busy(n: u64) -> u64 { (0..n).fold(0u64, |a, x| a.wrapping_mul(31).wrapping_add(x ^ (x >> 3))) }\n\
             fn main() {\n    let t = std::thread::spawn(|| fib(36));\n    let b = busy(400_000_000);\n    println!(\"{} {}\", t.join().unwrap(), b);\n}\n",
        )
        .unwrap();
        let mut run = ProfileRun::new(&egui::Context::default());
        run.start(BuildSpec { cargo_args: vec!["build".into(), "--release".into()], run_args: vec![], cwd: root.clone(), env: vec![] }, "heavy");
        let end = Instant::now() + Duration::from_secs(240);
        while run.phase != RunPhase::Done && run.phase != RunPhase::Failed && Instant::now() < end {
            run.poll();
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(run.phase, RunPhase::Done, "{:?}\n{:#?}", run.error, run.console);
        let p = run.profile.as_ref().unwrap();
        assert!(p.samples.len() > 100, "only {} samples", p.samples.len());
        let hot = p.hot(None, &|f| is_runtime(f));
        let names: Vec<String> = hot.iter().take(6).map(|h| format!("{} self={} total={}", p.frame_name(h.frame), h.selfc, h.total)).collect();
        let find_hot = |needle: &str| hot.iter().find(|h| p.frame_name(h.frame).contains(needle)).unwrap_or_else(|| panic!("no `{needle}` in {names:#?}"));
        let fib = find_hot("fib");
        assert!(fib.selfc > 20, "fib should dominate the worker thread: {names:#?}");
        assert!(p.frames[fib.frame as usize].file.as_deref().is_some_and(|f| f.ends_with("main.rs")), "no source location for fib");
        assert!(find_hot("busy").selfc > 20, "busy should show up: {names:#?}");
        // the two threads are attributed separately (a SIGPROF to the main thread would hide fib)
        assert!(p.threads.len() >= 2, "threads: {:?}", p.threads);
        let fib_threads: std::collections::HashSet<u32> = p.samples.iter().filter(|s| s.1.iter().any(|f| p.frame_name(*f).contains("fib"))).map(|s| s.0).collect();
        let busy_threads: std::collections::HashSet<u32> = p.samples.iter().filter(|s| s.1.iter().any(|f| p.frame_name(*f).contains("busy"))).map(|s| s.0).collect();
        assert!(fib_threads.is_disjoint(&busy_threads), "fib {fib_threads:?} / busy {busy_threads:?}");
        // deep recursion is cut off but flagged, and the tree is still well formed
        let t = p.tree(None, &|f| is_runtime(f));
        assert_eq!(t.total as usize, p.samples.len());
    }
}
