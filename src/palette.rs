//! Quick open / go to anything / command palette overlay.
//!
//! * `Ctrl+P`  files          * `Ctrl+T`  files + workspace symbols
//! * `>` commands             * `#` workspace symbols
//! * `@` symbols in file      * `:` go to line
use crate::editor::lsp::{Symbol, symbol_badge};
use crate::lsp::uri_to_path;
use crate::search::{fuzzy, fuzzy_path, scan_files};
use egui::{Align2, Id, Key, RichText};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cmd {
    Cargo(&'static str),
    QuickOpen,
    GoToAnything,
    GoToSymbolInFile,
    GoToLine,
    CommandPalette,
    Save,
    SaveAll,
    CloseTab,
    ToggleTerminal,
    ToggleTests,
    RunTests,
    RerunFailedTests,
    ToggleProblems,
    ToggleSidebar,
    FindInFile,
    ReplaceInFile,
    FindInFiles,
    FormatDocument,
    Rename,
    QuickFix,
    Refactor,
    FindReferences,
    GotoDefinition,
    GoToImplementation,
    GoToTypeDefinition,
    FoldAll,
    UnfoldAll,
    FoldRegion,
    UnfoldRegion,
    ToggleInlayHints,
    RunAtCursor,
    ProfileAtCursor,
    ToggleProfilePanel,
    DebugStart,
    DebugAtCursor,
    DebugStop,
    DebugStepOver,
    DebugStepIn,
    DebugStepOut,
    ToggleBreakpoint,
    ToggleDebugPanel,
    RestartRustAnalyzer,
    OpenFolder,
    CloseFolder,
    NewTerminal,
    CloseTerminal,
    NextTerminal,
    NewFile,
    NewFolder,
    ToggleTheme,
    FontBigger,
    FontSmaller,
    Settings,
    MarkdownPreview,
    // menu-only: the text view owns their keys
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    ToggleComment,
    ShowExplorer,
    Quit,
    About,
    KeyBindings,
    CheckDependencies,
}

pub const COMMANDS: &[(Cmd, &str)] = &[
    (Cmd::QuickOpen, "Go to File…"),
    (Cmd::GoToAnything, "Go to File or Symbol…"),
    (Cmd::GoToSymbolInFile, "Go to Symbol in File…"),
    (Cmd::GoToLine, "Go to Line…"),
    (Cmd::GotoDefinition, "Go to Definition"),
    (Cmd::FindReferences, "Find All References"),
    (Cmd::GoToImplementation, "Go to Implementation"),
    (Cmd::GoToTypeDefinition, "Go to Type Definition"),
    (Cmd::FoldRegion, "Fold"),
    (Cmd::UnfoldRegion, "Unfold"),
    (Cmd::FoldAll, "Fold All"),
    (Cmd::UnfoldAll, "Unfold All"),
    (Cmd::ToggleInlayHints, "Toggle Inlay Hints"),
    (Cmd::RunAtCursor, "Run (test / main at cursor)"),
    (Cmd::ProfileAtCursor, "Profile CPU (test / main at cursor)"),
    (Cmd::ToggleProfilePanel, "Toggle Profile Panel"),
    (Cmd::DebugStart, "Start / Continue Debugging"),
    (Cmd::DebugAtCursor, "Debug (test / main at cursor)"),
    (Cmd::DebugStop, "Stop Debugging"),
    (Cmd::DebugStepOver, "Step Over"),
    (Cmd::DebugStepIn, "Step Into"),
    (Cmd::DebugStepOut, "Step Out"),
    (Cmd::ToggleBreakpoint, "Toggle Breakpoint"),
    (Cmd::ToggleDebugPanel, "Toggle Debug Panel"),
    (Cmd::FindInFile, "Find"),
    (Cmd::ReplaceInFile, "Replace"),
    (Cmd::FindInFiles, "Find in Files"),
    (Cmd::Rename, "Rename Symbol"),
    (Cmd::QuickFix, "Quick Fix / Code Actions…"),
    (Cmd::Refactor, "Refactor…"),
    (Cmd::FormatDocument, "Format Document"),
    (Cmd::Save, "Save"),
    (Cmd::SaveAll, "Save All"),
    (Cmd::CloseTab, "Close Tab"),
    (Cmd::ToggleTerminal, "Toggle Terminal"),
    (Cmd::ToggleTests, "Toggle Tests Panel"),
    (Cmd::RunTests, "Tests: Run All"),
    (Cmd::RerunFailedTests, "Tests: Rerun Failed"),
    (Cmd::ToggleProblems, "Toggle Problems"),
    (Cmd::ToggleSidebar, "Toggle Sidebar"),
    (Cmd::Cargo("run"), "Cargo: Run"),
    (Cmd::Cargo("build"), "Cargo: Build"),
    (Cmd::Cargo("check"), "Cargo: Check"),
    (Cmd::Cargo("test"), "Cargo: Test"),
    (Cmd::Cargo("clippy"), "Cargo: Clippy"),
    (Cmd::Cargo("fmt"), "Cargo: Fmt"),
    (Cmd::Cargo("doc --open"), "Cargo: Doc (open)"),
    (Cmd::RestartRustAnalyzer, "Restart rust-analyzer"),
    (Cmd::OpenFolder, "Open Folder…"),
    (Cmd::CloseFolder, "Close Folder"),
    (Cmd::NewTerminal, "Terminal: New"),
    (Cmd::CloseTerminal, "Terminal: Close Current"),
    (Cmd::NextTerminal, "Terminal: Next"),
    (Cmd::NewFile, "Explorer: New File…"),
    (Cmd::NewFolder, "Explorer: New Folder…"),
    (Cmd::ToggleTheme, "Theme: Next (Nord / Tokyo Night / Light)"),
    (Cmd::FontBigger, "Font: Increase Size"),
    (Cmd::FontSmaller, "Font: Decrease Size"),
    (Cmd::Settings, "Open Settings"),
    (Cmd::MarkdownPreview, "Markdown: Toggle Preview"),
    (Cmd::KeyBindings, "Preferences: Keyboard Shortcuts"),
    (Cmd::CheckDependencies, "Preferences: Check Dependencies"),
    (Cmd::About, "Help: About rusted"),
    (Cmd::CommandPalette, "Show All Commands"),
];

pub enum Outcome {
    None,
    OpenFile(PathBuf),
    Goto { path: PathBuf, line: usize, col: usize },
    GotoLine(usize, Option<usize>),
    Run(Cmd),
}

#[derive(Clone)]
enum Item {
    File { abs: PathBuf, rel: String },
    Symbol(Symbol),
    Command(Cmd, &'static str),
}

pub struct Palette {
    /// false while no folder is open: there are no project files to list
    pub scan_enabled: bool,
    pub open: bool,
    /// Ctrl+T mode: plain input searches files *and* symbols.
    pub anything: bool,
    pub input: String,
    selected: usize,
    focus: bool,
    root: PathBuf,
    files: Vec<(PathBuf, String)>,
    scan: Option<Receiver<Vec<PathBuf>>>,
    pub symbols: Vec<Symbol>,
    pub doc_symbols: Vec<Symbol>,
    results: Vec<Item>,
    dirty: bool,
    sym_requested: Option<String>,
    sym_changed: Instant,
    doc_symbols_requested: bool,
}

impl Palette {
    pub fn new(root: &Path) -> Self {
        Self {
            scan_enabled: true,
            open: false,
            anything: false,
            input: String::new(),
            selected: 0,
            focus: false,
            root: root.to_path_buf(),
            files: vec![],
            scan: None,
            symbols: vec![],
            doc_symbols: vec![],
            results: vec![],
            dirty: true,
            sym_requested: None,
            sym_changed: Instant::now(),
            doc_symbols_requested: false,
        }
    }

    pub fn set_root(&mut self, root: &Path) {
        self.root = root.to_path_buf();
        self.files.clear();
        self.symbols.clear();
        self.doc_symbols.clear();
    }

    pub fn show(&mut self, ctx: &egui::Context, prefix: &str, anything: bool) {
        self.open = true;
        self.anything = anything;
        self.input = prefix.to_string();
        self.selected = 0;
        self.focus = true;
        self.dirty = true;
        self.symbols.clear();
        self.sym_requested = None;
        self.doc_symbols_requested = false;
        self.files.retain(|_| self.scan_enabled);
        self.scan = self.scan_enabled.then(|| scan_files(&self.root, ctx));
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn set_symbols(&mut self, s: Vec<Symbol>) {
        self.symbols = s;
        self.dirty = true;
    }
    pub fn set_doc_symbols(&mut self, s: Vec<Symbol>) {
        self.doc_symbols = s;
        self.dirty = true;
    }

    /// A workspace-symbol query the app should send now (debounced), if any.
    pub fn take_symbol_request(&mut self) -> Option<String> {
        if !self.open {
            return None;
        }
        let q = if let Some(r) = self.input.strip_prefix('#') {
            r.trim().to_string()
        } else if self.anything && !self.input.starts_with(['>', ':', '@']) {
            self.input.trim().to_string()
        } else {
            return None;
        };
        if q.is_empty() || self.sym_requested.as_deref() == Some(&q) {
            return None;
        }
        if self.sym_changed.elapsed() < Duration::from_millis(120) {
            return None;
        }
        self.sym_requested = Some(q.clone());
        Some(q)
    }

    /// True once when `@` mode needs the current file's symbols.
    pub fn take_doc_symbols_request(&mut self) -> bool {
        if self.open && self.input.starts_with('@') && !self.doc_symbols_requested {
            self.doc_symbols_requested = true;
            return true;
        }
        false
    }

    fn recompute(&mut self, open_paths: &[PathBuf]) {
        let mut out: Vec<(i32, Item)> = vec![];
        let input = self.input.clone();
        if let Some(q) = input.strip_prefix('>') {
            let q = q.trim();
            for &(c, t) in COMMANDS {
                if let Some(s) = fuzzy(q, t) {
                    out.push((s, Item::Command(c, t)));
                }
            }
        } else if input.starts_with(':') {
            // no list for go-to-line
        } else if let Some(q) = input.strip_prefix('@') {
            let q = q.trim();
            for s in &self.doc_symbols {
                if let Some(sc) = fuzzy(q, &s.name) {
                    out.push((sc - s.line as i32 / 50, Item::Symbol(s.clone())));
                }
            }
            if q.is_empty() {
                out.sort_by_key(|(_, i)| if let Item::Symbol(s) = i { s.line } else { 0 });
                out.iter_mut().for_each(|(s, _)| *s = 0);
            }
        } else if let Some(q) = input.strip_prefix('#') {
            self.add_symbols(q.trim(), &mut out);
        } else {
            let q = input.trim();
            for (abs, rel) in &self.files {
                if let Some(mut s) = fuzzy_path(q, rel) {
                    if q.is_empty() && open_paths.contains(abs) {
                        s += 1000;
                    }
                    out.push((s, Item::File { abs: abs.clone(), rel: rel.clone() }));
                }
            }
            if self.anything {
                self.add_symbols(q, &mut out);
            }
        }
        let keep_order = input.starts_with('@') && input[1..].trim().is_empty();
        if !keep_order {
            out.sort_by(|a, b| b.0.cmp(&a.0));
        }
        self.results = out.into_iter().take(40).map(|(_, i)| i).collect();
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
        self.dirty = false;
    }

    fn add_symbols(&self, q: &str, out: &mut Vec<(i32, Item)>) {
        if q.is_empty() {
            return;
        }
        for s in &self.symbols {
            // the server already filtered; the fuzzy score only orders them
            let sc = fuzzy(q, &s.name).map_or(-40, |x| x + 30);
            out.push((sc, Item::Symbol(s.clone())));
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context, open_paths: &[PathBuf]) -> Outcome {
        if !self.open {
            return Outcome::None;
        }
        if let Some(rx) = &self.scan {
            if let Ok(files) = rx.try_recv() {
                self.files = files
                    .into_iter()
                    .map(|p| {
                        let rel = p.strip_prefix(&self.root).unwrap_or(&p).to_string_lossy().into_owned();
                        (p, rel)
                    })
                    .collect();
                self.scan = None;
                self.dirty = true;
            }
        }
        if self.dirty {
            self.recompute(open_paths);
        }
        let mut outcome = Outcome::None;
        let (up, down, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            )
        });
        let n = self.results.len();
        if n > 0 {
            if up {
                self.selected = (self.selected + n - 1) % n;
            }
            if down {
                self.selected = (self.selected + 1) % n;
            }
        }
        if esc {
            self.close();
            return Outcome::None;
        }
        let mut clicked = None;
        let mut changed = false;
        let hint = if self.anything { "Go to file or symbol…  (> commands, : line, @ symbols in file)" } else { "Go to file…  (> commands, : line, # symbols, @ symbols in file)" };
        egui::Area::new(Id::unique("palette")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, [0.0, 48.0]).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(640.0);
                let te = ui.add(egui::TextEdit::singleline(&mut self.input).desired_width(f32::INFINITY).hint_text(hint));
                if self.focus {
                    te.request_focus();
                    self.focus = false;
                }
                changed = te.changed();
                ui.add_space(4.0);
                if self.input.starts_with(':') {
                    ui.label(RichText::new("Type a line number (and optional :column), then Enter").weak());
                } else if self.results.is_empty() {
                    let msg = if self.scan.is_some() && self.files.is_empty() { "Scanning files…" } else { "No results" };
                    ui.label(RichText::new(msg).weak());
                }
                egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (i, item) in self.results.iter().enumerate() {
                        let sel = i == self.selected;
                        let r = ui.horizontal(|ui| {
                            let mut hit = false;
                            match item {
                                Item::File { abs, rel } => {
                                    let (dir, name) = rel.rsplit_once('/').map_or(("", rel.as_str()), |(d, n)| (d, n));
                                    ui.label(RichText::new("📄").weak());
                                    hit |= ui.selectable_label(sel, RichText::new(name).monospace()).clicked();
                                    ui.label(RichText::new(dir).weak().small());
                                    if open_paths.contains(abs) {
                                        ui.label(RichText::new("open").weak().small());
                                    }
                                }
                                Item::Symbol(s) => {
                                    let (b, c) = symbol_badge(s.kind);
                                    ui.label(RichText::new(b).monospace().color(c));
                                    hit |= ui.selectable_label(sel, RichText::new(&s.name).monospace()).clicked();
                                    if let Some(cn) = &s.container {
                                        ui.label(RichText::new(cn).weak().small());
                                    }
                                    let file = uri_to_path(&s.uri)
                                        .map(|p| p.strip_prefix(&self.root).unwrap_or(&p).display().to_string())
                                        .unwrap_or_default();
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{file}:{}", s.line + 1)).weak().small());
                                    });
                                }
                                Item::Command(c, title) => {
                                    hit |= ui.selectable_label(sel, *title).clicked();
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(crate::keymap::label(*c)).weak().small().color(crate::theme::tk(0x9a, 0xa5, 0xce)));
                                    });
                                }
                            }
                            hit
                        });
                        if sel && (up || down) {
                            ui.scroll_to_rect(r.response.rect, None);
                        }
                        if r.inner {
                            clicked = Some(i);
                        }
                    }
                });
            });
        });
        if changed {
            self.selected = 0;
            self.dirty = true;
            self.sym_changed = Instant::now();
            self.doc_symbols_requested &= self.input.starts_with('@');
            ctx.request_repaint_after(Duration::from_millis(140));
        }
        let pick = clicked.or(enter.then_some(self.selected));
        if enter && self.input.starts_with(':') {
            let mut it = self.input[1..].split(':');
            let line = it.next().and_then(|s| s.trim().parse::<usize>().ok());
            let col = it.next().and_then(|s| s.trim().parse::<usize>().ok());
            if let Some(l) = line {
                outcome = Outcome::GotoLine(l.saturating_sub(1), col.map(|c| c.saturating_sub(1)));
                self.close();
            }
        } else if let Some(i) = pick {
            if let Some(item) = self.results.get(i).cloned() {
                outcome = match item {
                    Item::File { abs, .. } => Outcome::OpenFile(abs),
                    Item::Symbol(s) => match uri_to_path(&s.uri) {
                        Some(path) => Outcome::Goto { path, line: s.line, col: s.col },
                        None => Outcome::None,
                    },
                    Item::Command(c, ..) => Outcome::Run(c),
                };
                self.close();
            }
        }
        outcome
    }
}
