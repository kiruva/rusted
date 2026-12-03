//! Test runner: discovers the workspace's tests, runs them and shows a tree with results
//! (a Rider-style test panel). Works on stable: it builds the test executables with
//! `cargo test --no-run`, lists them with `--list` and parses libtest's pretty output.
use crate::debug::BuildSpec;
use egui::{Color32, RichText, Ui};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

// ---------------- model ----------------

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Status {
    NotRun,
    Running,
    Passed,
    Failed,
    Ignored,
}

/// One test executable (a crate's lib, bin or integration test).
#[derive(Clone, Debug)]
pub struct Target {
    pub label: String,
    pub exe: PathBuf,
    /// the package directory: tests run (and relative paths in panics resolve) from here
    pub dir: PathBuf,
    pub manifest: PathBuf,
    /// cargo selector that builds just this target: `--lib`, `--bin x`, `--test x`
    pub select: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Case {
    pub target: usize,
    pub name: String,
    pub status: Status,
    pub output: String,
    /// confirmed by the test executable's `--list` (as opposed to only found by scanning the sources)
    pub listed: bool,
    /// where the test is defined, when the source scan found it (0-based line)
    pub loc: Option<(PathBuf, usize)>,
}

/// What a run covers.
#[derive(Clone, Debug)]
pub enum Selection {
    All,
    /// every test of a target whose name starts with `prefix` (empty: the whole target)
    Prefix { target: String, prefix: String },
    /// exactly these tests: (target label, name)
    Exact(Vec<(String, String)>),
}

impl Selection {
    fn matches(&self, target: &str, name: &str) -> bool {
        match self {
            Selection::All => true,
            Selection::Prefix { target: t, prefix } => t == target && name.starts_with(prefix.as_str()),
            Selection::Exact(v) => v.iter().any(|(t, n)| t == target && n == name),
        }
    }

    fn covers_target(&self, target: &str) -> bool {
        match self {
            Selection::All => true,
            Selection::Prefix { target: t, .. } => t == target,
            Selection::Exact(v) => v.iter().any(|(t, _)| t == target),
        }
    }

