//! Rope-based multi-cursor text editor core (UI-independent) + egui view.
mod find;
mod fold;
pub mod layout;
pub mod lsp;
pub mod semantic;
pub mod snippet;
pub mod syntax;
mod view;

use ropey::Rope;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use syntax::Syntax;
use tree_sitter::{InputEdit, Point};

pub const TAB: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sel {
    pub anchor: usize,
    pub head: usize,
}
impl Sel {
    pub fn caret(p: usize) -> Self {
        Self { anchor: p, head: p }
    }
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone)]
struct Edit {
    pos: usize,
    removed: String,
    inserted: String,
}
struct Entry {
    id: u64,
    edits: Vec<Edit>,
    before: Vec<Sel>,
    after: Vec<Sel>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Type,
    Backspace,
    Delete,
    Other,
}

/// A replacement for one selection plus where the selection ends up (offsets in chars from `start`).
struct Rep {
    start: usize,
    end: usize,
    text: String,
    anchor: usize,
    head: usize,
}
impl Rep {
    fn caret(start: usize, end: usize, text: String) -> Self {
        let n = text.chars().count();
        Self { start, end, text, anchor: n, head: n }
    }
}

enum After {
    Map,
    Explicit(Vec<Sel>),
}

pub struct Editor {
    pub rope: Rope,
    pub sels: Vec<Sel>,
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    next_id: u64,
    clean: u64,
    group: Option<(Kind, Instant)>,
    pub syntax: Option<Syntax>,
    pub crlf: bool,
    want_col: Option<usize>,
    pub version: u64,
    pub reveal: bool,
    pub last_input: Instant,
    // --- LSP state ---
    pub lsp_on: bool,
    pub changes: Vec<lsp::Change>,
    pub diags: Vec<lsp::Diag>,
    pub completion: Option<lsp::Completion>,
    pub signature: Option<lsp::SigHelp>,
    pub events: Vec<lsp::Event>,
    pub hover: lsp::HoverState,
    pub find: find::Find,
    pub snippet: Option<snippet::Session>,
    pub ext: String,
    // --- semantic highlighting, hints, folds ---
    pub sem: semantic::Semantic,
    pub version_changed: Instant,
    pub folded: Vec<usize>,
    fold_ranges: Vec<(usize, usize)>,
    fold_ranges_ver: Option<u64>,
    fold_gen: u64,
    rows_key: Option<(u64, u64)>,
    pub rows: Option<std::sync::Arc<Vec<usize>>>,
    pub hidden: Vec<(usize, usize)>,
    pub hints: Vec<lsp::HintData>,
    pub hints_on: bool,
    pub hint_cover: Option<(u64, usize, usize)>,
    pub hint_pending: Option<(u64, usize, usize)>,
    // --- run / debug ---
    pub runnables: Vec<lsp::Runnable>,
    pub runnables_for: Option<u64>,
    pub runnables_pending: Option<u64>,
    /// breakpoint anchors: char index of the start of the line, mapped through edits
    pub breakpoints: Vec<usize>,
    /// line (0-based) where the debugger is stopped
    pub debug_line: Option<usize>,
    /// gutter ▶ clicked: (runnable index, screen position)
    pub gutter_run: Option<(usize, egui::Pos2)>,
    pub view_lines: (usize, usize),
    pub doc_hl: Vec<(usize, usize, u8)>,
    hl_done: Option<(u64, usize)>,
    pub max_cols_cache: (u64, usize),
    /// Screen position just below the primary caret (for popups owned by the app).
    pub caret_screen: Option<egui::Pos2>,
    pub focus_requested: bool,
    /// A command picked from the right-click menu, for the app to run.
    pub menu_cmd: Option<crate::palette::Cmd>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn pair_of(c: char) -> Option<char> {
    Some(match c {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '"' => '"',
        _ => return None,
    })
}

impl Editor {
    pub fn new(text: &str, ext: &str) -> Self {
        let crlf = text.contains("\r\n");
        let norm = if crlf { text.replace("\r\n", "\n") } else { text.to_string() };
        Self {
            rope: Rope::from_str(&norm),
            sels: vec![Sel::caret(0)],
            undo: vec![],
            redo: vec![],
            next_id: 1,
            clean: 0,
            group: None,
            syntax: Syntax::for_extension(ext),
            crlf,
            want_col: None,
            version: 0,
            reveal: false,
            last_input: Instant::now(),
            lsp_on: false,
            changes: vec![],
            diags: vec![],
            completion: None,
            signature: None,
            events: vec![],
            hover: Default::default(),
            find: Default::default(),
            snippet: None,
            ext: ext.to_ascii_lowercase(),
            sem: Default::default(),
            version_changed: Instant::now(),
            folded: vec![],
            fold_ranges: vec![],
            fold_ranges_ver: None,
            fold_gen: 0,
            rows_key: None,
            rows: None,
            hidden: vec![],
            hints: vec![],
            hints_on: true,
            hint_cover: None,
            hint_pending: None,
            runnables: vec![],
            runnables_for: None,
            runnables_pending: None,
            breakpoints: vec![],
            debug_line: None,
            gutter_run: None,
            view_lines: (0, 60),
            doc_hl: vec![],
            hl_done: None,
            max_cols_cache: (u64::MAX, 0),
            caret_screen: None,
            focus_requested: false,
            menu_cmd: None,
        }
    }

