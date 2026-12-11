mod cargo_build;
mod dap;
mod debug;
mod editor;
mod keymap;
mod lsp;
mod markdown;
mod palette;
mod prefs;
mod profile;
mod project;
mod search;
mod terminal;
mod testrun;
mod theme;

use editor::lsp::{Action, Diag, Event as EdEvent, FileOp};
use editor::Editor;
use egui::{Color32, Key, RichText};
use cargo_build::shell_quote;
use debug::{BuildSpec, Con, Debugger, Notice, Phase};
use editor::lsp::Runnable;
use palette::{Cmd, Outcome, Palette};
use profile::{ProfileRun, ProfileView, RunPhase};
use search::{ProjectSearch, build_regex};
use lsp::{Incoming, Lsp, path_to_uri, uri_to_path};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use terminal::Terminal;
use project::Git;
use theme::Settings;

enum Pend {
    Completion(PathBuf),
    Hover(PathBuf, usize),
    /// title, jump straight there when there is exactly one location
    Locations(String, bool),
    Signature(PathBuf),
    Semantic(PathBuf, u64),
    Hints(PathBuf, u64, usize, usize),
    Runnables(PathBuf, u64),
    DocHl(PathBuf, (u64, usize)),
    Format(PathBuf, u64),
    FormatDoc(PathBuf, u64),
    WorkspaceSymbols,
    DocSymbols(String),
    PrepareRename(PathBuf, usize, usize, String),
    Rename,
    CodeActions(&'static str),
    Resolve,
}

/// Which tab the bottom panel shows.
#[derive(PartialEq, Clone, Copy)]
enum Bottom {
    Terminal,
    Tests,
}

#[derive(PartialEq, Clone, Copy)]
enum Side {
    Explorer,
    Search,
}

#[derive(Default)]
struct SearchUi {
    query: String,
    case: bool,
    word: bool,
    regex: bool,
    replace: String,
    show_replace: bool,
    focus: bool,
    changed_at: Option<Instant>,
    search: Option<ProjectSearch>,
    error: Option<String>,
}

enum RScope {
    All,
    File(PathBuf),
    Hit(PathBuf, usize, usize, usize),
}

struct RefItem {
    path: PathBuf,
    line: usize,
    col: usize,
    preview: String,
}

struct Refs {
    title: String,
    items: Vec<RefItem>,
}

struct RenameBox {
    line: usize,
    col: usize,
    text: String,
    orig: String,
    focus: bool,
}

struct ActionsPopup {
    title: &'static str,
    items: Vec<Action>,
    selected: usize,
}

/// Expandable variable tree for one `variablesReference`.
fn var_tree(ui: &mut egui::Ui, dbg: &mut Debugger, vref: i64) {
    let Some(vars) = dbg.vars.get(&vref).cloned() else {
        ui.label(RichText::new("…").weak());
        return;
    };
    for v in vars {
        let value: String = v.value.chars().take(160).collect();
        let mut job = egui::text::LayoutJob::default();
        let mono = |c: Color32| egui::TextFormat { font_id: egui::FontId::monospace(12.0), color: c, ..Default::default() };
        job.append(&v.name, 0.0, mono(crate::theme::tk(0xe0, 0xaf, 0x68)));
        job.append(" = ", 0.0, mono(Color32::GRAY));
        job.append(&value, 0.0, mono(crate::theme::tk(0xc0, 0xca, 0xf5)));
        if let Some(t) = &v.ty {
            let t: String = if t.chars().count() > 36 { t.chars().take(35).chain(['…']).collect() } else { t.clone() };
            job.append(&format!("  {t}"), 0.0, mono(crate::theme::tk(0x56, 0x5f, 0x89)));
        }
        if v.vref > 0 {
            let id = egui::Id::unique(("dbgvar", vref, &v.name));
            let st = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
            st.show_header(ui, |ui| {
                ui.label(job);
            })
            .body(|ui| {
                dbg.expand(v.vref);
                var_tree(ui, dbg, v.vref);
            });
        } else {
            ui.label(job);
        }
    }
}

/// Consume one exact key chord (egui's own matching ignores extra Shift/Alt).
fn chord(ctx: &egui::Context, ctrl: bool, shift: bool, alt: bool, k: Key) -> bool {
    ctx.input_mut(|i| {
        let pos = i.events.iter().position(|e| {
            matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                if *key == k && modifiers.command == ctrl && modifiers.shift == shift && modifiers.alt == alt)
        });
        if let Some(p) = pos {
            i.events.remove(p);
            true
        } else {
            false
        }
    })
}

/// Dev hook for README screenshots. Nothing is saved (session, settings, recent folders) in this mode.
///
/// * `RUSTED_SCREENSHOT=out.png`   capture the window after `RUSTED_SHOT_AFTER` seconds (default 12), save, quit
/// * `RUSTED_SIZE=1600x1000`       window size
/// * `RUSTED_THEME=light|nord|tokyo`
/// * `RUSTED_LINE=40`              caret on that line (1-based)
/// * `RUSTED_PANEL=420`            height of the terminal / tests panel
/// * `RUSTED_PREVIEW=1`            Markdown preview on the active file
/// * `RUSTED_SETTINGS=general|keys|deps|about`
/// * `RUSTED_COMPLETE=line:col`    (1-based) put the caret there and ask for completions once rust-analyzer is up
struct Shot {
    path: PathBuf,
    after: Duration,
    requested: bool,
    complete: Option<(usize, usize, bool)>,
}

impl Shot {
    fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("RUSTED_SCREENSHOT")?);
        let after = std::env::var("RUSTED_SHOT_AFTER").ok().and_then(|v| v.parse().ok()).unwrap_or(12.0);
        let complete = std::env::var("RUSTED_COMPLETE").ok().and_then(|v| {
            let (l, c) = v.split_once(':')?;
            Some((l.parse::<usize>().ok()?.saturating_sub(1), c.parse::<usize>().ok()?.saturating_sub(1), false))
        });
        Some(Self { path, after: Duration::from_secs_f64(after), requested: false, complete })
    }
}

#[derive(Clone, Copy)]
enum TabAct {
    Close,
    CloseOthers,
    CloseRight,
    CloseSaved,
    CloseAll,
    CopyPath,
    CopyRelPath,
    OpenContaining,
    Preview,
}

enum ExOp {
    New { dir: PathBuf, folder: bool },
    Rename(PathBuf),
    Delete(PathBuf),
}

struct ExDialog {
    op: ExOp,
    text: String,
    focus: bool,
    error: Option<String>,
}

/// Rounded panel card; `l`/`r` are the outer margins on the left and right.
fn card(_l: i8, _r: i8) -> egui::Frame {
    let t = theme::theme();
    egui::Frame::new()
        .fill(t.panel)
        .stroke(egui::Stroke::new(1.0, t.border))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6))
}

/// Borderless strip on the window background (toolbar, status bar).
fn bar(v: i8) -> egui::Frame {
    egui::Frame::new().fill(theme::theme().chrome).inner_margin(egui::Margin::symmetric(12, v))
}

/// A title-bar window button (minimize / maximize / close), VS Code style.
fn win_button(ui: &mut egui::Ui, icon: &str, close: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(38.0, 26.0), egui::Sense::click());
    let th = theme::theme();
    let hovered = resp.hovered();
    if hovered {
        let fill = if close { egui::Color32::from_rgb(0xe8, 0x11, 0x23) } else { th.hover };
        ui.painter().rect_filled(rect, 4.0, fill);
    }
    let fg = if close && hovered { egui::Color32::WHITE } else { th.fg };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(14.0), fg);
    resp
}

/// Without the desktop's window frame, rusted provides the resize borders itself.
fn window_resize_edges(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as D;
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)) {
        return;
    }
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let r = ctx.viewport_rect();
    const EDGE: f32 = 5.0;
    const CORNER: f32 = 14.0;
    let (l, rt, t, b) = (p.x - r.min.x, r.max.x - p.x, p.y - r.min.y, r.max.y - p.y);
    let near = |d: f32, w: f32| d <= w;
    let dir = match () {
        _ if near(t, CORNER) && near(l, CORNER) && (near(t, EDGE) || near(l, EDGE)) => D::NorthWest,
        _ if near(t, CORNER) && near(rt, CORNER) && (near(t, EDGE) || near(rt, EDGE)) => D::NorthEast,
        _ if near(b, CORNER) && near(l, CORNER) && (near(b, EDGE) || near(l, EDGE)) => D::SouthWest,
        _ if near(b, CORNER) && near(rt, CORNER) && (near(b, EDGE) || near(rt, EDGE)) => D::SouthEast,
        _ if near(t, EDGE) => D::North,
        _ if near(b, EDGE) => D::South,
        _ if near(l, EDGE) => D::West,
        _ if near(rt, EDGE) => D::East,
        _ => return,
    };
    ctx.set_cursor_icon(match dir {
        D::North => egui::CursorIcon::ResizeNorth,
        D::South => egui::CursorIcon::ResizeSouth,
        D::East => egui::CursorIcon::ResizeEast,
        D::West => egui::CursorIcon::ResizeWest,
        D::NorthEast => egui::CursorIcon::ResizeNorthEast,
        D::NorthWest => egui::CursorIcon::ResizeNorthWest,
        D::SouthEast => egui::CursorIcon::ResizeSouthEast,
        D::SouthWest => egui::CursorIcon::ResizeSouthWest,
    });
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

/// Small rounded read-only label (branch, counts).
fn rail_button(ui: &mut egui::Ui, icon: &str, tip: &str, selected: bool) -> egui::Response {
    let t = theme::theme();
    let fill = if selected { t.accent.gamma_multiply(0.22) } else { egui::Color32::TRANSPARENT };
    let color = if selected { t.accent } else { t.weak };
    ui.add(egui::Button::new(RichText::new(icon).size(19.0).color(color)).fill(fill).min_size(egui::vec2(38.0, 38.0)))
        .on_hover_text(tip)
}