    /// libtest arguments that narrow a run of `target` down (a superset for prefixes, which libtest treats as substrings).
    fn args(&self, target: &str) -> Vec<String> {
        match self {
            Selection::All => vec![],
            Selection::Prefix { prefix, .. } if prefix.is_empty() => vec![],
            Selection::Prefix { prefix, .. } => vec![prefix.clone()],
            Selection::Exact(v) => {
                let mut a: Vec<String> = v.iter().filter(|(t, _)| t == target).map(|(_, n)| n.clone()).collect();
                a.extend(["--exact".into(), "--include-ignored".into()]);
                a
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    Building,
    Running,
    Done,
    Failed,
}

/// Things the panel asks the app to do.
pub enum Action {
    Open(PathBuf, usize),
    Debug(BuildSpec, String),
    Profile(BuildSpec, String),
}

// ---------------- libtest output parser ----------------

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Result(String, Status),
    Detail(String, String),
}

#[derive(Default)]
pub struct Parser {
    block: Option<(String, Vec<String>)>,
}

impl Parser {
    pub fn feed(&mut self, line: &str) -> Vec<Parsed> {
        let mut out = vec![];
        if let Some(rest) = line.strip_prefix("test ") {
            if let Some((name, res)) = rest.rsplit_once(" ... ") {
                let name = name.strip_suffix(" - should panic").unwrap_or(name).to_string();
                let status = match res.trim() {
                    "ok" => Some(Status::Passed),
                    "FAILED" => Some(Status::Failed),
                    r if r.starts_with("ignored") => Some(Status::Ignored),
                    _ => None,
                };
                if let Some(s) = status {
                    out.push(Parsed::Result(name, s));
                }
                return out;
            }
        }
        if let Some(name) = line.strip_prefix("---- ").and_then(|l| l.strip_suffix(" stdout ----").or_else(|| l.strip_suffix(" stderr ----"))) {
            self.flush(&mut out);
            self.block = Some((name.to_string(), vec![]));
        } else if line == "failures:" || line.starts_with("test result:") {
            self.flush(&mut out);
        } else if let Some((_, lines)) = &mut self.block {
            lines.push(line.to_string());
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Parsed> {
        let mut out = vec![];
        self.flush(&mut out);
        out
    }

    fn flush(&mut self, out: &mut Vec<Parsed>) {
        if let Some((name, mut lines)) = self.block.take() {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            out.push(Parsed::Detail(name, lines.join("\n")));
        }
    }
}

/// `name: test` lines of `--list --format terse`.
pub fn parse_list(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.strip_suffix(": test")).map(str::to_string).collect()
}

/// `src/x.rs:12:5` of the first panic message in a failure's output.
pub fn panic_location(output: &str) -> Option<(String, usize)> {
    let at = output.find("panicked at ")? + "panicked at ".len();
    let rest = &output[at..];
    let end = rest.find(|c: char| c == '\n' || c == ' ').unwrap_or(rest.len());
    let loc = rest[..end].trim_end_matches(':');
    let mut it = loc.rsplitn(3, ':');
    let _col = it.next()?;
    let line: usize = it.next()?.parse().ok()?;
    Some((it.next()?.to_string(), line))
}

// ---------------- static discovery (no build) ----------------

/// A test found by reading the sources.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub name: String,
    pub ignored: bool,
    pub file: PathBuf,
    pub line: usize,
}

fn is_test_attr(a: &str) -> bool {
    let inner = a.trim().trim_start_matches("#[").trim_end_matches(']').trim();
    let path = inner.split('(').next().unwrap_or("").trim();
    path == "test" || path.ends_with("::test")
}

fn mod_path_attr(a: &str) -> Option<String> {
    let inner = a.trim().strip_prefix("#[")?.strip_suffix(']')?.trim();
    let rest = inner.strip_prefix("path")?.trim().strip_prefix('=')?.trim();
    Some(rest.trim_matches('"').to_string())
}

/// Collect the `#[test]` functions of the module tree rooted at `file`. `dir` is where this module's `mod x;` files live.
pub fn scan_file(file: &Path, mod_path: &str, dir: &Path, out: &mut Vec<Found>, seen: &mut Vec<PathBuf>) {
    if seen.contains(&file.to_path_buf()) || seen.len() > 2000 {
        return;
    }
    seen.push(file.to_path_buf());
    let Ok(src) = std::fs::read_to_string(file) else { return };
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&tree_sitter_rust::LANGUAGE.into()).is_err() {
        return;
    }
    let Some(tree) = parser.parse(&src, None) else { return };
    walk(tree.root_node(), src.as_bytes(), file, mod_path, dir, out, seen);
}

fn walk(container: tree_sitter::Node, src: &[u8], file: &Path, path: &str, dir: &Path, out: &mut Vec<Found>, seen: &mut Vec<PathBuf>) {
    let join = |n: &str| if path.is_empty() { n.to_string() } else { format!("{path}::{n}") };
    let mut attrs: Vec<String> = vec![];
    let mut cur = container.walk();
    for node in container.named_children(&mut cur) {
        let text = |n: tree_sitter::Node| n.utf8_text(src).unwrap_or("").to_string();
        match node.kind() {
            "attribute_item" => attrs.push(text(node)),
            "function_item" => {
                if attrs.iter().any(|a| is_test_attr(a)) {
                    if let Some(name) = node.child_by_field_name("name") {
                        out.push(Found {
                            name: join(&text(name)),
                            ignored: attrs.iter().any(|a| a.trim().starts_with("#[ignore")),
                            file: file.to_path_buf(),
                            line: name.start_position().row,
                        });
                    }
                }
                attrs.clear();
            }
            "mod_item" => {
                if let Some(name) = node.child_by_field_name("name").map(text) {
                    let sub = join(&name);
                    match node.child_by_field_name("body") {
                        Some(body) => walk(body, src, file, &sub, &dir.join(&name), out, seen),
                        None => {
                            let explicit = attrs.iter().find_map(|a| mod_path_attr(a));
                            let cands = match explicit {
                                Some(p) => vec![file.parent().unwrap_or(dir).join(p)],
                                None => vec![dir.join(format!("{name}.rs")), dir.join(&name).join("mod.rs")],
                            };
                            if let Some(f) = cands.into_iter().find(|c| c.is_file()) {
                                let child_dir = if f.file_name().is_some_and(|n| n == "mod.rs") { f.parent().unwrap().to_path_buf() } else { dir.join(&name) };
                                scan_file(&f, &sub, &child_dir, out, seen);
                            }
                        }
                    }
                }
                attrs.clear();
            }
            "line_comment" | "block_comment" => {}
            _ => attrs.clear(),
        }
    }
}

/// The workspace's test targets from `cargo metadata` output: (target, crate root file).
pub fn metadata_targets(json: &str) -> Vec<(Target, PathBuf)> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let mut out = vec![];
    for pkg in v["packages"].as_array().into_iter().flatten() {
        let Some(manifest) = pkg["manifest_path"].as_str().map(PathBuf::from) else { continue };
        for t in pkg["targets"].as_array().into_iter().flatten() {
            if t["test"] != true {
                continue;
            }
            let (Some(name), Some(kind), Some(src)) = (t["name"].as_str(), t["kind"].as_array().and_then(|k| k.first()).and_then(|k| k.as_str()), t["src_path"].as_str()) else { continue };
            let (what, select) = match kind {
                "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro" => ("lib", vec!["--lib".to_string()]),
                "bin" => ("bin", vec!["--bin".to_string(), name.to_string()]),
                "test" => ("test", vec!["--test".to_string(), name.to_string()]),
                _ => continue,
            };
            let Some(dir) = manifest.parent().map(Path::to_path_buf) else { continue };
            out.push((Target { label: format!("{name} ({what})"), exe: PathBuf::new(), dir, manifest: manifest.clone(), select }, PathBuf::from(src)));
        }
    }
    out
}

/// Targets and tests of the workspace at `root`, without building anything.
fn static_scan(root: &Path) -> Option<(Vec<Target>, Vec<(usize, Found)>)> {
    let out = Command::new("cargo").args(["metadata", "--no-deps", "--format-version", "1"]).current_dir(root).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut targets = metadata_targets(&String::from_utf8_lossy(&out.stdout));
    targets.sort_by(|a, b| a.0.label.cmp(&b.0.label));
    let mut tests = vec![];
    for (i, (_, src)) in targets.iter().enumerate() {
        let mut found = vec![];
        scan_file(src, "", src.parent().unwrap_or(root), &mut found, &mut vec![]);
        tests.extend(found.into_iter().map(|f| (i, f)));
    }
    Some((targets.into_iter().map(|t| t.0).collect(), tests))
}

// ---------------- worker ----------------

enum Msg {
    Log(String),
    Targets(Vec<Target>),
    Listed { target: usize, tests: Vec<String>, ignored: Vec<String> },
    Result { target: usize, name: String, status: Status },
    Detail { target: usize, name: String, text: String },
    TargetDone { target: usize, code: Option<i32> },
    Finished { ok: bool },
}

struct Req {
    cwd: PathBuf,
    sel: Selection,
    run: bool,
}

fn artifacts(line: &str) -> Option<Target> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["reason"] != "compiler-artifact" || v["profile"]["test"] != true {
        return None;
    }
    let exe = PathBuf::from(v["executable"].as_str()?);
    let manifest = PathBuf::from(v["manifest_path"].as_str()?);
    let name = v["target"]["name"].as_str()?.to_string();
    let kind = v["target"]["kind"].as_array()?.first()?.as_str()?.to_string();
    let (what, select) = match kind.as_str() {
        "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro" => ("lib", vec!["--lib".to_string()]),
        "bin" => ("bin", vec!["--bin".to_string(), name.clone()]),
        "test" => ("test", vec!["--test".to_string(), name.clone()]),
        _ => return None,
    };
    let dir = manifest.parent()?.to_path_buf();
    Some(Target { label: format!("{name} ({what})"), exe, dir, manifest, select })
}