    pub fn text_for_save(&self) -> String {
        let s = self.rope.to_string();
        if self.crlf { s.replace('\n', "\r\n") } else { s }
    }
    fn top_id(&self) -> u64 {
        self.undo.last().map_or(0, |e| e.id)
    }
    pub fn is_dirty(&self) -> bool {
        self.top_id() != self.clean
    }
    pub fn mark_clean(&mut self) {
        self.clean = self.top_id();
        self.group = None;
    }

    /// Replace the buffer with `text` (the file as it is on disk now) and mark it clean.
    /// Only the changed middle is replaced, so carets, folds and breakpoints elsewhere stay
    /// put, and the reload is a single undo step. Returns whether anything changed.
    pub fn reload(&mut self, text: &str) -> bool {
        self.crlf = text.contains("\r\n");
        let new: Vec<char> = if self.crlf { text.replace("\r\n", "\n") } else { text.to_string() }.chars().collect();
        let old_n = self.len();
        let pre = self.rope.chars().zip(&new).take_while(|(a, b)| a == *b).count();
        let max_suf = old_n.min(new.len()) - pre;
        let suf = self.rope.chars_at(old_n).reversed().zip(new.iter().rev()).take(max_suf).take_while(|(a, b)| a == *b).count();
        let changed = pre != old_n || pre != new.len();
        if changed {
            let mid: String = new[pre..new.len() - suf].iter().collect();
            self.apply(Kind::Other, vec![(pre, old_n - suf, mid)], After::Map);
        }
        self.mark_clean();
        changed
    }
    #[allow(dead_code)]
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    // ---------- positions ----------
    pub fn len(&self) -> usize {
        self.rope.len_chars()
    }
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }
    pub fn line_of(&self, p: usize) -> usize {
        self.rope.char_to_line(p.min(self.len()))
    }
    pub fn line_start(&self, l: usize) -> usize {
        self.rope.line_to_char(l.min(self.line_count()))
    }
    pub fn line_end(&self, l: usize) -> usize {
        let s = self.line_start(l);
        let sl = self.rope.line(l);
        let n = sl.len_chars();
        if n > 0 && sl.char(n - 1) == '\n' { s + n - 1 } else { s + n }
    }
    pub fn col_of(&self, p: usize) -> usize {
        p - self.line_start(self.line_of(p))
    }
    fn char_at(&self, p: usize) -> Option<char> {
        (p < self.len()).then(|| self.rope.char(p))
    }
    fn before(&self, p: usize) -> Option<char> {
        (p > 0).then(|| self.rope.char(p - 1))
    }
    /// Leading whitespace of a line, up to `limit` chars.
    fn indent_of(&self, line: usize, limit: usize) -> String {
        self.rope.line(line).chars().take(limit).take_while(|c| *c == ' ' || *c == '\t').collect()
    }

    fn point(rope: &Rope, c: usize) -> Point {
        let line = rope.char_to_line(c);
        Point { row: line, column: rope.char_to_byte(c) - rope.line_to_byte(line) }
    }

    // ---------- primitive edit ----------
    fn raw_replace(&mut self, start: usize, end: usize, text: &str) -> Edit {
        if self.lsp_on {
            let ((sl, sc), (el, ec)) = (self.lsp_pos(start), self.lsp_pos(end));
            self.changes.push(lsp::Change { sl, sc, el, ec, text: text.to_string() });
        }
        let removed = self.rope.slice(start..end).to_string();
        let sb = self.rope.char_to_byte(start);
        let eb = self.rope.char_to_byte(end);
        let sp = Self::point(&self.rope, start);
        let ep = Self::point(&self.rope, end);
        self.rope.remove(start..end);
        self.rope.insert(start, text);
        if let Some(s) = &mut self.syntax {
            let new_end_position = match text.rfind('\n') {
                None => Point { row: sp.row, column: sp.column + text.len() },
                Some(i) => Point { row: sp.row + text.matches('\n').count(), column: text.len() - i - 1 },
            };
            s.edit(&InputEdit {
                start_byte: sb,
                old_end_byte: eb,
                new_end_byte: sb + text.len(),
                start_position: sp,
                old_end_position: ep,
                new_end_position,
            });
        }
        self.version += 1;
        self.version_changed = Instant::now();
        Edit { pos: start, removed, inserted: text.to_string() }
    }

