//! Row/column <-> pixel geometry. Folded lines hide rows, inlay hints widen lines.
use std::collections::HashMap;
use std::sync::Arc;

pub struct HintCol {
    /// char column the hint sits in front of
    pub col: usize,
    /// pixel width
    pub w: f32,
    pub label: String,
}

pub struct Geo {
    pub cw: f32,
    pub lh: f32,
    /// Visible document lines in order; `None` when nothing is folded (row == line).
    pub rows: Option<Arc<Vec<usize>>>,
    pub hints: HashMap<usize, Vec<HintCol>>,
}

impl Geo {
    pub fn row_of(&self, line: usize) -> usize {
        match &self.rows {
            None => line,
            Some(r) => r.partition_point(|&l| l < line),
        }
    }
    pub fn line_of_row(&self, row: usize) -> usize {
        match &self.rows {
            None => row,
            Some(r) => r.get(row).copied().unwrap_or_else(|| r.last().copied().unwrap_or(0)),
        }
    }
    #[allow(dead_code)]
    pub fn nrows(&self, lines: usize) -> usize {
        self.rows.as_ref().map_or(lines, |r| r.len())
    }
    pub fn y(&self, line: usize) -> f32 {
        self.row_of(line) as f32 * self.lh
    }
    fn hint_w(&self, line: usize, pred: impl Fn(usize) -> bool) -> f32 {
        self.hints.get(&line).map_or(0.0, |h| h.iter().filter(|x| pred(x.col)).map(|x| x.w).sum())
    }
    /// x of the caret when it sits at `col` (before any hint anchored at `col`).
    pub fn x_caret(&self, line: usize, col: usize) -> f32 {
        col as f32 * self.cw + self.hint_w(line, |c| c < col)
    }
    /// x of the glyph at `col` (after hints anchored at `col`).
    pub fn x_char(&self, line: usize, col: usize) -> f32 {
        col as f32 * self.cw + self.hint_w(line, |c| c <= col)
    }
    /// Column nearest to pixel offset `x` (relative to the text origin).
    pub fn col_at(&self, line: usize, x: f32) -> usize {
        let mut rem = x.max(0.0);
        let mut base = 0usize;
        if let Some(hs) = self.hints.get(&line) {
            for h in hs {
                let seg = (h.col - base) as f32 * self.cw;
                if rem <= seg + self.cw * 0.5 {
                    break;
                }
                if rem < seg + h.w {
                    return h.col; // clicked on the hint itself
                }
                rem -= seg + h.w;
                base = h.col;
            }
        }
        base + (rem / self.cw).round().max(0.0) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo(rows: Option<Vec<usize>>, hints: Vec<(usize, usize, f32)>) -> Geo {
        let mut m: HashMap<usize, Vec<HintCol>> = HashMap::new();
        for (line, col, w) in hints {
            m.entry(line).or_default().push(HintCol { col, w, label: String::new() });
        }
        Geo { cw: 10.0, lh: 20.0, rows: rows.map(Arc::new), hints: m }
    }

    #[test]
    fn folded_rows_map_lines_to_y() {
        let g = geo(Some(vec![0, 1, 5, 6]), vec![]);
        assert_eq!(g.row_of(5), 2);
        assert_eq!(g.y(6), 60.0);
        assert_eq!(g.line_of_row(2), 5);
        assert_eq!(g.nrows(100), 4);
        let g = geo(None, vec![]);
        assert_eq!((g.row_of(7), g.nrows(9)), (7, 9));
    }

    #[test]
    fn hints_shift_text_but_not_the_caret_in_front_of_them() {
        // a 30px hint in front of col 4 on line 0
        let g = geo(None, vec![(0, 4, 30.0)]);
        assert_eq!(g.x_caret(0, 4), 40.0); // caret before the hint
        assert_eq!(g.x_char(0, 4), 70.0); // glyph after it
        assert_eq!(g.x_caret(0, 5), 80.0);
        assert_eq!(g.x_caret(1, 5), 50.0); // other lines unaffected
    }

    #[test]
    fn pixel_to_column_roundtrips_around_hints() {
        let g = geo(None, vec![(0, 4, 30.0)]);
        for col in [0usize, 2, 4, 5, 9] {
            assert_eq!(g.col_at(0, g.x_caret(0, col)), col, "caret col {col}");
            if col != 4 {
                assert_eq!(g.col_at(0, g.x_char(0, col)), col, "char col {col}");
            }
        }
        assert_eq!(g.col_at(0, 55.0), 4); // inside the hint -> its anchor column
    }
}