fn run_child(cmd: &mut Command, pid: &AtomicI32) -> std::io::Result<std::process::Child> {
    let child = cmd.spawn()?;
    pid.store(child.id() as i32, Ordering::Relaxed);
    Ok(child)
}

fn worker(req: Req, tx: mpsc::Sender<Msg>, cancel: Arc<AtomicBool>, pid: Arc<AtomicI32>, ctx: egui::Context) {
    let send = |m: Msg| {
        let _ = tx.send(m);
        ctx.request_repaint();
    };
    let ok = (|| -> Result<(), String> {
        // 1. build every test executable
        let mut child = run_child(
            Command::new("cargo")
                .args(["test", "--no-run", "--workspace", "--message-format=json-render-diagnostics"])
                .current_dir(&req.cwd)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            &pid,
        )
        .map_err(|e| format!("cannot run cargo: {e}"))?;
        let stderr = child.stderr.take().unwrap();
        let (tx2, ctx2) = (tx.clone(), ctx.clone());
        let err_thread = std::thread::spawn(move || {
            for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx2.send(Msg::Log(l));
                ctx2.request_repaint();
            }
        });
        let mut targets: Vec<Target> = vec![];
        for l in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
            if let Some(t) = artifacts(&l) {
                if !targets.iter().any(|x| x.exe == t.exe) {
                    targets.push(t);
                }
            }
        }
        let built = child.wait().map(|s| s.success()).unwrap_or(false);
        let _ = err_thread.join();
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        if !built {
            return Err("build failed".into());
        }
        targets.sort_by(|a, b| a.label.cmp(&b.label));
        send(Msg::Targets(targets.clone()));

        // 2. list each target's tests, 3. run them
        for (i, t) in targets.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let base = |args: &[&str]| {
                let mut c = Command::new(&t.exe);
                c.args(args).current_dir(&t.dir).env("CARGO_MANIFEST_DIR", &t.dir).stdout(Stdio::piped()).stderr(Stdio::null());
                c
            };
            let list = |c: &mut Command| c.output().map(|o| parse_list(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
            let tests = list(&mut base(&["--list", "--format", "terse"]));
            let ignored = list(&mut base(&["--list", "--format", "terse", "--ignored"]));
            send(Msg::Listed { target: i, tests, ignored });
            if !req.run || !req.sel.covers_target(&t.label) {
                continue;
            }
            let mut args = req.sel.args(&t.label);
            args.extend(["--color".into(), "never".into()]);
            let mut child = match run_child(
                Command::new(&t.exe).args(&args).current_dir(&t.dir).env("CARGO_MANIFEST_DIR", &t.dir).stdout(Stdio::piped()).stderr(Stdio::piped()),
                &pid,
            ) {
                Ok(c) => c,
                Err(e) => {
                    send(Msg::Log(format!("cannot run {}: {e}", t.exe.display())));
                    continue;
                }
            };
            let stderr = child.stderr.take().unwrap();
            let (tx2, ctx2) = (tx.clone(), ctx.clone());
            let err_thread = std::thread::spawn(move || {
                for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let _ = tx2.send(Msg::Log(l));
                    ctx2.request_repaint();
                }
            });
            let mut parser = Parser::default();
            let emit = |ev: Vec<Parsed>| {
                for e in ev {
                    match e {
                        Parsed::Result(name, status) => send(Msg::Result { target: i, name, status }),
                        Parsed::Detail(name, text) => send(Msg::Detail { target: i, name, text }),
                    }
                }
            };
            for l in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
                emit(parser.feed(&l));
            }
            emit(parser.finish());
            let code = child.wait().ok().and_then(|s| s.code());
            let _ = err_thread.join();
            send(Msg::TargetDone { target: i, code });
        }
        Ok(())
    })();
    if let Err(e) = &ok {
        if e != "cancelled" {
            send(Msg::Log(e.clone()));
        }
    }
    send(Msg::Finished { ok: ok.is_ok() });
}

// ---------------- panel state ----------------

pub struct TestRun {
    pub phase: Phase,
    ctx: egui::Context,
    pub targets: Vec<Target>,
    pub cases: Vec<Case>,
    pub log: Vec<String>,
    selected: Option<usize>,
    filter: String,
    show_passed: bool,
    show_ignored: bool,
    rx: Option<mpsc::Receiver<Msg>>,
    cancel: Arc<AtomicBool>,
    pid: Arc<AtomicI32>,
    started: Instant,
    pub took: Option<Duration>,
    /// the selection of the run in flight
    sel: Selection,
    running: bool,
    root: PathBuf,
    scan_rx: Option<mpsc::Receiver<Option<(Vec<Target>, Vec<(usize, Found)>)>>>,
    scan_dirty: bool,
    scan_at: Instant,
}

