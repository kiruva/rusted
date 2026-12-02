//! Find / replace within a buffer (Ctrl+F / Ctrl+H) with a VS Code style floating bar.
use super::{After, Editor, Kind, Sel};
use crate::search::build_regex;
use egui::{Id, Key, Pos2, Rect, RichText};

#[derive(Default)]
pub struct Find {
    pub open: bool,
    pub query: String,
    pub replace: String,
    pub case: bool,
    pub word: bool,
    pub regex: bool,
    pub show_replace: bool,
    /// Sorted, non-overlapping char ranges.
    pub matches: Vec<(usize, usize)>,
    pub error: Option<String>,
    key: Option<(u64, String, bool, bool, bool)>,
    focus_query: bool,
    pub refocus_editor: bool,
}

enum Act {
    Next,
    Prev,
    Close,
    Replace,
    ReplaceAll,
    Changed,
}

impl Editor {
    pub fn open_find(&mut self, replace: bool) {
        let p = *self.sels.last().unwrap();
        let seed = if !p.is_empty() {
            (self.line_of(p.start()) == self.line_of(p.end())).then(|| self.rope.slice(p.start()..p.end()).to_string())
        } else {
            let (a, b) = self.word_range_at(p.head);
            (a < b).then(|| self.rope.slice(a..b).to_string())
        };
        self.find.open = true;
        self.find.show_replace |= replace;
        self.find.focus_query = true;
        if let Some(s) = seed {
            if s != self.find.query {
                self.find.query = s;
                self.find.key = None;
            }
        }
        self.find_refresh();
        self.find_step_from_start();
    }

    pub fn close_find(&mut self) {
        self.find.open = false;
        self.find.refocus_editor = true;
    }

    /// Recompute matches when the text, query or options changed.
    pub fn find_refresh(&mut self) {
        let f = &self.find;
        let key = (self.version, f.query.clone(), f.case, f.word, f.regex);
        if f.key.as_ref() == Some(&key) {
            return;
        }
        let (mut matches, mut error) = (vec![], None);
        match build_regex(&f.query, f.case, f.word, f.regex) {
            Err(e) => error = (!e.is_empty()).then_some(e),
            Ok(re) => {
                let text = self.rope.to_string();
                for m in re.find_iter(&text).take(20_000) {
                    if m.start() != m.end() {
                        matches.push((self.rope.byte_to_char(m.start()), self.rope.byte_to_char(m.end())));
                    }
                }
            }
        }
        self.find.matches = matches;
        self.find.error = error;
        self.find.key = Some(key);
    }

    pub fn find_current(&self) -> Option<usize> {
        let s = self.sels.last()?;
        self.find.matches.iter().position(|m| m.0 == s.start() && m.1 == s.end())
    }

    fn select_match(&mut self, idx: usize) {
        let (a, b) = self.find.matches[idx];
        self.sels = vec![Sel { anchor: a, head: b }];
        self.after_nav();
    }

    pub fn find_step(&mut self, forward: bool) {
        self.find_refresh();
        let m = &self.find.matches;
        if m.is_empty() {
            return;
        }
        let s = *self.sels.last().unwrap();
        let idx = if forward {
            m.iter().position(|x| x.0 >= s.end()).unwrap_or(0)
        } else {
            m.iter().rposition(|x| x.1 <= s.start()).unwrap_or(m.len() - 1)
        };
        self.select_match(idx);
    }

    /// Incremental search: first match at or after the selection start.
    pub fn find_step_from_start(&mut self) {
        self.find_refresh();
        let s = *self.sels.last().unwrap();
        if let Some(idx) = self.find.matches.iter().position(|x| x.0 >= s.start()).or(if self.find.matches.is_empty() { None } else { Some(0) }) {
            self.select_match(idx);
        }
    }

    fn replacement(&self, re: &regex::Regex, matched: &str) -> String {
        if self.find.regex { re.replace(matched, self.find.replace.as_str()).into_owned() } else { self.find.replace.clone() }
    }

    pub fn replace_current(&mut self) {
        self.find_refresh();
        if let (Some(idx), Ok(re)) = (self.find_current(), build_regex(&self.find.query, self.find.case, self.find.word, self.find.regex)) {
            let (a, b) = self.find.matches[idx];
            let text = self.replacement(&re, &self.rope.slice(a..b).to_string());
            self.apply(Kind::Other, vec![(a, b, text)], After::Map);
        }
        self.find_step(true);
    }

