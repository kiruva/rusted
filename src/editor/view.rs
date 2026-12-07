//! egui rendering + input for [`Editor`]. Only visible lines are laid out.
use super::layout::{Geo, HintCol};
use super::Editor;
use std::collections::HashMap;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, Event, EventFilter, FontId, Key, Pos2, Rect, Sense, Stroke, Ui, Vec2};


impl Editor {
    /// Visible-row geometry for the current text/fold state:
    /// `(geo, lines, nrows, first_row, last_row, first_line, last_line)`.
    fn frame_geo(&mut self, cw: f32, lh: f32, hcw: f32, viewport: Rect) -> (Geo, usize, usize, usize, usize, usize, usize) {
        if let Some(s) = &mut self.syntax {
            s.reparse(&self.rope);
        }
        self.refresh_folds();
        let lines = self.line_count();
        let nrows = self.rows.as_ref().map_or(lines, |r| r.len());
        let mut geo = Geo { cw, lh, rows: self.rows.clone(), hints: HashMap::new() };
        let first_row = ((viewport.min.y / lh).floor().max(0.0) as usize).min(nrows - 1);
        let last_row = ((viewport.max.y / lh).ceil() as usize + 1).min(nrows);
        let first = geo.line_of_row(first_row);
        let last = (geo.line_of_row(last_row.max(1) - 1) + 1).min(lines);
        self.view_lines = (first, last);
        if self.hints_on && !self.hints.is_empty() {
            let (p0, p1) = (self.line_start(first), if last < lines { self.line_start(last) } else { self.len() });
            let from = self.hints.partition_point(|h| h.pos < p0);
            for h in self.hints[from..].iter().take_while(|h| h.pos < p1) {
                let l = self.rope.char_to_line(h.pos);
                let w = h.label.chars().count() as f32 * hcw + 10.0;
                geo.hints.entry(l).or_default().push(HintCol { col: h.pos - self.rope.line_to_char(l), w, label: h.label.clone() });
            }
        }
        (geo, lines, nrows, first_row, last_row, first, last)
    }