    fn map_pos(edits: &[(usize, usize, String)], p: usize) -> usize {
        let mut d: isize = 0;
        for (s, e, t) in edits {
            let tl = t.chars().count() as isize;
            if *e <= p {
                d += tl - (*e - *s) as isize;
            } else if *s < p {
                return (*s as isize + d + tl) as usize;
            } else {
                break;
            }
        }
        (p as isize + d) as usize
    }

    /// Like `map_pos`, but an insertion exactly at `p` leaves `p` in front of the new text.
    fn map_range_start(edits: &[(usize, usize, String)], p: usize) -> usize {
        let mut d: isize = 0;
        for (s, e, t) in edits {
            let tl = t.chars().count() as isize;
            if *e <= p && !(*s == p && *e == p) {
                d += tl - (*e - *s) as isize;
            } else if *s < p {
                return (*s as isize + d) as usize;
            } else {
                break;
            }
        }
        (p as isize + d) as usize
    }

    /// Apply non-overlapping edits (original coordinates) as one undo step.
    fn apply(&mut self, kind: Kind, mut edits: Vec<(usize, usize, String)>, after: After) {
        edits.retain(|(s, e, t)| !(s == e && t.is_empty()));
        edits.sort_by_key(|e| e.0);
        if let Some(sess) = &mut self.snippet {
            for g in &mut sess.groups {
                for r in g {
                    *r = (Self::map_range_start(&edits, r.0), Self::map_pos(&edits, r.1));
                }
            }
        }
        if !edits.is_empty() {
            self.map_tokens(&edits);
            self.map_folds(&edits);
            for b in &mut self.breakpoints {
                *b = Self::map_range_start(&edits, *b);
            }
            for h in &mut self.hints {
                h.pos = Self::map_pos(&edits, h.pos);
            }
            self.doc_hl.clear();
        }
        let before = self.sels.clone();
        let new_sels = match after {
            After::Explicit(v) => v,
            After::Map => before
                .iter()
                .map(|s| Sel { anchor: Self::map_pos(&edits, s.anchor), head: Self::map_pos(&edits, s.head) })
                .collect(),
        };
        if edits.is_empty() {
            self.sels = new_sels;
            self.normalize();
            return;
        }
        let rec: Vec<Edit> = edits.iter().rev().map(|(s, e, t)| self.raw_replace(*s, *e, t)).collect();
        self.sels = new_sels;
        self.normalize();
        self.want_col = None;
        self.reveal = true;
        self.last_input = Instant::now();
        let now = Instant::now();
        let mergeable = kind != Kind::Other
            && matches!(self.group, Some((k, t)) if k == kind && now.duration_since(t) < Duration::from_secs(1))
            && self.undo.last().is_some_and(|e| e.after == before);
        let id = self.next_id;
        self.next_id += 1;
        if mergeable {
            let last = self.undo.last_mut().unwrap();
            last.edits.extend(rec);
            last.after = self.sels.clone();
            last.id = id;
        } else {
            self.undo.push(Entry { id, edits: rec, before, after: self.sels.clone() });
        }
        self.group = (kind != Kind::Other).then_some((kind, now));
        self.redo.clear();
    }

    fn replace_each(&mut self, kind: Kind, f: impl Fn(&Editor, Sel) -> Rep) {
        self.normalize();
        let reps: Vec<Rep> = self.sels.iter().map(|&s| f(self, s)).collect();
        let (mut d, mut last_end) = (0isize, 0usize);
        let (mut edits, mut sels) = (vec![], vec![]);
        for (i, r) in reps.into_iter().enumerate() {
            if i > 0 && r.start < last_end {
                continue;
            }
            let tl = r.text.chars().count() as isize;
            let base = (r.start as isize + d) as usize;
            sels.push(Sel { anchor: base + r.anchor, head: base + r.head });
            d += tl - (r.end - r.start) as isize;
            last_end = r.end;
            edits.push((r.start, r.end, r.text));
        }
        self.apply(kind, edits, After::Explicit(sels));
    }

    pub fn normalize(&mut self) {
        let len = self.len();
        for s in &mut self.sels {
            s.anchor = s.anchor.min(len);
            s.head = s.head.min(len);
        }
        self.sels.sort_by_key(|s| (s.start(), s.end()));
        let mut out: Vec<Sel> = vec![];
        for s in self.sels.drain(..) {
            if let Some(last) = out.last_mut() {
                if s.start() < last.end() || (s.start() == last.end() && (s.is_empty() || last.is_empty())) {
                    if s.end() > last.end() || (s.end() == last.end() && !s.is_empty()) {
                        *last = Sel { anchor: last.start().min(s.start()), head: last.end().max(s.end()) };
                    }
                    continue;
                }
            }
            out.push(s);
        }
        self.sels = out;
    }