struct Buffer {
    path: PathBuf,
    editor: Editor,
    /// The file's (mtime, size) when we last read or wrote it, to notice outside changes.
    disk: Option<DiskStamp>,
    /// Changed on disk while the buffer had unsaved edits: ask before doing anything.
    conflict: bool,
    /// Markdown preview shown beside the editor.
    md: Option<markdown::Preview>,
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

type DiskStamp = (std::time::SystemTime, u64);

fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

impl Buffer {
    fn title(&self) -> String {
        let n = self.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if self.editor.is_dirty() { format!("● {n}") } else { n }
    }
}

struct App {
    /// The open folder; the home directory while none is open (see `folder`).
    root: PathBuf,
    /// A folder is open. Without one, rusted shows the welcome / Open Folder state, like VS Code.
    folder: bool,
    /// A folder picked from a Recent list, opened at the end of the frame.
    pending_folder: Option<PathBuf>,
    buffers: Vec<Buffer>,
    active: usize,
    terms: Vec<Terminal>,
    term_active: usize,
    git: Git,
    ex: Option<ExDialog>,
    settings: Settings,
    show_settings: bool,
    keymap: keymap::Keymap,
    prefs: prefs::Prefs,
    /// editor / markdown preview split (fraction of the width given to the editor)
    md_split: f32,
    session_saved: Instant,
    last_title: String,
    show_term: bool,
    bottom: Bottom,
    tests: testrun::TestRun,
    focus_term: bool,
    focus_editor: bool,
    status: String,
    ctx: egui::Context,
    lsp: Option<Lsp>,
    pend: HashMap<i64, Pend>,
    comp_latest: HashMap<PathBuf, i64>,
    sig_latest: HashMap<PathBuf, i64>,
    diags: HashMap<PathBuf, Vec<Diag>>,
    progress: HashMap<String, String>,
    saving: HashMap<PathBuf, Instant>,
    show_problems: bool,
    palette: Palette,
    show_sidebar: bool,
    side: Side,
    sq: SearchUi,
    rename: Option<RenameBox>,
    actions: Option<ActionsPopup>,
    sym_latest: i64,
    refs: Option<Refs>,
    inlay_hints: bool,
    dbg: Debugger,
    run_menu: Option<(usize, egui::Pos2, Instant)>,
    show_debug: bool,
    prof: ProfileRun,
    prof_view: ProfileView,
    show_profile: bool,
    watch_input: String,
    console_input: String,
    /// dev hook: RUSTED_FOLDALL=1 folds everything after the first frame
    auto_fold: bool,
    /// dev hook: RUSTED_DEBUG=runnableLine:breakpointLine debugs the runnable there once available
    auto_debug: Option<(usize, usize)>,
    /// dev hook: RUSTED_PROFILE=runnableLine profiles the runnable there once available
    auto_profile: Option<usize>,
    started: Instant,
    /// dev hook for README screenshots, see `Shot`
    shot: Option<Shot>,
    disk_checked: Instant,
    auto_rename: Option<(usize, usize, String)>,
    /// dev hook state: (line, start col, end col, title substring, requested)
    auto_action: Option<(usize, usize, usize, String, bool)>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx); // PNG / JPEG / GIF / SVG, local or https, for the Markdown preview
        let settings = Settings::load();
        theme::set_theme(settings.theme());
        cc.egui_ctx.set_visuals(settings.theme().visuals());
        cc.egui_ctx.global_style_mut(|st| {
            st.spacing.item_spacing = egui::vec2(8.0, 5.0);
            st.spacing.button_padding = egui::vec2(8.0, 3.0);
            st.spacing.menu_margin = egui::Margin::same(6);
            for w in [&mut st.visuals.widgets.inactive, &mut st.visuals.widgets.hovered, &mut st.visuals.widgets.active] {
                w.corner_radius = egui::CornerRadius::same(5);
            }
        });
        let args: Vec<String> = std::env::args().skip(1).collect();
        let cwd = std::env::current_dir().unwrap_or_else(|_| home_dir());
        let launch = project::parse_launch(&args, &cwd);
        let folder = launch.folder.is_some();
        let root = launch.folder.clone().unwrap_or_else(home_dir);
        let mut app = Self {
            folder,
            pending_folder: None,
            root: root.clone(),
            buffers: vec![],
            active: 0,
            terms: vec![],
            term_active: 0,
            git: Git::new(),
            ex: None,
            show_settings: false,
            keymap: {
                let k = keymap::Keymap::load();
                k.publish();
                k
            },
            prefs: prefs::Prefs::new(),
            md_split: 0.5,
            session_saved: Instant::now(),
            last_title: String::new(),
            inlay_hints: settings.inlay_hints,
            settings,
            show_term: true,
            bottom: Bottom::Terminal,
            tests: testrun::TestRun::new(&cc.egui_ctx),
            focus_term: false,
            focus_editor: false,
            status: String::new(),
            ctx: cc.egui_ctx.clone(),
            lsp: None,
            pend: HashMap::new(),
            comp_latest: HashMap::new(),
            sig_latest: HashMap::new(),
            diags: HashMap::new(),
            progress: HashMap::new(),
            saving: HashMap::new(),
            show_problems: false,
            palette: Palette::new(&root),
            show_sidebar: true,
            side: Side::Explorer,
            sq: SearchUi::default(),
            rename: None,
            actions: None,
            sym_latest: -1,
            refs: None,
            dbg: Debugger::new(&cc.egui_ctx),
            run_menu: None,
            show_debug: true,
            prof: ProfileRun::new(&cc.egui_ctx),
            prof_view: ProfileView::default(),
            show_profile: true,
            watch_input: String::new(),
            console_input: String::new(),
            auto_fold: std::env::var_os("RUSTED_FOLDALL").is_some(),
            auto_profile: std::env::var("RUSTED_PROFILE").ok().and_then(|v| v.parse().ok()),
            auto_debug: std::env::var("RUSTED_DEBUG").ok().and_then(|v| {
                let (a, b) = v.split_once(':')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            }),
            started: Instant::now(),
            shot: Shot::from_env(),
            disk_checked: Instant::now(),
            // dev hook: RUSTED_RENAME=line:col:newName renames the symbol there once rust-analyzer is up
            // dev hook: RUSTED_REFACTOR=line:startcol:endcol:Title selects that range and applies the matching refactor
            auto_action: std::env::var("RUSTED_REFACTOR").ok().and_then(|v| {
                let mut it = v.splitn(4, ':');
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.to_string(), false))
            }),
            auto_rename: std::env::var("RUSTED_RENAME").ok().and_then(|v| {
                let mut it = v.splitn(3, ':');
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.to_string()))
            }),
        };
        app.palette.scan_enabled = app.folder;
        app.restart_terminal(&cc.egui_ctx);
        app.start_lsp();
        if app.folder {
            let root = app.root.clone();
            app.tests.scan(&root);
            if app.shot.is_none() {
                project::add_recent_folder(&root);
            }
        }
        // dev hook: RUSTED_TESTS=1 opens the Tests tab and runs every test
        if std::env::var_os("RUSTED_TESTS").is_some() {
            app.bottom = Bottom::Tests;
            let root = app.root.clone();
            app.tests.run_all(&root);
        }
        if launch.files.is_empty() {
            app.restore_session();
        }
        for f in &launch.files {
            app.open(f);
        }
        if !app.folder && !launch.files.is_empty() {
            app.restart_lsp(); // single files: rust-analyzer on the crate around them
        }
        // dev hooks for screenshots/testing: RUSTED_PALETTE="t:query" | ">cmd", RUSTED_FIND=query
        if let Ok(v) = std::env::var("RUSTED_PALETTE") {
            let (anything, text) = v.strip_prefix("t:").map_or((false, v.as_str()), |t| (true, t));
            app.palette.show(&cc.egui_ctx, text, anything);
        }
        if app.shot.is_some() {
            if let Ok(t) = std::env::var("RUSTED_THEME") {
                let mut th = theme::Theme::of(theme::Kind::parse(&t));
                th.font = app.settings.font;
                theme::set_theme(th);
                cc.egui_ctx.set_visuals(th.visuals());
            }
            // RUSTED_LINE=n (1-based): caret on that line of the active file
            if let Some(l) = std::env::var("RUSTED_LINE").ok().and_then(|v| v.parse::<usize>().ok()) {
                if let Some(e) = app.ed() {
                    e.goto(l.saturating_sub(1), 0);
                }
            }
            if std::env::var_os("RUSTED_PREVIEW").is_some() {
                if let Some(b) = app.buffers.get_mut(app.active) {
                    b.md = Some(markdown::Preview::default());
                }
            }
            if let Ok(t) = std::env::var("RUSTED_SETTINGS") {
                app.show_settings = true;
                app.prefs.tab = match t.as_str() {
                    "keys" => prefs::Tab::Keys,
                    "deps" => prefs::Tab::Deps,
                    "about" => prefs::Tab::About,
                    _ => prefs::Tab::General,
                };
            }
        }
        if let Ok(q) = std::env::var("RUSTED_FIND") {
            if let Some(e) = app.ed() {
                e.open_find(std::env::var("RUSTED_REPLACE").is_ok());
                e.find.query = q;
                e.find_refresh();
                e.find_step_from_start();
            }
        }
        app
    }

    fn restart_terminal(&mut self, ctx: &egui::Context) {
        self.terms.clear();
        self.term_active = 0;
        self.new_terminal(ctx);
    }

    fn new_terminal(&mut self, ctx: &egui::Context) {
        match Terminal::new(ctx, &self.root) {
            Ok(t) => {
                self.terms.push(t);
                self.term_active = self.terms.len() - 1;
                self.show_term = true;
                self.focus_term = true;
            }
            Err(e) => self.status = format!("terminal failed: {e}"),
        }
    }

    fn close_terminal(&mut self, i: usize) {
        if i < self.terms.len() {
            self.terms.remove(i);
        }
        if self.terms.is_empty() {
            self.show_term = false;
            self.term_active = 0;
        } else {
            self.term_active = self.term_active.min(self.terms.len() - 1);
            self.focus_term = true;
        }
    }

    fn apply_settings(&mut self) {
        let t = self.settings.theme();
        theme::set_theme(t);
        self.ctx.set_visuals(t.visuals());
        self.settings.save();
        if self.inlay_hints != self.settings.inlay_hints {
            self.inlay_hints = self.settings.inlay_hints;
            for b in &mut self.buffers {
                b.editor.hints_on = self.inlay_hints;
                b.editor.hints.clear();
                b.editor.hint_cover = None;
            }
        }
    }

    // ---------- session ----------
    fn save_session(&mut self) {
        self.session_saved = Instant::now();
        if !self.folder || self.shot.is_some() {
            return;
        }
        let files = self
            .buffers
            .iter()
            .map(|b| {
                let e = &b.editor;
                let head = e.sels.last().map_or(0, |s| s.head);
                project::SessionFile { path: std::env::current_dir().unwrap_or_default().join(&b.path), line: e.line_of(head), col: e.col_of(head) }
            })
            .collect();
        project::save_session(&self.root, &project::Session { files, active: self.active });
    }

    fn restore_session(&mut self) {
        if !self.folder {
            return;
        }
        let Some(s) = project::load_session(&self.root) else { return };
        for f in &s.files {
            if let Some(i) = self.open_background(&f.path) {
                self.buffers[i].editor.goto(f.line, f.col);
            }
        }
        self.active = s.active.min(self.buffers.len().saturating_sub(1));
        self.focus_editor = !self.buffers.is_empty();
    }

    fn start_lsp(&mut self) {
        self.lsp = None;
        self.pend.clear();
        self.diags.clear();
        self.progress.clear();
        // with no folder open, files still get IntelliSense from the Cargo project around them
        let root = if self.folder { Some(self.root.clone()) } else { self.buffers.iter().find_map(|b| project::cargo_root(&b.path)) };
        let Some(root) = root else { return };
        match Lsp::start(&self.ctx, &root) {
            Ok(l) => self.lsp = Some(l),
            Err(e) => self.status = format!("rust-analyzer unavailable: {e}"),
        }
    }

    fn is_rust(path: &Path) -> bool {
        path.extension().is_some_and(|e| e == "rs")
    }

    fn open_background(&mut self, path: &Path) -> Option<usize> {
        if let Some(i) = self.buffers.iter().position(|b| b.path == path) {
            return Some(i);
        }
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                self.buffers.push(Buffer { path: path.into(), editor: Editor::new(&text, &ext), disk: disk_stamp(path), conflict: false, md: None });
                let i = self.buffers.len() - 1;
                self.lsp_open(i);
                Some(i)
            }
            Err(e) => {
                self.status = format!("{}: {e}", path.display());
                None
            }
        }
    }

    fn open(&mut self, path: &Path) {
        if let Some(i) = self.open_background(path) {
            self.active = i;
            self.focus_editor = true;
        }
    }

    fn open_at(&mut self, path: &Path, line: usize, col: usize) {
        self.open(path);
        if let Some(b) = self.buffers.get_mut(self.active) {
            let at = b.editor.from_lsp(line, col);
            b.editor.set_caret(at, false);
        }
    }

    fn open_folder(&mut self, p: PathBuf) {
        self.save_session();
        self.git.reset();
        project::add_recent_folder(&p);
        self.folder = true;
        self.palette.scan_enabled = true;
        self.root = p;
        self.buffers.clear();
        self.active = 0;
        self.palette.set_root(&self.root);
        self.sq = SearchUi::default();
        self.rename = None;
        self.actions = None;
        let ctx = self.ctx.clone();
        self.restart_terminal(&ctx);
        self.start_lsp();
        self.restore_session();
        let root = self.root.clone();
        self.tests.scan(&root);
    }

    /// File / Edit / View / Run / Build / Test / Help. Returns the picked command and where the last menu ends
    /// (egui's menu bar claims the full width, so the caller can't tell from the cursor).
    fn menu_bar(&mut self, ui: &mut egui::Ui) -> (Option<Cmd>, f32) {
        let mut pick = None;
        let has_ed = !self.buffers.is_empty();
        let lsp = has_ed && self.lsp.is_some();
        let folder = self.folder;
        let debugging = self.dbg.phase != Phase::Idle;
        fn mi(ui: &mut egui::Ui, pick: &mut Option<Cmd>, text: &str, cmd: Cmd, enabled: bool) {
            if ui.add_enabled(enabled, egui::Button::new(text).shortcut_text(keymap::label(cmd))).clicked() {
                *pick = Some(cmd);
            }
        }
        fn link(ui: &mut egui::Ui, text: &str, url: &str) {
            if ui.button(text).on_hover_text(url).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
        }
        let width = |ui: &mut egui::Ui| ui.set_min_width(250.0);
        let end = egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                width(ui);
                mi(ui, &mut pick, "New File…", Cmd::NewFile, folder);
                mi(ui, &mut pick, "New Folder…", Cmd::NewFolder, folder);
                ui.separator();
                mi(ui, &mut pick, "Open Folder…", Cmd::OpenFolder, true);
                let recent: Vec<PathBuf> = project::recent_folders().into_iter().filter(|p| !folder || *p != self.root).take(10).collect();
                ui.add_enabled_ui(!recent.is_empty(), |ui| {
                    ui.menu_button("Open Recent", |ui| {
                        width(ui);
                        for p in recent {
                            let name = p.file_name().map_or(p.display().to_string(), |n| n.to_string_lossy().into_owned());
                            if ui.button(name).on_hover_text(p.display().to_string()).clicked() {
                                self.pending_folder = Some(p);
                            }
                        }
                    });
                });
                mi(ui, &mut pick, "Close Folder", Cmd::CloseFolder, folder);
                ui.separator();
                mi(ui, &mut pick, "Save", Cmd::Save, has_ed);
                mi(ui, &mut pick, "Save All", Cmd::SaveAll, has_ed);
                mi(ui, &mut pick, "Close Tab", Cmd::CloseTab, has_ed);
                ui.separator();
                mi(ui, &mut pick, "Settings…", Cmd::Settings, true);
                mi(ui, &mut pick, "Keyboard Shortcuts…", Cmd::KeyBindings, true);
                ui.separator();
                mi(ui, &mut pick, "Exit", Cmd::Quit, true);
            });
            ui.menu_button("Edit", |ui| {
                width(ui);
                mi(ui, &mut pick, "Undo", Cmd::Undo, has_ed);
                mi(ui, &mut pick, "Redo", Cmd::Redo, has_ed);
                ui.separator();
                mi(ui, &mut pick, "Cut", Cmd::Cut, has_ed);
                mi(ui, &mut pick, "Copy", Cmd::Copy, has_ed);
                mi(ui, &mut pick, "Paste", Cmd::Paste, has_ed);
                mi(ui, &mut pick, "Select All", Cmd::SelectAll, has_ed);
                ui.separator();
                mi(ui, &mut pick, "Find", Cmd::FindInFile, has_ed);
                mi(ui, &mut pick, "Replace", Cmd::ReplaceInFile, has_ed);
                mi(ui, &mut pick, "Find in Files", Cmd::FindInFiles, folder);
                ui.separator();
                mi(ui, &mut pick, "Toggle Line Comment", Cmd::ToggleComment, has_ed);
                mi(ui, &mut pick, "Format Document", Cmd::FormatDocument, lsp);
                ui.separator();
                ui.menu_button("Go to", |ui| {
                    width(ui);
                    mi(ui, &mut pick, "File…", Cmd::QuickOpen, folder);
                    mi(ui, &mut pick, "Symbol in Workspace…", Cmd::GoToAnything, folder);
                    mi(ui, &mut pick, "Symbol in File…", Cmd::GoToSymbolInFile, lsp);
                    mi(ui, &mut pick, "Line…", Cmd::GoToLine, has_ed);
                });
                ui.menu_button("Refactor", |ui| {
                    width(ui);
                    mi(ui, &mut pick, "Rename Symbol", Cmd::Rename, lsp);
                    mi(ui, &mut pick, "Quick Fix…", Cmd::QuickFix, lsp);
                    mi(ui, &mut pick, "Refactor…", Cmd::Refactor, lsp);
                });
                ui.menu_button("Navigate", |ui| {
                    width(ui);
                    mi(ui, &mut pick, "Go to Definition", Cmd::GotoDefinition, lsp);
                    mi(ui, &mut pick, "Go to Type Definition", Cmd::GoToTypeDefinition, lsp);
                    mi(ui, &mut pick, "Go to Implementations", Cmd::GoToImplementation, lsp);
                    mi(ui, &mut pick, "Find All References", Cmd::FindReferences, lsp);
                });
            });
            ui.menu_button("View", |ui| {
                width(ui);
                mi(ui, &mut pick, "Command Palette…", Cmd::CommandPalette, true);
                ui.separator();
                mi(ui, &mut pick, "Explorer", Cmd::ShowExplorer, true);
                mi(ui, &mut pick, "Search", Cmd::FindInFiles, folder);
                mi(ui, &mut pick, "Problems", Cmd::ToggleProblems, true);
                mi(ui, &mut pick, "Terminal", Cmd::ToggleTerminal, true);
                mi(ui, &mut pick, "Tests", Cmd::ToggleTests, true);
                mi(ui, &mut pick, "Toggle Sidebar", Cmd::ToggleSidebar, true);
                ui.separator();
                mi(ui, &mut pick, "Inlay Hints", Cmd::ToggleInlayHints, true);
                mi(ui, &mut pick, "Markdown Preview", Cmd::MarkdownPreview, has_ed);
                mi(ui, &mut pick, "Fold All", Cmd::FoldAll, has_ed);
                mi(ui, &mut pick, "Unfold All", Cmd::UnfoldAll, has_ed);
                ui.separator();
                mi(ui, &mut pick, "Next Theme", Cmd::ToggleTheme, true);
                mi(ui, &mut pick, "Zoom In", Cmd::FontBigger, true);
                mi(ui, &mut pick, "Zoom Out", Cmd::FontSmaller, true);
            });
            ui.menu_button("Run", |ui| {
                width(ui);
                mi(ui, &mut pick, "Run", Cmd::Cargo("run"), folder);
                mi(ui, &mut pick, "Run Release", Cmd::Cargo("run --release"), folder);
                mi(ui, &mut pick, "Run at Cursor", Cmd::RunAtCursor, lsp);
                ui.separator();
                mi(ui, &mut pick, if debugging { "Continue" } else { "Start Debugging" }, Cmd::DebugStart, folder);
                mi(ui, &mut pick, "Debug at Cursor", Cmd::DebugAtCursor, lsp);
                mi(ui, &mut pick, "Stop Debugging", Cmd::DebugStop, debugging);
                mi(ui, &mut pick, "Step Over", Cmd::DebugStepOver, debugging);
                mi(ui, &mut pick, "Step Into", Cmd::DebugStepIn, debugging);
                mi(ui, &mut pick, "Step Out", Cmd::DebugStepOut, debugging);
                mi(ui, &mut pick, "Toggle Breakpoint", Cmd::ToggleBreakpoint, has_ed);
                mi(ui, &mut pick, "Debug Panel", Cmd::ToggleDebugPanel, debugging);
                ui.separator();
                mi(ui, &mut pick, "Profile CPU at Cursor", Cmd::ProfileAtCursor, lsp);
                mi(ui, &mut pick, "Profile Panel", Cmd::ToggleProfilePanel, true);
            });
            ui.menu_button("Build", |ui| {
                width(ui);
                mi(ui, &mut pick, "Build", Cmd::Cargo("build"), folder);
                mi(ui, &mut pick, "Build Release", Cmd::Cargo("build --release"), folder);
                mi(ui, &mut pick, "Check", Cmd::Cargo("check"), folder);
                ui.separator();
                mi(ui, &mut pick, "Clippy", Cmd::Cargo("clippy"), folder);
                mi(ui, &mut pick, "Format Project (cargo fmt)", Cmd::Cargo("fmt"), folder);
                mi(ui, &mut pick, "Docs (open)", Cmd::Cargo("doc --open"), folder);
                ui.separator();
                mi(ui, &mut pick, "Clean", Cmd::Cargo("clean"), folder);
                mi(ui, &mut pick, "Update Dependencies", Cmd::Cargo("update"), folder);
                ui.separator();
                mi(ui, &mut pick, "Restart rust-analyzer", Cmd::RestartRustAnalyzer, true);
            });
            ui.menu_button("Test", |ui| {
                width(ui);
                mi(ui, &mut pick, "Run All Tests", Cmd::RunTests, folder);
                mi(ui, &mut pick, "Rerun Failed", Cmd::RerunFailedTests, folder);
                mi(ui, &mut pick, "Run Test at Cursor", Cmd::RunAtCursor, lsp);
                mi(ui, &mut pick, "Debug Test at Cursor", Cmd::DebugAtCursor, lsp);
                ui.separator();
                mi(ui, &mut pick, "Tests Panel", Cmd::ToggleTests, true);
                mi(ui, &mut pick, "cargo test in Terminal", Cmd::Cargo("test"), folder);
            });
            ui.menu_button("Help", |ui| {
                width(ui);
                mi(ui, &mut pick, "Show All Commands", Cmd::CommandPalette, true);
                mi(ui, &mut pick, "Keyboard Shortcuts", Cmd::KeyBindings, true);
                mi(ui, &mut pick, "Check Dependencies", Cmd::CheckDependencies, true);
                ui.separator();
                link(ui, "The Rust Book", "https://doc.rust-lang.org/book/");
                link(ui, "Rust by Example", "https://doc.rust-lang.org/rust-by-example/");
                link(ui, "Standard Library Docs", "https://doc.rust-lang.org/std/");
                link(ui, "Crates (crates.io)", "https://crates.io/");
                link(ui, "Crate Docs (docs.rs)", "https://docs.rs/");
                ui.separator();
                link(ui, "Report an Issue", "https://github.com/kiruva/rusted/issues");
                mi(ui, &mut pick, "About rusted", Cmd::About, true);
            });
            ui.cursor().left() // just past the Help menu
        });
        (pick, end.inner)
    }

    fn shot_frame(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint_after(Duration::from_millis(200));
        if let Some((line, col, done)) = &mut shot.complete {
            let ready = self.buffers.get(self.active).is_some_and(|b| b.editor.lsp_on) && self.progress.is_empty();
            if !*done && ready && self.started.elapsed() > shot.after.saturating_sub(Duration::from_secs(4)) {
                *done = true;
                let (l, c) = (*line, *col);
                if let Some(e) = self.ed() {
                    e.goto(l, c);
                    e.request_completion(None);
                }
                self.focus_editor = true;
            }
        }
        let shot = self.shot.as_mut().unwrap();
        if !shot.requested && self.started.elapsed() > shot.after {
            shot.requested = true;
            let (path, c) = (shot.path.clone(), ctx.clone());
            let save = egui::ScreenshotCallback::new(move |img| {
                let [w, h] = img.size;
                let bytes: Vec<u8> = img.pixels.iter().flat_map(|p| p.to_array()).collect();
                match image::save_buffer(&path, &bytes, w as u32, h as u32, image::ColorType::Rgba8) {
                    Ok(()) => eprintln!("screenshot saved: {}", path.display()),
                    Err(e) => eprintln!("screenshot failed: {e}"),
                }
                c.send_viewport_cmd(egui::ViewportCommand::Close);
                c.request_repaint();
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(save));
        }
    }

    /// Clickable list of recently opened folders (welcome screen, empty explorer).
    fn recent_list(&mut self, ui: &mut egui::Ui) {
        let recent = project::recent_folders();
        if recent.is_empty() {
            return;
        }
        ui.add_space(14.0);
        ui.label(RichText::new("Recent").strong());
        let home = home_dir();
        for p in recent.into_iter().take(8) {
            let name = p.file_name().map_or(p.display().to_string(), |n| n.to_string_lossy().into_owned());
            let dir = p.parent().map(|d| d.strip_prefix(&home).map_or(d.display().to_string(), |r| format!("~/{}", r.display()))).unwrap_or_default();
            ui.horizontal(|ui| {
                if ui.link(RichText::new(name).color(theme::theme().accent)).on_hover_text(p.display().to_string()).clicked() {
                    self.pending_folder = Some(p.clone());
                }
                ui.label(RichText::new(dir).weak().small());
            });
        }
    }

    /// Back to the no-folder state (File: Close Folder).
    fn close_folder(&mut self) {
        self.save_session();
        self.git.reset();
        self.folder = false;
        self.root = home_dir();
        self.palette.scan_enabled = false;
        self.palette.set_root(&self.root);
        self.buffers.clear();
        self.active = 0;
        self.diags.clear();
        self.sq = SearchUi::default();
        self.rename = None;
        self.actions = None;
        self.refs = None;
        self.tests = testrun::TestRun::new(&self.ctx);
        let ctx = self.ctx.clone();
        self.restart_terminal(&ctx);
        self.start_lsp();
    }

    fn restart_lsp(&mut self) {
        self.start_lsp();
        for i in 0..self.buffers.len() {
            self.buffers[i].editor.lsp_on = false;
            self.lsp_open(i);
        }
    }

    fn close_buffer(&mut self, i: usize) {
        if i >= self.buffers.len() {
            return;
        }
        let b = self.buffers.remove(i);
        if let (Some(l), true) = (&self.lsp, b.editor.lsp_on) {
            l.notify("textDocument/didClose", json!({"textDocument": {"uri": path_to_uri(&b.path)}}));
        }
        self.active = self.active.min(self.buffers.len().saturating_sub(1));
    }

    /// Right-click menu of an editor tab. Bulk closes keep tabs with unsaved edits.
    fn tab_action(&mut self, a: TabAct, i: usize) {
        let Some(path) = self.buffers.get(i).map(|b| b.path.clone()) else { return };
        let close_where = |app: &mut Self, keep: &dyn Fn(usize, &Buffer) -> bool| {
            let mut kept_dirty = 0;
            for j in (0..app.buffers.len()).rev() {
                if keep(j, &app.buffers[j]) {
                    continue;
                }
                if app.buffers[j].editor.is_dirty() {
                    kept_dirty += 1;
                } else {
                    app.close_buffer(j);
                }
            }
            if kept_dirty > 0 {
                app.status = format!("kept {kept_dirty} tab(s) with unsaved changes");
            }
            app.active = app.buffers.iter().position(|b| b.path == path).unwrap_or(app.active.min(app.buffers.len().saturating_sub(1)));
        };
        match a {
            TabAct::Close => self.close_buffer(i),
            TabAct::CloseOthers => close_where(self, &|j, _| j == i),
            TabAct::CloseRight => close_where(self, &|j, _| j <= i),
            TabAct::CloseSaved => close_where(self, &|_, b| b.editor.is_dirty()),
            TabAct::CloseAll => close_where(self, &|_, _| false),
            TabAct::CopyPath => self.ctx.copy_text(path.display().to_string()),
            TabAct::CopyRelPath => self.ctx.copy_text(path.strip_prefix(&self.root).unwrap_or(&path).display().to_string()),
            TabAct::OpenContaining => {
                if let Some(dir) = path.parent() {
                    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                    let _ = std::process::Command::new(opener).arg(dir).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
                }
            }
            TabAct::Preview => {
                self.active = i;
                self.run_cmd(Cmd::MarkdownPreview);
            }
        }
    }

    /// A link clicked in the Markdown preview: web links go to the browser, file links open here.
    fn open_link(&mut self, url: &str) {
        if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
            self.ctx.open_url(egui::OpenUrl::new_tab(url));
            return;
        }
        let file = url.split('#').next().unwrap_or("");
        if file.is_empty() {
            return; // in-page anchor
        }
        let base = self.buffers.get(self.active).and_then(|b| b.path.parent().map(Path::to_path_buf)).unwrap_or_else(|| self.root.clone());
        let p = if Path::new(file).is_absolute() { PathBuf::from(file) } else { base.join(file) };
        if p.is_file() {
            self.open(&p);
        } else {
            self.status = format!("link target not found: {}", p.display());
        }
    }

    // ---------- LSP plumbing ----------
    fn lsp_open(&mut self, i: usize) {
        let (Some(l), Some(b)) = (&self.lsp, self.buffers.get_mut(i)) else { return };
        if !Self::is_rust(&b.path) {
            return;
        }
        l.notify(
            "textDocument/didOpen",
            json!({"textDocument": {
                "uri": path_to_uri(&b.path), "languageId": "rust",
                "version": b.editor.version, "text": b.editor.text_for_save().replace("\r\n", "\n")
            }}),
        );
        b.editor.lsp_on = true;
        b.editor.hints_on = self.inlay_hints;
        b.editor.sem.set_legend(l.legend.clone());
        b.editor.changes.clear();
        b.editor.diags = self.diags.get(&b.path).cloned().unwrap_or_default();
    }

    /// Send pending incremental edits for buffer `i`.
    fn lsp_sync(&mut self, i: usize) {
        let (Some(l), Some(b)) = (&self.lsp, self.buffers.get_mut(i)) else { return };
        if !b.editor.lsp_on || b.editor.changes.is_empty() {
            return;
        }
        let changes: Vec<Value> = b
            .editor
            .changes
            .drain(..)
            .map(|c| {
                json!({"range": {"start": {"line": c.sl, "character": c.sc}, "end": {"line": c.el, "character": c.ec}}, "text": c.text})
            })
            .collect();
        l.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": path_to_uri(&b.path), "version": b.editor.version}, "contentChanges": changes}),
        );
    }

    fn lsp_events(&mut self, i: usize) {
        self.lsp_sync(i);
        let Some(b) = self.buffers.get_mut(i) else { return };
        let events = std::mem::take(&mut b.editor.events);
        let (Some(l), path) = (&mut self.lsp, b.path.clone()) else { return };
        let doc = json!({"uri": path_to_uri(&path)});
        for ev in events {
            let pos = |line: usize, col: usize| json!({"line": line, "character": col});
            match ev {
                EdEvent::Completion { line, col, trigger } => {
                    let ctx = match trigger {
                        Some(c @ ('.' | ':')) => json!({"triggerKind": 2, "triggerCharacter": c.to_string()}),
                        _ => json!({"triggerKind": 1}),
                    };
                    let id = l.request(
                        "textDocument/completion",
                        json!({"textDocument": doc, "position": pos(line, col), "context": ctx}),
                    );
                    self.pend.insert(id, Pend::Completion(path.clone()));
                    self.comp_latest.insert(path.clone(), id);
                }
                EdEvent::Signature { line, col, kind, trigger } => {
                    let mut ctx = json!({"triggerKind": kind, "isRetrigger": kind == 3});
                    if let Some(c) = trigger {
                        ctx["triggerCharacter"] = json!(c.to_string());
                    }
                    let id = l.request(
                        "textDocument/signatureHelp",
                        json!({"textDocument": doc, "position": pos(line, col), "context": ctx}),
                    );
                    self.pend.insert(id, Pend::Signature(path.clone()));
                    self.sig_latest.insert(path.clone(), id);
                }
                EdEvent::Hover { line, col, pos: p } => {
                    if self.dbg.is_stopped() {
                        // value of the variable under the mouse while paused
                        let ed = &b.editor;
                        let (ws, we) = ed.word_range_at(p);
                        let expr = ed.rope.slice(ws..we).to_string();
                        if !expr.is_empty() {
                            self.dbg.evaluate_hover(path.clone(), p, expr);
                        }
                    }
                    let id = l.request("textDocument/hover", json!({"textDocument": doc, "position": pos(line, col)}));
                    self.pend.insert(id, Pend::Hover(path.clone(), p));
                }
                EdEvent::Definition { line, col } => {
                    let id = l.request("textDocument/definition", json!({"textDocument": doc, "position": pos(line, col)}));
                    let ed = &b.editor;
                    let (ws, we) = ed.word_range_at(ed.sels.last().unwrap().head);
                    self.pend.insert(id, Pend::Locations(format!("Definitions of `{}`", ed.rope.slice(ws..we)), true));
                }
            }
        }
    }

    fn poll_lsp(&mut self) {
        let mut msgs = vec![];
        if let Some(l) = &self.lsp {
            while let Ok(m) = l.rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            match m {
                Incoming::Notification { method, params } => match method.as_str() {
                    "textDocument/publishDiagnostics" => {
                        let Some(path) = params["uri"].as_str().and_then(uri_to_path) else { continue };
                        let d = editor::lsp::parse_diags(&params["diagnostics"]);
                        if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                            b.editor.diags = d.clone();
                        }
                        if d.is_empty() {
                            self.diags.remove(&path);
                        } else {
                            self.diags.insert(path, d);
                        }
                    }
                    "$/progress" => {
                        let token = params["token"].to_string();
                        let v = &params["value"];
                        match v["kind"].as_str() {
                            Some("end") => {
                                self.progress.remove(&token);
                                // indexing finished: tokens/hints computed earlier may be empty or wrong
                                for b in &mut self.buffers {
                                    b.editor.mark_semantic_stale();
                                }
                            }
                            _ => {
                                let mut t = v["title"].as_str().unwrap_or("").to_string();
                                if let Some(m) = v["message"].as_str() {
                                    t = format!("{t} {m}");
                                }
                                if let Some(p) = v["percentage"].as_u64() {
                                    t = format!("{t} {p}%");
                                }
                                let prev = self.progress.get(&token).cloned().unwrap_or_default();
                                self.progress.insert(token, if t.trim().is_empty() { prev } else { t });
                            }
                        }
                    }
                    _ => {}
                },
                Incoming::Response { id, result } => {
                    let Some(p) = self.pend.remove(&id) else { continue };
                    let err = result.as_ref().err().and_then(|e| e["message"].as_str()).map(str::to_owned);
                    let v = result.unwrap_or(Value::Null);
                    match p {
                        Pend::Completion(path) => {
                            if self.comp_latest.get(&path) == Some(&id) {
                                if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                    b.editor.set_completion(editor::lsp::parse_completion(&v));
                                }
                            }
                        }
                        Pend::Signature(path) => {
                            if self.sig_latest.get(&path) == Some(&id) {
                                if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                    b.editor.signature = editor::lsp::parse_signature(&v);
                                }
                            }
                        }
                        Pend::Hover(path, pos) => {
                            if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                b.editor.hover.text = editor::lsp::parse_hover(&v).map(|t| (pos, t));
                            }
                        }
                        Pend::Locations(title, jump_single) => self.show_locations(title, &v, jump_single, err),
                        Pend::Semantic(path, ver) => {
                            if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                if err.is_some() {
                                    // server not ready ("content modified"): retry shortly
                                    b.editor.sem.requested = None;
                                    b.editor.touch_version_clock();
                                } else if b.editor.version == ver {
                                    b.editor.set_semantic_tokens(&v["data"], ver);
                                } else {
                                    b.editor.sem.requested = None;
                                }
                            }
                        }
                        Pend::Hints(path, ver, a, z) => {
                            if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                if err.is_none() && b.editor.version == ver {
                                    b.editor.set_hints(&v, ver, a, z);
                                } else {
                                    b.editor.hint_pending = None;
                                    b.editor.touch_version_clock();
                                }
                            }
                        }
                        Pend::Runnables(path, ver) => {
                            if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                b.editor.runnables_pending = None;
                                if err.is_none() && b.editor.version == ver {
                                    b.editor.runnables = editor::lsp::parse_runnables(&v);
                                    b.editor.runnables_for = Some(ver);
                                } else {
                                    b.editor.touch_version_clock();
                                }
                            }
                        }
                        Pend::DocHl(path, key) => {
                            if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                                b.editor.set_doc_highlights(&v, key);
                            }
                        }
                        Pend::WorkspaceSymbols => {
                            if id == self.sym_latest {
                                self.palette.set_symbols(editor::lsp::parse_workspace_symbols(&v));
                            }
                        }
                        Pend::DocSymbols(uri) => self.palette.set_doc_symbols(editor::lsp::parse_document_symbols(&v, &uri)),
                        Pend::PrepareRename(path, line, col, seed) => match editor::lsp::parse_prepare_rename(&v) {
                            None => self.status = err.map_or("Nothing to rename here".into(), |e| format!("rename: {e}")),
                            Some((range, placeholder)) => {
                                let from_range = range.and_then(|(sl, sc, el, ec)| {
                                    let b = self.buffers.iter().find(|b| b.path == path)?;
                                    let (a, z) = (b.editor.from_lsp(sl, sc), b.editor.from_lsp(el, ec));
                                    Some(b.editor.rope.slice(a..z.max(a)).to_string())
                                });
                                let text = placeholder.or(from_range).filter(|t| !t.is_empty()).unwrap_or(seed);
                                self.rename = Some(RenameBox { line, col, orig: text.clone(), text, focus: true });
                            }
                        },
                        Pend::Rename => {
                            if let Some(e) = err {
                                self.status = format!("rename failed: {e}");
                            } else {
                                let ops = editor::lsp::parse_workspace_edit(&v);
                                let (n, f) = self.apply_workspace_edit(ops);
                                self.status = format!("renamed: {n} edit(s) in {f} file(s) — unsaved, Save All to keep");
                            }
                        }
                        Pend::CodeActions(title) => {
                            let items = editor::lsp::parse_code_actions(&v);
                            if items.is_empty() {
                                self.status = err.unwrap_or_else(|| "No code actions available".into());
                            } else {
                                self.actions = Some(ActionsPopup { title, items, selected: 0 });
                            }
                        }
                        Pend::Resolve => {
                            let ops = editor::lsp::parse_workspace_edit(&v["edit"]);
                            let (n, f) = self.apply_workspace_edit(ops);
                            self.status = format!("applied {n} edit(s) in {f} file(s) (unsaved)");
                            self.run_server_command(&v["command"]);
                        }
                        Pend::FormatDoc(path, version) => {
                            if let Some(i) = self.buffers.iter().position(|b| b.path == path) {
                                if self.buffers[i].editor.version == version {
                                    let edits = editor::lsp::parse_edits(&v);
                                    if !edits.is_empty() {
                                        self.buffers[i].editor.apply_lsp_edits(&edits);
                                    }
                                }
                            }
                        }
                        Pend::Format(path, version) => {
                            self.saving.remove(&path);
                            let Some(i) = self.buffers.iter().position(|b| b.path == path) else { continue };
                            if self.buffers[i].editor.version == version {
                                let edits = editor::lsp::parse_edits(&v);
                                if !edits.is_empty() {
                                    self.buffers[i].editor.apply_lsp_edits(&edits);
                                }
                            }
                            self.write_buffer(i);
                        }
                    }
                }
            }
        }
        // formatting that never answered must not block saving
        let stale: Vec<PathBuf> = self.saving.iter().filter(|(_, t)| t.elapsed() > Duration::from_secs(3)).map(|(p, _)| p.clone()).collect();
        for p in stale {
            self.saving.remove(&p);
            if let Some(i) = self.buffers.iter().position(|b| b.path == p) {
                self.write_buffer(i);
            }
        }
        if !self.saving.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    /// Pick up files changed outside rusted (git, cargo fix, another editor, Claude...).
    /// Clean buffers reload silently; buffers with unsaved edits get a Reload / Keep mine bar.
    fn check_disk(&mut self) {
        if self.disk_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.disk_checked = Instant::now();
        for i in 0..self.buffers.len() {
            let b = &mut self.buffers[i];
            let now = disk_stamp(&b.path);
            if now.is_none() || now == b.disk || b.conflict {
                continue; // deleted / unchanged / already asking
            }
            let Ok(text) = std::fs::read_to_string(&b.path) else { continue };
            b.disk = now;
            if b.editor.text_for_save() == text {
                continue; // touched, same content
            }
            if b.editor.is_dirty() {
                b.conflict = true;
            } else {
                self.reload_buffer(i, &text);
            }
        }
        if !self.buffers.is_empty() {
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn reload_buffer(&mut self, i: usize, text: &str) {
        let Some(b) = self.buffers.get_mut(i) else { return };
        b.conflict = false;
        b.disk = disk_stamp(&b.path);
        if b.editor.reload(text) {
            self.status = format!("reloaded {} (changed on disk; Ctrl+Z restores the old text)", b.path.display());
        }
        self.lsp_sync(i);
    }

    fn write_buffer(&mut self, i: usize) {
        self.lsp_sync(i);
        let Some(b) = self.buffers.get_mut(i) else { return };
        match std::fs::write(&b.path, b.editor.text_for_save()) {
            Ok(()) => {
                b.editor.mark_clean();
                b.disk = disk_stamp(&b.path);
                b.conflict = false;
                if b.path.extension().is_some_and(|e| e == "rs" || e == "toml") {
                    self.tests.mark_dirty();
                }
                self.status = format!("saved {}", b.path.display());
                if let (Some(l), true) = (&self.lsp, b.editor.lsp_on) {
                    l.notify("textDocument/didSave", json!({"textDocument": {"uri": path_to_uri(&b.path)}}));
                }
            }
            Err(e) => self.status = format!("save failed: {e}"),
        }
    }

    /// Save the active buffer, formatting with rust-analyzer first when available.
    fn save(&mut self) {
        let i = self.active;
        let Some(b) = self.buffers.get(i) else { return };
        if b.editor.lsp_on && self.lsp.is_some() && !self.saving.contains_key(&b.path) {
            let (path, version) = (b.path.clone(), b.editor.version);
            self.lsp_sync(i);
            let id = self.lsp.as_mut().unwrap().request(
                "textDocument/formatting",
                json!({"textDocument": {"uri": path_to_uri(&path)}, "options": {"tabSize": 4, "insertSpaces": true}}),
            );
            self.pend.insert(id, Pend::Format(path.clone(), version));
            self.saving.insert(path, Instant::now());
        } else {
            self.write_buffer(i);
        }
    }

    fn save_all(&mut self) {
        for i in 0..self.buffers.len() {
            if self.buffers[i].editor.is_dirty() {
                self.write_buffer(i);
            }
        }
    }

    // ---------- commands ----------
    fn ed(&mut self) -> Option<&mut Editor> {
        self.buffers.get_mut(self.active).map(|b| &mut b.editor)
    }

    fn run_cmd(&mut self, cmd: Cmd) {
        let ctx = self.ctx.clone();
        match cmd {
            Cmd::Cargo(c) => self.run_in_terminal(&format!("cargo {c}")),
            Cmd::QuickOpen => self.palette.show(&ctx, "", false),
            Cmd::GoToAnything => self.palette.show(&ctx, "", true),
            Cmd::GoToSymbolInFile => self.palette.show(&ctx, "@", false),
            Cmd::GoToLine => self.palette.show(&ctx, ":", false),
            Cmd::CommandPalette => self.palette.show(&ctx, ">", false),
            Cmd::Save => self.save(),
            Cmd::SaveAll => self.save_all(),
            Cmd::CloseTab => self.close_buffer(self.active),
            Cmd::ToggleTerminal => {
                self.show_term = !self.show_term || self.bottom != Bottom::Terminal;
                self.bottom = Bottom::Terminal;
                self.focus_term = self.show_term;
            }
            Cmd::ToggleTests => {
                self.show_term = !self.show_term || self.bottom != Bottom::Tests;
                self.bottom = Bottom::Tests;
            }
            Cmd::RunTests => {
                self.save_all();
                self.show_term = true;
                self.bottom = Bottom::Tests;
                if !self.folder {
                    self.status = "Open a folder to run its tests".into();
                    return;
                }
                let root = self.root.clone();
                self.tests.run_all(&root);
            }
            Cmd::RerunFailedTests => {
                self.save_all();
                self.show_term = true;
                self.bottom = Bottom::Tests;
                if !self.folder {
                    self.status = "Open a folder to run its tests".into();
                    return;
                }
                let root = self.root.clone();
                self.tests.rerun_failed(&root);
            }
            Cmd::ToggleProblems => self.show_problems = !self.show_problems,
            Cmd::ToggleSidebar => self.show_sidebar = !self.show_sidebar,
            Cmd::FindInFile => match self.ed() {
                Some(e) => e.open_find(false),
                None => self.status = "open a file first".into(),
            },
            Cmd::ReplaceInFile => match self.ed() {
                Some(e) => e.open_find(true),
                None => self.status = "open a file first".into(),
            },
            Cmd::FindInFiles => {
                self.show_sidebar = true;
                self.side = Side::Search;
                self.sq.focus = true;
                if let Some(e) = self.ed() {
                    let s = *e.sels.last().unwrap();
                    if !s.is_empty() && e.line_of(s.start()) == e.line_of(s.end()) {
                        let t = e.rope.slice(s.start()..s.end()).to_string();
                        self.sq.query = t;
                        self.sq.changed_at = Some(Instant::now() - Duration::from_secs(1));
                    }
                }
            }
            Cmd::FormatDocument => self.request_format_doc(),
            Cmd::Rename => self.start_rename(),
            Cmd::QuickFix => self.request_code_actions(None, "Quick fix / actions"),
            Cmd::Refactor => self.request_code_actions(Some(&["refactor"]), "Refactor"),
            Cmd::FindReferences => self.request_locations("textDocument/references", "References to", false, true),
            Cmd::GoToImplementation => self.request_locations("textDocument/implementation", "Implementations of", true, false),
            Cmd::GoToTypeDefinition => self.request_locations("textDocument/typeDefinition", "Type of", true, false),
            Cmd::FoldRegion => {
                if let Some(e) = self.ed() {
                    e.fold_at_caret();
                }
            }
            Cmd::UnfoldRegion => {
                if let Some(e) = self.ed() {
                    e.unfold_at_caret();
                }
            }
            Cmd::FoldAll => {
                if let Some(e) = self.ed() {
                    e.fold_all();
                }
            }
            Cmd::UnfoldAll => {
                if let Some(e) = self.ed() {
                    e.unfold_all();
                }
            }
            Cmd::RunAtCursor => self.run_at_cursor(false),
            Cmd::DebugAtCursor => self.run_at_cursor(true),
            Cmd::DebugStart => {
                if self.dbg.is_stopped() {
                    self.dbg.resume();
                } else if !self.dbg.active() {
                    self.run_at_cursor(true);
                }
            }
            Cmd::DebugStop => self.dbg.stop(),
            Cmd::DebugStepOver => self.dbg.step_over(),
            Cmd::DebugStepIn => self.dbg.step_in(),
            Cmd::DebugStepOut => self.dbg.step_out(),
            Cmd::ToggleDebugPanel => self.show_debug = !self.show_debug,
            Cmd::ToggleProfilePanel => self.show_profile = !self.show_profile,
            Cmd::ProfileAtCursor => self.profile_at_cursor(),
            Cmd::ToggleBreakpoint => {
                if let Some(e) = self.ed() {
                    let l = e.line_of(e.sels.last().unwrap().head);
                    e.toggle_breakpoint(l);
                }
            }
            Cmd::ToggleInlayHints => {
                self.inlay_hints = !self.inlay_hints;
                for b in &mut self.buffers {
                    b.editor.hints_on = self.inlay_hints;
                    b.editor.hints.clear();
                    b.editor.hint_cover = None;
                }
                self.status = format!("inlay hints {}", if self.inlay_hints { "on" } else { "off" });
            }
            Cmd::GotoDefinition => {
                if let Some(e) = self.ed() {
                    if e.lsp_on {
                        let (line, col) = e.lsp_pos(e.sels.last().unwrap().head);
                        e.events.push(EdEvent::Definition { line, col });
                    }
                }
            }
            Cmd::RestartRustAnalyzer => self.restart_lsp(),
            Cmd::NewTerminal => self.new_terminal(&ctx),
            Cmd::CloseTerminal => self.close_terminal(self.term_active),
            Cmd::NextTerminal => {
                if !self.terms.is_empty() {
                    self.term_active = (self.term_active + 1) % self.terms.len();
                    self.show_term = true;
                    self.focus_term = true;
                }
            }
            Cmd::NewFile | Cmd::NewFolder => {
                let dir = self.buffers.get(self.active).and_then(|b| b.path.parent().map(Path::to_path_buf)).unwrap_or_else(|| self.root.clone());
                self.show_sidebar = true;
                self.side = Side::Explorer;
                self.ex = Some(ExDialog { op: ExOp::New { dir, folder: matches!(cmd, Cmd::NewFolder) }, text: String::new(), focus: true, error: None });
            }
            Cmd::ToggleTheme => {
                self.settings.kind = self.settings.kind.next();
                self.apply_settings();
            }
            Cmd::FontBigger | Cmd::FontSmaller => {
                self.settings.font = (self.settings.font + if matches!(cmd, Cmd::FontBigger) { 1.0 } else { -1.0 }).clamp(8.0, 32.0);
                self.apply_settings();
            }
            Cmd::Settings => self.show_settings = !self.show_settings,
            Cmd::KeyBindings | Cmd::CheckDependencies | Cmd::About => {
                self.show_settings = true;
                self.prefs.tab = match cmd {
                    Cmd::KeyBindings => prefs::Tab::Keys,
                    Cmd::CheckDependencies => prefs::Tab::Deps,
                    _ => prefs::Tab::About,
                };
            }
            Cmd::MarkdownPreview => {
                if let Some(b) = self.buffers.get_mut(self.active) {
                    if markdown::is_markdown(&b.editor.ext) {
                        b.md = if b.md.is_some() { None } else { Some(markdown::Preview::default()) };
                    } else {
                        self.status = "Preview is available for Markdown files".into();
                    }
                }
            }
            Cmd::CloseFolder => self.close_folder(),
            Cmd::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Cmd::ShowExplorer => {
                self.show_sidebar = true;
                self.side = Side::Explorer;
            }
            Cmd::Undo | Cmd::Redo | Cmd::Cut | Cmd::Copy | Cmd::Paste | Cmd::SelectAll | Cmd::ToggleComment => {
                if let Some(e) = self.buffers.get_mut(self.active).map(|b| &mut b.editor) {
                    match cmd {
                        Cmd::Undo => e.undo(),
                        Cmd::Redo => e.redo(),
                        Cmd::Cut => ctx.copy_text(e.cut()),
                        Cmd::Copy => ctx.copy_text(e.selected_text()),
                        // the window reads the clipboard and sends it to the focused editor next frame
                        Cmd::Paste => ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste),
                        Cmd::SelectAll => e.select_all(),
                        _ => e.toggle_comment(),
                    }
                    self.focus_editor = true;
                }
            }
            Cmd::OpenFolder => {
                if let Some(p) = rfd::FileDialog::new().set_directory(&self.root).pick_folder() {
                    self.open_folder(p);
                }
            }
        }
    }

    /// Apply a workspace edit; open files are edited in place (unsaved), others are opened as tabs.
    fn apply_workspace_edit(&mut self, ops: Vec<FileOp>) -> (usize, usize) {
        let (mut n, mut files) = (0, 0);
        for op in ops {
            match op {
                FileOp::Edits(uri, edits, snippet) => {
                    let Some(path) = uri_to_path(&uri) else { continue };
                    let Some(i) = self.open_background(&path) else { continue };
                    self.buffers[i].editor.apply_lsp_edits_snippet(&edits, snippet);
                    if snippet.is_some() {
                        // refactors that leave a name to type (extract variable/function): jump there
                        self.active = i;
                        self.focus_editor = true;
                    }
                    n += edits.len();
                    files += 1;
                }
                FileOp::Rename(o, nw) => {
                    let (Some(old), Some(new)) = (uri_to_path(&o), uri_to_path(&nw)) else { continue };
                    let was_open = self.buffers.iter().position(|b| b.path == old);
                    if let Some(i) = was_open {
                        if self.buffers[i].editor.is_dirty() {
                            self.write_buffer(i);
                        }
                        self.close_buffer(i);
                    }
                    if let Some(parent) = new.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if std::fs::rename(&old, &new).is_ok() && was_open.is_some() {
                        self.open_background(&new);
                    }
                }
                FileOp::Create(u) => {
                    if let Some(p) = uri_to_path(&u) {
                        if let Some(parent) = p.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        if !p.exists() {
                            let _ = std::fs::write(&p, "");
                        }
                    }
                }
                FileOp::Delete(u) => {
                    if let Some(p) = uri_to_path(&u) {
                        if let Some(i) = self.buffers.iter().position(|b| b.path == p) {
                            self.close_buffer(i);
                        }
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
        (n, files)
    }

    fn lsp_doc_position(&mut self) -> Option<(PathBuf, usize, usize, usize, usize)> {
        let i = self.active;
        let b = self.buffers.get(i)?;
        if !b.editor.lsp_on || self.lsp.is_none() {
            self.status = "needs rust-analyzer (open a .rs file)".into();
            return None;
        }
        let h = b.editor.sels.last().unwrap().head;
        let (line, col) = b.editor.lsp_pos(h);
        let path = b.path.clone();
        for j in 0..self.buffers.len() {
            self.lsp_sync(j);
        }
        Some((path, line, col, h, i))
    }

    fn start_rename(&mut self) {
        let Some((path, line, col, h, i)) = self.lsp_doc_position() else { return };
        let ed = &self.buffers[i].editor;
        let (ws, we) = ed.word_range_at(h);
        let seed = ed.rope.slice(ws..we).to_string();
        let id = self.lsp.as_mut().unwrap().request(
            "textDocument/prepareRename",
            json!({"textDocument": {"uri": path_to_uri(&path)}, "position": {"line": line, "character": col}}),
        );
        self.pend.insert(id, Pend::PrepareRename(path, line, col, seed));
    }

    /// `only`: restrict to code-action kinds (e.g. `["refactor"]`); `None` = everything (quick fixes too).
    fn request_code_actions(&mut self, only: Option<&'static [&'static str]>, title: &'static str) {
        let Some((path, ..)) = self.lsp_doc_position() else { return };
        let ed = &self.buffers[self.active].editor;
        let ((sl, sc), (el, ec)) = ed.selection_lsp();
        let diags: Vec<Value> = ed
            .diags
            .iter()
            .filter(|d| (d.sl, d.sc) <= (el, ec) && (d.el, d.ec) >= (sl, sc))
            .map(editor::lsp::diag_json)
            .collect();
        let id = self.lsp.as_mut().unwrap().request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": path_to_uri(&path)},
                "range": {"start": {"line": sl, "character": sc}, "end": {"line": el, "character": ec}},
                "context": match only {
                    Some(k) => json!({"diagnostics": diags, "triggerKind": 1, "only": k}),
                    None => json!({"diagnostics": diags, "triggerKind": 1}),
                }
            }),
        );
        self.pend.insert(id, Pend::CodeActions(title));
    }

    /// definition / references / implementation / type definition share one request shape.
    fn request_locations(&mut self, method: &str, what: &str, jump_single: bool, with_context: bool) {
        let Some((path, line, col, h, i)) = self.lsp_doc_position() else { return };
        let ed = &self.buffers[i].editor;
        let (ws, we) = ed.word_range_at(h);
        let symbol = ed.rope.slice(ws..we).to_string();
        let mut params = json!({
            "textDocument": {"uri": path_to_uri(&path)},
            "position": {"line": line, "character": col}
        });
        if with_context {
            params["context"] = json!({"includeDeclaration": true});
        }
        let id = self.lsp.as_mut().unwrap().request(method, params);
        self.pend.insert(id, Pend::Locations(format!("{what} `{symbol}`"), jump_single));
    }

    fn show_locations(&mut self, title: String, v: &Value, jump_single: bool, err: Option<String>) {
        let mut locs = editor::lsp::parse_locations(v);
        locs.sort();
        locs.dedup();
        if locs.is_empty() {
            self.status = err.unwrap_or_else(|| format!("{title}: nothing found"));
            return;
        }
        if locs.len() == 1 && jump_single {
            if let Some(path) = uri_to_path(&locs[0].0) {
                self.open_at(&path, locs[0].1, locs[0].2);
            }
            return;
        }
        let mut cache: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let mut items = vec![];
        for (uri, line, col) in locs {
            let Some(path) = uri_to_path(&uri) else { continue };
            let lines = cache.entry(path.clone()).or_insert_with(|| match self.buffers.iter().find(|b| b.path == path) {
                Some(b) => b.editor.text().lines().map(str::to_owned).collect(),
                None => std::fs::read_to_string(&path).map(|t| t.lines().map(str::to_owned).collect()).unwrap_or_default(),
            });
            let preview = lines.get(line).map(|l| l.trim().to_string()).unwrap_or_default();
            items.push(RefItem { path, line, col, preview });
        }
        let files = items.iter().map(|i| &i.path).collect::<std::collections::HashSet<_>>().len();
        self.status = format!("{title}: {} location(s) in {files} file(s)", items.len());
        self.refs = Some(Refs { title, items });
    }

    /// Semantic tokens, inlay hints and symbol highlights for the visible buffer, when due.
    fn lsp_background(&mut self) {
        let (Some(l), Some(b)) = (&mut self.lsp, self.buffers.get_mut(self.active)) else { return };
        if !b.editor.lsp_on {
            return;
        }
        let doc = json!({"uri": path_to_uri(&b.path)});
        if let Some(v) = b.editor.sem_due() {
            let id = l.request("textDocument/semanticTokens/full", json!({"textDocument": doc}));
            b.editor.sem.requested = Some(v);
            self.pend.insert(id, Pend::Semantic(b.path.clone(), v));
        }
        if let Some((a, z, v)) = b.editor.hints_due() {
            // the server rejects positions past the last line: end at the document end instead
            let (el, ec) = if z >= b.editor.line_count() { b.editor.lsp_pos(b.editor.len()) } else { (z, 0) };
            let id = l.request(
                "textDocument/inlayHint",
                json!({"textDocument": doc, "range": {"start": {"line": a, "character": 0}, "end": {"line": el, "character": ec}}}),
            );
            b.editor.hint_pending = Some((v, a, z));
            self.pend.insert(id, Pend::Hints(b.path.clone(), v, a, z));
        }
        if let Some(v) = b.editor.runnables_due() {
            let id = l.request("experimental/runnables", json!({"textDocument": doc, "position": null}));
            b.editor.runnables_pending = Some(v);
            self.pend.insert(id, Pend::Runnables(b.path.clone(), v));
        }
        let key = b.editor.hl_key();
        if let Some((line, col)) = b.editor.hl_due() {
            let id = l.request("textDocument/documentHighlight", json!({"textDocument": doc, "position": {"line": line, "character": col}}));
            self.pend.insert(id, Pend::DocHl(b.path.clone(), key));
        }
        let e = &b.editor;
        if e.sem.for_version != Some(e.version) || e.hints_due().is_some() || e.hint_cover.is_none() {
            self.ctx.request_repaint_after(Duration::from_millis(160));
        }
    }

    fn request_format_doc(&mut self) {
        let Some((path, ..)) = self.lsp_doc_position() else { return };
        let version = self.buffers[self.active].editor.version;
        let id = self.lsp.as_mut().unwrap().request(
            "textDocument/formatting",
            json!({"textDocument": {"uri": path_to_uri(&path)}, "options": {"tabSize": 4, "insertSpaces": true}}),
        );
        self.pend.insert(id, Pend::FormatDoc(path, version));
    }

    /// Client-side commands rust-analyzer attaches to code actions.
    fn run_server_command(&mut self, cmd: &Value) {
        match cmd["command"].as_str() {
            // e.g. after "Extract into variable": let the user name the new binding right away
            Some("rust-analyzer.rename") => self.start_rename(),
            Some("rust-analyzer.triggerParameterHints") => {
                if let Some(e) = self.ed() {
                    e.request_signature(1, None);
                }
            }
            _ => {}
        }
    }

    fn apply_action(&mut self, idx: usize) {
        let Some(pop) = self.actions.take() else { return };
        let Some(a) = pop.items.get(idx) else { return };
        if a.raw["edit"].is_object() {
            let ops = editor::lsp::parse_workspace_edit(&a.raw["edit"]);
            let (n, f) = self.apply_workspace_edit(ops);
            self.status = format!("{}: {n} edit(s) in {f} file(s) (unsaved)", a.title);
            let cmd = a.raw["command"].clone();
            self.run_server_command(&cmd);
        } else if let Some(l) = &mut self.lsp {
            let id = l.request("codeAction/resolve", a.raw.clone());
            self.pend.insert(id, Pend::Resolve);
        }
    }

    // ---------- project search sidebar ----------
    fn search_start(&mut self) {
        let sq = &mut self.sq;
        sq.search = None;
        sq.error = None;
        match build_regex(&sq.query, sq.case, sq.word, sq.regex) {
            Ok(re) => {
                let overlays = self
                    .buffers
                    .iter()
                    .filter(|b| b.editor.is_dirty())
                    .map(|b| (b.path.clone(), b.editor.text()))
                    .collect();
                if self.folder {
                    sq.search = Some(ProjectSearch::start(&self.root, re, &self.ctx, overlays));
                } else {
                    sq.error = Some("Open a folder to search in files".into());
                }
            }
            Err(e) => sq.error = (!e.is_empty()).then_some(e),
        }
    }

    /// Replace search matches in the whole project, one file, or one hit.
    /// Files are edited as (undoable, unsaved) buffers; use Save All to write them out.
    fn replace_in_project(&mut self, scope: RScope) {
        let Ok(re) = build_regex(&self.sq.query, self.sq.case, self.sq.word, self.sq.regex) else { return };
        let (repl, is_regex) = (self.sq.replace.clone(), self.sq.regex);
        let paths: Vec<PathBuf> = match &scope {
            RScope::All => self.sq.search.as_ref().map(|s| s.results.iter().map(|f| f.path.clone()).collect()).unwrap_or_default(),
            RScope::File(p) | RScope::Hit(p, ..) => vec![p.clone()],
        };
        let (mut total, mut files) = (0, 0);
        for p in paths {
            let Some(i) = self.open_background(&p) else { continue };
            let ed = &mut self.buffers[i].editor;
            let n = match &scope {
                RScope::Hit(_, line, a, b) => {
                    let ls = ed.line_start((*line).min(ed.line_count() - 1));
                    ed.replace_with(&re, &repl, is_regex, Some((ls + a, ls + b)))
                }
                _ => ed.replace_with(&re, &repl, is_regex, None),
            };
            if n > 0 {
                total += n;
                files += 1;
            }
        }
        self.status = format!("replaced {total} match(es) in {files} file(s) — unsaved, use Save All to write them");
        self.search_start();
    }

    fn search_view(&mut self, ui: &mut egui::Ui) -> Option<(PathBuf, usize, usize, usize)> {
        let mut goto = None;
        let ctx = ui.ctx().clone();
        let te = ui.add(egui::TextEdit::singleline(&mut self.sq.query).hint_text("Search").desired_width(f32::INFINITY));
        if std::mem::take(&mut self.sq.focus) {
            te.request_focus();
        }
        let mut changed = te.changed();
        let mut now = false;
        if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            now = true;
            te.request_focus();
        }
        if self.sq.show_replace {
            ui.add(egui::TextEdit::singleline(&mut self.sq.replace).hint_text("Replace").desired_width(f32::INFINITY));
        }
        ui.horizontal(|ui| {
            ui.toggle_value(&mut self.sq.show_replace, "⇄").on_hover_text("Toggle replace");
            changed |= ui.toggle_value(&mut self.sq.case, "Aa").on_hover_text("Match case").changed();
            changed |= ui.toggle_value(&mut self.sq.word, "ab").on_hover_text("Whole word").changed();
            changed |= ui.toggle_value(&mut self.sq.regex, ".*").on_hover_text("Regex").changed();
        });
        if changed {
            self.sq.changed_at = Some(Instant::now());
        }
        if let Some(t) = self.sq.changed_at {
            if now || t.elapsed() > Duration::from_millis(250) {
                self.sq.changed_at = None;
                self.search_start();
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else if now {
            self.search_start();
        }
        if let Some(e) = &self.sq.error {
            ui.colored_label(crate::theme::tk(0xf7, 0x76, 0x8e), e);
        }
        let root = self.root.clone();
        let show_replace = self.sq.show_replace;
        let mut rep: Option<RScope> = None;
        if let Some(s) = &mut self.sq.search {
            s.poll();
            let state = if s.done { "" } else { "  …searching" };
            let trunc = if s.truncated { format!("  (first {} shown)", search::MAX_HITS) } else { String::new() };
            ui.label(RichText::new(format!("{} results in {} files{trunc}{state}", s.total, s.results.len())).weak().small());
            if show_replace && s.total > 0 && s.done && ui.button(format!("Replace all {} in {} files", s.total, s.results.len())).clicked() {
                rep = Some(RScope::All);
            }
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                for f in &s.results {
                    let rel = f.path.strip_prefix(&root).unwrap_or(&f.path).display().to_string();
                    let id = egui::Id::unique(("search_file", &f.path));
                    let st = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
                    st.show_header(ui, |ui| {
                        ui.label(RichText::new(format!("{rel}  ({})", f.hits.len())).strong());
                        if show_replace && ui.small_button("↻").on_hover_text("Replace in this file").clicked() {
                            rep = Some(RScope::File(f.path.clone()));
                        }
                    })
                    .body(|ui| {
                        for h in &f.hits {
                            let chars: Vec<char> = h.preview.chars().collect();
                            let part = |a: usize, b: usize| chars[a.min(chars.len())..b.min(chars.len())].iter().collect::<String>();
                            let font = egui::FontId::monospace(12.0);
                            let fmt = |bg: Color32| egui::TextFormat { font_id: font.clone(), background: bg, color: crate::theme::tk(0xc0, 0xca, 0xf5), ..Default::default() };
                            let mut job = egui::text::LayoutJob::default();
                            job.append(&format!("{:>4}  ", h.line + 1), 0.0, egui::TextFormat { font_id: font.clone(), color: Color32::GRAY, ..Default::default() });
                            job.append(&part(0, h.pstart), 0.0, fmt(Color32::TRANSPARENT));
                            job.append(&part(h.pstart, h.pend), 0.0, fmt(Color32::from_rgba_unmultiplied(0xe0, 0xaf, 0x68, 110)));
                            job.append(&part(h.pend, chars.len()), 0.0, fmt(Color32::TRANSPARENT));
                            ui.horizontal(|ui| {
                                if show_replace && ui.small_button("↻").on_hover_text("Replace this match").clicked() {
                                    rep = Some(RScope::Hit(f.path.clone(), h.line, h.start, h.end));
                                }
                                if ui.selectable_label(false, job).clicked() {
                                    goto = Some((f.path.clone(), h.line, h.start, h.end));
                                }
                            });
                        }
                    });
                }
            });
        }
        if let Some(scope) = rep {
            self.replace_in_project(scope);
        }
        goto
    }

    // ---------- popups owned by the app ----------
    fn draw_popups(&mut self, ctx: &egui::Context, apply: &mut Option<usize>) {
        let at = self
            .buffers
            .get(self.active)
            .and_then(|b| b.editor.caret_screen)
            .unwrap_or(egui::pos2(300.0, 200.0));
        // ▶ in the gutter opens the run menu
        if let Some((i, pos)) = self.ed().and_then(|e| e.gutter_run.take()) {
            self.run_menu = Some((i, pos, Instant::now()));
        }
        let mut chosen: Option<(usize, u8)> = None;
        if let Some((i, pos, opened)) = self.run_menu {
            let short = self.buffers.get(self.active).and_then(|b| b.editor.runnables.get(i)).map(|r| r.short());
            match short {
                Some(short) => {
                    let area = egui::Area::new(egui::Id::unique("run_menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            if ui.button(format!("▶  Run '{short}'")).clicked() {
                                chosen = Some((i, 0));
                            }
                            if ui.button(format!("🐞  Debug '{short}'")).clicked() {
                                chosen = Some((i, 1));
                            }
                            if ui.button(format!("⏱  Profile '{short}'")).clicked() {
                                chosen = Some((i, 2));
                            }
                        });
                    });
                    let clicked_away = ctx.input(|i| i.pointer.primary_clicked())
                        && ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| !area.response.rect.contains(p))
                        && opened.elapsed() > Duration::from_millis(250);
                    if clicked_away || ctx.input(|i| i.key_pressed(Key::Escape)) {
                        self.run_menu = None;
                    }
                }
                None => self.run_menu = None,
            }
        }
        if let Some((i, mode)) = chosen {
            self.run_menu = None;
            let r = self.buffers.get(self.active).and_then(|b| b.editor.runnables.get(i).cloned());
            match mode {
                2 => self.launch_profile(r),
                m => self.launch(r, m == 1),
            }
        }
        let mut rename_commit = None;
        let mut rename_cancel = false;
        if let Some(r) = &mut self.rename {
            egui::Area::new(egui::Id::unique("rename_box")).order(egui::Order::Foreground).fixed_pos(at).show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new("Rename symbol — Enter to apply, Esc to cancel").weak().small());
                    let out = egui::TextEdit::singleline(&mut r.text).desired_width(280.0).show(ui);
                    if std::mem::take(&mut r.focus) {
                        out.response.request_focus();
                        let mut st = out.state.clone();
                        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(r.text.chars().count()),
                        )));
                        st.store(ctx, out.response.id);
                    }
                    if out.response.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Enter)) {
                            rename_commit = Some((r.line, r.col, r.text.clone(), r.orig.clone()));
                        } else {
                            rename_cancel = true;
                        }
                    }
                    if ui.input(|i| i.key_pressed(Key::Escape)) {
                        rename_cancel = true;
                    }
                });
            });
        }
        if rename_cancel {
            self.rename = None;
            self.focus_editor = true;
        }
        if let Some((line, col, new, orig)) = rename_commit {
            self.rename = None;
            self.focus_editor = true;
            if !new.is_empty() && new != orig {
                if let (Some(b), Some(l)) = (self.buffers.get(self.active), &mut self.lsp) {
                    let id = l.request(
                        "textDocument/rename",
                        json!({"textDocument": {"uri": path_to_uri(&b.path)}, "position": {"line": line, "character": col}, "newName": new}),
                    );
                    self.pend.insert(id, Pend::Rename);
                }
            }
        }
        if let Some(a) = &self.actions {
            egui::Area::new(egui::Id::unique("actions_popup")).order(egui::Order::Foreground).fixed_pos(at).show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(format!("{} — ↑↓ Enter", a.title)).weak().small());
                    for (i, it) in a.items.iter().enumerate() {
                        let icon = match it.kind.as_str() {
                            k if k.starts_with("quickfix") => "💡",
                            k if k.starts_with("refactor.extract") => "✂",
                            k if k.starts_with("refactor.inline") => "⤵",
                            k if k.starts_with("refactor.rewrite") => "✏",
                            _ => "🔧",
                        };
                        if ui.selectable_label(i == a.selected, format!("{icon} {}", it.title)).clicked() {
                            *apply = Some(i);
                        }
                    }
                });
            });
        }
    }

    // ---------- run / debug ----------
    fn run_at_cursor(&mut self, debug: bool) {
        let r = self.buffers.get(self.active).and_then(|b| {
            let l = b.editor.line_of(b.editor.sels.last().unwrap().head);
            b.editor.runnable_at(l).map(|i| b.editor.runnables[i].clone())
        });
        self.launch(r, debug);
    }

    /// Run in the terminal, or build + debug. `None` = the project's default binary.
    fn launch(&mut self, r: Option<Runnable>, debug: bool) {
        if debug {
            let (spec, title) = match &r {
                Some(r) => {
                    let cwd = r.cwd.as_ref().map(PathBuf::from).unwrap_or_else(|| self.root.clone());
                    let mut env = r.env.clone();
                    if !env.iter().any(|(k, _)| k == "CARGO_MANIFEST_DIR") {
                        env.push(("CARGO_MANIFEST_DIR".into(), cwd.to_string_lossy().into_owned()));
                    }
                    (BuildSpec { cargo_args: r.build_args(), run_args: r.exec_args.clone(), cwd, env }, r.short())
                }
                None => (BuildSpec { cargo_args: vec!["build".into()], run_args: vec![], cwd: self.root.clone(), env: vec![] }, "project".into()),
            };
            self.save_all();
            self.show_debug = true;
            let bps = self.all_breakpoints();
            self.dbg.start(spec, &title, bps);
        } else {
            let (cargo_args, exec_args, cwd, env) = match &r {
                Some(r) => (r.cargo_args.clone(), r.exec_args.clone(), r.cwd.clone(), r.env.clone()),
                None => (vec!["run".to_string()], vec![], None, vec![]),
            };
            let mut cmd = String::new();
            for (k, v) in &env {
                cmd.push_str(&format!("{k}={} ", shell_quote(v)));
            }
            cmd.push_str("cargo");
            for a in &cargo_args {
                cmd.push(' ');
                cmd.push_str(&shell_quote(a));
            }
            if !exec_args.is_empty() {
                cmd.push_str(" --");
                for a in &exec_args {
                    cmd.push(' ');
                    cmd.push_str(&shell_quote(a));
                }
            }
            if let Some(c) = cwd.filter(|c| Path::new(c) != self.root) {
                cmd = format!("cd {} && {cmd}", shell_quote(&c));
            }
            self.run_in_terminal(&cmd);
        }
    }

    fn profile_at_cursor(&mut self) {
        let r = self.buffers.get(self.active).and_then(|b| {
            let l = b.editor.line_of(b.editor.sels.last().unwrap().head);
            b.editor.runnable_at(l).map(|i| b.editor.runnables[i].clone())
        });
        self.launch_profile(r);
    }

    /// Build optimized with debug info, run under the sampler, show a flame graph.
    fn launch_profile(&mut self, r: Option<Runnable>) {
        let (spec, title) = match &r {
            Some(r) => {
                let cwd = r.cwd.as_ref().map(PathBuf::from).unwrap_or_else(|| self.root.clone());
                let mut env = r.env.clone();
                if !env.iter().any(|(k, _)| k == "CARGO_MANIFEST_DIR") {
                    env.push(("CARGO_MANIFEST_DIR".into(), cwd.to_string_lossy().into_owned()));
                }
                (BuildSpec { cargo_args: r.profile_args(), run_args: r.exec_args.clone(), cwd, env }, r.short())
            }
            None => (BuildSpec { cargo_args: vec!["build".into(), "--release".into()], run_args: vec![], cwd: self.root.clone(), env: vec![] }, "project".into()),
        };
        self.save_all();
        self.show_profile = true;
        self.prof.start(spec, &title);
    }

    fn profile_panel(&mut self, ui: &mut egui::Ui) {
        let mut jump = None;
        let mut close = false;
        egui::Panel::bottom("profile").show_separator_line(false).frame(card(0, 4)).resizable(true).default_size(340.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("⏱ Profile — {}", self.prof.title)).strong());
                let status = match self.prof.phase {
                    RunPhase::Building => "building (release + debug info)…",
                    RunPhase::Running => "running under the sampler…",
                    RunPhase::Symbolizing => "symbolizing…",
                    RunPhase::Done => "",
                    RunPhase::Failed => "failed",
                    RunPhase::Idle => "",
                };
                ui.label(RichText::new(status).weak());
                if self.prof.phase == RunPhase::Running {
                    ui.label(RichText::new(format!("{:.0}s", self.prof.started.elapsed().as_secs_f32())).weak());
                    if ui.button("⏹ Stop & show results").on_hover_text("snapshot what has been sampled so far, then stop the program").clicked() {
                        self.prof.stop_and_show();
                    }
                }
                if self.prof.busy() && ui.button("Cancel").clicked() {
                    self.prof.cancel();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("×").clicked() {
                        close = true;
                    }
                });
            });
            ui.separator();
            match self.prof.phase {
                RunPhase::Done => {
                    if let Some(p) = &self.prof.profile {
                        jump = self.prof_view.ui(ui, p, &self.root, &self.prof.console);
                    }
                }
                _ => {
                    if let Some(e) = &self.prof.error {
                        ui.colored_label(crate::theme::tk(0xf7, 0x76, 0x8e), e);
                    }
                    egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            for l in &self.prof.console {
                                ui.label(RichText::new(l).monospace().size(12.0));
                            }
                        });
                    });
                }
            }
        });
        if close {
            self.prof.cancel();
            self.prof.phase = RunPhase::Idle;
        }
        if let Some((path, line)) = jump {
            self.open_at(&path, line, 0);
        }
    }

    fn all_breakpoints(&self) -> HashMap<PathBuf, Vec<usize>> {
        self.buffers
            .iter()
            .map(|b| (b.path.clone(), b.editor.breakpoint_lines()))
            .filter(|(_, l)| !l.is_empty())
            .collect()
    }

    fn clear_debug_lines(&mut self) {
        for b in &mut self.buffers {
            b.editor.debug_line = None;
        }
    }

    fn show_frame_source(&mut self) {
        self.clear_debug_lines();
        let Some(f) = self.dbg.frames.get(self.dbg.selected).cloned() else { return };
        if let Some(p) = f.path.filter(|p| p.exists()) {
            self.open(&p);
            if let Some(e) = self.ed() {
                e.debug_line = Some(f.line);
                let at = e.line_start(f.line.min(e.line_count() - 1));
                e.set_caret(at, false);
            }
        }
    }

    fn poll_debug(&mut self) {
        for n in self.dbg.poll() {
            match n {
                Notice::Stopped { .. } => {
                    self.show_debug = true;
                    self.show_frame_source();
                }
                Notice::Running => self.clear_debug_lines(),
                Notice::Ended(msg) => {
                    self.clear_debug_lines();
                    self.status = format!("debug: {msg}");
                }
                Notice::Hover { path, pos, text } => {
                    if let Some(b) = self.buffers.iter_mut().find(|b| b.path == path) {
                        b.editor.hover.text = Some((pos, text));
                    }
                }
            }
        }
        if self.dbg.active() {
            for b in &self.buffers {
                let lines = b.editor.breakpoint_lines();
                if !lines.is_empty() || self.dbg.sent.contains_key(&b.path) {
                    self.dbg.set_breakpoints(&b.path, lines);
                }
            }
        } else if self.dbg.phase == Phase::Ended {
            self.clear_debug_lines();
        }
    }

    fn debug_panel(&mut self, ui: &mut egui::Ui) {
        let mut show_frame = None;
        let mut close = false;
        egui::Panel::bottom("debug").show_separator_line(false).frame(card(0, 4)).resizable(true).default_size(250.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("🐞 {}", self.dbg.title)).strong());
                let phase = match self.dbg.phase {
                    Phase::Building => "building…",
                    Phase::Launching => "starting…",
                    Phase::Running => "running",
                    Phase::Stopped => "paused",
                    Phase::Ended => "finished",
                    Phase::Idle => "",
                };
                ui.label(RichText::new(phase).weak());
                ui.separator();
                let stopped = self.dbg.is_stopped();
                ui.add_enabled_ui(stopped, |ui| {
                    if ui.button("▶ Continue").on_hover_text("F5").clicked() {
                        self.dbg.resume();
                    }
                    if ui.button("➜ Over").on_hover_text("F10").clicked() {
                        self.dbg.step_over();
                    }
                    if ui.button("⤵ Into").on_hover_text("F11").clicked() {
                        self.dbg.step_in();
                    }
                    if ui.button("⤴ Out").on_hover_text("Shift+F11").clicked() {
                        self.dbg.step_out();
                    }
                });
                if self.dbg.phase == Phase::Running && ui.button("⏸ Pause").clicked() {
                    self.dbg.pause();
                }
                if self.dbg.active() && ui.button("⏹ Stop").on_hover_text("Shift+F5").clicked() {
                    self.dbg.stop();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("×").on_hover_text("Close panel (stops the session)").clicked() {
                        close = true;
                    }
                });
            });
            ui.separator();
            let h = ui.available_height();
            ui.columns(3, |cols| {
                // call stack + watches
                cols[0].label(RichText::new("Call stack").strong().small());
                let frames = self.dbg.frames.clone();
                egui::ScrollArea::vertical().id_salt("dbg_stack").max_height(h * 0.55).show(&mut cols[0], |ui| {
                    for (i, f) in frames.iter().enumerate() {
                        let loc = f
                            .path
                            .as_ref()
                            .map(|p| format!("  {}:{}", p.file_name().unwrap_or_default().to_string_lossy(), f.line + 1))
                            .unwrap_or_default();
                        let short = f.name.rsplit("::").take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("::");
                        if ui.selectable_label(i == self.dbg.selected, format!("{short}{loc}")).clicked() {
                            show_frame = Some(i);
                        }
                    }
                });
                cols[0].separator();
                cols[0].label(RichText::new("Watch").strong().small());
                let mut remove = None;
                for (i, (e, v)) in self.dbg.watches.iter().enumerate() {
                    cols[0].horizontal(|ui| {
                        if ui.small_button("×").clicked() {
                            remove = Some(i);
                        }
                        ui.label(RichText::new(format!("{e} = {}", v.as_deref().unwrap_or("…"))).monospace().size(12.0));
                    });
                }
                if let Some(i) = remove {
                    self.dbg.watches.remove(i);
                }
                let w = cols[0].add(egui::TextEdit::singleline(&mut self.watch_input).hint_text("add watch expression").desired_width(f32::INFINITY));
                if w.lost_focus() && cols[0].input(|i| i.key_pressed(Key::Enter)) && !self.watch_input.trim().is_empty() {
                    let e = std::mem::take(&mut self.watch_input);
                    self.dbg.add_watch(e);
                    w.request_focus();
                }
                // variables
                cols[1].label(RichText::new("Variables").strong().small());
                let scopes = self.dbg.scopes.clone();
                egui::ScrollArea::vertical().id_salt("dbg_vars").auto_shrink([false; 2]).show(&mut cols[1], |ui| {
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        if scopes.is_empty() {
                            ui.label(RichText::new(if self.dbg.is_stopped() { "…" } else { "not paused" }).weak());
                        }
                        for (name, vref) in scopes {
                            ui.label(RichText::new(name).weak().small());
                            var_tree(ui, &mut self.dbg, vref);
                        }
                    });
                });
                // console
                cols[2].label(RichText::new("Console").strong().small());
                let ch = (h - 52.0).max(40.0);
                egui::ScrollArea::vertical().id_salt("dbg_console").stick_to_bottom(true).max_height(ch).auto_shrink([false, true]).show(&mut cols[2], |ui| {
                  ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    for (k, l) in &self.dbg.console {
                        let col = match k {
                            Con::Build => crate::theme::tk(0x7a, 0x84, 0xad),
                            Con::Debugger => crate::theme::tk(0x7d, 0xcf, 0xff),
                            Con::Program => crate::theme::tk(0xc0, 0xca, 0xf5),
                            Con::Input => crate::theme::tk(0xe0, 0xaf, 0x68),
                            Con::Error => crate::theme::tk(0xf7, 0x76, 0x8e),
                        };
                        ui.label(RichText::new(l).monospace().size(12.0).color(col));
                    }
                  });
                });
                let c = cols[2].add(egui::TextEdit::singleline(&mut self.console_input).hint_text(crate::debug::repl_hint()).desired_width(f32::INFINITY));
                if c.lost_focus() && cols[2].input(|i| i.key_pressed(Key::Enter)) && !self.console_input.trim().is_empty() {
                    let e = std::mem::take(&mut self.console_input);
                    self.dbg.evaluate_repl(e);
                    c.request_focus();
                }
            });
        });
        if close {
            self.dbg.stop();
            self.dbg.phase = Phase::Idle;
            self.clear_debug_lines();
        }
        if let Some(i) = show_frame {
            self.dbg.select_frame(i);
            self.show_frame_source();
        }
    }

    fn run_in_terminal(&mut self, cmd: &str) {
        self.save_all();
        self.show_term = true;
        self.focus_term = true;
        if let Some(t) = self.terms.get(self.term_active) {
            t.write(&format!("{cmd}\r"));
        }
    }

    fn git_color(&self, p: &Path, is_dir: bool) -> Option<Color32> {
        let t = theme::theme();
        let c = |d: (u8, u8, u8), l: (u8, u8, u8)| {
            if t.light { Color32::from_rgb(l.0, l.1, l.2) } else { t.adapt(Color32::from_rgb(d.0, d.1, d.2)) }
        };
        Some(match self.git.status(p, is_dir)? {
            'M' | 'R' => c((0xe0, 0xaf, 0x68), (0x8f, 0x5e, 0x15)),
            'A' | '?' => c((0x9e, 0xce, 0x6a), (0x3a, 0x7d, 0x1e)),
            'D' => c((0xf7, 0x76, 0x8e), (0xc0, 0x30, 0x40)),
            _ => c((0xff, 0x9e, 0x64), (0xb0, 0x50, 0x10)),
        })
    }

    fn entry_menu(&mut self, ui: &mut egui::Ui, path: &Path, is_dir: bool) {
        let dir = if is_dir { path.to_path_buf() } else { path.parent().unwrap_or(&self.root).to_path_buf() };
        let mut dlg = None;
        if ui.button("📄 New File…").clicked() {
            dlg = Some((ExOp::New { dir: dir.clone(), folder: false }, String::new()));
        }
        if ui.button("📁 New Folder…").clicked() {
            dlg = Some((ExOp::New { dir, folder: true }, String::new()));
        }
        if path != self.root {
            ui.separator();
            if ui.button("✏ Rename…").clicked() {
                let n = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                dlg = Some((ExOp::Rename(path.to_path_buf()), n));
            }
            if ui.button("🗑 Delete…").clicked() {
                dlg = Some((ExOp::Delete(path.to_path_buf()), String::new()));
            }
        }
        ui.separator();
        if ui.button("📋 Copy Path").clicked() {
            ui.ctx().copy_text(path.display().to_string());
        }
        if let Some((op, text)) = dlg {
            self.ex = Some(ExDialog { op, text, focus: true, error: None });
            ui.close();
        }
    }

    fn tree(&mut self, ui: &mut egui::Ui, dir: &Path, depth: usize, to_open: &mut Option<PathBuf>) {
        let mut entries: Vec<_> = match std::fs::read_dir(dir) {
            Ok(rd) => rd.flatten().collect(),
            Err(_) => return,
        };
        entries.sort_by_key(|e| (!e.path().is_dir(), e.file_name().to_string_lossy().to_lowercase()));
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "target" {
                continue;
            }
            let p = e.path();
            let is_dir = p.is_dir();
            let col = self.git_color(&p, is_dir);
            let mut text = RichText::new(format!("{} {name}", if is_dir { "📁" } else { "📄" }));
            if let Some(c) = col {
                text = text.color(c);
            }
            if is_dir {
                let r = egui::CollapsingHeader::new(text).id_salt(&p).show(ui, |ui| self.tree(ui, &p, depth + 1, to_open));
                r.header_response.context_menu(|ui| self.entry_menu(ui, &p, true));
            } else {
                let sel = self.buffers.get(self.active).is_some_and(|b| b.path == p);
                let r = ui.selectable_label(sel, text);
                if r.clicked() {
                    *to_open = Some(p.clone());
                }
                r.context_menu(|ui| self.entry_menu(ui, &p, false));
            }
        }
    }

    // ---------- explorer file operations ----------
    fn relocate_buffers(&mut self, old: &Path, new: &Path) {
        for i in 0..self.buffers.len() {
            let Ok(rest) = self.buffers[i].path.strip_prefix(old).map(Path::to_path_buf) else { continue };
            let old_path = self.buffers[i].path.clone();
            if let (Some(l), true) = (&self.lsp, self.buffers[i].editor.lsp_on) {
                l.notify("textDocument/didClose", json!({"textDocument": {"uri": path_to_uri(&old_path)}}));
            }
            self.diags.remove(&old_path);
            self.buffers[i].path = new.join(rest);
            self.buffers[i].editor.lsp_on = false;
            self.lsp_open(i);
        }
    }

    fn drop_buffers_under(&mut self, p: &Path) {
        while let Some(i) = self.buffers.iter().position(|b| b.path.starts_with(p)) {
            self.diags.remove(&self.buffers[i].path.clone());
            self.close_buffer(i);
        }
    }

    fn files_changed(&mut self) {
        self.palette.set_root(&self.root.clone());
        let ctx = self.ctx.clone();
        self.git.reset();
        if self.folder {
            self.git.refresh(&self.root, &ctx);
        }
    }

    fn do_explorer_op(&mut self, op: &ExOp, text: &str) -> Result<(), String> {
        let name = text.trim();
        match op {
            ExOp::New { dir, folder } => {
                if name.is_empty() {
                    return Err("enter a name".into());
                }
                let path = dir.join(name);
                if !path.starts_with(dir) || name.starts_with('/') || name.split('/').any(|c| c == "..") {
                    return Err("name must stay inside the folder".into());
                }
                if path.exists() {
                    return Err(format!("{name} already exists"));
                }
                if *folder {
                    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
                } else {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
                    self.open(&path);
                }
                self.status = format!("created {}", path.display());
            }
            ExOp::Rename(old) => {
                if name.is_empty() || name.contains('/') {
                    return Err("enter a plain file name".into());
                }
                let new = old.with_file_name(name);
                if new == *old {
                    return Ok(());
                }
                if new.exists() {
                    return Err(format!("{name} already exists"));
                }
                std::fs::rename(old, &new).map_err(|e| e.to_string())?;
                self.relocate_buffers(old, &new);
                self.status = format!("renamed to {name}");
            }
            ExOp::Delete(p) => {
                let r = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
                r.map_err(|e| e.to_string())?;
                self.drop_buffers_under(p);
                self.status = format!("deleted {}", p.display());
            }
        }
        self.files_changed();
        Ok(())
    }

    fn explorer_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.ex.take() else { return };
        let title = match &d.op {
            ExOp::New { folder: false, .. } => "New File",
            ExOp::New { folder: true, .. } => "New Folder",
            ExOp::Rename(_) => "Rename",
            ExOp::Delete(_) => "Delete",
        };
        let (mut ok, mut cancel) = (false, ctx.input(|i| i.key_pressed(Key::Escape)));
        egui::Window::new(title).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, -80.0]).show(ctx, |ui| {
            match &d.op {
                ExOp::New { dir, .. } => {
                    ui.label(RichText::new(format!("in {}", dir.strip_prefix(&self.root).map_or(".".into(), |r| format!("./{}", r.display())))).weak());
                }
                ExOp::Rename(p) => {
                    ui.label(RichText::new(p.display().to_string()).weak());
                }
                ExOp::Delete(p) => {
                    let what = if p.is_dir() { "folder and everything in it" } else { "file" };
                    ui.label(format!("Delete this {what}?"));
                    ui.label(RichText::new(p.display().to_string()).strong());
                    ui.label(RichText::new("This cannot be undone.").weak());
                }
            }
            if !matches!(d.op, ExOp::Delete(_)) {
                let r = ui.add(egui::TextEdit::singleline(&mut d.text).desired_width(320.0));
                if d.focus {
                    r.request_focus();
                    d.focus = false;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    ok = true;
                }
            }
            if let Some(e) = &d.error {
                ui.colored_label(crate::theme::tk(0xf7, 0x76, 0x8e), e);
            }
            ui.horizontal(|ui| {
                let label = if matches!(d.op, ExOp::Delete(_)) { "Delete" } else { "OK" };
                if ui.button(label).clicked() {
                    ok = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if cancel {
            return;
        }
        if ok {
            match self.do_explorer_op(&d.op, &d.text) {
                Ok(()) => return,
                Err(e) => d.error = Some(e),
            }
        }
        self.ex = Some(d);
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let before = (self.settings.kind, self.settings.font, self.settings.inlay_hints, self.settings.native_titlebar);
        let mut keys_changed = false;
        egui::Window::new("Settings").open(&mut open).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_TOP).default_pos(ctx.content_rect().center_top() + egui::vec2(0.0, 70.0)).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.horizontal(|ui| {
                for (t, name) in prefs::Tab::ALL {
                    ui.selectable_value(&mut self.prefs.tab, t, name);
                }
            });
            ui.separator();
            match self.prefs.tab {
                prefs::Tab::General => {
                    egui::Grid::new("settings").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                        ui.label("Theme");
                        ui.horizontal(|ui| {
                            for k in theme::Kind::ALL {
                                ui.selectable_value(&mut self.settings.kind, k, k.label());
                            }
                        });
                        ui.end_row();
                        ui.label("Font size");
                        ui.add(egui::Slider::new(&mut self.settings.font, 8.0..=32.0).step_by(1.0));
                        ui.end_row();
                        ui.label("Inlay hints");
                        ui.checkbox(&mut self.settings.inlay_hints, "");
                        ui.end_row();
                        ui.label("Native title bar");
                        ui.checkbox(&mut self.settings.native_titlebar, "").on_hover_text("Use the desktop's title bar instead of rusted's built-in one");
                        ui.end_row();
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("Saved to ~/.config/rusted/settings.json").weak().small());
                }
                prefs::Tab::Keys => keys_changed = self.prefs.keys_ui(ui, &mut self.keymap),
                prefs::Tab::Deps => self.prefs.deps_ui(ui, ctx),
                prefs::Tab::About => prefs::about_ui(ui),
            }
        });
        self.show_settings = open;
        if keys_changed {
            self.keymap.save();
            self.keymap.publish();
        }
        if let Some(cmd) = self.prefs.run.take() {
            if self.terms.is_empty() {
                self.new_terminal(ctx);
            }
            self.bottom = Bottom::Terminal;
            self.run_in_terminal(&cmd);
        }
        if before.3 != self.settings.native_titlebar {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(self.settings.native_titlebar));
        }
        if before != (self.settings.kind, self.settings.font, self.settings.inlay_hints, self.settings.native_titlebar) {
            self.apply_settings();
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.check_disk();
        // ---- keyboard: VS Code style chords (most specific first) ----
        let term_focused = self.show_term && self.bottom == Bottom::Terminal && self.terms.get(self.term_active).is_some_and(|t| t.focused);
        let mut cmds: Vec<Cmd> = vec![];
        if self.prefs.capture_key(&ctx, &mut self.keymap) {
            self.keymap.save();
            self.keymap.publish();
        }
        if !self.prefs.recording() {
            for (k, cmd) in self.keymap.chords() {
                if term_focused && k.yields_to_terminal(cmd) {
                    continue; // Ctrl+F, Ctrl+B, ... belong to the shell
                }
                if chord(&ctx, k.ctrl, k.shift, k.alt, k.key) {
                    cmds.push(cmd);
                }
            }
        }
        // Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+PageDown / Ctrl+PageUp: cycle tabs
        let n = self.buffers.len();
        if n > 1 {
            let fwd = chord(&ctx, true, false, false, Key::Tab) || chord(&ctx, true, false, false, Key::PageDown);
            let back = chord(&ctx, true, true, false, Key::Tab) || chord(&ctx, true, false, false, Key::PageUp);
            if fwd || back {
                self.active = if fwd { (self.active + 1) % n } else { (self.active + n - 1) % n };
                self.focus_editor = true;
            }
        }
        // F3 / Shift+F3: next / previous match of the last search
        let (next, prev) = (chord(&ctx, false, false, false, Key::F3), chord(&ctx, false, true, false, Key::F3));
        if next || prev {
            if let Some(e) = self.ed() {
                if !e.find.query.is_empty() {
                    e.find_step(next);
                }
            }
        }
        // quick-fix popup keys must be consumed before the editor sees them
        let mut apply_idx: Option<usize> = None;
        if let Some(a) = &mut self.actions {
            let n = a.items.len();
            let (up, down, enter, esc, typed) = ctx.input_mut(|i| {
                let r = (
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, Key::Enter),
                    i.consume_key(egui::Modifiers::NONE, Key::Escape),
                    i.events.iter().any(|e| matches!(e, egui::Event::Text(_))),
                );
                r
            });
            if up {
                a.selected = (a.selected + n - 1) % n;
            }
            if down {
                a.selected = (a.selected + 1) % n;
            }
            if enter {
                apply_idx = Some(a.selected);
            }
            if esc || typed {
                self.actions = None;
            }
        }
        for c in cmds {
            self.run_cmd(c);
        }
        self.poll_lsp();
        if self.folder {
            self.git.poll(&self.root.clone(), &ctx);
        }
        if ctx.input(|i| i.viewport().close_requested()) || self.session_saved.elapsed() > Duration::from_secs(15) {
            self.save_session();
        }
        self.poll_debug();
        self.prof.poll();
        self.tests.poll();

        let th = theme::theme();
        let (n_err, n_warn) = self.diags.values().flatten().fold((0, 0), |(e, w), d| match d.severity {
            1 => (e + 1, w),
            2 => (e, w + 1),
            _ => (e, w),
        });
        let custom_titlebar = !self.settings.native_titlebar;
        egui::Panel::top("toolbar").frame(bar(5)).show_separator_line(false).show(ui, |ui| {
            if custom_titlebar {
                // the bar doubles as the window title bar: empty space drags, double-click maximizes.
                // Registered before the buttons, so the buttons on top still get their clicks.
                let area = ui.max_rect().expand2(egui::vec2(12.0, 5.0));
                let bg = ui.interact(area, egui::Id::unique("titlebar"), egui::Sense::click_and_drag());
                if bg.double_clicked() {
                    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                } else if bg.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
            }
            ui.horizontal(|ui| {
                ui.add(egui::Image::new((prefs::app_icon(&ctx).id(), egui::vec2(18.0, 18.0))));
                ui.add_space(2.0);
                let (pick, menus_end) = self.menu_bar(ui);
                // command center: VS Code's search pill in the middle, opens Go to File
                let name = if self.folder { self.root.file_name().map_or("rusted".into(), |n| n.to_string_lossy().into_owned()) } else { "rusted".into() };
                let full = ui.max_rect();
                let w = (full.width() * 0.32).clamp(160.0, 420.0);
                let pill = egui::Rect::from_center_size(egui::pos2(full.center().x, full.center().y), egui::vec2(w, 24.0));
                let right_reserved = if custom_titlebar { 3.0 * 38.0 + 16.0 } else { 16.0 };
                if pill.left() > menus_end + 12.0 && pill.right() < full.right() - right_reserved {
                    let keys = keymap::label(Cmd::QuickOpen);
                    let text = RichText::new(format!("🔍  {name}")).color(th.weak);
                    let r = ui.put(pill, egui::Button::new(text).fill(th.raised).stroke(egui::Stroke::new(1.0, th.border)).corner_radius(6));
                    if r.on_hover_text(format!("Go to file ({keys}), > for commands")).clicked() {
                        self.run_cmd(Cmd::QuickOpen);
                    }
                }
                if let Some(c) = pick {
                    self.run_cmd(c);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if custom_titlebar {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        if win_button(ui, "🗙", true).on_hover_text("Close").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                        if win_button(ui, if max { "🗗" } else { "🗖" }, false).on_hover_text(if max { "Restore" } else { "Maximize" }).clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                        }
                        if win_button(ui, "🗕", false).on_hover_text("Minimize").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }
                    }
                });
            });
        });

        egui::Panel::bottom("status").frame(bar(3)).show_separator_line(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                let ready = self.progress.is_empty();
                let dot = if ready { th.adapt(egui::Color32::from_rgb(0x9e, 0xce, 0x6a)) } else { th.adapt(egui::Color32::from_rgb(0xe0, 0xaf, 0x68)) };
                ui.label(RichText::new("●").color(dot).small());
                match self.progress.values().next() {
                    Some(p) => ui.label(RichText::new(p).color(th.weak)),
                    None if self.status.is_empty() => ui.label(RichText::new("Ready").color(th.weak)),
                    None => ui.label(RichText::new(&self.status).color(th.weak)),
                };
                if !self.git.branch().is_empty() {
                    ui.separator();
                    let n = self.git.changes();
                    ui.label(RichText::new(format!("⎇ {}{}", self.git.branch(), if n > 0 { format!("  ±{n}") } else { String::new() })).color(th.weak));
                }
                ui.separator();
                ui.label(RichText::new(format!("⛔ {n_err}  ⚠ {n_warn}")).color(th.weak));
                if self.lsp.is_none() {
                    ui.separator();
                    ui.label(RichText::new("no rust-analyzer").color(th.weak));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(b) = self.buffers.get(self.active) {
                        let e = &b.editor;
                        let s = *e.sels.last().unwrap();
                        let lang = match b.path.extension().and_then(|x| x.to_str()) {
                            Some("rs") => "Rust".to_string(),
                            Some("toml") => "TOML".into(),
                            Some("md") => "Markdown".into(),
                            Some("json") => "JSON".into(),
                            Some(x) => x.to_uppercase(),
                            None => "Text".into(),
                        };
                        let crlf = e.text_for_save().contains("\r\n");
                        for t in [lang.as_str(), if crlf { "CRLF" } else { "LF" }, "UTF-8", "Spaces: 4"] {
                            ui.label(RichText::new(t).color(th.weak));
                            ui.separator();
                        }
                        let sel = if s.is_empty() { String::new() } else { format!("  ({} selected)", s.end() - s.start()) };
                        let multi = if e.sels.len() > 1 { format!("  [{} cursors]", e.sels.len()) } else { String::new() };
                        ui.label(RichText::new(format!("Ln {}, Col {}{sel}{multi}", e.line_of(s.head) + 1, e.col_of(s.head) + 1)).color(th.weak));
                    }
                });
            });
        });

        egui::Panel::left("activity").exact_size(48.0).resizable(false).show_separator_line(false).frame(egui::Frame::new().fill(th.chrome).inner_margin(egui::Margin::symmetric(5, 2))).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            for (side, icon, tip) in [(Side::Explorer, "📁", "Explorer"), (Side::Search, "🔎", "Search (Ctrl+Shift+F)")] {
                if rail_button(ui, icon, tip, self.show_sidebar && self.side == side).clicked() {
                    if self.show_sidebar && self.side == side {
                        self.show_sidebar = false;
                    } else {
                        self.show_sidebar = true;
                        self.side = side;
                    }
                }
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                if rail_button(ui, "⚙", "Settings (Ctrl+,)", self.show_settings).clicked() {
                    self.show_settings = !self.show_settings;
                }
                if rail_button(ui, "⌨", "Terminal (Ctrl+`)", self.show_term && self.bottom == Bottom::Terminal).clicked() {
                    self.run_cmd(Cmd::ToggleTerminal);
                }
                if rail_button(ui, "☑", "Tests", self.show_term && self.bottom == Bottom::Tests).clicked() {
                    self.run_cmd(Cmd::ToggleTests);
                }
            });
        });
        if self.show_term {
            egui::Panel::bottom("terminal").resizable(true).default_size(std::env::var("RUSTED_PANEL").ok().and_then(|v| v.parse().ok()).unwrap_or(200.0)).frame(card(0, 4).fill(th.term_bg)).show_separator_line(false).show(ui, |ui| {
                ui.visuals_mut().override_text_color = Some(th.term_fg);
                ui.visuals_mut().widgets.hovered.weak_bg_fill = th.term_fg.gamma_multiply(0.12);
                let (mut close, mut add) = (None, false);
                let mut term_cmd = None;
                ui.horizontal(|ui| {
                    for i in 0..self.terms.len() {
                        if ui.selectable_label(self.bottom == Bottom::Terminal && i == self.term_active, if self.terms.len() == 1 { "⌨ Terminal".to_string() } else { format!("⌨ Terminal {}", i + 1) }).clicked() {
                            self.term_active = i;
                            self.bottom = Bottom::Terminal;
                            self.focus_term = true;
                        }
                        if self.terms.len() > 1 && ui.small_button("×").clicked() {
                            close = Some(i);
                        }
                    }
                    add = ui.small_button("+").on_hover_text("New terminal (Ctrl+Shift+`)").clicked();
                    ui.separator();
                    let badge = self.tests.badge();
                    let label = if badge.is_empty() { "☑ Tests".to_string() } else { format!("☑ Tests  {badge}") };
                    if ui.selectable_label(self.bottom == Bottom::Tests, label).clicked() {
                        self.bottom = Bottom::Tests;
                    }
                });
                let mut test_actions = vec![];
                if self.bottom == Bottom::Tests {
                    let root = self.root.clone();
                    test_actions = self.tests.ui(ui, &root);
                } else if let Some(t) = self.terms.get_mut(self.term_active) {
                    t.ui(ui, &mut self.focus_term);
                    if let Some(c) = t.menu_action.take() {
                        term_cmd = Some(c);
                    }
                }
                for a in test_actions {
                    match a {
                        testrun::Action::Open(path, line) => self.open_at(&path, line, 0),
                        testrun::Action::Debug(spec, title) => {
                            self.save_all();
                            self.show_debug = true;
                            let bps = self.all_breakpoints();
                            self.dbg.start(spec, &title, bps);
                        }
                        testrun::Action::Profile(spec, title) => {
                            self.save_all();
                            self.show_profile = true;
                            self.prof.start(spec, &title);
                        }
                    }
                }
                if let Some(i) = close {
                    self.close_terminal(i);
                }
                if add {
                    self.new_terminal(&ctx);
                }
                if let Some(c) = term_cmd {
                    self.run_cmd(c);
                }
            });
        }

        if self.dbg.phase != Phase::Idle && self.show_debug {
            self.debug_panel(ui);
        }
        if self.prof.phase != RunPhase::Idle && self.show_profile {
            self.profile_panel(ui);
        }

        let mut goto: Option<(PathBuf, usize, usize)> = None;
        let mut close_refs = false;
        if let Some(r) = &self.refs {
            egui::Panel::bottom("references").show_separator_line(false).frame(card(0, 4)).resizable(true).default_size(200.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} — {}", r.title, r.items.len())).strong());
                    if ui.small_button("×").clicked() {
                        close_refs = true;
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    let mut last: Option<&PathBuf> = None;
                    for it in &r.items {
                        if last != Some(&it.path) {
                            let rel = it.path.strip_prefix(&self.root).unwrap_or(&it.path).display().to_string();
                            ui.label(RichText::new(rel).strong().small());
                            last = Some(&it.path);
                        }
                        let text = format!("{:>5}  {}", it.line + 1, it.preview);
                        if ui.selectable_label(false, RichText::new(text).monospace().size(12.0)).clicked() {
                            goto = Some((it.path.clone(), it.line, it.col));
                        }
                    }
                });
            });
        }
        if close_refs {
            self.refs = None;
        }
        if self.show_problems {
            egui::Panel::bottom("problems").show_separator_line(false).frame(card(0, 4)).resizable(true).default_size(160.0).show(ui, |ui| {
                let mut rows: Vec<(&PathBuf, &Diag)> =
                    self.diags.iter().flat_map(|(p, v)| v.iter().map(move |d| (p, d))).filter(|(_, d)| d.severity <= 2).collect();
                rows.sort_by_key(|(p, d)| (d.severity, (*p).clone(), d.sl));
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    if rows.is_empty() {
                        ui.label(RichText::new("No problems").weak());
                    }
                    for (p, d) in rows {
                        let rel = p.strip_prefix(&self.root).unwrap_or(p).display();
                        let icon = if d.severity == 1 { "⛔" } else { "⚠" };
                        let first = d.message.lines().next().unwrap_or("");
                        if ui.selectable_label(false, format!("{icon} {rel}:{}:{}  {first}", d.sl + 1, d.sc + 1)).clicked() {
                            goto = Some((p.clone(), d.sl, d.sc));
                        }
                    }
                });
            });
        }
        if let Some((p, line, col)) = goto {
            self.open(&p);
            if let Some(b) = self.buffers.get_mut(self.active) {
                let at = b.editor.from_lsp(line, col);
                b.editor.set_caret(at, false);
            }
        }

        let mut to_open = None;
        let mut hit_goto = None;
        if self.show_sidebar {
            egui::Panel::left("project").resizable(true).default_size(260.0).show_separator_line(false).frame(card(0, 2)).show(ui, |ui| {
                match self.side {
                    Side::Explorer => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Explorer").strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("📁+").on_hover_text("New folder").clicked() {
                                    self.run_cmd(Cmd::NewFolder);
                                }
                                if ui.small_button("📄+").on_hover_text("New file").clicked() {
                                    self.run_cmd(Cmd::NewFile);
                                }
                            });
                        });
                        ui.add_space(2.0);
                        if !self.folder {
                            ui.add_space(12.0);
                            ui.label(RichText::new("No folder opened.").weak());
                            ui.add_space(6.0);
                            if ui.add(egui::Button::new(RichText::new("Open Folder").color(th.accent_fg)).fill(th.accent_strong).min_size(egui::vec2(ui.available_width(), 28.0))).clicked() {
                                self.run_cmd(Cmd::OpenFolder);
                            }
                            ui.add_space(6.0);
                            ui.label(RichText::new("Or start rusted from a terminal: rusted .").weak().small());
                            self.recent_list(ui);
                            return;
                        }
                        egui::ScrollArea::both().auto_shrink([false; 2]).show(ui, |ui| {
                            let root = self.root.clone();
                            let name = root.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            let r = egui::CollapsingHeader::new(RichText::new(format!("📦 {name}")).strong())
                                .id_salt("root")
                                .default_open(true)
                                .show(ui, |ui| self.tree(ui, &root, 0, &mut to_open));
                            r.header_response.context_menu(|ui| self.entry_menu(ui, &root, true));
                        });
                    }
                    Side::Search => {
                        ui.label(RichText::new("Search").strong());
                        ui.add_space(2.0);
                        hit_goto = self.search_view(ui);
                    }
                }
            });
        }
        if let Some(p) = to_open {
            self.open(&p);
        }
        if let Some((path, line, a, b)) = hit_goto {
            self.open(&path);
            if let Some(e) = self.ed() {
                e.select_lc(line, a, b);
            }
        }

        let (mut menu_cmd, mut md_link) = (None, None);
        egui::CentralPanel::default().frame(card(2, 4)).show(ui, |ui| {
            let mut close = None;
            let mut tab_act: Option<(TabAct, usize)> = None;
            egui::ScrollArea::horizontal().id_salt("tabs").auto_shrink([false, true]).show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, b) in self.buffers.iter().enumerate() {
                        let active = i == self.active;
                        let r = ui.selectable_label(active, b.title()).on_hover_text(b.path.display().to_string());
                        if r.clicked() {
                            self.active = i;
                        }
                        if r.middle_clicked() {
                            close = Some(i);
                        }
                        r.context_menu(|ui| {
                            ui.set_min_width(200.0);
                            let mut act = |ui: &mut egui::Ui, a: TabAct, text: &str, keys: &str| {
                                if ui.add(egui::Button::new(text).shortcut_text(keys)).clicked() {
                                    tab_act = Some((a, i));
                                }
                            };
                            act(ui, TabAct::Close, "Close", &keymap::label(Cmd::CloseTab));
                            act(ui, TabAct::CloseOthers, "Close Others", "");
                            act(ui, TabAct::CloseRight, "Close to the Right", "");
                            act(ui, TabAct::CloseSaved, "Close Saved", "");
                            act(ui, TabAct::CloseAll, "Close All", "");
                            ui.separator();
                            act(ui, TabAct::CopyPath, "Copy Path", "");
                            act(ui, TabAct::CopyRelPath, "Copy Relative Path", "");
                            act(ui, TabAct::OpenContaining, "Open Containing Folder", "");
                            if markdown::is_markdown(&b.editor.ext) {
                                ui.separator();
                                act(ui, TabAct::Preview, if b.md.is_some() { "Close Preview" } else { "Open Preview" }, &keymap::label(Cmd::MarkdownPreview));
                            }
                        });
                        if active && self.focus_editor {
                            r.scroll_to_me(None);
                        }
                        if ui.add(egui::Button::new(RichText::new("×").color(th.weak)).frame(false).small()).on_hover_text("Close (Ctrl+W)").clicked() {
                            close = Some(i);
                        }
                        ui.add_space(4.0);
                    }
                });
            });
            if let Some(i) = close {
                self.close_buffer(i);
            }
            if let Some((a, i)) = tab_act {
                self.tab_action(a, i);
            }
            let mut toggle_preview = false;
            if let Some(b) = self.buffers.get(self.active) {
                let rel = b.path.strip_prefix(&self.root).unwrap_or(&b.path).to_path_buf();
                let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (i, part) in parts.iter().enumerate() {
                        let last = i + 1 == parts.len();
                        if i > 0 {
                            ui.label(RichText::new("›").color(th.weak).small());
                        }
                        ui.label(RichText::new(part).color(if last { th.fg } else { th.weak }).small());
                    }
                    if markdown::is_markdown(&b.editor.ext) {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (icon, tip) = if b.md.is_some() { ("✕ Close Preview", "Close the Markdown preview") } else { ("👁 Open Preview", "Show the rendered Markdown beside the editor") };
                            let keys = keymap::label(Cmd::MarkdownPreview);
                            toggle_preview = ui.small_button(icon).on_hover_text(if keys.is_empty() { tip.to_string() } else { format!("{tip} ({keys})") }).clicked();
                        });
                    }
                });
            }
            if toggle_preview {
                self.run_cmd(Cmd::MarkdownPreview);
            }
            ui.add_space(2.0);
            if self.buffers.get(self.active).is_some_and(|b| b.conflict) {
                let (mut reload, mut keep) = (false, false);
                egui::Frame::new().fill(crate::theme::tk(0xe0, 0xaf, 0x68).gamma_multiply(0.18)).inner_margin(egui::Margin::symmetric(8, 4)).corner_radius(4).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("⚠ This file changed on disk, and you have unsaved edits.").color(th.fg));
                        reload = ui.button("Reload from disk").on_hover_text("Discard your edits (Ctrl+Z brings them back)").clicked();
                        keep = ui.button("Keep mine").on_hover_text("Keep your version; saving overwrites the file").clicked();
                    });
                });
                if reload {
                    let i = self.active;
                    match std::fs::read_to_string(&self.buffers[i].path) {
                        Ok(text) => self.reload_buffer(i, &text),
                        Err(e) => self.status = format!("reload failed: {e}"),
                    }
                } else if keep {
                    self.buffers[self.active].conflict = false;
                }
            }
            let Some(b) = self.buffers.get_mut(self.active) else {
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() / 3.0).max(20.0));
                    ui.label(RichText::new("rusted").size(28.0).strong());
                    ui.add_space(12.0);
                    egui::Grid::new("welcome").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                        for (k, d) in [
                            ("Ctrl+P", "Go to file"),
                            ("Ctrl+Shift+P", "All commands"),
                            ("Ctrl+Shift+F", "Find in files"),
                            ("Ctrl+T", "Go to symbol"),
                            ("Ctrl+`", "Toggle terminal"),
                            ("Ctrl+,", "Settings"),
                        ] {
                            ui.label(RichText::new(k).monospace().strong());
                            ui.label(RichText::new(d).weak());
                            ui.end_row();
                        }
                    });
                    if !self.folder {
                        ui.add_space(16.0);
                        if ui.add(egui::Button::new(RichText::new("📁  Open Folder…").color(th.accent_fg)).fill(th.accent_strong).min_size(egui::vec2(180.0, 30.0))).clicked() {
                            self.run_cmd(Cmd::OpenFolder);
                        }
                        ui.allocate_ui(egui::vec2(320.0, 260.0), |ui| self.recent_list(ui));
                    }
                });
                return;
            };
            let focus = std::mem::take(&mut self.focus_editor);
            let path = b.path.to_string_lossy().into_owned();
            let Buffer { editor, md, .. } = b;
            match md {
                None => editor.ui(ui, &path, focus),
                Some(md) => {
                    // editor | draggable splitter | rendered preview
                    let full = ui.available_rect_before_wrap();
                    let x = (full.min.x + full.width() * self.md_split).round();
                    let split = egui::Rect::from_x_y_ranges(x - 3.0..=x + 3.0, full.y_range());
                    let sr = ui.interact(split, egui::Id::unique("md_split"), egui::Sense::drag());
                    if sr.dragged() {
                        if let Some(p) = sr.interact_pointer_pos() {
                            self.md_split = ((p.x - full.min.x) / full.width()).clamp(0.15, 0.85);
                        }
                    }
                    if sr.hovered() || sr.dragged() {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                    let left = egui::Rect::from_min_max(full.min, egui::pos2(x - 3.0, full.max.y));
                    let right = egui::Rect::from_min_max(egui::pos2(x + 3.0, full.min.y), full.max);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| editor.ui(ui, &path, focus));
                    let line = if sr.hovered() || sr.dragged() { th.accent } else { th.border };
                    ui.painter().vline(x, full.y_range(), egui::Stroke::new(1.0, line));
                    let version = editor.version;
                    let rope = &editor.rope;
                    md_link = ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| md.ui(ui, &path, version, || rope.to_string())).inner;
                    ui.advance_cursor_after_rect(full);
                }
            }
            menu_cmd = editor.menu_cmd.take();
        });
        if let Some(c) = menu_cmd {
            self.run_cmd(c);
        }
        if let Some(url) = md_link {
            self.open_link(&url);
        }
        for i in 0..self.buffers.len() {
            self.lsp_sync(i);
        }
        if self.auto_fold && self.started.elapsed() > Duration::from_secs(1) {
            self.auto_fold = false;
            if let Some(e) = self.ed() {
                e.fold_all();
            }
        }
        if let Some(rl) = self.auto_profile {
            let r = self.buffers.get(self.active).and_then(|b| b.editor.runnable_at(rl).map(|i| b.editor.runnables[i].clone()));
            if r.is_some() {
                self.auto_profile = None;
                self.launch_profile(r);
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        if let Some((rl, bl)) = self.auto_debug {
            let ready = self.buffers.get(self.active).is_some_and(|b| b.editor.runnable_at(rl).is_some());
            if ready {
                self.auto_debug = None;
                if let Some(e) = self.ed() {
                    e.toggle_breakpoint(bl);
                }
                let r = self.buffers.get(self.active).and_then(|b| b.editor.runnable_at(rl).map(|i| b.editor.runnables[i].clone()));
                self.launch(r, true);
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        self.lsp_background();
        if self.auto_rename.is_some() {
            if self.started.elapsed() > Duration::from_secs(5) {
                let (line, col, new) = self.auto_rename.take().unwrap();
                if let (Some(b), Some(l)) = (self.buffers.get(self.active), &mut self.lsp) {
                    let id = l.request(
                        "textDocument/rename",
                        json!({"textDocument": {"uri": path_to_uri(&b.path)}, "position": {"line": line, "character": col}, "newName": new}),
                    );
                    self.pend.insert(id, Pend::Rename);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        if let Some((line, a, b, title, requested)) = self.auto_action.clone() {
            if !requested && self.started.elapsed() > Duration::from_secs(5) {
                if let Some(e) = self.ed() {
                    e.select_lc(line, a, b);
                }
                self.request_code_actions(Some(&["refactor"]), "Refactor");
                self.auto_action.as_mut().unwrap().4 = true;
            } else if let Some(p) = &self.actions {
                if let Some(i) = p.items.iter().position(|it| it.title.contains(&title)) {
                    apply_idx = Some(i);
                    self.auto_action = None;
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        self.lsp_events(self.active);

        let title = {
            let proj = if self.folder { self.root.file_name().map_or(String::new(), |n| format!("{} - ", n.to_string_lossy())) } else { String::new() };
            match self.buffers.get(self.active) {
                Some(b) => format!("{}{} - {proj}rusted", if b.editor.is_dirty() { "● " } else { "" }, b.path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())),
                None => format!("{proj}rusted"),
            }
        };
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
        self.explorer_dialog(&ctx);
        self.settings_window(&ctx);
        // popups + palette (drawn last so they sit on top)
        self.draw_popups(&ctx, &mut apply_idx);
        if let Some(i) = apply_idx {
            self.apply_action(i);
            self.focus_editor = true;
        }
        let palette_was_open = self.palette.open;
        let open_paths: Vec<PathBuf> = self.buffers.iter().map(|b| b.path.clone()).collect();
        match self.palette.ui(&ctx, &open_paths) {
            Outcome::None => {}
            Outcome::OpenFile(p) => self.open(&p),
            Outcome::Goto { path, line, col } => self.open_at(&path, line, col),
            Outcome::GotoLine(l, c) => {
                if let Some(e) = self.ed() {
                    e.goto(l, c.unwrap_or(0));
                }
                self.focus_editor = true;
            }
            Outcome::Run(c) => self.run_cmd(c),
        }
        if palette_was_open && !self.palette.open {
            self.focus_editor = true;
        }
        if let Some(q) = self.palette.take_symbol_request() {
            if let Some(l) = &mut self.lsp {
                let id = l.request("workspace/symbol", json!({"query": q}));
                self.pend.insert(id, Pend::WorkspaceSymbols);
                self.sym_latest = id;
            }
        }
        if self.palette.take_doc_symbols_request() {
            if let (Some(l), Some(b)) = (&mut self.lsp, self.buffers.get(self.active)) {
                if b.editor.lsp_on {
                    let uri = path_to_uri(&b.path);
                    let id = l.request("textDocument/documentSymbol", json!({"textDocument": {"uri": uri}}));
                    self.pend.insert(id, Pend::DocSymbols(uri));
                }
            }
        }
        if let Some(p) = self.pending_folder.take() {
            self.open_folder(p);
        }
        self.shot_frame(&ctx);
        if !self.settings.native_titlebar {
            window_resize_edges(&ctx); // last, so its cursor wins over the widgets underneath
        }
    }
}

/// App icon (source: assets/rusted.svg). Wayland ignores it and uses the .desktop file's icon instead.
pub const ICON_PNG: &[u8] = include_bytes!("../assets/rusted-256.png");

fn main() -> eframe::Result {
    project::import_shell_path();
    eframe::run_native(
        "rusted",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size(
                    std::env::var("RUSTED_SIZE")
                        .ok()
                        .and_then(|v| {
                            let (w, h) = v.split_once('x')?;
                            Some([w.parse().ok()?, h.parse().ok()?])
                        })
                        .unwrap_or([1280.0, 800.0]),
                )
                .with_min_inner_size([480.0, 300.0])
                .with_app_id("rusted")
                .with_icon(eframe::icon_data::from_png_bytes(ICON_PNG).unwrap_or_default())
                .with_decorations(theme::Settings::load().native_titlebar),
            ..Default::default()
        },
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
