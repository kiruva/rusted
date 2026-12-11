//! Project-level state: git status for the explorer and session restore.
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Info {
    files: HashMap<PathBuf, char>,
    dirs: HashSet<PathBuf>,
    branch: String,
}

pub struct Git {
    rx: Option<Receiver<Info>>,
    info: Info,
    last: Option<Instant>,
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn scan(root: &Path) -> Info {
    let mut info = Info::default();
    let Some(top) = git(root, &["rev-parse", "--show-toplevel"]) else { return info };
    let top = PathBuf::from(top.trim());
    info.branch = git(root, &["branch", "--show-current"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| git(root, &["rev-parse", "--short", "HEAD"]).map(|s| format!("({})", s.trim())))
        .unwrap_or_default();
    let Some(st) = git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]) else { return info };
    let mut it = st.split('\0');
    while let Some(e) = it.next() {
        if e.len() < 4 {
            continue;
        }
        let (xy, path) = (&e[..2], &e[3..]);
        if xy.starts_with('R') || xy.starts_with('C') {
            it.next(); // original path
        }
        let b = xy.as_bytes();
        let c = if xy.contains('U') || xy == "AA" || xy == "DD" {
            'U'
        } else if xy == "??" {
            '?'
        } else if b[1] != b' ' {
            b[1] as char
        } else {
            b[0] as char
        };
        let p = top.join(path);
        let mut d = p.parent();
        while let Some(dir) = d {
            if dir == top || !dir.starts_with(&top) || !info.dirs.insert(dir.to_path_buf()) {
                break;
            }
            d = dir.parent();
        }
        info.files.insert(p, c);
    }
    info
}

impl Git {
    pub fn new() -> Self {
        Self { rx: None, info: Info::default(), last: None }
    }

    pub fn refresh(&mut self, root: &Path, ctx: &egui::Context) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.last = Some(Instant::now());
        let (root, ctx) = (root.to_path_buf(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(scan(&root));
            ctx.request_repaint();
        });
    }

    /// Collect a finished scan and start a new one every few seconds.
    pub fn poll(&mut self, root: &Path, ctx: &egui::Context) {
        if let Some(rx) = &self.rx {
            if let Ok(i) = rx.try_recv() {
                self.info = i;
                self.rx = None;
            }
        }
        match self.last {
            Some(t) if t.elapsed() < Duration::from_secs(4) => ctx.request_repaint_after(Duration::from_secs(4) - t.elapsed()),
            _ => self.refresh(root, ctx),
        }
    }

    pub fn reset(&mut self) {
        self.info = Info::default();
        self.rx = None;
        self.last = None;
    }

    pub fn branch(&self) -> &str {
        &self.info.branch
    }

    pub fn changes(&self) -> usize {
        self.info.files.len()
    }

    /// Status letter of a file (`M`, `A`, `D`, `R`, `?`, `U`); directories report `M` when they contain changes.
    pub fn status(&self, p: &Path, is_dir: bool) -> Option<char> {
        if is_dir { self.info.dirs.contains(p).then_some('M') } else { self.info.files.get(p).copied() }
    }
}

pub struct SessionFile {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
}

pub struct Session {
    pub files: Vec<SessionFile>,
    pub active: usize,
}

const FILE: &str = "sessions.json";

pub fn save_session(root: &Path, s: &Session) {
    let mut all = crate::theme::read_json(FILE);
    if !all.is_object() {
        all = json!({});
    }
    all[root.to_string_lossy().as_ref()] = json!({
        "active": s.active,
        "files": s.files.iter().map(|f| json!({"path": f.path, "line": f.line, "col": f.col})).collect::<Vec<_>>(),
    });
    crate::theme::write_json(FILE, &all);
}

pub fn load_session(root: &Path) -> Option<Session> {
    let all = crate::theme::read_json(FILE);
    let v: &Value = all.get(root.to_string_lossy().as_ref())?;
    let files = v["files"]
        .as_array()?
        .iter()
        .filter_map(|f| {
            Some(SessionFile {
                path: PathBuf::from(f["path"].as_str()?),
                line: f["line"].as_u64()? as usize,
                col: f["col"].as_u64()? as usize,
            })
        })
        .filter(|f| f.path.is_file())
        .collect();
    Some(Session { files, active: v["active"].as_u64().unwrap_or(0) as usize })
}

const RECENT: &str = "recent.json";

/// Recently opened folders, newest first (only ones that still exist).
pub fn recent_folders() -> Vec<PathBuf> {
    let v = crate::theme::read_json(RECENT);
    v.as_array().map_or(vec![], |a| a.iter().filter_map(|p| p.as_str().map(PathBuf::from)).filter(|p| p.is_dir()).collect())
}

pub fn add_recent_folder(p: &Path) {
    let mut v = recent_folders();
    v.retain(|x| x != p);
    v.insert(0, p.to_path_buf());
    v.truncate(10);
    crate::theme::write_json(RECENT, &json!(v));
}