impl TestRun {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            phase: Phase::Idle,
            ctx: ctx.clone(),
            targets: vec![],
            cases: vec![],
            log: vec![],
            selected: None,
            filter: String::new(),
            show_passed: true,
            show_ignored: true,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            pid: Arc::new(AtomicI32::new(0)),
            started: Instant::now(),
            took: None,
            sel: Selection::All,
            running: false,
            root: PathBuf::new(),
            scan_rx: None,
            scan_dirty: false,
            scan_at: Instant::now(),
        }
    }

    /// Read the project's tests from its sources in the background, so the panel is populated without a build.
    pub fn scan(&mut self, root: &Path) {
        if self.root != root {
            self.root = root.to_path_buf();
            self.targets.clear();
            self.cases.clear();
            self.selected = None;
            self.phase = Phase::Idle;
            self.log.clear();
            self.took = None;
        }
        self.scan_dirty = true;
        self.scan_at = Instant::now() - Duration::from_secs(10);
    }

    /// Sources changed: look again soon.
    pub fn mark_dirty(&mut self) {
        self.scan_dirty = true;
        self.scan_at = Instant::now();
    }

    fn start_scan(&mut self) {
        let (tx, rx) = mpsc::channel();
        let (root, ctx) = (self.root.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(static_scan(&root));
            ctx.request_repaint();
        });
        self.scan_rx = Some(rx);
        self.scan_dirty = false;
    }

    fn merge_scan(&mut self, targets: Vec<Target>, found: Vec<(usize, Found)>) {
        let sel_name = self.selected_key();
        // targets: keep the known ones (they may know their executable), add new ones at the end so indexes stay valid
        let map: Vec<usize> = targets
            .into_iter()
            .map(|t| match self.targets.iter().position(|x| x.label == t.label) {
                Some(i) => i,
                None => {
                    self.targets.push(t);
                    self.targets.len() - 1
                }
            })
            .collect();
        let mut keep: Vec<bool> = vec![true; self.cases.len()];
        let scanned: std::collections::HashSet<usize> = map.iter().copied().collect();
        for (k, c) in self.cases.iter().enumerate() {
            // sources are authoritative only for tests the executable has not confirmed
            if !c.listed && scanned.contains(&c.target) && !found.iter().any(|(t, f)| map[*t] == c.target && f.name == c.name) {
                keep[k] = false;
            }
        }
        let mut k = 0;
        self.cases.retain(|_| {
            k += 1;
            keep[k - 1]
        });
        for (t, f) in found {
            let target = map[t];
            match self.cases.iter_mut().find(|c| c.target == target && c.name == f.name) {
                Some(c) => c.loc = Some((f.file, f.line)),
                None => self.cases.push(Case {
                    target,
                    name: f.name,
                    status: if f.ignored { Status::Ignored } else { Status::NotRun },
                    output: String::new(),
                    listed: false,
                    loc: Some((f.file, f.line)),
                }),
            }
        }
        self.cases.sort_by(|a, b| (a.target, &a.name).cmp(&(b.target, &b.name)));
        self.reselect(sel_name);
    }

    fn selected_key(&self) -> Option<(String, String)> {
        self.selected.and_then(|i| self.cases.get(i)).map(|c| (self.label_of(c).to_string(), c.name.clone()))
    }

    fn reselect(&mut self, key: Option<(String, String)>) {
        self.selected = key.and_then(|(l, n)| self.cases.iter().position(|c| self.targets[c.target].label == l && c.name == n));
    }

    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Building | Phase::Running)
    }

    pub fn count(&self, s: Status) -> usize {
        self.cases.iter().filter(|c| c.status == s).count()
    }

    fn label_of(&self, c: &Case) -> &str {
        self.targets.get(c.target).map_or("", |t| t.label.as_str())
    }

    /// Build, discover and (when `run`) run the selected tests.
    pub fn start(&mut self, root: &Path, sel: Selection, run: bool) {
        self.cancel();
        self.log.clear();
        self.took = None;
        self.started = Instant::now();
        self.sel = sel.clone();
        self.running = run;
        if run {
            // everything the selection covers is about to run; stale output goes away
            for i in 0..self.cases.len() {
                let label = self.label_of(&self.cases[i]).to_string();
                if sel.matches(&label, &self.cases[i].name) {
                    self.cases[i].status = Status::Running;
                    self.cases[i].output.clear();
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.pid = Arc::new(AtomicI32::new(0));
        let (cancel, pid, ctx) = (self.cancel.clone(), self.pid.clone(), self.ctx.clone());
        let req = Req { cwd: root.to_path_buf(), sel, run };
        std::thread::spawn(move || worker(req, tx, cancel, pid, ctx));
        self.rx = Some(rx);
        self.phase = Phase::Building;
    }

    pub fn run_all(&mut self, root: &Path) {
        self.start(root, Selection::All, true);
    }

    pub fn rerun_failed(&mut self, root: &Path) {
        let failed: Vec<(String, String)> = self.cases.iter().filter(|c| c.status == Status::Failed).map(|c| (self.label_of(c).to_string(), c.name.clone())).collect();
        if failed.is_empty() {
            return;
        }
        self.start(root, Selection::Exact(failed), true);
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let pid = self.pid.load(Ordering::Relaxed);
        if pid > 0 {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        if self.busy() {
            self.finish(false);
        }
        self.rx = None;
    }

    fn finish(&mut self, ok: bool) {
        self.took = Some(self.started.elapsed());
        for c in &mut self.cases {
            if c.status == Status::Running {
                c.status = Status::NotRun;
            }
        }
        self.phase = if ok { Phase::Done } else { Phase::Failed };
    }

    pub fn poll(&mut self) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(r) = rx.try_recv() {
                self.scan_rx = None;
                // a build in flight is more accurate than the scan
                if let Some((t, f)) = r.filter(|_| !self.busy()) {
                    self.merge_scan(t, f);
                }
            }
        }
        if self.scan_dirty && self.scan_rx.is_none() && !self.busy() && !self.root.as_os_str().is_empty() && self.scan_at.elapsed() > Duration::from_millis(800) {
            self.start_scan();
        }
        let mut msgs = vec![];
        if let Some(rx) = &self.rx {
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            match m {
                Msg::Log(l) => {
                    self.log.push(l);
                    if self.log.len() > 5000 {
                        self.log.drain(..1000);
                    }
                }
                Msg::Targets(t) => {
                    // remember results across rebuilds by (label, name)
                    let old: Vec<(String, Case)> = self.cases.iter().map(|c| (self.label_of(c).to_string(), c.clone())).collect();
                    let sel_name = self.selected_key();
                    self.targets = t;
                    self.cases = old.into_iter().filter_map(|(label, c)| Some(Case { target: self.targets.iter().position(|t| t.label == label)?, ..c })).collect();
                    self.cases.sort_by(|a, b| (a.target, &a.name).cmp(&(b.target, &b.name)));
                    self.reselect(sel_name);
                    self.phase = Phase::Running;
                }
                Msg::Listed { target, tests, ignored } => {
                    let sel_name = self.selected_key();
                    let label = self.targets[target].label.clone();
                    let mut names: Vec<String> = tests;
                    for n in &ignored {
                        if !names.contains(n) {
                            names.push(n.clone());
                        }
                    }
                    // drop tests that no longer exist, add new ones
                    self.cases.retain(|c| c.target != target || names.contains(&c.name));
                    for n in names {
                        let is_ignored = ignored.contains(&n);
                        match self.cases.iter_mut().find(|c| c.target == target && c.name == n) {
                            Some(c) => {
                                c.listed = true;
                                if is_ignored && c.status == Status::NotRun {
                                    c.status = Status::Ignored;
                                }
                            }
                            None => {
                                let status = if self.running && self.sel.matches(&label, &n) {
                                    Status::Running
                                } else if is_ignored {
                                    Status::Ignored
                                } else {
                                    Status::NotRun
                                };
                                self.cases.push(Case { target, name: n, status, output: String::new(), listed: true, loc: None });
                            }
                        }
                    }
                    self.cases.sort_by(|a, b| (a.target, &a.name).cmp(&(b.target, &b.name)));
                    self.reselect(sel_name);
                }
                Msg::Result { target, name, status } => {
                    if let Some(c) = self.cases.iter_mut().find(|c| c.target == target && c.name == name) {
                        c.status = status;
                    }
                }
                Msg::Detail { target, name, text } => {
                    if let Some(c) = self.cases.iter_mut().find(|c| c.target == target && c.name == name) {
                        c.output = text;
                    }
                }
                Msg::TargetDone { target, code } => {
                    // the process died without reporting everything (crash, abort, exit()): fail what was still running
                    if code.is_none() {
                        for c in self.cases.iter_mut().filter(|c| c.target == target && c.status == Status::Running) {
                            c.status = Status::Failed;
                            c.output = "the test process ended without reporting a result (crashed or aborted)".into();
                        }
                    }
                }
                Msg::Finished { ok } => {
                    self.rx = None;
                    self.finish(ok);
                }
            }
        }
        if self.busy() {
            self.ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    /// Build spec to debug or profile one test.
    fn spec_for(&self, i: usize, release: bool) -> Option<(BuildSpec, String)> {
        let c = self.cases.get(i)?;
        let t = self.targets.get(c.target)?;
        let mut cargo_args: Vec<String> = vec!["test".into(), "--no-run".into()];
        if release {
            cargo_args.push("--release".into());
        }
        cargo_args.extend(["--manifest-path".into(), t.manifest.to_string_lossy().into_owned()]);
        cargo_args.extend(t.select.iter().cloned());
        let env = vec![("CARGO_MANIFEST_DIR".to_string(), t.dir.to_string_lossy().into_owned())];
        let run_args = vec![c.name.clone(), "--exact".into(), "--nocapture".into(), "--include-ignored".into()];
        Some((BuildSpec { cargo_args, run_args, cwd: t.dir.clone(), env }, c.name.clone()))
    }

    // ---------------- UI ----------------

    pub fn badge(&self) -> String {
        let (f, p) = (self.count(Status::Failed), self.count(Status::Passed));
        match self.phase {
            Phase::Building | Phase::Running => "…".into(),
            _ if f > 0 => format!("✖ {f}"),
            _ if p > 0 => format!("✔ {p}"),
            _ => String::new(),
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, root: &Path) -> Vec<Action> {
        let th = crate::theme::theme();
        let mut actions = vec![];
        let mut run: Option<(Selection, bool)> = None;
        let mut stop = false;

        ui.horizontal(|ui| {
            let busy = self.busy();
            if ui.add_enabled(!busy, egui::Button::new("▶ Run all")).on_hover_text("Run every test in the workspace").clicked() {
                run = Some((Selection::All, true));
            }
            let failed = self.count(Status::Failed);
            if ui.add_enabled(!busy && failed > 0, egui::Button::new("↻ Rerun failed")).clicked() {
                run = Some((Selection::Exact(self.cases.iter().filter(|c| c.status == Status::Failed).map(|c| (self.label_of(c).to_string(), c.name.clone())).collect()), true));
            }
            if ui.add_enabled(busy, egui::Button::new("⏹ Stop")).clicked() {
                stop = true;
            }
            if ui.add_enabled(!busy, egui::Button::new("⟳ Refresh")).on_hover_text("Rebuild and list the tests without running them").clicked() {
                run = Some((Selection::All, false));
            }
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("filter").desired_width(140.0));
            ui.checkbox(&mut self.show_passed, "passed");
            ui.checkbox(&mut self.show_ignored, "ignored");
            let (p, f, i, n) = (self.count(Status::Passed), self.count(Status::Failed), self.count(Status::Ignored), self.cases.len());
            let mut s = format!("{n} tests");
            if p + f > 0 || busy {
                s = format!("{p} passed, {f} failed, {i} ignored of {n}");
            }
            let status = match self.phase {
                Phase::Building => " — building…".to_string(),
                Phase::Running => format!(" — running {:.0}s", self.started.elapsed().as_secs_f32()),
                Phase::Done => self.took.map(|t| format!(" — {:.1}s", t.as_secs_f32())).unwrap_or_default(),
                Phase::Failed => " — failed".into(),
                Phase::Idle => String::new(),
            };
            ui.label(RichText::new(format!("{s}{status}")).color(if f > 0 { Color32::from_rgb(0xf7, 0x76, 0x8e) } else { th.weak }));
        });
        ui.separator();

        if self.cases.is_empty() {
            if self.busy() || !self.log.is_empty() {
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).monospace().size(12.0));
                    }
                });
            } else {
                ui.add_space(8.0);
                ui.label(RichText::new("No tests found. Press Run all to build and run them, or Refresh to rebuild and list them.").color(th.weak));
            }
        } else {
            egui::Panel::right("test_detail").resizable(true).default_size(ui.available_width() * 0.5).show_separator_line(true).show(ui, |ui| {
                self.detail(ui, &mut actions);
            });
            self.tree(ui, root, &mut run, &mut actions);
        }

        if stop {
            self.cancel();
        }
        if let Some((sel, r)) = run {
            self.start(root, sel, r);
        }
        actions
    }

    fn visible(&self, c: &Case) -> bool {
        let f = self.filter.trim();
        (f.is_empty() || c.name.contains(f))
            && match c.status {
                Status::Passed => self.show_passed,
                Status::Ignored => self.show_ignored,
                _ => true,
            }
    }

    fn tree(&mut self, ui: &mut Ui, _root: &Path, run: &mut Option<(Selection, bool)>, actions: &mut Vec<Action>) {
        #[derive(Default)]
        struct Node {
            kids: BTreeMap<String, Node>,
            leaf: Option<usize>,
        }
        let mut tops: Vec<(usize, Node)> = vec![];
        for (i, c) in self.cases.iter().enumerate() {
            if !self.visible(c) {
                continue;
            }
            if tops.last().map(|t| t.0) != Some(c.target) {
                tops.push((c.target, Node::default()));
            }
            let mut n = &mut tops.last_mut().unwrap().1;
            let parts: Vec<&str> = c.name.split("::").collect();
            for (k, p) in parts.iter().enumerate() {
                n = n.kids.entry((*p).to_string()).or_default();
                if k + 1 == parts.len() {
                    n.leaf = Some(i);
                }
            }
        }
        let busy = self.busy();
        egui::ScrollArea::both().id_salt("test_tree").auto_shrink([false; 2]).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            // status of a group: the worst of what is inside
            fn agg(n: &Node, cases: &[Case]) -> (Status, usize, usize) {
                let mut worst = Status::NotRun;
                let (mut done, mut total) = (0, 0);
                let mut visit = |s: Status| {
                    total += 1;
                    if s == Status::Passed {
                        done += 1;
                    }
                    let rank = |s: Status| match s {
                        Status::Failed => 4,
                        Status::Running => 3,
                        Status::Passed => 2,
                        Status::Ignored => 1,
                        Status::NotRun => 0,
                    };
                    if rank(s) > rank(worst) {
                        worst = s;
                    }
                };
                fn walk(n: &Node, cases: &[Case], f: &mut dyn FnMut(Status)) {
                    if let Some(i) = n.leaf {
                        f(cases[i].status);
                    }
                    for k in n.kids.values() {
                        walk(k, cases, f);
                    }
                }
                walk(n, cases, &mut visit);
                (worst, done, total)
            }
            #[allow(clippy::too_many_arguments)]
            fn draw(me: &mut TestRun, ui: &mut Ui, id: &str, target: usize, path: &str, name: &str, n: &Node, busy: bool, run: &mut Option<(Selection, bool)>, actions: &mut Vec<Action>) {
                let label = me.targets[target].label.clone();
                if n.kids.is_empty() {
                    if let Some(i) = n.leaf {
                        let c = &me.cases[i];
                        let (icon, col) = status_style(c.status);
                        let text = RichText::new(format!("{icon} {name}")).color(col);
                        let r = ui.selectable_label(me.selected == Some(i), text);
                        if r.clicked() {
                            me.selected = Some(i);
                        }
                        if r.double_clicked() {
                            if let Some((p, l)) = source_of(&me.cases[i], &me.targets[target].dir) {
                                actions.push(Action::Open(p, l));
                            }
                        }
                        r.context_menu(|ui| test_menu(me, ui, i, busy, run, actions));
                    }
                    return;
                }
                let (st, done, total) = agg(n, &me.cases);
                let (icon, col) = status_style(st);
                let title = RichText::new(format!("{icon} {name}")).color(col);
                let header = egui::CollapsingHeader::new(title).id_salt(id).default_open(true).show(ui, |ui| {
                    for (k, child) in &n.kids {
                        let cp = format!("{path}{k}");
                        let sub = if child.kids.is_empty() { cp.clone() } else { format!("{cp}::") };
                        draw(me, ui, &format!("{id}/{k}"), target, &sub, k, child, busy, run, actions);
                    }
                });
                header.header_response.clone().on_hover_text(format!("{done}/{total} passed"));
                header.header_response.context_menu(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new("▶ Run")).clicked() {
                        *run = Some((Selection::Prefix { target: label.clone(), prefix: path.to_string() }, true));
                        ui.close();
                    }
                });
            }
            let tops_data = tops;
            for (target, node) in &tops_data {
                let label = self.targets[*target].label.clone();
                let id = format!("t{target}");
                // the target is the root group; its modules hang below
                let (st, done, total) = agg(node, &self.cases);
                let (icon, col) = status_style(st);
                let h = egui::CollapsingHeader::new(RichText::new(format!("{icon} {label}")).strong().color(col)).id_salt(&id).default_open(true).show(ui, |ui| {
                    for (k, child) in &node.kids {
                        let sub = if child.kids.is_empty() { k.clone() } else { format!("{k}::") };
                        draw(self, ui, &format!("{id}/{k}"), *target, &sub, k, child, busy, run, actions);
                    }
                });
                h.header_response.clone().on_hover_text(format!("{done}/{total} passed"));
                h.header_response.context_menu(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new("▶ Run")).clicked() {
                        *run = Some((Selection::Prefix { target: label.clone(), prefix: String::new() }, true));
                        ui.close();
                    }
                });
            }
        });
    }

    fn detail(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let th = crate::theme::theme();
        let Some(i) = self.selected.filter(|i| *i < self.cases.len()) else {
            if self.phase == Phase::Failed || !self.log.is_empty() {
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).monospace().size(12.0));
                    }
                });
            } else {
                ui.label(RichText::new("Select a test to see its output.").color(th.weak));
            }
            return;
        };
        let c = self.cases[i].clone();
        let dir = self.targets[c.target].dir.clone();
        let (icon, col) = status_style(c.status);
        ui.label(RichText::new(format!("{icon} {}", c.name)).strong().color(col));
        if let Some((file, line)) = panic_location(&c.output) {
            let path = if Path::new(&file).is_absolute() { PathBuf::from(&file) } else { dir.join(&file) };
            if ui.link(format!("↗ {file}:{line}")).on_hover_text("Open the failing line").clicked() {
                actions.push(Action::Open(path, line.saturating_sub(1)));
            }
        } else if ui.link("↗ go to test").clicked() {
            if let Some((p, l)) = source_of(&c, &dir) {
                actions.push(Action::Open(p, l));
            }
        }
        ui.separator();
        egui::ScrollArea::both().id_salt("test_out").auto_shrink([false; 2]).show(ui, |ui| match (c.status, c.output.is_empty()) {
            (_, false) => {
                ui.add(egui::Label::new(RichText::new(&c.output).monospace().size(12.0)).selectable(true));
            }
            (Status::Passed, _) => {
                ui.label(RichText::new("Passed. Output of passing tests is not captured.").color(th.weak));
            }
            (Status::Running, _) => {
                ui.label(RichText::new("Running…").color(th.weak));
            }
            _ => {}
        });
    }
}