    pub fn ui(&mut self, ui: &mut Ui, key: &str, want_focus: bool) {
        let font = FontId::monospace(crate::theme::theme().font);
        let hint_font = FontId::monospace(crate::theme::theme().font - 2.0);
        let (cw, lh, hcw) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font).ceil() + 2.0, f.glyph_width(&hint_font, 'M')));
        if let Some(s) = &mut self.syntax {
            s.reparse(&self.rope);
        }
        self.refresh_folds();
        let lines = self.line_count();
        let digits = lines.to_string().len().max(3);
        let gutter_w = (digits as f32 + 4.0) * cw;
        if self.max_cols_cache.0 != self.version {
            self.max_cols_cache = (self.version, self.rope.lines().map(|l| l.len_chars()).max().unwrap_or(0));
        }
        let max_cols = self.max_cols_cache.1;
        let nrows = self.rows.as_ref().map_or(lines, |r| r.len());
        let outer = ui.available_rect_before_wrap();
        let content = Vec2::new(
            (gutter_w + (max_cols as f32 + 4.0) * cw).max(outer.width()),
            nrows as f32 * lh + (outer.height() - lh * 2.0).max(0.0),
        );

        egui::ScrollArea::both().id_salt(key).auto_shrink([false; 2]).show_viewport(ui, |ui, viewport| {
            let (rect, resp) = ui.allocate_exact_size(content, Sense::click_and_drag());
            let origin = rect.min + Vec2::new(gutter_w, 0.0);
            let clip = ui.clip_rect();

            // ---- geometry for this frame: folded rows and inlay hints on visible lines ----
            let geo_key = (self.version, self.fold_gen);
            let (geo, lines, nrows, first_row, last_row, first, last) = self.frame_geo(cw, lh, hcw, viewport);

            let refocus = std::mem::take(&mut self.find.refocus_editor) || std::mem::take(&mut self.focus_requested);
            if want_focus || refocus {
                ui.memory_mut(|m| m.request_focus(resp.id));
            }
            let focused = ui.memory(|m| m.has_focus(resp.id));
            if focused {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        resp.id,
                        EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                    )
                });
                self.handle_keys(ui);
            }
            // keys may have changed the text or folds: rebuild geometry so no stale line index survives
            let (geo, lines, nrows, first_row, last_row, first, last) = if (self.version, self.fold_gen) != geo_key {
                self.frame_geo(cw, lh, hcw, viewport)
            } else {
                (geo, lines, nrows, first_row, last_row, first, last)
            };
            let geo_key = (self.version, self.fold_gen);

            // mouse -> char position (rows/hints aware)
            let pos_at = |ed: &Editor, geo: &Geo, p: Pos2| -> usize {
                let row = (((p.y - rect.min.y) / lh).floor().max(0.0) as usize).min(nrows - 1);
                let l = geo.line_of_row(row).min(ed.line_count() - 1);
                let c = geo.col_at(l, p.x - origin.x).min(ed.line_end(l) - ed.line_start(l));
                ed.line_start(l) + c
            };
            let m = ui.input(|i| i.modifiers);
            let pressed = resp.hovered() && ui.input(|i| i.pointer.primary_pressed());
            if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                let in_gutter = p.x < clip.min.x + gutter_w;
                if pressed && in_gutter {
                    let row = (((p.y - rect.min.y) / lh).floor().max(0.0) as usize).min(nrows - 1);
                    let l = geo.line_of_row(row);
                    let rel = p.x - clip.min.x;
                    if rel > gutter_w - 1.9 * cw {
                        self.toggle_fold(l); // chevron column
                    } else if rel < 2.0 * cw && self.runnable_on_line(l).is_some() {
                        self.gutter_run = self.runnable_on_line(l).map(|i| (i, p)); // ▶ opens the run menu
                    } else {
                        self.toggle_breakpoint(l); // line numbers toggle breakpoints
                    }
                } else if resp.triple_clicked() && !in_gutter {
                    let at = pos_at(self, &geo, p);
                    self.select_line_at(at);
                } else if resp.double_clicked() && !in_gutter {
                    let at = pos_at(self, &geo, p);
                    self.select_word_at(at);
                } else if pressed {
                    let at = pos_at(self, &geo, p);
                    ui.memory_mut(|mem| mem.request_focus(resp.id));
                    if m.alt {
                        self.add_cursor(at);
                    } else {
                        self.set_caret(at, m.shift);
                    }
                } else if resp.dragged() && !in_gutter {
                    let at = pos_at(self, &geo, p);
                    self.drag_to(at);
                }
                if resp.clicked() && m.command && self.lsp_on && !in_gutter {
                    let at = pos_at(self, &geo, p);
                    let (line, col) = self.lsp_pos(at);
                    self.events.push(super::lsp::Event::Definition { line, col });
                }
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
            // right click: move the caret there unless it lands inside the selection, then show the menu
            if resp.secondary_clicked() {
                if let Some(p) = ui.input(|i| i.pointer.interact_pos()).filter(|p| p.x >= clip.min.x + gutter_w) {
                    let at = pos_at(self, &geo, p);
                    if !self.sels.iter().any(|s| !s.is_empty() && s.start() <= at && at <= s.end()) {
                        self.set_caret(at, false);
                    }
                }
                ui.memory_mut(|mem| mem.request_focus(resp.id));
                self.completion = None;
            }
            resp.context_menu(|ui| self.context_menu(ui));

            // mouse input (fold toggles etc.) may have changed things too
            let (geo, lines, _, first_row, last_row, first, last) = if (self.version, self.fold_gen) != geo_key {
                self.frame_geo(cw, lh, hcw, viewport)
            } else {
                (geo, lines, nrows, first_row, last_row, first, last)
            };
            let byte_start = self.rope.char_to_byte(self.line_start(first));
            let byte_end = self.rope.char_to_byte(if last < lines { self.line_start(last) } else { self.len() });
            let colors = match &mut self.syntax {
                Some(s) => s.highlight(&self.rope, byte_start..byte_end),
                None => vec![None; byte_end - byte_start],
            };

            let painter = ui.painter_at(clip);
            painter.rect_filled(clip, 0.0, crate::theme::theme().bg);
            let primary = *self.sels.last().unwrap();
            self.find_refresh_if_open();
            let cur_line = self.line_of(primary.head);
            let bracket = self.matching_bracket();
            let xy = |ed: &Editor, p: usize| -> Pos2 {
                let l = ed.line_of(p);
                Pos2::new(origin.x + geo.x_caret(l, ed.col_of(p)), rect.min.y + geo.y(l))
            };
            let hl_bg = |kind: u8| Color32::from_rgba_unmultiplied(0x7a, 0xa2, 0xf7, if kind == 3 { 70 } else { 38 });

            for row in first_row..last_row {
                let l = geo.line_of_row(row);
                let y = rect.min.y + row as f32 * lh;
                let (ls, le) = (self.line_start(l), self.line_end(l));
                let rect_x = |a: usize, b: usize| -> (f32, f32) { (origin.x + geo.x_caret(l, a), origin.x + geo.x_caret(l, b)) };
                if l == cur_line && primary.is_empty() {
                    painter.rect_filled(Rect::from_min_size(Pos2::new(clip.min.x, y), Vec2::new(clip.width(), lh)), 0.0, crate::theme::theme().line_hl);
                }
                if self.debug_line == Some(l) {
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(clip.min.x, y), Vec2::new(clip.width(), lh)),
                        0.0,
                        Color32::from_rgba_unmultiplied(0xe0, 0xaf, 0x68, 46),
                    );
                }
                // other uses of the symbol under the caret
                if !self.doc_hl.is_empty() {
                    for &(a, b, kind) in self.doc_hl.iter().filter(|h| h.0 <= le && h.1 >= ls && h.1 > h.0) {
                        let (x0, x1) = rect_x(a.max(ls) - ls, b.min(le) - ls);
                        painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y + 1.0), Pos2::new(x1, y + lh - 1.0)), 2.0, hl_bg(kind));
                    }
                }
                for s in self.sels.iter().filter(|s| !s.is_empty() && s.start() <= le && s.end() >= ls) {
                    let a = s.start().max(ls) - ls;
                    let mut b = s.end().min(le) - ls;
                    if s.end() > le {
                        b += 1; // include the newline
                    }
                    let (x0, x1) = rect_x(a, b);
                    painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + lh)), 0.0, crate::theme::theme().sel);
                }
                if self.find.open && !self.find.matches.is_empty() {
                    let cur = self.find_current();
                    let m = &self.find.matches;
                    let from = m.partition_point(|x| x.1 <= ls);
                    for (k, &(a, b)) in m.iter().enumerate().skip(from).take_while(|(_, x)| x.0 <= le) {
                        let (a, b) = (a.max(ls) - ls, b.min(le) - ls);
                        if b <= a {
                            continue;
                        }
                        let alpha = if Some(k) == cur { 150 } else { 70 };
                        let (x0, x1) = rect_x(a, b);
                        painter.rect_filled(
                            Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + lh)),
                            2.0,
                            Color32::from_rgba_unmultiplied(0xe0, 0xaf, 0x68, alpha),
                        );
                    }
                }

                // text: syntax colours, overridden by rust-analyzer semantic styles; segments split around inlay hints
                let line = self.rope.slice(ls..le);
                let mut byte = self.rope.char_to_byte(ls) - byte_start;
                let toks = &self.sem.toks;
                let mut ti = toks.partition_point(|t| t.end <= ls);
                let mut tok_style: Option<(usize, Option<super::semantic::Style>)> = None;
                let hint_cols: Vec<usize> = geo.hints.get(&l).map(|h| h.iter().map(|x| x.col).collect()).unwrap_or_default();
                let mut hi = 0;
                let (mut seg_col, mut job) = (0usize, LayoutJob::default());
                let (mut run, mut run_key): (String, Option<(Option<Color32>, bool, bool)>) = (String::new(), None);
                let flush_run = |job: &mut LayoutJob, run: &mut String, key: Option<(Option<Color32>, bool, bool)>| {
                    if let (false, Some((c, u, i))) = (run.is_empty(), key) {
                        let col = c.unwrap_or(crate::theme::theme().fg);
                        job.append(
                            run,
                            0.0,
                            TextFormat {
                                font_id: font.clone(),
                                color: col,
                                italics: i,
                                underline: if u { Stroke::new(1.0, col) } else { Stroke::NONE },
                                ..Default::default()
                            },
                        );
                        run.clear();
                    }
                };
                for (ci, ch) in line.chars().enumerate() {
                    if hi < hint_cols.len() && hint_cols[hi] == ci {
                        flush_run(&mut job, &mut run, run_key);
                        if !job.text.is_empty() {
                            let g = ui.fonts_mut(|f| f.layout_job(std::mem::take(&mut job)));
                            painter.galley(Pos2::new(origin.x + geo.x_char(l, seg_col), y + 1.0), g, crate::theme::theme().fg);
                        }
                        seg_col = ci;
                        while hi < hint_cols.len() && hint_cols[hi] == ci {
                            hi += 1;
                        }
                    }
                    let gpos = ls + ci;
                    while ti < toks.len() && toks[ti].end <= gpos {
                        ti += 1;
                    }
                    let mut color = colors.get(byte).copied().flatten();
                    let (mut underline, mut italic) = (false, false);
                    if ti < toks.len() && toks[ti].start <= gpos {
                        let st = match tok_style {
                            Some((i, st)) if i == ti => st,
                            _ => {
                                let st = self.sem.style(&toks[ti]);
                                tok_style = Some((ti, st));
                                st
                            }
                        };
                        if let Some(st) = st {
                            (color, underline, italic) = (Some(st.color), st.underline, st.italic);
                        }
                    }
                    byte += ch.len_utf8();
                    let key = Some((color, underline, italic));
                    if key != run_key {
                        flush_run(&mut job, &mut run, run_key);
                        run_key = key;
                    }
                    run.push(ch);
                }
                flush_run(&mut job, &mut run, run_key);
                if !job.text.is_empty() {
                    let g = ui.fonts_mut(|f| f.layout_job(job));
                    painter.galley(Pos2::new(origin.x + geo.x_char(l, seg_col), y + 1.0), g, crate::theme::theme().fg);
                }

                // inlay hints
                if let Some(hs) = geo.hints.get(&l) {
                    for h in hs {
                        let x = origin.x + geo.x_caret(l, h.col);
                        let r = Rect::from_min_size(Pos2::new(x + 1.0, y + 3.0), Vec2::new(h.w - 2.0, lh - 6.0));
                        painter.rect_filled(r, 3.0, Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 14));
                        painter.text(
                            Pos2::new(x + 5.0, y + lh / 2.0),
                            egui::Align2::LEFT_CENTER,
                            h.label.trim_start(),
                            hint_font.clone(),
                            crate::theme::tk(0x7a, 0x84, 0xad),
                        );
                    }
                }

                // folded block marker: `⋯ }` after the header
                if let Some(end) = self.fold_end(l).filter(|_| self.is_folded(l)) {
                    let tail = self.rope.line(end).to_string();
                    let tail = tail.trim();
                    let label = if tail.chars().count() <= 4 { format!("⋯ {tail}") } else { "⋯".to_string() };
                    let x = origin.x + geo.x_caret(l, le - ls) + cw;
                    let w = label.chars().count() as f32 * hcw + 12.0;
                    painter.rect_filled(Rect::from_min_size(Pos2::new(x, y + 3.0), Vec2::new(w, lh - 6.0)), 3.0, Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 22));
                    painter.text(Pos2::new(x + 6.0, y + lh / 2.0), egui::Align2::LEFT_CENTER, label, hint_font.clone(), crate::theme::tk(0x9a, 0xa5, 0xce));
                }
            }

            if let Some((a, b)) = bracket {
                for p in [a, b] {
                    if self.is_hidden(self.line_of(p)) {
                        continue;
                    }
                    let r = Rect::from_min_size(xy(self, p), Vec2::new(cw, lh));
                    painter.rect_stroke(r, 2.0, Stroke::new(1.0, crate::theme::tk(0x7a, 0xa2, 0xf7)), egui::StrokeKind::Inside);
                }
            }

            // diagnostics: squiggles
            for d in self.diags.iter().filter(|d| d.el >= first && d.sl < last) {
                let color = match d.severity {
                    1 => crate::theme::tk(0xf7, 0x76, 0x8e),
                    2 => crate::theme::tk(0xe0, 0xaf, 0x68),
                    _ => crate::theme::tk(0x7a, 0xa2, 0xf7),
                };
                let (a, b) = (self.from_lsp(d.sl, d.sc), self.from_lsp(d.el, d.ec));
                for l in d.sl.max(first)..=d.el.min(last.saturating_sub(1)) {
                    if self.is_hidden(l) {
                        continue;
                    }
                    let (ls, le) = (self.line_start(l), self.line_end(l));
                    let x0 = a.max(ls).min(le) - ls;
                    let mut x1 = b.min(le).max(ls) - ls;
                    if x1 <= x0 {
                        x1 = (x0 + 1).min(le - ls).max(x0);
                    }
                    if x1 == x0 {
                        continue;
                    }
                    let y = rect.min.y + geo.y(l) + lh - 2.0;
                    let (px0, px1) = (origin.x + geo.x_char(l, x0), origin.x + geo.x_caret(l, x1));
                    let mut pts = vec![];
                    let (mut x, mut up) = (px0, false);
                    while x < px1 {
                        pts.push(Pos2::new(x, y + if up { -1.5 } else { 0.5 }));
                        x += 2.0;
                        up = !up;
                    }
                    pts.push(Pos2::new(px1, y));
                    painter.add(egui::Shape::line(pts, Stroke::new(1.0, color)));
                }
            }

            // hover tracking
            let mut tip: Option<(Pos2, Vec<String>)> = None;
            if self.lsp_on && resp.hovered() && self.completion.is_none() && !ui.input(|i| i.pointer.any_down()) {
                if let Some(hp) = ui.input(|i| i.pointer.hover_pos()).filter(|p| p.x >= clip.min.x + gutter_w) {
                    let at = pos_at(self, &geo, hp);
                    let l = self.line_of(at);
                    let col = geo.col_at(l, hp.x - origin.x - cw * 0.5);
                    let over_text = hp.x >= origin.x && col < self.line_end(l) - self.line_start(l);
                    if over_text {
                        let wstart = self.word_range_at(at).0;
                        match self.hover.at {
                            Some((w, _)) if w == wstart => {}
                            _ => {
                                self.hover.at = Some((wstart, std::time::Instant::now()));
                                self.hover.requested = None;
                            }
                        }
                        let since = self.hover.at.map_or(0.0, |(_, t)| t.elapsed().as_secs_f32());
                        if since > 0.35 && self.hover.requested != Some(wstart) {
                            self.hover.requested = Some(wstart);
                            let (line, c) = self.lsp_pos(at);
                            self.events.push(super::lsp::Event::Hover { line, col: c, pos: wstart });
                        } else if since <= 0.35 {
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
                        }
                        let mut msgs: Vec<String> = vec![];
                        for d in &self.diags {
                            let (a, b) = (self.from_lsp(d.sl, d.sc), self.from_lsp(d.el, d.ec));
                            if at >= a && at <= b.max(a + 1) {
                                msgs.push(d.message.clone());
                            }
                        }
                        if since > 0.35 {
                            if let Some(t) = self.hover_text_for(at) {
                                msgs.push(t.to_string());
                            }
                        }
                        if !msgs.is_empty() {
                            tip = Some((hp + Vec2::new(12.0, 16.0), msgs));
                        }
                    } else {
                        self.hover.at = None;
                    }
                }
            } else if !resp.hovered() {
                self.hover.at = None;
            }

            // carets
            let t = ui.input(|i| i.time);
            let idle = self.last_input.elapsed().as_secs_f64();
            let blink_on = idle < 0.5 || ((t * 2.0) as u64) % 2 == 0;
            for s in &self.sels {
                if self.is_hidden(self.line_of(s.head)) {
                    continue;
                }
                let p = xy(self, s.head);
                let r = Rect::from_min_size(p, Vec2::new(2.0, lh));
                if focused {
                    if blink_on {
                        painter.rect_filled(r, 0.0, crate::theme::theme().fg);
                    }
                } else {
                    painter.rect_stroke(Rect::from_min_size(p, Vec2::new(cw, lh)), 0.0, Stroke::new(1.0, crate::theme::theme().gutter_active), egui::StrokeKind::Inside);
                }
            }
            if focused {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
            if self.reveal {
                self.reveal = false;
                let p = xy(self, primary.head);
                let r = Rect::from_min_size(p, Vec2::new(cw, lh)).expand2(Vec2::new(cw * 4.0, lh));
                // keep the caret clear of the sticky gutter on the left
                ui.scroll_to_rect(r.expand2(Vec2::new(gutter_w, 0.0)), None);
            }

            self.caret_screen = Some(xy(self, primary.head) + Vec2::new(0.0, lh));
            self.find_bar(ui.ctx(), clip);

            // gutter (sticky on horizontal scroll): line numbers, fold chevrons, problem dots
            let g = Rect::from_min_max(clip.min, Pos2::new(clip.min.x + gutter_w, clip.max.y));
            painter.rect_filled(g, 0.0, crate::theme::theme().bg);
            let gutter_hover = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| g.contains(p));
            let num_right = g.max.x - cw * 1.8;
            for row in first_row..last_row {
                let l = geo.line_of_row(row);
                let y = rect.min.y + row as f32 * lh;
                let active = self.sels.iter().any(|s| self.line_of(s.head) == l);
                let bp = self.has_breakpoint(l);
                if bp {
                    let w = digits as f32 * cw;
                    painter.rect_filled(
                        Rect::from_min_max(Pos2::new(num_right - w - 5.0, y + 1.0), Pos2::new(num_right + 5.0, y + lh - 1.0)),
                        5.0,
                        crate::theme::tk(0xd0, 0x46, 0x4f),
                    );
                }
                painter.text(
                    Pos2::new(num_right, y + 1.0),
                    egui::Align2::RIGHT_TOP,
                    l + 1,
                    font.clone(),
                    if bp { Color32::WHITE } else if active { crate::theme::theme().gutter_active } else { crate::theme::theme().gutter_fg },
                );
                let icon = FontId::proportional(13.0);
                if self.debug_line == Some(l) {
                    painter.text(Pos2::new(g.min.x + cw, y + lh / 2.0), egui::Align2::CENTER_CENTER, "➜", icon.clone(), crate::theme::tk(0xe0, 0xaf, 0x68));
                } else if self.runnable_on_line(l).is_some() {
                    let c = Pos2::new(g.min.x + cw, y + lh / 2.0);
                    painter.add(egui::Shape::convex_polygon(
                        vec![c + Vec2::new(-3.5, -5.0), c + Vec2::new(-3.5, 5.0), c + Vec2::new(5.5, 0.0)],
                        crate::theme::tk(0x9e, 0xce, 0x6a),
                        Stroke::NONE,
                    ));
                }
                let folded = self.is_folded(l);
                if folded || (gutter_hover && self.is_fold_start(l)) {
                    painter.text(
                        Pos2::new(g.max.x - cw * 0.9, y + lh / 2.0),
                        egui::Align2::CENTER_CENTER,
                        if folded { "▸" } else { "▾" },
                        FontId::proportional(12.0),
                        if folded { crate::theme::tk(0x9a, 0xa5, 0xce) } else { crate::theme::theme().gutter_active },
                    );
                }
            }
            for d in self.diags.iter().filter(|d| d.severity <= 2 && d.sl >= first && d.sl < last && !self.is_hidden(d.sl)) {
                let c = if d.severity == 1 { crate::theme::tk(0xf7, 0x76, 0x8e) } else { crate::theme::tk(0xe0, 0xaf, 0x68) };
                painter.circle_filled(Pos2::new(g.min.x + 2.1 * cw, rect.min.y + geo.y(d.sl) + lh / 2.0), 3.0, c);
            }

            // signature help (above the caret line so it never covers the completion list)
            if let Some(sig) = &self.signature {
                let at = xy(self, primary.head) - Vec2::new(0.0, 2.0);
                let mono = |c: Color32| TextFormat { font_id: FontId::monospace(13.0), color: c, ..Default::default() };
                let chars: Vec<char> = sig.label.chars().collect();
                let slice = |a: usize, b: usize| chars[a.min(chars.len())..b.min(chars.len())].iter().collect::<String>();
                let mut job = LayoutJob::default();
                match sig.active.and_then(|i| sig.params.get(i)).copied().filter(|r| r.1 > r.0) {
                    Some((a, b)) => {
                        job.append(&slice(0, a), 0.0, mono(crate::theme::theme().fg));
                        job.append(
                            &slice(a, b),
                            0.0,
                            TextFormat {
                                underline: Stroke::new(1.0, crate::theme::tk(0xff, 0x9e, 0x64)),
                                ..mono(crate::theme::tk(0xff, 0x9e, 0x64))
                            },
                        );
                        job.append(&slice(b, chars.len()), 0.0, mono(crate::theme::theme().fg));
                    }
                    None => job.append(&sig.label, 0.0, mono(crate::theme::theme().fg)),
                }
                egui::Area::new(egui::Id::unique("signature_popup"))
                    .order(egui::Order::Foreground)
                    .pivot(egui::Align2::LEFT_BOTTOM)
                    .fixed_pos(at)
                    .interactable(false)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_max_width(720.0);
                            if sig.total > 1 {
                                ui.label(egui::RichText::new(format!("{}/{}", sig.index + 1, sig.total)).weak().small());
                            }
                            ui.label(job);
                            if let Some(d) = &sig.param_doc {
                                ui.label(egui::RichText::new(d.lines().take(4).collect::<Vec<_>>().join("\n")).size(12.0));
                            }
                            if let Some(d) = &sig.doc {
                                ui.separator();
                                ui.label(egui::RichText::new(d.lines().take(6).collect::<Vec<_>>().join("\n")).weak().size(12.0));
                            }
                        });
                    });
            }

            // completion popup
            if self.completion.is_some() {
                self.refilter_completion();
            }
            let mut accept = None;
            if let Some(c) = &self.completion {
                let at = xy(self, primary.head) + Vec2::new(0.0, lh);
                egui::Area::new(egui::Id::unique("completion_popup"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(at)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_min_width(320.0);
                            egui::ScrollArea::vertical().max_height(lh * 12.0).show(ui, |ui| {
                                for (row, &i) in c.shown.iter().enumerate() {
                                    let it = &c.items[i];
                                    let (kc, kcol) = kind_badge(it.kind);
                                    let r = ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(kc).monospace().color(kcol));
                                        let clicked = ui
                                            .selectable_label(row == c.selected, egui::RichText::new(&it.label).monospace())
                                            .clicked();
                                        if let Some(d) = &it.detail {
                                            ui.label(egui::RichText::new(d).weak().small());
                                        }
                                        clicked
                                    });
                                    if row == c.selected {
                                        ui.scroll_to_rect(r.response.rect, None);
                                    }
                                    if r.inner {
                                        accept = Some(row);
                                    }
                                }
                            });
                        });
                    });
            }
            if let Some(row) = accept {
                self.accept_completion(Some(row));
            }

            // hover / diagnostic tooltip
            if let Some((pos, msgs)) = tip {
                egui::Area::new(egui::Id::unique("hover_tip"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pos)
                    .interactable(false)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_max_width(640.0);
                            for (i, m) in msgs.iter().enumerate() {
                                if i > 0 {
                                    ui.separator();
                                }
                                let text: String = m.lines().take(30).collect::<Vec<_>>().join("\n");
                                ui.label(egui::RichText::new(text).monospace().size(13.0));
                            }
                        });
                    });
            }
        });
    }

    fn context_menu(&mut self, ui: &mut Ui) {
        use crate::keymap::label;
        use crate::palette::Cmd;
        ui.set_min_width(230.0);
        let item = |ui: &mut Ui, text: &str, keys: String, enabled: bool| ui.add_enabled(enabled, egui::Button::new(text).shortcut_text(keys)).clicked();
        let mut pick = None;
        let lsp = self.lsp_on;
        for (cmd, text) in [
            (Cmd::GotoDefinition, "Go to Definition"),
            (Cmd::GoToTypeDefinition, "Go to Type Definition"),
            (Cmd::GoToImplementation, "Go to Implementations"),
            (Cmd::FindReferences, "Find All References"),
        ] {
            if item(ui, text, label(cmd), lsp) {
                pick = Some(cmd);
            }
        }
        ui.separator();
        for (cmd, text) in [(Cmd::Rename, "Rename Symbol"), (Cmd::QuickFix, "Quick Fix…"), (Cmd::Refactor, "Refactor…")] {
            if item(ui, text, label(cmd), lsp) {
                pick = Some(cmd);
            }
        }
        if item(ui, "Format Document", label(Cmd::FormatDocument), lsp) {
            pick = Some(Cmd::FormatDocument);
        }
        ui.separator();
        if item(ui, "Cut", "Ctrl+X".into(), true) {
            // like VS Code: with no selection, cut / copy take the whole line
            let t = self.cut();
            ui.ctx().copy_text(t);
        }
        if item(ui, "Copy", "Ctrl+C".into(), true) {
            ui.ctx().copy_text(self.selected_text());
        }
        if item(ui, "Paste", "Ctrl+V".into(), true) {
            // the window reads the clipboard and delivers it as a paste event next frame
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
        ui.separator();
        if item(ui, "Select All", "Ctrl+A".into(), true) {
            self.select_all();
        }
        if item(ui, "Toggle Line Comment", "Ctrl+/".into(), true) {
            self.toggle_comment();
        }
        ui.separator();
        if item(ui, "Toggle Breakpoint", label(Cmd::ToggleBreakpoint), true) {
            pick = Some(Cmd::ToggleBreakpoint);
        }
        let line = self.line_of(self.sels.last().map_or(0, |s| s.head));
        if self.runnable_at(line).is_some() {
            if item(ui, "Run", label(Cmd::RunAtCursor), true) {
                pick = Some(Cmd::RunAtCursor);
            }
            if item(ui, "Debug", label(Cmd::DebugAtCursor), true) {
                pick = Some(Cmd::DebugAtCursor);
            }
        }
        if crate::markdown::is_markdown(&self.ext) {
            ui.separator();
            if item(ui, "Toggle Preview", label(Cmd::MarkdownPreview), true) {
                pick = Some(Cmd::MarkdownPreview);
            }
        }
        ui.separator();
        if item(ui, "Command Palette…", label(Cmd::CommandPalette), true) {
            pick = Some(Cmd::CommandPalette);
        }
        if pick.is_some() {
            self.menu_cmd = pick;
        }
    }

    fn handle_keys(&mut self, ui: &mut Ui) {
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            match ev {
                Event::Text(t) => {
                    if !t.chars().all(|c| c.is_control()) {
                        self.type_text(&t);
                        self.after_typing(&t);
                    }
                }
                Event::Paste(t) => self.paste(&t),
                Event::Copy => ui.ctx().copy_text(self.selected_text()),
                Event::Cut => {
                    let t = self.cut();
                    ui.ctx().copy_text(t);
                }
                Event::Key { key, pressed: true, modifiers: m, .. } => {
                    let (cmd, sh, alt) = (m.command, m.shift, m.alt);
                    if self.completion.as_ref().is_some_and(|c| !c.shown.is_empty()) && !cmd && !alt {
                        match key {
                            Key::ArrowUp => { self.completion_move(-1); continue; }
                            Key::ArrowDown => { self.completion_move(1); continue; }
                            Key::Enter | Key::Tab => { self.accept_completion(None); continue; }
                            Key::Escape => { self.completion = None; continue; }
                            _ => {}
                        }
                    }
                    match key {
                        Key::ArrowLeft => self.move_h(-1, cmd, sh),
                        Key::ArrowRight => self.move_h(1, cmd, sh),
                        Key::ArrowUp if cmd && alt => self.add_cursor_vertical(-1),
                        Key::ArrowDown if cmd && alt => self.add_cursor_vertical(1),
                        Key::ArrowUp if alt && sh => self.duplicate_lines(false),
                        Key::ArrowDown if alt && sh => self.duplicate_lines(true),
                        Key::ArrowUp if alt => self.move_lines(-1),
                        Key::ArrowDown if alt => self.move_lines(1),
                        Key::ArrowUp => self.move_v(-1, sh),
                        Key::ArrowDown => self.move_v(1, sh),
                        Key::PageUp => self.move_v(-30, sh),
                        Key::PageDown => self.move_v(30, sh),
                        Key::Home if cmd => self.move_doc(false, sh),
                        Key::End if cmd => self.move_doc(true, sh),
                        Key::Home => self.move_home(sh),
                        Key::End => self.move_end(sh),
                        Key::Enter if cmd => self.insert_line(!sh),
                        Key::Enter => {
                            self.newline();
                            if self.signature.is_some() {
                                self.request_signature(3, None);
                            }
                        }
                        Key::Backspace => {
                            self.backspace(cmd);
                            self.after_delete();
                        }
                        Key::Delete => self.delete(cmd),
                        Key::Space if cmd && !sh => self.request_completion(None),
                        Key::Tab => self.tab(sh),
                        Key::Escape if self.signature.is_some() => self.signature = None,
                        Key::Escape if self.snippet.is_some() => self.snippet = None,
                        Key::Escape if self.find.open => self.close_find(),
                        Key::Escape => self.escape(),
                        Key::Space if cmd && sh => self.request_signature(1, None),
                        Key::A if cmd => self.select_all(),
                        Key::Z if cmd && sh => self.redo(),
                        Key::Z if cmd => self.undo(),
                        Key::Y if cmd => self.redo(),
                        Key::D if cmd && sh => self.duplicate_lines(true),
                        Key::L if cmd => self.select_line_expand(),
                        Key::D if cmd => self.select_next_occurrence(),
                        Key::K if cmd && sh => self.delete_lines(),
                        Key::OpenBracket if cmd && sh => self.fold_at_caret(),
                        Key::CloseBracket if cmd && sh => self.unfold_at_caret(),
                        Key::Slash if cmd => self.toggle_comment(),
                        Key::CloseBracket if cmd => self.indent_lines(),
                        Key::OpenBracket if cmd => self.outdent_lines(),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

impl Editor {
    fn find_refresh_if_open(&mut self) {
        if self.find.open {
            self.find_refresh();
        }
    }

    fn after_typing(&mut self, t: &str) {
        if !self.lsp_on {
            return;
        }
        match t.chars().last() {
            Some('(') | Some(',') => self.request_signature(2, t.chars().last()),
            Some(')') => self.signature = None,
            Some(_) if self.signature.is_some() => self.request_signature(3, None),
            _ => {}
        }
        match t.chars().last() {
            Some(c) if super::is_word(c) || c == '.' => self.request_completion(Some(c)),
            Some(':') if self.rope.slice(..self.sels.last().unwrap().head).to_string().ends_with("::") => {
                self.request_completion(Some(':'))
            }
            _ => self.completion = None,
        }
    }
    fn after_delete(&mut self) {
        if self.signature.is_some() {
            self.request_signature(3, None);
        }
        if self.completion.is_some() {
            let (_, prefix) = self.word_prefix();
            let h = self.sels.last().unwrap().head;
            if prefix.is_empty() && self.before(h) != Some('.') {
                self.completion = None;
            } else {
                self.request_completion(None);
            }
        }
    }
}

fn kind_badge(kind: u8) -> (&'static str, Color32) {
    let c = |r, g, b| crate::theme::tk(r, g, b);
    match kind {
        2 | 3 | 4 => ("ƒ", c(0x7a, 0xa2, 0xf7)),
        5 | 10 => ("p", c(0x73, 0xda, 0xca)),
        6 => ("v", c(0xc0, 0xca, 0xf5)),
        7 | 22 => ("S", c(0x2a, 0xc3, 0xde)),
        8 => ("T", c(0x2a, 0xc3, 0xde)),
        9 => ("m", c(0x7d, 0xcf, 0xff)),
        13 | 20 => ("E", c(0xff, 0x9e, 0x64)),
        14 => ("k", c(0xbb, 0x9a, 0xf7)),
        15 => ("✂", c(0x9e, 0xce, 0x6a)),
        21 => ("c", c(0xff, 0x9e, 0x64)),
        _ => ("·", c(0x9a, 0xa5, 0xce)),
    }
}
