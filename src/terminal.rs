//! Embedded terminal: alacritty_terminal (emulation + pty) rendered with egui.
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode, point_to_viewport, viewport_to_point};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use egui::{Color32, FontId, Key, Modifiers, Pos2, Rect, Sense, Vec2};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct Proxy {
    ctx: egui::Context,
    sender: Arc<Mutex<Option<EventLoopSender>>>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(s) = event {
            if let Some(tx) = self.sender.lock().unwrap().as_ref() {
                let _ = tx.send(Msg::Input(s.into_bytes().into()));
            }
        }
        self.ctx.request_repaint();
    }
}

struct Size {
    cols: usize,
    lines: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Terminal {
    term: Arc<FairMutex<Term<Proxy>>>,
    sender: EventLoopSender,
    cols: usize,
    lines: usize,
    /// Whether the terminal had keyboard focus during the last frame.
    pub focused: bool,
    /// Sub-line scroll distance carried between frames (smooth scrolling sends a few px at a time).
    scroll_acc: f32,
    /// A command picked from the right-click menu that the app should run (new / kill terminal).
    pub menu_action: Option<crate::palette::Cmd>,
}

impl Terminal {
    pub fn new(ctx: &egui::Context, cwd: &Path) -> anyhow::Result<Self> {
        let (cols, lines) = (100, 20);
        let shared = Arc::new(Mutex::new(None));
        let proxy = Proxy { ctx: ctx.clone(), sender: shared.clone() };
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &Size { cols, lines },
            proxy.clone(),
        )));
        let opts = tty::Options {
            working_directory: Some(cwd.to_path_buf()),
            env: [("TERM".to_string(), "xterm-256color".to_string())].into(),
            ..Default::default()
        };
        let ws = WindowSize { num_lines: lines as u16, num_cols: cols as u16, cell_width: 8, cell_height: 16 };
        let pty = tty::new(&opts, ws, 0)?;
        let el = EventLoop::new(term.clone(), proxy, pty, false, false)?;
        let sender = el.channel();
        *shared.lock().unwrap() = Some(sender.clone());
        el.spawn();
        Ok(Self { term, sender, cols, lines, focused: false, scroll_acc: 0.0, menu_action: None })
    }

    pub fn write(&self, s: &str) {
        let _ = self.sender.send(Msg::Input(s.to_owned().into_bytes().into()));
    }

    fn resize(&mut self, cols: usize, lines: usize, cw: f32, ch: f32) {
        if cols == self.cols && lines == self.lines || cols < 2 || lines < 1 {
            return;
        }
        self.cols = cols;
        self.lines = lines;
        self.term.lock().resize(Size { cols, lines });
        let _ = self.sender.send(Msg::Resize(WindowSize {
            num_lines: lines as u16,
            num_cols: cols as u16,
            cell_width: cw as u16,
            cell_height: ch as u16,
        }));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, focus_wanted: &mut bool) {
        let font = FontId::monospace(crate::theme::theme().font);
        let (cw, ch) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let size = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        if resp.clicked() {
            *focus_wanted = true;
        }
        let id = resp.id;
        if *focus_wanted {
            ui.memory_mut(|m| m.request_focus(id));
            *focus_wanted = false;
        }
        self.resize((rect.width() / cw) as usize, (rect.height() / ch) as usize, cw, ch);

        let focused = ui.memory(|m| m.has_focus(id));
        self.focused = focused;
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                )
            });
            self.handle_input(ui);
        }
        if resp.hovered() {
            self.handle_scroll(ui, ch);
        }
        self.handle_mouse(ui, &resp, rect, cw, ch);
        if resp.secondary_clicked() {
            ui.memory_mut(|m| m.request_focus(id));
        }
        resp.context_menu(|ui| self.context_menu(ui));

        let painter = ui.painter_at(rect);
        let tb = crate::theme::theme().term_bg;
        painter.rect_filled(rect, 0.0, tb);
        let term = self.term.lock();
        let content = term.renderable_content();
        let colors = content.colors;
        let resolve = |c: Color, fg: bool| -> Color32 {
            let rgb = match c {
                Color::Spec(rgb) => rgb,
                Color::Named(n) => colors[n].unwrap_or_else(|| named(n)),
                Color::Indexed(i) => colors[i as usize].unwrap_or_else(|| indexed(i)),
            };
            let _ = fg;
            Color32::from_rgb(rgb.r, rgb.g, rgb.b)
        };
        let sel_bg = crate::theme::theme().sel;
        for cell in content.display_iter {
            // grid lines are negative in scrollback; place cells by their row on screen
            let Some(vp) = point_to_viewport(content.display_offset, cell.point) else { continue };
            let pos = rect.min + Vec2::new(vp.column.0 as f32 * cw, vp.line as f32 * ch);
            let mut fg = resolve(cell.fg, true);
            let mut bg = resolve(cell.bg, false);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if content.selection.is_some_and(|r| r.contains(cell.point)) {
                bg = sel_bg;
            }
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let w = if cell.flags.contains(Flags::WIDE_CHAR) { 2.0 * cw } else { cw };
            if bg == sel_bg || bg != tb && !matches!(cell.bg, Color::Named(NamedColor::Background)) {
                painter.rect_filled(Rect::from_min_size(pos, Vec2::new(w, ch)), 0.0, bg);
            }
            if cell.c != ' ' && !cell.flags.contains(Flags::HIDDEN) {
                painter.text(pos, egui::Align2::LEFT_TOP, cell.c, font.clone(), fg);
            }
        }
        if content.display_offset == 0 {
            let p = content.cursor.point;
            let pos: Pos2 = rect.min + Vec2::new(p.column.0 as f32 * cw, p.line.0 as f32 * ch);
            let r = Rect::from_min_size(pos, Vec2::new(cw, ch));
            if focused {
                painter.rect_filled(r, 0.0, Color32::from_white_alpha(140));
            } else {
                painter.rect_stroke(r, 0.0, egui::Stroke::new(1.0, Color32::GRAY), egui::StrokeKind::Inside);
            }
        }
    }

    /// Mouse wheel: scroll the history, or send arrow keys to full-screen apps (less, vim).
    fn handle_scroll(&mut self, ui: &egui::Ui, ch: f32) {
        self.scroll_acc += ui.input(|i| i.smooth_scroll_delta.y);
        let n = (self.scroll_acc / ch).trunc() as i32;
        if n == 0 {
            return;
        }
        self.scroll_acc -= n as f32 * ch;
        let mut term = self.term.lock();
        let mode = *term.mode();
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let key = if mode.contains(TermMode::APP_CURSOR) {
                if n > 0 { "\x1bOA" } else { "\x1bOB" }
            } else if n > 0 {
                "\x1b[A"
            } else {
                "\x1b[B"
            };
            drop(term);
            self.write(&key.repeat(n.unsigned_abs() as usize));
        } else {
            term.scroll_display(Scroll::Delta(n));
        }
    }

    /// Mouse selection: drag selects, double-click a word, triple-click a line.
    fn handle_mouse(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: Rect, cw: f32, ch: f32) {
        let Some(p) = ui.input(|i| i.pointer.interact_pos()) else { return };
        let mut term = self.term.lock();
        let offset = term.grid().display_offset();
        let (cols, lines) = (term.columns(), term.screen_lines());
        // pointer -> grid point (+ which half of the cell, so selections end where the mouse is)
        let x = ((p.x - rect.min.x) / cw).max(0.0);
        let row = (((p.y - rect.min.y) / ch).max(0.0) as usize).min(lines.saturating_sub(1));
        let col = (x as usize).min(cols.saturating_sub(1));
        let side = if x as usize >= cols || x.fract() >= 0.5 { Side::Right } else { Side::Left };
        let point = viewport_to_point(offset, Point::new(row, Column(col)));

        let pressed = resp.hovered() && ui.input(|i| i.pointer.primary_pressed());
        if resp.triple_clicked() {
            term.selection = Some(Selection::new(SelectionType::Lines, point, side));
        } else if resp.double_clicked() {
            term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
        } else if pressed {
            term.selection = Some(Selection::new(SelectionType::Simple, point, side));
        } else if resp.dragged_by(egui::PointerButton::Primary) {
            // dragging past the top/bottom edge scrolls the history
            if p.y < rect.min.y {
                term.scroll_display(Scroll::Delta(1));
            } else if p.y > rect.max.y {
                term.scroll_display(Scroll::Delta(-1));
            }
            let offset = term.grid().display_offset();
            let point = viewport_to_point(offset, Point::new(row, Column(col)));
            if let Some(sel) = &mut term.selection {
                sel.update(point, side);
            }
            ui.ctx().request_repaint();
        }
    }

    fn context_menu(&mut self, ui: &mut egui::Ui) {
        let has_sel = self.term.lock().selection.as_ref().is_some_and(|s| !s.is_empty());
        if ui.add_enabled(has_sel, egui::Button::new("Copy").shortcut_text("Ctrl+Shift+C")).clicked() {
            self.copy_selection(ui);
            ui.close();
        }
        if ui.add(egui::Button::new("Paste").shortcut_text("Ctrl+Shift+V")).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            ui.close();
        }
        if ui.button("Select All").clicked() {
            let mut term = self.term.lock();
            let (top, bottom) = (term.topmost_line(), term.bottommost_line());
            let last = term.last_column();
            let mut sel = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
            sel.update(Point::new(bottom, last), Side::Right);
            term.selection = Some(sel);
            ui.close();
        }
        ui.separator();
        if ui.button("Clear").on_hover_text("Clear the screen and scrollback").clicked() {
            self.term.lock().grid_mut().clear_history();
            self.before_typing();
            self.write("\x0c");
            ui.close();
        }
        ui.separator();
        if ui.add(egui::Button::new("New Terminal").shortcut_text(crate::keymap::label(crate::palette::Cmd::NewTerminal))).clicked() {
            self.menu_action = Some(crate::palette::Cmd::NewTerminal);
            ui.close();
        }
        if ui.button("Kill Terminal").clicked() {
            self.menu_action = Some(crate::palette::Cmd::CloseTerminal);
            ui.close();
        }
    }

    /// Copy the selection; `false` if nothing is selected.
    fn copy_selection(&self, ui: &egui::Ui) -> bool {
        let mut term = self.term.lock();
        match term.selection_to_string().filter(|s| !s.is_empty()) {
            Some(text) => {
                ui.ctx().copy_text(text);
                term.selection = None;
                true
            }
            None => false,
        }
    }

    /// Typing jumps back to the prompt and drops the selection, like other terminals.
    fn before_typing(&self) {
        let mut term = self.term.lock();
        term.selection = None;
        term.scroll_display(Scroll::Bottom);
    }

    fn handle_input(&self, ui: &egui::Ui) {
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::Text(t) => {
                    self.before_typing();
                    self.write(&t);
                }
                egui::Event::Paste(t) => {
                    self.before_typing();
                    self.write(&t);
                }
                // egui turns Ctrl+C / Ctrl+X into Copy / Cut: copy when there's a selection,
                // otherwise they're the usual control characters (Ctrl+C interrupts the program)
                egui::Event::Copy => {
                    if !self.copy_selection(ui) {
                        self.before_typing();
                        self.write("\x03");
                    }
                }
                egui::Event::Cut => {
                    self.before_typing();
                    self.write("\x18");
                }
                egui::Event::Key { key: Key::C, pressed: true, modifiers, .. } if modifiers.ctrl && modifiers.shift => {
                    self.copy_selection(ui);
                }
                egui::Event::Key { key: Key::V, pressed: true, modifiers, .. } if modifiers.ctrl && modifiers.shift => {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                }
                egui::Event::Key { key, pressed: true, modifiers, .. } => {
                    if let Some(s) = key_bytes(key, modifiers, app_cursor) {
                        self.before_typing();
                        self.write(&s);
                    }
                }
                _ => {}
            }
        }
    }
}