fn test_menu(me: &mut TestRun, ui: &mut Ui, i: usize, busy: bool, run: &mut Option<(Selection, bool)>, actions: &mut Vec<Action>) {
    let (label, name, target) = (me.label_of(&me.cases[i]).to_string(), me.cases[i].name.clone(), me.cases[i].target);
    if ui.add_enabled(!busy, egui::Button::new("▶ Run")).clicked() {
        *run = Some((Selection::Exact(vec![(label.clone(), name.clone())]), true));
        ui.close();
    }
    if ui.button("🐞 Debug").clicked() {
        if let Some((spec, title)) = me.spec_for(i, false) {
            actions.push(Action::Debug(spec, title));
        }
        ui.close();
    }
    if ui.button("⏱ Profile").clicked() {
        if let Some((spec, title)) = me.spec_for(i, true) {
            actions.push(Action::Profile(spec, title));
        }
        ui.close();
    }
    if ui.button("↗ Go to source").clicked() {
        if let Some((p, l)) = source_of(&me.cases[i], &me.targets[target].dir) {
            actions.push(Action::Open(p, l));
        }
        ui.close();
    }
}

pub fn status_style(s: Status) -> (&'static str, Color32) {
    let th = crate::theme::theme();
    match s {
        Status::Passed => ("✔", th.adapt(Color32::from_rgb(0x9e, 0xce, 0x6a))),
        Status::Failed => ("✖", Color32::from_rgb(0xf7, 0x76, 0x8e)),
        Status::Running => ("⏱", th.adapt(Color32::from_rgb(0xe0, 0xaf, 0x68))),
        Status::Ignored => ("◌", th.weak),
        Status::NotRun => ("○", th.weak),
    }
}