    // ---------- undo ----------
    pub fn undo(&mut self) {
        self.snippet = None;
        let Some(e) = self.undo.pop() else { return };
        for ed in e.edits.iter().rev() {
            let n = ed.inserted.chars().count();
            self.raw_replace(ed.pos, ed.pos + n, &ed.removed);
        }
        self.sels = e.before.clone();
        self.redo.push(e);
        self.after_nav();
    }
    pub fn redo(&mut self) {
        self.snippet = None;
        let Some(e) = self.redo.pop() else { return };
        for ed in &e.edits {
            let n = ed.removed.chars().count();
            self.raw_replace(ed.pos, ed.pos + n, &ed.inserted);
        }
        self.sels = e.after.clone();
        self.undo.push(e);
        self.after_nav();
    }
    fn after_nav(&mut self) {
        self.completion = None;
        self.doc_hl.clear();
        self.group = None;
        self.want_col = None;
        self.reveal = true;
        self.last_input = Instant::now();
        self.normalize();
        self.keep_carets_visible(usize::MAX);
        self.validate_snippet();
        if self.signature.is_some() {
            self.request_signature(3, None);
        }
    }

    // ---------- typing ----------
    pub fn type_text(&mut self, t: &str) {
        let t = t.replace("\r\n", "\n").replace('\r', "\n");
        let mut it = t.chars();
        if let (Some(c), None) = (it.next(), it.next()) {
            if matches!(c, ')' | ']' | '}' | '"')
                && self.sels.iter().all(|s| s.is_empty() && self.char_at(s.head) == Some(c))
            {
                for s in &mut self.sels {
                    *s = Sel::caret(s.head + 1);
                }
                self.after_nav();
                return;
            }
            if let Some(close) = pair_of(c) {
                self.replace_each(Kind::Type, |ed, s| {
                    if s.is_empty() {
                        let ok_next = ed.char_at(s.head).is_none_or(|n| n.is_whitespace() || ")]};,".contains(n));
                        let ok_prev = c != '"' || !ed.before(s.head).is_some_and(is_word);
                        if ok_next && ok_prev {
                            return Rep { start: s.head, end: s.head, text: format!("{c}{close}"), anchor: 1, head: 1 };
                        }
                        Rep::caret(s.head, s.head, c.to_string())
                    } else {
                        let inner = ed.rope.slice(s.start()..s.end()).to_string();
                        let n = inner.chars().count();
                        let (a, h) = if s.anchor < s.head { (1, 1 + n) } else { (1 + n, 1) };
                        Rep { start: s.start(), end: s.end(), text: format!("{c}{inner}{close}"), anchor: a, head: h }
                    }
                });
                return;
            }
        }
        self.replace_each(Kind::Type, |_, s| Rep::caret(s.start(), s.end(), t.clone()));
    }

    pub fn paste(&mut self, t: &str) {
        let t = t.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = t.split('\n').collect();
        if self.sels.len() > 1 && lines.len() == self.sels.len() {
            self.normalize();
            let mut d = 0isize;
            let (mut edits, mut sels) = (vec![], vec![]);
            for (s, l) in self.sels.iter().zip(&lines) {
                let n = l.chars().count();
                let p = (s.start() as isize + d) as usize + n;
                sels.push(Sel::caret(p));
                d += n as isize - (s.end() - s.start()) as isize;
                edits.push((s.start(), s.end(), l.to_string()));
            }
            self.apply(Kind::Other, edits, After::Explicit(sels));
        } else {
            self.replace_each(Kind::Other, |_, s| Rep::caret(s.start(), s.end(), t.clone()));
        }
    }

    pub fn newline(&mut self) {
        self.replace_each(Kind::Other, |ed, s| {
            let line = ed.line_of(s.start());
            let col = ed.col_of(s.start());
            let indent = ed.indent_of(line, col);
            let (prev, next) = (ed.before(s.start()), ed.char_at(s.end()));
            let tab = " ".repeat(TAB);
            if matches!(prev, Some('{' | '(' | '[')) {
                if next == prev.and_then(pair_of) {
                    let text = format!("\n{indent}{tab}\n{indent}");
                    let off = 1 + indent.chars().count() + TAB;
                    return Rep { start: s.start(), end: s.end(), text, anchor: off, head: off };
                }
                return Rep::caret(s.start(), s.end(), format!("\n{indent}{tab}"));
            }
            Rep::caret(s.start(), s.end(), format!("\n{indent}"))
        });
    }