fn key_bytes(key: Key, m: Modifiers, app: bool) -> Option<String> {
    let csi = |c: char| if app { format!("\x1bO{c}") } else { format!("\x1b[{c}") };
    Some(match key {
        Key::Enter => "\r".into(),
        Key::Backspace => "\x7f".into(),
        Key::Tab => if m.shift { "\x1b[Z".into() } else { "\t".into() },
        Key::Escape => "\x1b".into(),
        Key::ArrowUp => csi('A'),
        Key::ArrowDown => csi('B'),
        Key::ArrowRight => csi('C'),
        Key::ArrowLeft => csi('D'),
        Key::Home => csi('H'),
        Key::End => csi('F'),
        Key::PageUp => "\x1b[5~".into(),
        Key::PageDown => "\x1b[6~".into(),
        Key::Delete => "\x1b[3~".into(),
        k if m.ctrl && !m.shift => {
            let name = k.name();
            let c = name.chars().next()?.to_ascii_lowercase();
            if name.len() == 1 && c.is_ascii_lowercase() {
                ((c as u8 - b'a' + 1) as char).to_string()
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

fn named(n: NamedColor) -> Rgb {
    let i = n as usize;
    match n {
        NamedColor::Foreground | NamedColor::BrightForeground => rgb_of(crate::theme::theme().term_fg),
        NamedColor::Background => rgb_of(crate::theme::theme().term_bg),
        _ if i < 16 => ansi(i),
        _ => rgb_of(crate::theme::theme().term_fg),
    }
}

fn rgb_of(c: Color32) -> Rgb {
    Rgb { r: c.r(), g: c.g(), b: c.b() }
}

fn ansi(i: usize) -> Rgb {
    if crate::theme::theme().kind == crate::theme::Kind::Nord { NORD_ANSI[i] } else { ANSI[i] }
}

const NORD_ANSI: [Rgb; 16] = [
    c(0x3b, 0x42, 0x52), c(0xbf, 0x61, 0x6a), c(0xa3, 0xbe, 0x8c), c(0xeb, 0xcb, 0x8b),
    c(0x81, 0xa1, 0xc1), c(0xb4, 0x8e, 0xad), c(0x88, 0xc0, 0xd0), c(0xe5, 0xe9, 0xf0),
    c(0x4c, 0x56, 0x6a), c(0xbf, 0x61, 0x6a), c(0xa3, 0xbe, 0x8c), c(0xeb, 0xcb, 0x8b),
    c(0x81, 0xa1, 0xc1), c(0xb4, 0x8e, 0xad), c(0x8f, 0xbc, 0xbb), c(0xec, 0xef, 0xf4),
];

const fn c(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}
const ANSI: [Rgb; 16] = [
    c(0x15, 0x16, 0x1e), c(0xf7, 0x76, 0x8e), c(0x9e, 0xce, 0x6a), c(0xe0, 0xaf, 0x68),
    c(0x7a, 0xa2, 0xf7), c(0xbb, 0x9a, 0xf7), c(0x7d, 0xcf, 0xff), c(0xa9, 0xb1, 0xd6),
    c(0x41, 0x48, 0x68), c(0xf7, 0x76, 0x8e), c(0x9e, 0xce, 0x6a), c(0xe0, 0xaf, 0x68),
    c(0x7a, 0xa2, 0xf7), c(0xbb, 0x9a, 0xf7), c(0x7d, 0xcf, 0xff), c(0xc0, 0xca, 0xf5),
];

fn indexed(i: u8) -> Rgb {
    match i {
        0..=15 => ansi(i as usize),
        16..=231 => {
            let i = i - 16;
            let l = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            c(l(i / 36), l((i / 6) % 6), l(i % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            c(v, v, v)
        }
    }
}
