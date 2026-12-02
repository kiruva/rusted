//! Shared search helpers: pattern building, fuzzy ranking, project-wide search, file scanning.
use regex::{Regex, RegexBuilder};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

pub fn build_regex(query: &str, case: bool, word: bool, is_regex: bool) -> Result<Regex, String> {
    if query.is_empty() {
        return Err(String::new());
    }
    let mut p = if is_regex { query.to_string() } else { regex::escape(query) };
    if word {
        p = format!(r"\b(?:{p})\b");
    }
    RegexBuilder::new(&p)
        .case_insensitive(!case)
        .multi_line(true)
        .size_limit(10 << 20)
        .build()
        .map_err(|e| e.to_string().lines().last().unwrap_or("invalid pattern").trim().to_string())
}

/// Subsequence fuzzy score (higher is better); `None` if `query` doesn't match.
pub fn fuzzy(query: &str, cand: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand: Vec<char> = cand.chars().collect();
    let mut score = 0i32;
    let mut ci = 0usize;
    let mut prev: Option<usize> = None;
    for q in query.chars().flat_map(char::to_lowercase) {
        let mut found = None;
        while ci < cand.len() {
            if cand[ci].to_lowercase().next() == Some(q) {
                found = Some(ci);
                ci += 1;
                break;
            }
            ci += 1;
        }
        let i = found?;
        let boundary = i == 0 || matches!(cand[i - 1], '/' | '_' | '-' | '.' | ' ') || (cand[i].is_uppercase() && cand[i - 1].is_lowercase());
        score += 10;
        if boundary {
            score += 12;
        }
        match prev {
            Some(p) if p + 1 == i => score += 15,
            Some(p) => score -= (i - p - 1).min(8) as i32,
            None => score -= i.min(10) as i32,
        }
        prev = Some(i);
    }
    Some(score - cand.len() as i32 / 8)
}

/// Rank a path: matches on the file name count extra.
pub fn fuzzy_path(query: &str, rel: &str) -> Option<i32> {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    let whole = fuzzy(query, rel);
    let b = fuzzy(query, base).map(|s| s + 40);
    match (whole, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn walker(root: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .require_git(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy();
            !matches!(n.as_ref(), "target" | ".git" | "node_modules")
        })
        .build()
}

pub fn scan_files(root: &Path, ctx: &egui::Context) -> mpsc::Receiver<Vec<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    let (root, ctx) = (root.to_path_buf(), ctx.clone());
    std::thread::spawn(move || {
        let files: Vec<PathBuf> = walker(&root)
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| e.into_path())
            .take(100_000)
            .collect();
        let _ = tx.send(files);
        ctx.request_repaint();
    });
    rx
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub line: usize,
    /// Match columns in chars within the original line.
    pub start: usize,
    pub end: usize,
    /// Leading-whitespace-trimmed line and the match range inside it.
    pub preview: String,
    pub pstart: usize,
    pub pend: usize,
}

pub struct FileHits {
    pub path: PathBuf,
    pub hits: Vec<Hit>,
}

enum Msg {
    File(FileHits),
    Done { truncated: bool },
}

pub const MAX_HITS: usize = 2_000;

pub struct ProjectSearch {
    rx: mpsc::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    pub results: Vec<FileHits>,
    pub total: usize,
    pub done: bool,
    pub truncated: bool,
}

