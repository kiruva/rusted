//! Debug session: build -> gdb or lldb-dap (DAP) -> breakpoints, stepping, stack, variables, console.
use crate::cargo_build::{self, BuildMsg};
use crate::dap::Dap;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

#[derive(Clone, Debug)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub value: String,
    pub ty: Option<String>,
    pub vref: i64,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Phase {
    Idle,
    Building,
    Launching,
    Running,
    Stopped,
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Con {
    Build,
    Debugger,
    Program,
    Input,
    Error,
}

pub enum Notice {
    /// Execution stopped; `path`/`line` (0-based) of the selected frame when it has source.
    #[allow(dead_code)]
    Stopped { path: Option<PathBuf>, line: usize },
    Running,
    Ended(String),
    Hover { path: PathBuf, pos: usize, text: String },
}

pub struct BuildSpec {
    pub cargo_args: Vec<String>,
    pub run_args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

enum Eval {
    Watch(usize),
    Hover(PathBuf, usize, String),
    #[allow(dead_code)]
    Repl(String),
}

enum Pending {
    Init,
    Launch,
    #[allow(dead_code)]
    SetBps(PathBuf),
    Other,
    Stack,
    Scopes,
    Vars(i64),
    Eval(Eval),
}

pub struct Debugger {
    pub phase: Phase,
    ctx: egui::Context,
    dap: Option<Dap>,
    pending: HashMap<i64, Pending>,
    build_rx: Option<mpsc::Receiver<BuildMsg>>,
    build_cancel: Option<Arc<AtomicBool>>,
    pub console: Vec<(Con, String)>,
    pub frames: Vec<Frame>,
    pub selected: usize,
    pub scopes: Vec<(String, i64)>,
    pub vars: HashMap<i64, Vec<Var>>,
    requested: HashSet<i64>,
    pub thread: i64,
    pub watches: Vec<(String, Option<String>)>,
    spec: Option<BuildSpec>,
    exe: Option<PathBuf>,
    initialized: bool,
    /// breakpoints as last sent to the adapter (0-based lines)
    pub sent: HashMap<PathBuf, Vec<usize>>,
    queued: HashMap<PathBuf, Vec<usize>>,
    tty_rx: Option<mpsc::Receiver<String>>,
    _tty_slave: Option<File>,
    pub break_on_panic: bool,
    pub title: String,
    adapter: Adapter,
    /// last step command and the source line it started from (to skip lldb's extra locations of the same line)
    stepping: Option<(&'static str, Option<(PathBuf, usize)>)>,
    last_reason: String,
}

fn open_pty() -> Option<(File, File, String)> {
    unsafe {
        let (mut m, mut s) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        if libc::openpty(&mut m, &mut s, name.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
            return None;
        }
        let path = std::ffi::CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned();
        Some((File::from_raw_fd(m), File::from_raw_fd(s), path))
    }
}

/// Which DAP adapter drives the debuggee.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Adapter {
    Gdb,
    Lldb,
}

/// The adapter to use and the program to start it with. macOS has no gdb: use Xcode's (or LLVM's) lldb-dap.
fn find_adapter() -> (Adapter, String) {
    if cfg!(target_os = "macos") {
        if let Some(p) = find_lldb_dap() {
            return (Adapter::Lldb, p);
        }
    }
    (Adapter::Gdb, "gdb".into())
}

pub(crate) fn find_lldb_dap() -> Option<String> {
    let usable = |p: &str| std::process::Command::new(p).arg("--help").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok();
    if let Ok(p) = std::env::var("RUSTED_LLDB_DAP") {
        if usable(&p) {
            return Some(p);
        }
    }
    let mut cands: Vec<String> = vec!["lldb-dap".into(), "lldb-vscode".into()];
    if let Ok(o) = std::process::Command::new("xcrun").args(["-f", "lldb-dap"]).output() {
        if o.status.success() {
            cands.insert(0, String::from_utf8_lossy(&o.stdout).trim().to_string());
        }
    }
    cands.extend(["/opt/homebrew/opt/llvm/bin/lldb-dap".into(), "/usr/local/opt/llvm/bin/lldb-dap".into()]);
    cands.into_iter().find(|c| usable(c))
}

/// Placeholder in the console input for the active adapter.
pub fn repl_hint() -> &'static str {
    if cfg!(target_os = "macos") { "evaluate / `lldb command" } else { "evaluate / gdb command" }
}

fn rust_etc() -> Option<String> {
    let out = std::process::Command::new("rustc").args(["--print", "sysroot"]).output().ok()?;
    Some(format!("{}/lib/rustlib/etc", String::from_utf8_lossy(&out.stdout).trim()))
}

impl Debugger {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            phase: Phase::Idle,
            ctx: ctx.clone(),
            dap: None,
            pending: HashMap::new(),
            build_rx: None,
            build_cancel: None,
            console: vec![],
            frames: vec![],
            selected: 0,
            scopes: vec![],
            vars: HashMap::new(),
            requested: HashSet::new(),
            thread: 1,
            watches: vec![],
            spec: None,
            exe: None,
            initialized: false,
            sent: HashMap::new(),
            queued: HashMap::new(),
            tty_rx: None,
            _tty_slave: None,
            break_on_panic: true,
            title: String::new(),
            adapter: Adapter::Gdb,
            stepping: None,
            last_reason: String::new(),
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self.phase, Phase::Idle | Phase::Ended)
    }

    pub fn is_stopped(&self) -> bool {
        self.phase == Phase::Stopped
    }

    fn log(&mut self, k: Con, s: impl Into<String>) {
        self.console.push((k, s.into()));
        if self.console.len() > 5000 {
            self.console.drain(..1000);
        }
    }

    /// Build the target, then launch it under the debug adapter. `bps`: breakpoints per file (0-based lines).
    pub fn start(&mut self, spec: BuildSpec, title: &str, bps: HashMap<PathBuf, Vec<usize>>) {
        self.stop();
        self.reset_session();
        self.title = title.to_string();
        self.console.clear();
        self.queued = bps;
        self.phase = Phase::Building;
        let mut label = String::from("cargo");
        for a in &spec.cargo_args {
            label.push(' ');
            label.push_str(&cargo_build::shell_quote(a));
        }
        self.log(Con::Build, format!("$ {label}"));
        let (rx, cancel) = cargo_build::spawn(&self.ctx, &spec.cwd, &spec.cargo_args, &spec.env);
        self.build_rx = Some(rx);
        self.build_cancel = Some(cancel);
        self.spec = Some(spec);
    }

    fn reset_session(&mut self) {
        self.pending.clear();
        self.frames.clear();
        self.scopes.clear();
        self.vars.clear();
        self.requested.clear();
        self.selected = 0;
        self.initialized = false;
        self.sent.clear();
        self.exe = None;
        for w in &mut self.watches {
            w.1 = None;
        }
    }

    /// Terminate everything (build, debuggee, adapter).
    pub fn stop(&mut self) {
        if let Some(c) = self.build_cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        self.build_rx = None;
        if let Some(d) = &mut self.dap {
            d.request("disconnect", json!({"terminateDebuggee": true}));
        }
        self.dap = None; // Drop kills the adapter (and with it the debuggee)
        self.tty_rx = None;
        self._tty_slave = None;
        if self.phase != Phase::Idle {
            self.phase = Phase::Ended;
        }
    }

    fn launch_adapter(&mut self, exe: PathBuf) {
        let (adapter, program) = find_adapter();
        self.adapter = adapter;
        let args = match adapter {
            Adapter::Gdb => match self.gdb_args() {
                Some(a) => a,
                None => return,
            },
            Adapter::Lldb => vec![],
        };
        match Dap::start(&self.ctx, &program, &args) {
            Ok(mut dap) => {
                let id = dap.request(
                    "initialize",
                    json!({"clientID": "rusted", "adapterID": if adapter == Adapter::Gdb { "gdb" } else { "lldb-dap" },
                           "linesStartAt1": true, "columnsStartAt1": true, "pathFormat": "path", "supportsVariableType": true}),
                );
                self.pending.insert(id, Pending::Init);
                self.dap = Some(dap);
                self.phase = Phase::Launching;
                self.exe = Some(exe);
            }
            Err(e) => {
                let hint = match adapter {
                    Adapter::Gdb => "install gdb (with Python) to debug",
                    Adapter::Lldb => "install Xcode or the Command Line Tools to debug",
                };
                self.log(Con::Error, format!("{e} — {hint}"));
                self.phase = Phase::Ended;
            }
        }
    }

    /// gdb arguments; also sets up the pty the program's output arrives through. None: failed (session ended).
    fn gdb_args(&mut self) -> Option<Vec<String>> {
        let spec = self.spec.as_ref()?;
        let Some((master, slave, tty)) = open_pty() else {
            self.log(Con::Error, "cannot allocate a pty for the program's output");
            self.phase = Phase::Ended;
            return None;
        };
        // program output arrives through the pty so it never mixes with the debugger protocol
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let mut m = master;
            let mut buf = [0u8; 4096];
            let mut carry = String::new();
            while let Ok(n) = m.read(&mut buf) {
                if n == 0 {
                    break;
                }
                carry.push_str(&String::from_utf8_lossy(&buf[..n]).replace('\r', ""));
                while let Some(i) = carry.find('\n') {
                    let line: String = carry.drain(..=i).collect();
                    let _ = tx.send(line.trim_end_matches('\n').to_string());
                }
                ctx.request_repaint();
            }
            if !carry.is_empty() {
                let _ = tx.send(carry);
            }
        });
        self.tty_rx = Some(rx);
        self._tty_slave = Some(slave);

        let mut args: Vec<String> = vec!["-nx".into(), "--interpreter=dap".into()];
        if let Some(etc) = rust_etc() {
            args.extend([
                format!("--directory={etc}"),
                "-iex".into(),
                format!("add-auto-load-safe-path {etc}"),
                "-iex".into(),
                format!("source {etc}/gdb_load_rust_pretty_printers.py"),
            ]);
        }
        args.extend(["-iex".into(), format!("set inferior-tty {tty}")]);
        args.extend(["-iex".into(), "set debuginfod enabled off".into()]);
        for (k, v) in &spec.env {
            args.extend(["-iex".into(), format!("set environment {k}={v}")]);
        }
        Some(args)
    }

    /// The DAP `launch` arguments for the active adapter.
    fn launch_args(&self, exe: &Path, spec: &BuildSpec) -> Value {
        let mut a = json!({"program": exe.to_string_lossy(), "args": spec.run_args, "cwd": spec.cwd.to_string_lossy()});
        if self.adapter == Adapter::Lldb {
            a["env"] = json!(spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>());
            a["stopOnEntry"] = json!(false);
            // Rust-aware value formatting (String, Vec, Option, ...), same as the gdb pretty-printers
            if let Some(etc) = rust_etc() {
                // lldb_lookup.py registers its own formatters on import
                a["initCommands"] = json!([format!("command script import \"{etc}/lldb_lookup.py\"")]);
            }
        }
        a
    }

    fn send(&mut self, cmd: &str, args: Value, p: Pending) {
        if let Some(d) = &mut self.dap {
            let id = d.request(cmd, args);
            self.pending.insert(id, p);
        }
    }

    pub fn set_breakpoints(&mut self, path: &Path, lines: Vec<usize>) {
        if self.sent.get(path) == Some(&lines) {
            return;
        }
        if !self.initialized || self.dap.is_none() {
            self.queued.insert(path.to_path_buf(), lines);
            return;
        }
        self.sent.insert(path.to_path_buf(), lines.clone());
        let bps: Vec<Value> = lines.iter().map(|l| json!({"line": l + 1})).collect();
        self.send(
            "setBreakpoints",
            json!({"source": {"path": path.to_string_lossy()}, "breakpoints": bps}),
            Pending::SetBps(path.to_path_buf()),
        );
    }

    fn step_cmd(&mut self, cmd: &'static str) {
        if self.phase == Phase::Stopped {
            let t = self.thread;
            self.stepping = (cmd != "continue").then(|| (cmd, self.frames.get(self.selected).and_then(|f| Some((f.path.clone()?, f.line)))));
            self.phase = Phase::Running;
            self.send(cmd, json!({"threadId": t}), Pending::Other);
        }
    }
    pub fn resume(&mut self) {
        self.step_cmd("continue");
    }
    pub fn step_over(&mut self) {
        self.step_cmd("next");
    }
    pub fn step_in(&mut self) {
        self.step_cmd("stepIn");
    }
    pub fn step_out(&mut self) {
        self.step_cmd("stepOut");
    }
    pub fn pause(&mut self) {
        if self.phase == Phase::Running {
            let t = self.thread;
            self.send("pause", json!({"threadId": t}), Pending::Other);
        }
    }

    pub fn select_frame(&mut self, i: usize) {
        if i >= self.frames.len() {
            return;
        }
        self.selected = i;
        self.scopes.clear();
        self.vars.clear();
        self.requested.clear();
        let id = self.frames[i].id;
        self.send("scopes", json!({"frameId": id}), Pending::Scopes);
        self.eval_watches();
    }

    pub fn expand(&mut self, vref: i64) {
        if vref > 0 && !self.vars.contains_key(&vref) && self.requested.insert(vref) {
            self.send("variables", json!({"variablesReference": vref}), Pending::Vars(vref));
        }
    }

    fn frame_id(&self) -> Option<i64> {
        self.frames.get(self.selected).map(|f| f.id)
    }

    fn eval_watches(&mut self) {
        let Some(fid) = self.frame_id() else { return };
        for i in 0..self.watches.len() {
            let e = self.watches[i].0.clone();
            self.send("evaluate", json!({"expression": e, "frameId": fid, "context": "watch"}), Pending::Eval(Eval::Watch(i)));
        }
    }

    pub fn add_watch(&mut self, expr: String) {
        self.watches.push((expr, None));
        self.eval_watches();
    }

    pub fn evaluate_repl(&mut self, expr: String) {
        self.log(Con::Input, format!("> {expr}"));
        let fid = self.frame_id();
        let mut a = json!({"expression": expr, "context": "repl"});
        if let Some(f) = fid {
            a["frameId"] = json!(f);
        }
        self.send("evaluate", a, Pending::Eval(Eval::Repl(expr)));
    }

    pub fn evaluate_hover(&mut self, path: PathBuf, pos: usize, expr: String) {
        if let Some(fid) = self.frame_id() {
            self.send("evaluate", json!({"expression": expr, "frameId": fid, "context": "hover"}), Pending::Eval(Eval::Hover(path, pos, expr)));
        }
    }

    /// Process build output, adapter messages and program output. Returns UI-relevant notices.
    pub fn poll(&mut self) -> Vec<Notice> {
        let mut notices = vec![];
        // build
        let mut done = None;
        if let Some(rx) = &self.build_rx {
            while let Ok(m) = rx.try_recv() {
                match m {
                    BuildMsg::Line(l) => self.console.push((Con::Build, l)),
                    BuildMsg::Done { ok, exe } => done = Some((ok, exe)),
                }
            }
        }
        if let Some((ok, exe)) = done {
            self.build_rx = None;
            self.build_cancel = None;
            match (ok, exe) {
                (true, Some(exe)) => {
                    self.log(Con::Build, format!("built {}", exe.display()));
                    self.launch_adapter(exe);
                }
                (true, None) => {
                    self.log(Con::Error, "build succeeded but produced no executable");
                    self.phase = Phase::Ended;
                    notices.push(Notice::Ended("nothing to debug".into()));
                }
                _ => {
                    self.log(Con::Error, "build failed");
                    self.phase = Phase::Ended;
                    notices.push(Notice::Ended("build failed".into()));
                }
            }
        }
        // program output
        let mut lines = vec![];
        if let Some(rx) = &self.tty_rx {
            while let Ok(l) = rx.try_recv() {
                lines.push(l);
            }
        }
        for l in lines {
            self.log(Con::Program, l);
        }
        // adapter
        let mut msgs = vec![];
        if let Some(d) = &self.dap {
            while let Ok(m) = d.rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            match m["type"].as_str() {
                Some("event") => self.on_event(&m, &mut notices),
                Some("response") => self.on_response(&m, &mut notices),
                _ => {}
            }
        }
        notices
    }

    fn on_event(&mut self, m: &Value, notices: &mut Vec<Notice>) {
        let body = &m["body"];
        match m["event"].as_str().unwrap_or("") {
            "initialized" => {
                self.initialized = true;
                let queued = std::mem::take(&mut self.queued);
                for (p, lines) in queued {
                    self.set_breakpoints(&p, lines);
                }
                if self.break_on_panic {
                    self.send("setFunctionBreakpoints", json!({"breakpoints": [{"name": "rust_panic"}]}), Pending::Other);
                }
                self.send("configurationDone", json!({}), Pending::Other);
            }
            "output" if self.adapter == Adapter::Lldb => {
                // lldb-dap forwards the program's stdout/stderr as output events; everything else is debugger chatter
                let text = body["output"].as_str().unwrap_or("").trim_end_matches('\n').to_string();
                let k = match body["category"].as_str() {
                    Some("stdout") | Some("stderr") => Con::Program,
                    _ => Con::Debugger,
                };
                if !text.is_empty() {
                    for l in text.lines() {
                        self.log(k, l.to_string());
                    }
                }
            }
            "output" => {
                // gdb prints its banner before the session starts; ignore it
                if self.initialized {
                    let text = body["output"].as_str().unwrap_or("").trim_end_matches('\n').to_string();
                    // breakpoints are set before the program is loaded, which makes gdb chatty
                    let noise = ["pending.", "No source file named", "No symbol table is loaded", "No symbol \"rust_panic\""];
                    if !text.is_empty() && !noise.iter().any(|n| text.contains(n)) {
                        let k = if body["category"] == "stderr" { Con::Error } else { Con::Debugger };
                        self.log(k, text);
                    }
                }
            }
            "stopped" => {
                self.phase = Phase::Stopped;
                self.thread = body["threadId"].as_i64().unwrap_or(self.thread);
                let reason = body["reason"].as_str().unwrap_or("stopped").to_string();
                if reason != "step" && !(self.adapter == Adapter::Lldb && reason == "breakpoint" && self.stepping.is_some()) {
                    self.log(Con::Debugger, format!("stopped: {reason}"));
                }
                self.last_reason = reason;
                self.frames.clear();
                self.vars.clear();
                self.requested.clear();
                self.scopes.clear();
                let t = self.thread;
                self.send("stackTrace", json!({"threadId": t, "levels": 64}), Pending::Stack);
            }
            "continued" => {
                if self.phase == Phase::Stopped {
                    self.phase = Phase::Running;
                    notices.push(Notice::Running);
                }
            }
            "exited" => {
                let code = body["exitCode"].as_i64().unwrap_or(0);
                self.log(Con::Debugger, format!("process exited with code {code}"));
            }
            "terminated" => {
                self.dap = None;
                self.phase = Phase::Ended;
                notices.push(Notice::Ended("finished".into()));
            }
            _ => {}
        }
    }

    fn on_response(&mut self, m: &Value, notices: &mut Vec<Notice>) {
        let Some(id) = m["request_seq"].as_i64() else { return };
        let Some(p) = self.pending.remove(&id) else { return };
        let ok = m["success"].as_bool().unwrap_or(false);
        let body = &m["body"];
        if !ok {
            let msg = m["message"].as_str().unwrap_or("request failed").to_string();
            match p {
                Pending::Eval(Eval::Repl(_)) => self.log(Con::Error, msg),
                Pending::Eval(Eval::Watch(i)) => {
                    if let Some(w) = self.watches.get_mut(i) {
                        w.1 = Some(format!("<{msg}>"));
                    }
                }
                Pending::Eval(Eval::Hover(..)) | Pending::Other | Pending::SetBps(_) | Pending::Vars(_) => {}
                _ => self.log(Con::Error, msg),
            }
            return;
        }
        match p {
            Pending::Init => {
                let exe = self.exe.clone().unwrap();
                let spec = self.spec.as_ref().unwrap();
                let args = self.launch_args(&exe, spec);
                self.send("launch", args, Pending::Launch);
            }
            Pending::Launch => {
                if self.phase == Phase::Launching {
                    self.phase = Phase::Running;
                    notices.push(Notice::Running);
                }
            }
            Pending::Stack => {
                self.frames = body["stackFrames"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|f| Frame {
                                id: f["id"].as_i64().unwrap_or(0),
                                name: f["name"].as_str().unwrap_or("?").to_string(),
                                path: f["source"]["path"].as_str().map(PathBuf::from),
                                line: (f["line"].as_u64().unwrap_or(1) as usize).saturating_sub(1),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // lldb gives a breakpoint line several locations; stepping onto the next one of the line we
                // just left is not a real stop, so keep stepping
                if let Some((cmd, Some((path, line)))) = self.stepping.take() {
                    let top = self.frames.first();
                    if self.adapter == Adapter::Lldb
                        && self.last_reason == "breakpoint"
                        && top.is_some_and(|f| f.path.as_deref() == Some(path.as_path()) && f.line == line)
                    {
                        let t = self.thread;
                        self.stepping = Some((cmd, Some((path, line))));
                        self.phase = Phase::Running;
                        self.send(cmd, json!({"threadId": t}), Pending::Other);
                        return;
                    }
                }
                // land on the first frame that has source we can show
                let sel = self.frames.iter().position(|f| f.path.as_ref().is_some_and(|p| p.exists())).unwrap_or(0);
                self.select_frame(sel);
                let f = self.frames.get(sel);
                notices.push(Notice::Stopped { path: f.and_then(|f| f.path.clone()), line: f.map_or(0, |f| f.line) });
            }
            Pending::Scopes => {
                self.scopes = body["scopes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| Some((s["name"].as_str()?.to_string(), s["variablesReference"].as_i64()?)))
                            .filter(|(n, _)| n != "Registers")
                            .collect()
                    })
                    .unwrap_or_default();
                let refs: Vec<i64> = self.scopes.iter().map(|s| s.1).collect();
                for r in refs {
                    self.expand(r);
                }
            }
            Pending::Vars(vref) => {
                let vars = body["variables"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|v| Var {
                                name: v["name"].as_str().unwrap_or("").to_string(),
                                value: v["value"].as_str().unwrap_or("").to_string(),
                                ty: v["type"].as_str().map(str::to_owned),
                                vref: v["variablesReference"].as_i64().unwrap_or(0),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.vars.insert(vref, vars);
            }
            Pending::Eval(Eval::Watch(i)) => {
                if let Some(w) = self.watches.get_mut(i) {
                    w.1 = Some(body["result"].as_str().unwrap_or("").to_string());
                }
            }
            Pending::Eval(Eval::Repl(_)) => {
                let r = body["result"].as_str().unwrap_or("").to_string();
                if !r.is_empty() {
                    self.log(Con::Debugger, r);
                }
            }
            Pending::Eval(Eval::Hover(path, pos, expr)) => {
                let r = body["result"].as_str().unwrap_or("").to_string();
                let ty = body["type"].as_str().map(|t| format!("  : {t}")).unwrap_or_default();
                notices.push(Notice::Hover { path, pos, text: format!("{expr} = {r}{ty}") });
            }
            Pending::SetBps(_) | Pending::Other => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const SRC: &str = "fn fib(n: u32) -> u64 {\n    if n < 2 {\n        n as u64\n    } else {\n        fib(n - 1) + fib(n - 2)\n    }\n}\n\nfn main() {\n    let v = vec![1, 2, 3];\n    let s = String::from(\"hi\");\n    let r = fib(10);\n    println!(\"{} {:?} {}\", r, v, s);\n}\n";

    fn pump(d: &mut Debugger, secs: u64, mut done: impl FnMut(&mut Debugger, &[Notice]) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            let n = d.poll();
            if done(d, &n) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Needs gdb (with Python) and cargo; slow. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn debug_session_end_to_end() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/dbg-e2e");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname=\"dbgp\"\nversion=\"0.1.0\"\nedition=\"2021\"\n").unwrap();
        let src = root.join("src/main.rs");
        std::fs::write(&src, SRC).unwrap();

        let mut d = Debugger::new(&egui::Context::default());
        let spec = BuildSpec { cargo_args: vec!["build".into(), "--bin".into(), "dbgp".into()], run_args: vec![], cwd: root.clone(), env: vec![] };
        d.start(spec, "dbgp", HashMap::from([(src.clone(), vec![12])])); // line 13 (1-based): the println!

        let mut stop = None;
        assert!(
            pump(&mut d, 180, |_, n| {
                for x in n {
                    if let Notice::Stopped { path, line } = x {
                        stop = Some((path.clone(), *line));
                    }
                }
                stop.is_some()
            }),
            "never stopped; console: {:#?}",
            d.console
        );
        let (path, line) = stop.unwrap();
        assert_eq!(line, 12);
        assert_eq!(path.as_deref(), Some(src.as_path()));
        assert_eq!(d.phase, Phase::Stopped);
        assert!(d.frames[0].name.contains("main"), "{:?}", d.frames);

        // locals arrive asynchronously; `v` is a Vec that expands into elements
        assert!(pump(&mut d, 20, |d, _| d.scopes.first().is_some_and(|s| d.vars.contains_key(&s.1))), "no locals");
        let locals = d.vars[&d.scopes[0].1].clone();
        let get = |n: &str| locals.iter().find(|v| v.name == n).unwrap_or_else(|| panic!("no var {n}: {locals:?}")).clone();
        assert_eq!(get("r").value, "55");
        assert_eq!(get("s").value, "\"hi\"", "String is pretty-printed");
        let v = get("v");
        assert!(v.value.contains("size=3"), "Vec is pretty-printed: {}", v.value);
        d.expand(v.vref);
        assert!(pump(&mut d, 20, |d, _| d.vars.contains_key(&v.vref)));
        let elems: Vec<&str> = d.vars[&v.vref].iter().map(|e| e.value.as_str()).collect();
        assert_eq!(elems, ["1", "2", "3"]);

        // watch expression
        d.add_watch("r + 1".into());
        assert!(pump(&mut d, 20, |d, _| d.watches[0].1.is_some()));
        assert_eq!(d.watches[0].1.as_deref(), Some("56"));

        // step over the println, then run to the end
        d.step_over();
        let mut next = None;
        assert!(pump(&mut d, 20, |_, n| {
            for x in n {
                if let Notice::Stopped { line, .. } = x {
                    next = Some(*line);
                }
            }
            next.is_some()
        }));
        assert_eq!(next, Some(13), "console: {:#?} frames: {:#?}", d.console, d.frames);
        d.resume();
        assert!(pump(&mut d, 30, |d, _| d.phase == Phase::Ended), "did not end: {:?}", d.phase);
        assert!(d.console.iter().any(|(k, l)| *k == Con::Program && l.contains("55 [1, 2, 3] hi")), "program output missing: {:#?}", d.console);
    }
}