fn source_of(c: &Case, dir: &Path) -> Option<(PathBuf, usize)> {
    c.loc.clone().or_else(|| find_source(dir, &c.name))
}

/// Find `fn <leaf>` of a test in the package's sources; prefers the file the module path points to.
pub fn find_source(dir: &Path, name: &str) -> Option<(PathBuf, usize)> {
    let mut parts: Vec<&str> = name.split("::").collect();
    let leaf = parts.pop()?;
    let re = regex::Regex::new(&format!(r"\bfn\s+{}\b", regex::escape(leaf))).ok()?;
    let mut best: Option<(i32, PathBuf, usize)> = None;
    for e in ignore::WalkBuilder::new(dir).build().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "rs") || p.strip_prefix(dir).unwrap_or(p).components().any(|c| c.as_os_str() == "target") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(p) else { continue };
        if let Some(line) = text.lines().position(|l| re.is_match(l)) {
            let path = p.to_string_lossy();
            // the more module names appear in the file's path, the likelier it is the right one
            let score = parts.iter().filter(|m| path.contains(&format!("/{m}.rs")) || path.contains(&format!("/{m}/"))).count() as i32;
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, p.to_path_buf(), line));
            }
        }
    }
    best.map(|(_, p, l)| (p, l))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(text: &str) -> Vec<Parsed> {
        let mut p = Parser::default();
        let mut v: Vec<Parsed> = text.lines().flat_map(|l| p.feed(l)).collect();
        v.extend(p.finish());
        v
    }

    #[test]
    fn parses_results_and_failure_blocks() {
        let out = "\nrunning 4 tests\ntest a::ok_one ... ok\ntest a::bad ... FAILED\ntest b::skipped ... ignored, not now\ntest b::panics - should panic ... ok\n\nfailures:\n\n---- a::bad stdout ----\nthread 'a::bad' panicked at src/a.rs:12:9:\nassertion `left == right` failed\n  left: 1\n right: 2\nnote: run with `RUST_BACKTRACE=1`\n\n\nfailures:\n    a::bad\n\ntest result: FAILED. 2 passed; 1 failed; 1 ignored\n";
        let ev = feed_all(out);
        assert_eq!(ev[0], Parsed::Result("a::ok_one".into(), Status::Passed));
        assert_eq!(ev[1], Parsed::Result("a::bad".into(), Status::Failed));
        assert_eq!(ev[2], Parsed::Result("b::skipped".into(), Status::Ignored));
        assert_eq!(ev[3], Parsed::Result("b::panics".into(), Status::Passed));
        let Parsed::Detail(name, text) = &ev[4] else { panic!("{ev:?}") };
        assert_eq!(name, "a::bad");
        assert!(text.starts_with("thread 'a::bad' panicked at src/a.rs:12:9:"), "{text}");
        assert!(text.ends_with("RUST_BACKTRACE=1`"), "trailing blank lines trimmed: {text:?}");
        assert_eq!(ev.len(), 5);
        assert_eq!(panic_location(text), Some(("src/a.rs".into(), 12)));
    }

    #[test]
    fn list_and_selection() {
        assert_eq!(parse_list("a::b: test\nc: benchmark\nd::e: test\n"), ["a::b", "d::e"]);
        let s = Selection::Prefix { target: "x (lib)".into(), prefix: "a::".into() };
        assert!(s.matches("x (lib)", "a::b") && !s.matches("x (lib)", "b::a::c") && !s.matches("y (lib)", "a::b"));
        let e = Selection::Exact(vec![("x (lib)".into(), "a::b".into())]);
        assert_eq!(e.args("x (lib)"), ["a::b", "--exact", "--include-ignored"]);
        assert!(!e.covers_target("y (lib)"));
    }

    #[test]
    fn artifacts_are_test_targets_only() {
        let lib = r#"{"reason":"compiler-artifact","manifest_path":"/p/Cargo.toml","target":{"kind":["lib"],"name":"foo"},"profile":{"test":true},"executable":"/p/target/debug/deps/foo-1"}"#;
        let t = artifacts(lib).unwrap();
        assert_eq!((t.label.as_str(), t.select.as_slice(), t.dir.as_path()), ("foo (lib)", &["--lib".to_string()][..], Path::new("/p")));
        assert!(artifacts(&lib.replace("\"test\":true", "\"test\":false")).is_none());
        assert!(artifacts(&lib.replace("\"lib\"", "\"example\"")).is_none());
    }

    #[test]
    fn panic_locations() {
        assert_eq!(panic_location("thread 'x' panicked at tests/t.rs:7:5:\nboom"), Some(("tests/t.rs".into(), 7)));
        assert_eq!(panic_location("no panic here"), None);
    }

    #[test]
    fn scans_sources_for_tests() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scan-fixture");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/util")).unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            "mod util;\nmod plain;\n#[test]\nfn top() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    #[ignore = \"slow\"]\n    fn slow() {}\n    #[tokio::test]\n    async fn asynced() {}\n    fn helper() {}\n    mod inner {\n        #[test]\n        fn deep() {}\n    }\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("src/util/mod.rs"), "mod sub;\n#[test]\nfn in_util() {}\n").unwrap();
        std::fs::write(root.join("src/util/sub.rs"), "#[test]\nfn in_sub() {}\n").unwrap();
        std::fs::write(root.join("src/plain.rs"), "// a comment\n#[test]\nfn in_plain() {}\nfn not_a_test() {}\n").unwrap();
        let mut found = vec![];
        scan_file(&root.join("src/lib.rs"), "", &root.join("src"), &mut found, &mut vec![]);
        let mut names: Vec<(&str, bool)> = found.iter().map(|f| (f.name.as_str(), f.ignored)).collect();
        names.sort();
        assert_eq!(
            names,
            [("plain::in_plain", false), ("tests::asynced", false), ("tests::inner::deep", false), ("tests::slow", true), ("top", false), ("util::in_util", false), ("util::sub::in_sub", false)]
        );
        let top = found.iter().find(|f| f.name == "top").unwrap();
        assert_eq!(top.line, 3);
        assert!(top.file.ends_with("src/lib.rs"));
    }

    #[test]
    fn metadata_gives_test_targets() {
        let json = r#"{"packages":[{"manifest_path":"/w/a/Cargo.toml","targets":[
            {"kind":["lib"],"name":"a","src_path":"/w/a/src/lib.rs","test":true},
            {"kind":["bin"],"name":"a-cli","src_path":"/w/a/src/main.rs","test":true},
            {"kind":["test"],"name":"it","src_path":"/w/a/tests/it.rs","test":true},
            {"kind":["example"],"name":"ex","src_path":"/w/a/examples/ex.rs","test":false},
            {"kind":["custom-build"],"name":"build-script-build","src_path":"/w/a/build.rs","test":false}]}]}"#;
        let t = metadata_targets(json);
        let labels: Vec<&str> = t.iter().map(|x| x.0.label.as_str()).collect();
        assert_eq!(labels, ["a (lib)", "a-cli (bin)", "it (test)"]);
        assert_eq!(t[2].0.select, ["--test", "it"]);
        assert_eq!(t[0].1, Path::new("/w/a/src/lib.rs"));
    }

    fn wait(t: &mut TestRun) {
        let end = Instant::now() + Duration::from_secs(240);
        while t.busy() && Instant::now() < end {
            t.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        t.poll();
    }

    /// Builds a tiny crate with passing, failing and ignored tests and drives the real worker.
    /// Needs cargo; slow. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn runs_a_real_crate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-e2e");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname=\"tproj\"\nversion=\"0.1.0\"\nedition=\"2021\"\n").unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add(1, 2), 3); }\n    #[test]\n    fn broken() { assert_eq!(add(1, 1), 3); }\n    #[test]\n    #[ignore]\n    fn slow() {}\n    mod deep {\n        #[test]\n        fn nested() {}\n    }\n}\n",
        )
        .unwrap();
        let mut t = TestRun::new(&egui::Context::default());
        // the panel is populated from the sources before anything is built
        t.scan(&root);
        let end = Instant::now() + Duration::from_secs(30);
        while t.cases.is_empty() && Instant::now() < end {
            t.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        let names: Vec<(&str, Status)> = t.cases.iter().map(|c| (c.name.as_str(), c.status)).collect();
        assert_eq!(names, [("tests::adds", Status::NotRun), ("tests::broken", Status::NotRun), ("tests::deep::nested", Status::NotRun), ("tests::slow", Status::Ignored)]);
        assert!(t.cases.iter().all(|c| !c.listed && c.loc.is_some()));
        t.run_all(&root);
        wait(&mut t);
        let st = |t: &TestRun, n: &str| t.cases.iter().find(|c| c.name.ends_with(n)).unwrap_or_else(|| panic!("no {n}: {:#?}", t.log)).status;
        assert_eq!(t.phase, Phase::Done, "{:#?}", t.log);
        assert_eq!(st(&t, "tests::adds"), Status::Passed);
        assert_eq!(st(&t, "tests::broken"), Status::Failed);
        assert_eq!(st(&t, "tests::slow"), Status::Ignored);
        assert_eq!(st(&t, "deep::nested"), Status::Passed);
        let broken = t.cases.iter().find(|c| c.name.ends_with("broken")).unwrap();
        assert!(broken.output.contains("assertion `left == right` failed"), "{}", broken.output);
        assert_eq!(panic_location(&broken.output).map(|l| l.0), Some("src/lib.rs".into()));
        assert!(find_source(&t.targets[0].dir, &broken.name).is_some_and(|(p, l)| p.ends_with("src/lib.rs") && l == 7));

        // fix the test, rerun only the failed one
        let src = std::fs::read_to_string(root.join("src/lib.rs")).unwrap().replace("add(1, 1), 3", "add(1, 1), 2");
        std::fs::write(root.join("src/lib.rs"), src).unwrap();
        t.rerun_failed(&root);
        wait(&mut t);
        assert_eq!(st(&t, "tests::broken"), Status::Passed, "{:#?}", t.log);
        assert_eq!(t.count(Status::Failed), 0);
    }
}