impl Drop for ProjectSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl ProjectSearch {
    /// `overlays`: unsaved buffer contents that take precedence over what's on disk.
    pub fn start(root: &Path, re: Regex, ctx: &egui::Context, overlays: std::collections::HashMap<PathBuf, String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (root, ctx, c2) = (root.to_path_buf(), ctx.clone(), cancel.clone());
        std::thread::spawn(move || {
            let mut total = 0;
            let mut truncated = false;
            'files: for e in walker(&root).flatten() {
                if c2.load(Ordering::Relaxed) {
                    return;
                }
                if !e.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let text = match overlays.get(e.path()) {
                    Some(t) => t.clone(),
                    None => {
                        if e.metadata().map_or(true, |m| m.len() > 2 << 20) {
                            continue;
                        }
                        let Ok(bytes) = std::fs::read(e.path()) else { continue };
                        if bytes[..bytes.len().min(8192)].contains(&0) {
                            continue;
                        }
                        let Ok(text) = String::from_utf8(bytes) else { continue };
                        text
                    }
                };
                let mut hits = vec![];
                for (n, line) in text.lines().enumerate() {
                    for m in re.find_iter(line) {
                        if m.start() == m.end() {
                            continue;
                        }
                        let trimmed = line.trim_start();
                        let off = line.len() - trimmed.len();
                        let cut: String = trimmed.chars().take(240).collect();
                        let pstart = line[off..m.start().max(off)].chars().count();
                        let pend = pstart + line[m.start().max(off)..m.end()].chars().count();
                        hits.push(Hit {
                            line: n,
                            start: line[..m.start()].chars().count(),
                            end: line[..m.end()].chars().count(),
                            preview: cut,
                            pstart,
                            pend,
                        });
                        total += 1;
                        if total >= MAX_HITS {
                            truncated = true;
                            break;
                        }
                    }
                    if truncated {
                        break;
                    }
                }
                if !hits.is_empty() {
                    let _ = tx.send(Msg::File(FileHits { path: e.into_path(), hits }));
                    ctx.request_repaint();
                }
                if truncated {
                    break 'files;
                }
            }
            let _ = tx.send(Msg::Done { truncated });
            ctx.request_repaint();
        });
        Self { rx, cancel, results: vec![], total: 0, done: false, truncated: false }
    }

    pub fn poll(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::File(f) => {
                    self.total += f.hits.len();
                    self.results.push(f);
                }
                Msg::Done { truncated } => {
                    self.done = true;
                    self.truncated = truncated;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_options() {
        let r = build_regex("a.c", false, false, false).unwrap();
        assert!(r.is_match("A.C") && !r.is_match("abc"));
        let r = build_regex("a.c", true, false, true).unwrap();
        assert!(r.is_match("abc") && !r.is_match("ABC"));
        let r = build_regex("foo", false, true, false).unwrap();
        assert!(r.is_match("a foo b") && !r.is_match("foobar"));
        assert!(build_regex("(", false, false, true).is_err());
    }

    #[test]
    fn fuzzy_prefers_tight_boundary_matches() {
        let a = fuzzy_path("main", "src/main.rs").unwrap();
        let b = fuzzy_path("main", "src/domain/application.rs").unwrap();
        assert!(a > b);
        assert!(fuzzy("zzz", "src/main.rs").is_none());
        assert!(fuzzy_path("ev", "src/editor/view.rs").is_some());
    }

    #[test]
    fn project_search_sees_unsaved_buffers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let file = root.join("search.rs");
        let mut overlays = std::collections::HashMap::new();
        overlays.insert(file.clone(), "needle_in_unsaved_buffer\n".to_string());
        let re = build_regex("needle_in_unsaved_buffer", true, false, false).unwrap();
        let mut s = ProjectSearch::start(&root, re, &egui::Context::default(), overlays);
        let t = std::time::Instant::now();
        while !s.done && t.elapsed().as_secs() < 10 {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(s.results.len(), 1);
        assert_eq!(s.results[0].path, file);
        // the real file text on disk no longer matches what the buffer says
        assert!(!s.results[0].hits.is_empty());
    }

    #[test]
    fn project_search_finds_hits() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let re = build_regex("fn build_regex", true, false, false).unwrap();
        let mut s = ProjectSearch::start(&root, re, &egui::Context::default(), Default::default());
        let t = std::time::Instant::now();
        while !s.done && t.elapsed().as_secs() < 10 {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(s.done);
        assert_eq!(s.results.len(), 1);
        let h = &s.results[0].hits[0];
        assert!(s.results[0].path.ends_with("search.rs"));
        assert_eq!(&h.preview[h.pstart..h.pend], "fn build_regex");
    }
}