    pub fn backspace(&mut self, word: bool) {
        self.replace_each(Kind::Backspace, |ed, s| {
            let h = s.head;
            let (a, b) = if !s.is_empty() {
                (s.start(), s.end())
            } else if h == 0 {
                (0, 0)
            } else if word {
                (ed.word_left(h), h)
            } else {
                let col = ed.col_of(h);
                let ls = ed.line_start(ed.line_of(h));
                let all_sp = col > 0 && (ls..h).all(|i| ed.rope.char(i) == ' ');
                let pair = ed.before(h).and_then(pair_of) == ed.char_at(h) && ed.char_at(h).is_some();
                if all_sp {
                    (h - ((col - 1) % TAB + 1), h)
                } else if pair {
                    (h - 1, h + 1)
                } else {
                    (h - 1, h)
                }
            };
            Rep::caret(a, b, String::new())
        });
    }

    pub fn delete(&mut self, word: bool) {
        self.replace_each(Kind::Delete, |ed, s| {
            let (a, b) = if !s.is_empty() {
                (s.start(), s.end())
            } else if word {
                (s.head, ed.word_right(s.head))
            } else {
                (s.head, (s.head + 1).min(ed.len()))
            };
            Rep::caret(a, b, String::new())
        });
    }

    pub fn tab(&mut self, shift: bool) {
        if self.snippet_jump(!shift) {
            return;
        }
        let multi = self.sels.iter().any(|s| self.line_of(s.start()) != self.line_of(s.end()));
        if shift {
            self.outdent_lines();
        } else if multi {
            self.indent_lines();
        } else {
            self.replace_each(Kind::Other, |ed, s| {
                let n = TAB - ed.col_of(s.start()) % TAB;
                Rep::caret(s.start(), s.end(), " ".repeat(n))
            });
        }
    }

    fn selected_lines(&self) -> BTreeSet<usize> {
        let mut set = BTreeSet::new();
        for s in &self.sels {
            let (l0, mut l1) = (self.line_of(s.start()), self.line_of(s.end()));
            if l1 > l0 && self.col_of(s.end()) == 0 {
                l1 -= 1;
            }
            set.extend(l0..=l1);
        }
        set
    }

    fn line_blocks(&self) -> Vec<(usize, usize)> {
        let mut blocks: Vec<(usize, usize)> = vec![];
        for l in self.selected_lines() {
            match blocks.last_mut() {
                Some(b) if b.1 + 1 == l => b.1 = l,
                _ => blocks.push((l, l)),
            }
        }
        blocks
    }

    pub fn indent_lines(&mut self) {
        let edits = self
            .selected_lines()
            .into_iter()
            .filter(|&l| self.line_end(l) > self.line_start(l))
            .map(|l| (self.line_start(l), self.line_start(l), " ".repeat(TAB)))
            .collect();
        self.apply(Kind::Other, edits, After::Map);
    }

    pub fn outdent_lines(&mut self) {
        let mut edits = vec![];
        for l in self.selected_lines() {
            let s = self.line_start(l);
            let n = self.rope.line(l).chars().take(TAB).take_while(|c| *c == ' ').count();
            if n > 0 {
                edits.push((s, s + n, String::new()));
            } else if self.char_at(s) == Some('\t') {
                edits.push((s, s + 1, String::new()));
            }
        }
        self.apply(Kind::Other, edits, After::Map);
    }

    pub fn toggle_comment(&mut self) {
        let Some(c) = self.syntax.as_ref().and_then(|s| s.comment) else { return };
        let lines: Vec<usize> = self
            .selected_lines()
            .into_iter()
            .filter(|&l| self.rope.line(l).chars().any(|ch| !ch.is_whitespace()))
            .collect();
        if lines.is_empty() {
            return;
        }
        let first_text = |l: usize| -> usize {
            self.rope.line(l).chars().take_while(|ch| *ch == ' ' || *ch == '\t').count()
        };
        let commented = |l: usize| -> bool {
            let s = self.line_start(l) + first_text(l);
            self.rope.slice(s..self.line_end(l)).to_string().starts_with(c)
        };
        let mut edits = vec![];
        if lines.iter().all(|&l| commented(l)) {
            for &l in &lines {
                let s = self.line_start(l) + first_text(l);
                let n = c.chars().count() + usize::from(self.char_at(s + c.chars().count()) == Some(' '));
                edits.push((s, s + n, String::new()));
            }
        } else {
            let col = lines.iter().map(|&l| first_text(l)).min().unwrap();
            for &l in &lines {
                let p = self.line_start(l) + col;
                edits.push((p, p, format!("{c} ")));
            }
        }
        self.apply(Kind::Other, edits, After::Map);
    }

    pub fn delete_lines(&mut self) {
        let mut edits = vec![];
        for (a, b) in self.line_blocks() {
            let (s, e) = if b + 1 < self.line_count() {
                (self.line_start(a), self.line_start(b + 1))
            } else {
                (if a > 0 { self.line_start(a) - 1 } else { 0 }, self.line_end(b))
            };
            edits.push((s, e, String::new()));
        }
        self.apply(Kind::Other, edits, After::Map);
    }

