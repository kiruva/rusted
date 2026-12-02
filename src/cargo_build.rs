//! Background `cargo` builds that report the produced executable.
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

pub enum BuildMsg {
    /// a line of cargo's (rendered) progress/diagnostic output
    Line(String),
    Done { ok: bool, exe: Option<PathBuf> },
}

/// Shell-quote one argument for display / pasting into a terminal.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Run `cargo <args> --message-format=json-render-diagnostics`; the last compiler artifact with an
/// executable is reported in `Done`. Set the returned flag to cancel.
pub fn spawn(ctx: &egui::Context, cwd: &Path, args: &[String], env: &[(String, String)]) -> (mpsc::Receiver<BuildMsg>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let (ctx, cwd, args, env, flag) = (ctx.clone(), cwd.to_path_buf(), args.to_vec(), env.to_vec(), cancel.clone());
    std::thread::spawn(move || {
        let child = Command::new("cargo")
            .args(&args)
            .arg("--message-format=json-render-diagnostics")
            .current_dir(&cwd)
            .envs(env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(BuildMsg::Line(format!("cannot run cargo: {e}")));
                let _ = tx.send(BuildMsg::Done { ok: false, exe: None });
                return;
            }
        };
        let pid = child.id() as i32;
        let finished = Arc::new(AtomicBool::new(false));
        {
            let (flag, finished) = (flag.clone(), finished.clone());
            std::thread::spawn(move || {
                while !finished.load(Ordering::Relaxed) {
                    if flag.load(Ordering::Relaxed) {
                        unsafe { libc::kill(pid, libc::SIGTERM) };
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
        }
        let stderr = child.stderr.take().unwrap();
        let (tx2, ctx2) = (tx.clone(), ctx.clone());
        let err_thread = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx2.send(BuildMsg::Line(line));
                ctx2.request_repaint();
            }
        });
        let mut exe = None;
        for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v["reason"] == "compiler-artifact" {
                    if let Some(p) = v["executable"].as_str() {
                        exe = Some(PathBuf::from(p));
                    }
                }
            }
        }
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        let _ = err_thread.join();
        finished.store(true, Ordering::Relaxed);
        let _ = tx.send(BuildMsg::Done { ok: ok && !flag.load(Ordering::Relaxed), exe });
        ctx.request_repaint();
    });
    (rx, cancel)
}

#[cfg(test)]
mod tests {
    use super::shell_quote;

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("--package"), "--package");
        assert_eq!(shell_quote("tests::adds"), "tests::adds");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
