//! Code folding: syntax-derived ranges, fold state anchored to text, and the visible-row table.
use super::Editor;
use std::sync::Arc;

impl Editor {
    /// Recompute fold candidates and the visible-row table when text or fold state changed.
    pub fn refresh_folds(&mut self) {
        if self.fold_ranges_ver != Some(self.version) {
            self.fold_ranges = self.syntax.as_ref().map(|s| s.fold_ranges()).unwrap_or_default();
            self.fold_ranges_ver = Some(self.version);
        }
        let key = (self.version, self.fold_gen);
        if self.rows_key == Some(key) {
            return;
        }
        self.rows_key = Some(key);
        let mut hidden: Vec<(usize, usize)> = vec![];
        let mut keep = vec![];
        for &a in &self.folded {
            let l = self.line_of(a);
            if let Ok(i) = self.fold_ranges.binary_search_by_key(&l, |r| r.0) {
                hidden.push((l + 1, self.fold_ranges[i].1));
                keep.push(a);
            }
        }
        self.folded = keep;
        hidden.sort();
        self.hidden = hidden;
        self.rows = if self.hidden.is_empty() {
            None
        } else {
            let mut rows = Vec::with_capacity(self.line_count());
            let mut hi = 0;
            for l in 0..self.line_count() {
                while hi < self.hidden.len() && self.hidden[hi].1 < l {
                    hi += 1;
                }
                if hi < self.hidden.len() && l >= self.hidden[hi].0 && l <= self.hidden[hi].1 {
                    continue;
                }
                rows.push(l);
            }
            Some(Arc::new(rows))
        };
    }

    pub fn is_fold_start(&self, line: usize) -> bool {
        self.fold_ranges.binary_search_by_key(&line, |r| r.0).is_ok()
    }

    pub fn is_folded(&self, line: usize) -> bool {
        self.folded.iter().any(|&a| self.line_of(a) == line)
    }

    /// For a folded header line: the last hidden line (shown as the closing part).
    pub fn fold_end(&self, line: usize) -> Option<usize> {
        self.hidden.iter().find(|h| h.0 == line + 1).map(|h| h.1)
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.hidden.iter().any(|&(a, b)| line >= a && line <= b)
    }

    fn bump(&mut self) {
        self.fold_gen += 1;
    }

    pub fn toggle_fold(&mut self, line: usize) {
        if !self.is_fold_start(line) {
            return;
        }
        let anchor = self.line_start(line);
        if let Some(i) = self.folded.iter().position(|&a| self.line_of(a) == line) {
            self.folded.remove(i);
        } else {
            self.folded.push(anchor);
            self.keep_carets_visible(line);
        }
        self.bump();
    }

    /// Fold the innermost foldable range containing the caret.
    pub fn fold_at_caret(&mut self) {
        let l = self.line_of(self.sels.last().unwrap().head);
        let best = self.fold_ranges.iter().filter(|r| r.0 <= l && l <= r.1 && !self.is_folded(r.0)).max_by_key(|r| r.0);
        if let Some(&(s, _)) = best {
            self.toggle_fold(s);
        }
    }

    /// Unfold the folded range at/around the caret (innermost first).
    pub fn unfold_at_caret(&mut self) {
        let l = self.line_of(self.sels.last().unwrap().head);
        let target = self
            .folded
            .iter()
            .map(|&a| self.line_of(a))
            .filter(|&s| s == l || self.fold_ranges.binary_search_by_key(&s, |r| r.0).is_ok_and(|i| self.fold_ranges[i].1 >= l && s < l))
            .max();
        if let Some(s) = target {
            self.toggle_fold(s);
        }
    }

    pub fn fold_all(&mut self) {
        self.folded = self.fold_ranges.iter().map(|r| self.line_start(r.0)).collect();
        let l = self.line_of(self.sels.last().unwrap().head);
        self.bump();
        self.rows_key = None;
        self.refresh_folds();
        self.keep_carets_visible(l);
    }

    pub fn unfold_all(&mut self) {
        self.folded.clear();
        self.bump();
    }

    /// Fold state follows the text through edits.
    pub(super) fn map_folds(&mut self, edits: &[(usize, usize, String)]) {
        for a in &mut self.folded {
            *a = Self::map_range_start(edits, *a);
        }
        self.bump();
    }

    /// A caret inside hidden lines would be invisible: reveal it by unfolding.
    pub fn keep_carets_visible(&mut self, except_header: usize) {
        if self.hidden.is_empty() && self.folded.is_empty() {
            return;
        }
        let heads: Vec<usize> = self.sels.iter().map(|s| self.line_of(s.head)).collect();
        let mut changed = false;
        let folds: Vec<usize> = self.folded.clone();
        for a in folds {
            let s = self.line_of(a);
            if let Ok(i) = self.fold_ranges.binary_search_by_key(&s, |r| r.0) {
                let (lo, hi) = (s + 1, self.fold_ranges[i].1);
                if s != except_header && heads.iter().any(|&h| h >= lo && h <= hi) {
                    self.folded.retain(|&x| x != a);
                    changed = true;
                } else if s == except_header && heads.iter().any(|&h| h >= lo && h <= hi) {
                    // folding the range that holds the caret: move the caret to the header line end
                    let end = self.line_end(s);
                    for sel in &mut self.sels {
                        let h = self.rope.char_to_line(sel.head.min(self.rope.len_chars()));
                        if h >= lo && h <= hi {
                            *sel = super::Sel::caret(end);
                        }
                    }
                }
            }
        }
        if changed {
            self.bump();
        }
    }
}
