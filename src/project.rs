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
}