/// Where the program was started from: `rusted`, `rusted .`, `rusted <dir> [files]`, `rusted <file>...`.
#[derive(Debug, Default, PartialEq)]
pub struct Launch {
    pub folder: Option<PathBuf>,
    pub files: Vec<PathBuf>,
}

pub fn parse_launch(args: &[String], cwd: &Path) -> Launch {
    let mut l = Launch::default();
    for a in args.iter().filter(|a| !a.starts_with('-')) {
        let p = cwd.join(a);
        let p = p.canonicalize().unwrap_or(p);
        if p.is_dir() {
            if l.folder.is_none() {
                l.folder = Some(p);
            }
        } else {
            l.files.push(p);
        }
    }
    l
}

/// Started from a launcher (Dock, Finder, app menu) rather than a terminal, the process gets a bare
/// PATH without ~/.cargo/bin and friends. Like VS Code, ask the login shell for its PATH and use that.
/// Call before any threads exist (it sets an environment variable).
pub fn import_shell_path() {
    let from_terminal = std::env::var_os("TERM").is_some_and(|t| t != "dumb");
    let mut path: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if !from_terminal {
        if let Some(shell_path) = login_shell_path() {
            let mut merged: Vec<PathBuf> = std::env::split_paths(&shell_path).collect();
            let rest: Vec<PathBuf> = path.into_iter().filter(|p| !merged.contains(p)).collect();
            merged.extend(rest);
            path = merged;
        }
    }
    // rustup's default location, in case the shell setup doesn't add it
    if let Some(home) = std::env::var_os("HOME") {
        let cargo_bin = PathBuf::from(home).join(".cargo/bin");
        if cargo_bin.is_dir() && !path.contains(&cargo_bin) {
            path.push(cargo_bin);
        }
    }
    if let Ok(joined) = std::env::join_paths(&path) {
        // SAFETY: called at the very start of main; the only other thread (the shell reader) never reads the environment
        unsafe { std::env::set_var("PATH", joined) };
    }
}

/// PATH as the user's interactive login shell sets it (bash, zsh, fish, ...), with a 5 s limit.
fn login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| if cfg!(target_os = "macos") { "/bin/zsh".into() } else { "/bin/sh".into() });
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", "env"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut out, &mut s);
        let _ = tx.send(s);
    });
    let text = rx.recv_timeout(Duration::from_secs(5)).ok();
    let _ = child.kill();
    let _ = child.wait();
    // shell greetings may print around it; PATH= starts its own line
    text?.lines().find_map(|l| l.strip_prefix("PATH=")).map(str::to_string).filter(|p| !p.is_empty())
}

/// The nearest folder at or above `p` that has a Cargo.toml.
pub fn cargo_root(p: &Path) -> Option<PathBuf> {
    p.ancestors().skip_while(|d| !d.is_dir()).find(|d| d.join("Cargo.toml").is_file()).map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_scan_reports_changes_and_dirs() {
        let d = std::env::temp_dir().join(format!("rusted_git_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let run = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&d).args(a).output().unwrap().status.success());
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(d.join("a.txt"), "1").unwrap();
        std::fs::write(d.join("sub/b.txt"), "1").unwrap();
        run(&["add", "."]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"]);
        std::fs::write(d.join("a.txt"), "2").unwrap();
        std::fs::write(d.join("sub/new.txt"), "n").unwrap();
        std::fs::remove_file(d.join("sub/b.txt")).unwrap();
        let top = PathBuf::from(git(&d, &["rev-parse", "--show-toplevel"]).unwrap().trim());
        let i = scan(&d);
        assert_eq!(i.branch, "main");
        assert_eq!(i.files[&top.join("a.txt")], 'M');
        assert_eq!(i.files[&top.join("sub/new.txt")], '?');
        assert_eq!(i.files[&top.join("sub/b.txt")], 'D');
        assert!(i.dirs.contains(&top.join("sub")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `cargo test login_shell -- --ignored --nocapture`: what a launcher-started rusted would get.
    #[test]
    #[ignore]
    fn login_shell_path_found() {
        let p = login_shell_path().expect("shell PATH");
        println!("{p}");
        assert!(p.contains('/'));
    }

    #[test]
    fn launch_args_like_vscode() {
        let d = std::env::temp_dir().join(format!("rusted_launch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("proj/src")).unwrap();
        std::fs::write(d.join("proj/Cargo.toml"), "").unwrap();
        std::fs::write(d.join("proj/src/main.rs"), "").unwrap();
        let d = d.canonicalize().unwrap();
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_launch(&a(&[]), &d), Launch::default());
        assert_eq!(parse_launch(&a(&["."]), &d.join("proj")).folder, Some(d.join("proj")));
        let l = parse_launch(&a(&["proj", "proj/src/main.rs"]), &d);
        assert_eq!((l.folder, l.files), (Some(d.join("proj")), vec![d.join("proj/src/main.rs")]));
        let l = parse_launch(&a(&["proj/src/main.rs"]), &d);
        assert_eq!(l.folder, None);
        assert_eq!(cargo_root(&l.files[0]), Some(d.join("proj")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