    /// `down`: the cursor follows the copy below (VS Code Shift+Alt+Down); otherwise it stays on the upper one.
    pub fn duplicate_lines(&mut self, down: bool) {
        let mut edits = vec![];
        for (a, b) in self.line_blocks() {
            let has_next = b + 1 < self.line_count();
            let (s, e) = (self.line_start(a), if has_next { self.line_start(b + 1) } else { self.line_end(b) });
            let block = self.rope.slice(s..e).to_string();
            match (down, has_next) {
                (true, true) => edits.push((s, s, block)),
                (true, false) => edits.push((s, s, format!("{block}\n"))),
                (false, true) => edits.push((e, e, block)),
                (false, false) => edits.push((e, e, format!("\n{block}"))),
            }
        }
        self.apply(Kind::Other, edits, After::Map);
    }

    /// Ctrl+Enter / Ctrl+Shift+Enter: open a new line below / above without splitting the current one.
    pub fn insert_line(&mut self, below: bool) {
        if below {
            let carets: Vec<Sel> = self.sels.iter().map(|s| Sel::caret(self.line_end(self.line_of(s.end())))).collect();
            self.sels = carets;
            self.normalize();
            self.newline();
        } else {
            self.replace_each(Kind::Other, |ed, s| {
                let l = ed.line_of(s.start());
                let ls = ed.line_start(l);
                let indent = ed.indent_of(l, usize::MAX);
                let n = indent.chars().count();
                Rep { start: ls, end: ls, text: format!("{indent}\n"), anchor: n, head: n }
            });
        }
    }

    /// Ctrl+L: select whole lines; repeating extends by one line.
    pub fn select_line_expand(&mut self) {
        let new: Vec<Sel> = self
            .sels
            .iter()
            .map(|s| {
                let a = self.line_start(self.line_of(s.start()));
                let l = self.line_of(s.end());
                let b = if l + 1 < self.line_count() { self.line_start(l + 1) } else { self.len() };
                Sel { anchor: a, head: b }
            })
            .collect();
        self.sels = new;
        self.after_nav();
    }

    /// Select `[start_col, end_col)` (chars) on `line`.
    pub fn select_lc(&mut self, line: usize, start_col: usize, end_col: usize) {
        let l = line.min(self.line_count() - 1);
        let (ls, le) = (self.line_start(l), self.line_end(l));
        self.sels = vec![Sel { anchor: (ls + start_col).min(le), head: (ls + end_col).min(le) }];
        self.after_nav();
    }

    /// Primary selection as an LSP range ((line, col), (line, col)).
    pub fn selection_lsp(&self) -> ((usize, usize), (usize, usize)) {
        let s = self.sels.last().unwrap();
        (self.lsp_pos(s.start()), self.lsp_pos(s.end()))
    }

    pub fn move_lines(&mut self, dir: i32) {
        let lines = self.selected_lines();
        let (a, b) = (*lines.first().unwrap(), *lines.last().unwrap());
        let after_b = |l: usize| if l + 1 < self.line_count() { self.line_start(l + 1) } else { self.len() };
        let (start, end, text, shift): (usize, usize, String, isize);
        if dir < 0 {
            if a == 0 {
                return;
            }
            let prev = self.rope.slice(self.line_start(a - 1)..self.line_start(a)).to_string();
            let block = self.rope.slice(self.line_start(a)..after_b(b)).to_string();
            start = self.line_start(a - 1);
            end = after_b(b);
            text = if block.ends_with('\n') { format!("{block}{prev}") } else { format!("{block}\n{}", prev.trim_end_matches('\n')) };
            shift = -(prev.chars().count() as isize);
        } else {
            if b + 1 >= self.line_count() {
                return;
            }
            let next = self.rope.slice(self.line_start(b + 1)..after_b(b + 1)).to_string();
            let block = self.rope.slice(self.line_start(a)..self.line_start(b + 1)).to_string();
            start = self.line_start(a);
            end = after_b(b + 1);
            text = if next.ends_with('\n') { format!("{next}{block}") } else { format!("{next}\n{}", block.trim_end_matches('\n')) };
            shift = next.trim_end_matches('\n').chars().count() as isize + 1;
        }
        let sels = self
            .sels
            .iter()
            .map(|s| Sel { anchor: (s.anchor as isize + shift) as usize, head: (s.head as isize + shift) as usize })
            .collect();
        self.apply(Kind::Other, vec![(start, end, text)], After::Explicit(sels));
    }