    /// Replace every match as one undo step; returns the count.
    pub fn replace_all(&mut self) -> usize {
        self.find_refresh();
        let Ok(re) = build_regex(&self.find.query, self.find.case, self.find.word, self.find.regex) else { return 0 };
        let (repl, regex_mode) = (self.find.replace.clone(), self.find.regex);
        self.replace_with(&re, &repl, regex_mode, None)
    }

    /// Replace matches of `re` (optionally only those fully inside the char `range`) as one undo step.
    /// In regex mode `$1`-style captures in `repl` are expanded. Returns the number replaced.
    pub fn replace_with(&mut self, re: &regex::Regex, repl: &str, regex_mode: bool, range: Option<(usize, usize)>) -> usize {
        let text = self.rope.to_string();
        let mut edits = vec![];
        for m in re.find_iter(&text) {
            if m.start() == m.end() {
                continue;
            }
            let (a, b) = (self.rope.byte_to_char(m.start()), self.rope.byte_to_char(m.end()));
            if range.is_some_and(|(ra, rb)| a < ra || b > rb) {
                continue;
            }
            let new = if regex_mode { re.replace(&text[m.range()], repl).into_owned() } else { repl.to_string() };
            edits.push((a, b, new));
        }
        let n = edits.len();
        self.apply(Kind::Other, edits, After::Map);
        n
    }

    /// Floating find/replace bar, top-right of the editor viewport.
    pub fn find_bar(&mut self, ctx: &egui::Context, clip: Rect) {
        if !self.find.open {
            return;
        }
        self.find_refresh();
        let cur = self.find_current();
        let mut act: Option<Act> = None;
        let width = 470.0;
        let pos = Pos2::new((clip.max.x - width - 22.0).max(clip.min.x + 4.0), clip.min.y + 6.0);
        let f = &mut self.find;
        egui::Area::new(Id::unique("find_bar")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button(if f.show_replace { "▾" } else { "▸" }).clicked() {
                        f.show_replace = !f.show_replace;
                    }
                    let q = ui.add(egui::TextEdit::singleline(&mut f.query).hint_text("Find").desired_width(190.0));
                    if f.focus_query {
                        q.request_focus();
                        f.focus_query = false;
                    }
                    if q.changed() {
                        act = Some(Act::Changed);
                    }
                    if q.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        act = Some(if ui.input(|i| i.modifiers.shift) { Act::Prev } else { Act::Next });
                        q.request_focus();
                    }
                    if q.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                        act = Some(Act::Close);
                    }
                    let mut opts = false;
                    opts |= ui.toggle_value(&mut f.case, "Aa").on_hover_text("Match case").changed();
                    opts |= ui.toggle_value(&mut f.word, "ab").on_hover_text("Whole word").changed();
                    opts |= ui.toggle_value(&mut f.regex, ".*").on_hover_text("Regex").changed();
                    if opts {
                        act = Some(Act::Changed);
                    }
                    if let Some(e) = &f.error {
                        ui.label(RichText::new("invalid").color(crate::theme::tk(0xf7, 0x76, 0x8e))).on_hover_text(e);
                    } else if f.query.is_empty() {
                        ui.label(RichText::new("—").weak());
                    } else if f.matches.is_empty() {
                        ui.label(RichText::new("No results").color(crate::theme::tk(0xf7, 0x76, 0x8e)));
                    } else {
                        ui.label(RichText::new(format!("{} of {}", cur.map_or("?".into(), |c| (c + 1).to_string()), f.matches.len())).weak());
                    }
                    if ui.small_button("↑").clicked() {
                        act = Some(Act::Prev);
                    }
                    if ui.small_button("↓").clicked() {
                        act = Some(Act::Next);
                    }
                    if ui.small_button("✕").clicked() {
                        act = Some(Act::Close);
                    }
                });
                if f.show_replace {
                    ui.horizontal(|ui| {
                        ui.add_space(24.0);
                        let r = ui.add(egui::TextEdit::singleline(&mut f.replace).hint_text("Replace").desired_width(190.0));
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            act = Some(Act::Replace);
                            r.request_focus();
                        }
                        if r.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                            act = Some(Act::Close);
                        }
                        if ui.button("Replace").clicked() {
                            act = Some(Act::Replace);
                        }
                        if ui.button("All").clicked() {
                            act = Some(Act::ReplaceAll);
                        }
                    });
                }
            });
        });
        match act {
            Some(Act::Changed) => {
                self.find.key = None;
                self.find_step_from_start();
            }
            Some(Act::Next) => self.find_step(true),
            Some(Act::Prev) => self.find_step(false),
            Some(Act::Close) => self.close_find(),
            Some(Act::Replace) => self.replace_current(),
            Some(Act::ReplaceAll) => {
                self.replace_all();
            }
            None => {}
        }
    }
}