    pub fn selected_text(&self) -> String {
        let parts: Vec<String> = if self.sels.iter().all(|s| s.is_empty()) {
            // copy whole lines when nothing is selected
            let mut ls: Vec<usize> = self.sels.iter().map(|s| self.line_of(s.head)).collect();
            ls.dedup();
            ls.into_iter().map(|l| format!("{}\n", self.rope.line(l).to_string().trim_end_matches('\n'))).collect()
        } else {
            self.sels.iter().filter(|s| !s.is_empty()).map(|s| self.rope.slice(s.start()..s.end()).to_string()).collect()
        };
        parts.join("\n").trim_end_matches('\n').to_string() + if self.sels.iter().all(|s| s.is_empty()) { "\n" } else { "" }
    }

    pub fn cut(&mut self) -> String {
        let text = self.selected_text();
        if self.sels.iter().all(|s| s.is_empty()) {
            self.delete_lines();
        } else {
            self.replace_each(Kind::Other, |_, s| Rep::caret(s.start(), s.end(), String::new()));
        }
        text
    }

    // ---------- movement / selection ----------
    fn word_left(&self, mut p: usize) -> usize {
        while p > 0 && self.rope.char(p - 1).is_whitespace() {
            p -= 1;
        }
        if p > 0 {
            let w = is_word(self.rope.char(p - 1));
            while p > 0 {
                let c = self.rope.char(p - 1);
                if c.is_whitespace() || is_word(c) != w {
                    break;
                }
                p -= 1;
            }
        }
        p
    }
    fn word_right(&self, mut p: usize) -> usize {
        let n = self.len();
        while p < n && self.rope.char(p).is_whitespace() {
            p += 1;
        }
        if p < n {
            let w = is_word(self.rope.char(p));
            while p < n {
                let c = self.rope.char(p);
                if c.is_whitespace() || is_word(c) != w {
                    break;
                }
                p += 1;
            }
        }
        p
    }

    fn set_heads(&mut self, extend: bool, f: impl Fn(&Editor, Sel) -> usize) {
        let new: Vec<Sel> = self
            .sels
            .iter()
            .map(|&s| {
                let h = f(self, s);
                if extend { Sel { anchor: s.anchor, head: h } } else { Sel::caret(h) }
            })
            .collect();
        self.sels = new;
        self.after_nav();
    }

    pub fn move_h(&mut self, dir: i32, word: bool, extend: bool) {
        self.set_heads(extend, |ed, s| {
            if !extend && !s.is_empty() && !word {
                return if dir < 0 { s.start() } else { s.end() };
            }
            match (dir < 0, word) {
                (true, true) => ed.word_left(s.head),
                (true, false) => s.head.saturating_sub(1),
                (false, true) => ed.word_right(s.head),
                (false, false) => (s.head + 1).min(ed.len()),
            }
        });
    }

    pub fn move_v(&mut self, delta: i32, extend: bool) {
        let single = self.sels.len() == 1;
        let want = self.want_col;
        let mut new_want = None;
        let new: Vec<Sel> = self
            .sels
            .iter()
            .map(|&s| {
                let (l, c) = (self.line_of(s.head), self.col_of(s.head));
                let w = if single { want.unwrap_or(c) } else { c };
                if single {
                    new_want = Some(w);
                }
                let mut nl = l as i64 + delta as i64;
                if nl >= 0 && (nl as usize) < self.line_count() {
                    nl = self.skip_hidden(nl as usize, delta) as i64;
                }
                let h = if nl < 0 {
                    0
                } else if nl as usize >= self.line_count() {
                    self.len()
                } else {
                    let nl = nl as usize;
                    self.line_start(nl) + w.min(self.line_end(nl) - self.line_start(nl))
                };
                if extend { Sel { anchor: s.anchor, head: h } } else { Sel::caret(h) }
            })
            .collect();
        self.sels = new;
        self.after_nav();
        self.want_col = new_want;
    }

    /// Moving vertically over a folded block lands on the line after it (or its header going up).
    fn skip_hidden(&self, l: usize, delta: i32) -> usize {
        match self.hidden.iter().find(|h| l >= h.0 && l <= h.1) {
            Some(h) if delta > 0 => h.1 + 1,
            Some(h) => h.0 - 1,
            None => l,
        }
    }

    pub fn move_home(&mut self, extend: bool) {
        self.set_heads(extend, |ed, s| {
            let l = ed.line_of(s.head);
            let ls = ed.line_start(l);
            let first = ls + ed.indent_of(l, usize::MAX).chars().count();
            if s.head == first { ls } else { first }
        });
    }
    pub fn move_end(&mut self, extend: bool) {
        self.set_heads(extend, |ed, s| ed.line_end(ed.line_of(s.head)));
    }
    pub fn move_doc(&mut self, end: bool, extend: bool) {
        self.set_heads(extend, |ed, _| if end { ed.len() } else { 0 });
    }

    pub fn select_all(&mut self) {
        self.sels = vec![Sel { anchor: 0, head: self.len() }];
        self.after_nav();
    }
    pub fn escape(&mut self) {
        let last = *self.sels.last().unwrap();
        self.sels = vec![if self.sels.len() > 1 { last } else { Sel::caret(last.head) }];
        self.after_nav();
    }
    pub fn add_cursor_vertical(&mut self, delta: i32) {
        let s = if delta < 0 { self.sels[0] } else { *self.sels.last().unwrap() };
        let (l, c) = (self.line_of(s.head), self.col_of(s.head));
        let nl = l as i64 + delta as i64;
        if nl < 0 || nl as usize >= self.line_count() {
            return;
        }
        let nl = nl as usize;
        let p = self.line_start(nl) + c.min(self.line_end(nl) - self.line_start(nl));
        self.sels.push(Sel::caret(p));
        self.after_nav();
    }
    pub fn add_cursor(&mut self, p: usize) {
        self.sels.push(Sel::caret(p.min(self.len())));
        self.after_nav();
    }

    pub fn word_range_at(&self, p: usize) -> (usize, usize) {
        let (mut a, mut b) = (p, p);
        while a > 0 && is_word(self.rope.char(a - 1)) {
            a -= 1;
        }
        while b < self.len() && is_word(self.rope.char(b)) {
            b += 1;
        }
        (a, b)
    }
    pub fn select_word_at(&mut self, p: usize) {
        let (a, b) = self.word_range_at(p);
        self.sels = vec![Sel { anchor: a, head: b }];
        self.after_nav();
    }
    pub fn select_line_at(&mut self, p: usize) {
        let l = self.line_of(p);
        let end = if l + 1 < self.line_count() { self.line_start(l + 1) } else { self.line_end(l) };
        self.sels = vec![Sel { anchor: self.line_start(l), head: end }];
        self.after_nav();
    }

    /// Ctrl+D: select the word, or add the next occurrence of the selected text.
    pub fn select_next_occurrence(&mut self) {
        let last = *self.sels.last().unwrap();
        if last.is_empty() {
            let (a, b) = self.word_range_at(last.head);
            if a < b {
                *self.sels.last_mut().unwrap() = Sel { anchor: a, head: b };
                self.after_nav();
            }
            return;
        }
        let needle = self.rope.slice(last.start()..last.end()).to_string();
        let hay = self.rope.to_string();
        let from = self.rope.char_to_byte(last.end());
        let found = hay[from..].find(&needle).map(|i| i + from).or_else(|| hay.find(&needle));
        if let Some(b) = found {
            let a = self.rope.byte_to_char(b);
            let e = a + needle.chars().count();
            if !self.sels.iter().any(|s| s.start() == a) {
                self.sels.push(Sel { anchor: a, head: e });
                self.after_nav();
            }
        }
    }

    pub fn set_caret(&mut self, p: usize, extend: bool) {
        let p = p.min(self.len());
        if extend {
            let l = self.sels.last_mut().unwrap();
            l.head = p;
            let l = *l;
            self.sels = vec![l];
        } else {
            self.sels = vec![Sel::caret(p)];
        }
        self.after_nav();
    }
    pub fn drag_to(&mut self, p: usize) {
        let p = p.min(self.len());
        self.sels.last_mut().unwrap().head = p;
        self.group = None;
        self.reveal = false;
    }

    #[allow(dead_code)]
    pub fn goto(&mut self, line: usize, col: usize) {
        let l = line.min(self.line_count() - 1);
        let p = self.line_start(l) + col.min(self.line_end(l) - self.line_start(l));
        self.sels = vec![Sel::caret(p)];
        self.after_nav();
    }

    /// Bracket under/next to the primary caret and its match.
    pub fn matching_bracket(&self) -> Option<(usize, usize)> {
        let h = self.sels.last()?.head;
        let try_at = |p: usize| -> Option<(usize, usize)> {
            let c = self.char_at(p)?;
            let (open, close, fwd) = match c {
                '(' => ('(', ')', true),
                '[' => ('[', ']', true),
                '{' => ('{', '}', true),
                ')' => ('(', ')', false),
                ']' => ('[', ']', false),
                '}' => ('{', '}', false),
                _ => return None,
            };
            let mut depth = 0i32;
            let mut i = p as isize;
            let mut steps = 0;
            while i >= 0 && (i as usize) < self.len() && steps < 50_000 {
                let ch = self.rope.char(i as usize);
                if ch == open { depth += if fwd { 1 } else { -1 } }
                if ch == close { depth += if fwd { -1 } else { 1 } }
                if depth == 0 {
                    return Some((p, i as usize));
                }
                i += if fwd { 1 } else { -1 };
                steps += 1;
            }
            None
        };
        try_at(h).or_else(|| h.checked_sub(1).and_then(try_at))
    }
}

#[cfg(test)]
mod tests;
