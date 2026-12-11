//! The Settings window's extra pages: Key Bindings, Dependencies and About.
use crate::keymap::{Chord, FIXED, Keymap, defaults};
use crate::palette::{COMMANDS, Cmd};
use crate::search::fuzzy;
use crate::theme::{config_dir, theme, tk};
use egui::{Color32, Key, RichText};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Keys,
    Deps,
    About,
}

impl Tab {
    pub const ALL: [(Tab, &'static str); 4] = [(Tab::General, "General"), (Tab::Keys, "Key Bindings"), (Tab::Deps, "Dependencies"), (Tab::About, "About")];
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rec {
    Replace(Cmd),
    Add(Cmd),
}

pub struct Prefs {
    pub tab: Tab,
    filter: String,
    recording: Option<Rec>,
    notice: Option<String>,
    deps: Vec<Dep>,
    scan: Option<Receiver<Vec<Dep>>>,
    /// A command the user asked to run in the integrated terminal (an install fix).
    pub run: Option<String>,
}

impl Prefs {
    pub fn new() -> Self {
        Self { tab: Tab::General, filter: String::new(), recording: None, notice: None, deps: vec![], scan: None, run: None }
    }

    pub fn recording(&self) -> bool {
        self.recording.is_some()
    }

    /// While recording a shortcut, grab the next key press before anything else sees it.
    /// Returns true when the keymap changed.
    pub fn capture_key(&mut self, ctx: &egui::Context, km: &mut Keymap) -> bool {
        let Some(rec) = self.recording else { return false };
        let got = ctx.input_mut(|i| {
            let k = i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some(Chord { ctrl: modifiers.command, shift: modifiers.shift, alt: modifiers.alt, key: *key }),
                _ => None,
            });
            if k.is_some() {
                i.events.retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
            }
            k
        });
        let Some(k) = got else { return false };
        self.recording = None;
        if k == (Chord { ctrl: false, shift: false, alt: false, key: Key::Escape }) {
            return false;
        }
        let cmd = match rec {
            Rec::Replace(c) | Rec::Add(c) => c,
        };
        // a chord belongs to one command: take it away from whoever had it
        let taken: Vec<&str> = km
            .users_of(k, cmd)
            .into_iter()
            .map(|other| {
                let v = km.get(other).iter().copied().filter(|x| *x != k).collect();
                km.set(other, v);
                title(other)
            })
            .collect();
        self.notice = (!taken.is_empty()).then(|| format!("{} was removed from {}", k.label(), taken.join(", ")));
        let mut v = if matches!(rec, Rec::Add(_)) { km.get(cmd).to_vec() } else { vec![] };
        if !v.contains(&k) {
            v.push(k);
        }
        km.set(cmd, v);
        true
    }

    /// Key Bindings page. Returns true when the keymap changed.
    pub fn keys_ui(&mut self, ui: &mut egui::Ui, km: &mut Keymap) -> bool {
        let th = theme();
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Search commands or keys…").desired_width(260.0));
            if ui.button("Reset all").on_hover_text("Restore every default shortcut").clicked() {
                km.reset_all();
                self.notice = None;
                changed = true;
            }
        });
        if let Some(n) = &self.notice {
            ui.label(RichText::new(format!("ℹ {n}")).color(tk(0xe0, 0xaf, 0x68)).small());
        }
        ui.add_space(4.0);
        let q = self.filter.trim().to_string();
        egui::ScrollArea::vertical().max_height(420.0).auto_shrink([false, true]).show(ui, |ui| {
            egui::Grid::new("keys").num_columns(3).striped(true).spacing([12.0, 6.0]).show(ui, |ui| {
                for &(cmd, name) in COMMANDS {
                    let keys = km.get(cmd).to_vec();
                    let key_text = keys.iter().map(Chord::label).collect::<Vec<_>>().join(" ");
                    if !q.is_empty() && fuzzy(&q, name).is_none() && !key_text.to_lowercase().contains(&q.to_lowercase()) {
                        continue;
                    }
                    let custom = keys != defaults(cmd);
                    ui.label(if custom { RichText::new(name).strong() } else { RichText::new(name) });
                    ui.horizontal(|ui| {
                        if matches!(self.recording, Some(Rec::Replace(c) | Rec::Add(c)) if c == cmd) {
                            ui.label(RichText::new("Press a key combination…  (Esc cancels)").color(th.accent));
                        } else if keys.is_empty() {
                            ui.label(RichText::new("—").weak());
                        } else {
                            for k in &keys {
                                kbd(ui, &k.label());
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if ui.small_button("✏").on_hover_text("Change shortcut").clicked() {
                            self.recording = Some(Rec::Replace(cmd));
                        }
                        if ui.small_button("➕").on_hover_text("Add another shortcut").clicked() {
                            self.recording = Some(Rec::Add(cmd));
                        }
                        if !keys.is_empty() && ui.small_button("🗑").on_hover_text("Remove shortcut").clicked() {
                            km.set(cmd, vec![]);
                            changed = true;
                        }
                        if custom && ui.small_button("⟲").on_hover_text("Reset to default").clicked() {
                            km.set(cmd, defaults(cmd));
                            changed = true;
                        }
                    });
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            egui::CollapsingHeader::new("Editor keys (fixed)").show(ui, |ui| {
                egui::Grid::new("fixed_keys").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                    for (what, k) in FIXED {
                        ui.label(*what);
                        ui.label(RichText::new(*k).monospace().weak());
                        ui.end_row();
                    }
                });
            });
        });
        ui.add_space(4.0);
        ui.label(RichText::new("Saved to ~/.config/rusted/keybindings.json (only your changes)").weak().small());
        changed
    }

    /// Dependencies page: which external tools each feature needs, and how to get them.
    pub fn deps_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.deps.is_empty() && self.scan.is_none() {
            self.rescan(ctx);
        }
        if let Some(rx) = &self.scan {
            if let Ok(d) = rx.try_recv() {
                self.deps = d;
                self.scan = None;
            }
        }
        ui.horizontal(|ui| {
            let scanning = self.scan.is_some();
            if ui.add_enabled(!scanning, egui::Button::new("⟳ Rescan")).clicked() {
                self.rescan(ctx);
            }
            if scanning {
                ui.spinner();
                ui.label(RichText::new("Checking tools…").weak());
            } else {
                let missing = self.deps.iter().filter(|d| d.state == State::Missing).count();
                let warn = self.deps.iter().filter(|d| d.state == State::Warn).count();
                let msg = match (missing, warn) {
                    (0, 0) => "Everything rusted can use is installed.".to_string(),
                    _ => format!("{missing} missing, {warn} with warnings"),
                };
                ui.label(RichText::new(msg).weak());
            }
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(440.0).auto_shrink([false, true]).show(ui, |ui| {
            for d in &self.deps {
                let (icon, color) = match d.state {
                    State::Ok => ("✔", tk(0x9e, 0xce, 0x6a)),
                    State::Warn => ("⚠", tk(0xe0, 0xaf, 0x68)),
                    State::Missing => ("✖", tk(0xf7, 0x76, 0x8e)),
                };
                egui::Frame::new().fill(theme().raised.gamma_multiply(0.5)).corner_radius(6).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon).color(color).strong());
                        ui.label(RichText::new(d.name).strong());
                        ui.label(RichText::new(&d.detail).weak().small());
                    });
                    ui.label(RichText::new(d.feature).small());
                    if let Some(fix) = &d.fix {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(fix).monospace().small().color(theme().accent));
                            if ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(fix.clone());
                            }
                            if d.runnable && ui.small_button("Run in terminal").clicked() {
                                self.run = Some(fix.clone());
                            }
                        });
                    }
                });
                ui.add_space(4.0);
            }
        });
        ui.label(RichText::new("Tools are looked up on rusted's PATH. If a tool works in your shell but shows as missing here, start rusted from that shell or add its folder to your session's PATH.").weak().small());
    }

    fn rescan(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(scan());
            ctx.request_repaint();
        });
        self.scan = Some(rx);
    }
}

fn title(c: Cmd) -> &'static str {
    COMMANDS.iter().find(|(x, _)| *x == c).map_or("?", |(_, t)| t)
}

/// A key cap.
pub fn kbd(ui: &mut egui::Ui, text: &str) {
    let th = theme();
    egui::Frame::new().fill(th.raised).stroke(egui::Stroke::new(1.0, th.border)).corner_radius(4).inner_margin(egui::Margin::symmetric(5, 1)).show(ui, |ui| {
        ui.label(RichText::new(text).monospace().small());
    });
}

// ---------------------------------------------------------------- dependencies

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ok,
    Warn,
    Missing,
}

struct Dep {
    name: &'static str,
    feature: &'static str,
    state: State,
    detail: String,
    fix: Option<String>,
    /// the fix is a shell command that can be run as is
    runnable: bool,
}

/// First line of a successful command's output (stdout, else stderr).
fn first_line(prog: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(prog).args(args).stdin(Stdio::null()).output().ok()?;
    if !o.status.success() {
        return None;
    }
    let out = String::from_utf8_lossy(if o.stdout.iter().any(|b| !b.is_ascii_whitespace()) { &o.stdout } else { &o.stderr }).into_owned();
    Some(out.lines().next().unwrap_or("").trim().to_string())
}

fn has(prog: &str) -> bool {
    Command::new(prog).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

/// The system package manager's install command for a package.
fn pkg_install(pkg: &str) -> Option<String> {
    let pm: &[(&str, &str)] = &[
        ("pacman", "sudo pacman -S --needed"),
        ("apt", "sudo apt install"),
        ("dnf", "sudo dnf install"),
        ("zypper", "sudo zypper install"),
        ("brew", "brew install"),
    ];
    pm.iter().find(|(p, _)| has(p)).map(|(_, cmd)| format!("{cmd} {pkg}"))
}

fn dep(name: &'static str, feature: &'static str, state: State, detail: impl Into<String>, fix: Option<String>) -> Dep {
    let runnable = fix.as_deref().is_some_and(|f| !f.contains("rebuild") && !f.starts_with("Install"));
    Dep { name, feature, state, detail: detail.into(), fix, runnable }
}

fn scan() -> Vec<Dep> {
    use State::*;
    let mut v = vec![];
    let rustup = first_line("rustup", &["--version"]);
    let rustup_fix = |what: &str| -> Option<String> {
        Some(if rustup.is_some() { format!("rustup component add {what}") } else { format!("Install rustup (https://rustup.rs), then: rustup component add {what}") })
    };
    let rustup_install = "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh".to_string();

    v.push(match &rustup {
        Some(ver) => dep("rustup", "Manages toolchains and components (rust-analyzer, rust-src, rustfmt, clippy)", Ok, ver.clone(), None),
        None => dep("rustup", "Manages toolchains and components (rust-analyzer, rust-src, rustfmt, clippy)", Warn, "not found, so components must come from your distro", Some(rustup_install.clone())),
    });
    let cargo = first_line("cargo", &["--version"]);
    v.push(match &cargo {
        Some(ver) => dep("cargo", "Build, Run, Test, Check (Run / Build / Test menus)", Ok, ver.clone(), None),
        None => dep("cargo", "Build, Run, Test, Check (Run / Build / Test menus)", Missing, "not found", Some(rustup_install.clone())),
    });
    let rustc = first_line("rustc", &["--version"]);
    v.push(match &rustc {
        Some(ver) => dep("rustc", "The Rust compiler", Ok, ver.clone(), None),
        None => dep("rustc", "The Rust compiler", Missing, "not found", Some(rustup_install)),
    });
    let ra = first_line("rust-analyzer", &["--version"]);
    v.push(match &ra {
        Some(ver) => dep("rust-analyzer", "IntelliSense: completion, hover, go to definition, rename, inlay hints, diagnostics", Ok, ver.clone(), None),
        None => dep("rust-analyzer", "IntelliSense: completion, hover, go to definition, rename, inlay hints, diagnostics", Missing, "not found", rustup_fix("rust-analyzer")),
    });
    let sysroot = first_line("rustc", &["--print", "sysroot"]);
    if let Some(sr) = &sysroot {
        let src = Path::new(sr).join("lib/rustlib/src/rust/library");
        v.push(if src.is_dir() {
            dep("rust-src", "Completion and go-to-definition into the standard library", Ok, "installed", None)
        } else {
            dep("rust-src", "Completion and go-to-definition into the standard library", Warn, "std sources not installed", rustup_fix("rust-src"))
        });
    }
    v.push(match first_line("rustfmt", &["--version"]) {
        Some(ver) => dep("rustfmt", "Format Document (Shift+Alt+F)", Ok, ver, None),
        None => dep("rustfmt", "Format Document (Shift+Alt+F)", Missing, "not found", rustup_fix("rustfmt")),
    });
    if cargo.is_some() {
        v.push(match first_line("cargo", &["clippy", "--version"]) {
            Some(ver) => dep("clippy", "Cargo: Clippy lints", Ok, ver, None),
            None => dep("clippy", "Cargo: Clippy lints", Warn, "not installed", rustup_fix("clippy")),
        });
    }

    // ---- debugger
    if cfg!(target_os = "macos") {
        v.push(match crate::debug::find_lldb_dap() {
            Some(p) => dep("lldb-dap", "Debugging (F5, breakpoints, variables)", Ok, p, None),
            None => dep("lldb-dap", "Debugging (F5, breakpoints, variables)", Missing, "not found", Some("xcode-select --install".into())),
        });
        if let Some(sr) = &sysroot {
            let ok = Path::new(sr).join("lib/rustlib/etc/lldb_lookup.py").is_file();
            v.push(dep("Rust formatters", "Readable String / Vec / Option values in the debugger", if ok { Ok } else { Warn }, if ok { "found" } else { "lldb_lookup.py missing from the toolchain" }, None));
        }
    } else {
        let gdb = first_line("gdb", &["--version"]);
        let feature = "Debugging (F5, breakpoints, stepping, variables). Needs gdb 14+ with Python";
        v.push(match &gdb {
            None => dep("gdb", feature, Missing, "not found", pkg_install("gdb")),
            Some(ver) => {
                let major = ver.split_whitespace().rev().find_map(|w| w.split('.').next()?.parse::<u32>().ok()).unwrap_or(0);
                let py = Command::new("gdb")
                    .args(["-nx", "-batch", "-ex", "python print('rusted-ok')"])
                    .stdin(Stdio::null())
                    .output()
                    .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("rusted-ok"));
                if major < 14 {
                    dep("gdb", feature, Missing, format!("{ver}: too old for DAP (needs 14+)"), pkg_install("gdb"))
                } else if !py {
                    dep("gdb", feature, Missing, format!("{ver}: built without Python"), pkg_install("gdb"))
                } else {
                    dep("gdb", feature, Ok, ver.clone(), None)
                }
            }
        });
        if let Some(sr) = &sysroot {
            let ok = Path::new(sr).join("lib/rustlib/etc/gdb_load_rust_pretty_printers.py").is_file();
            v.push(dep("Rust pretty-printers", "Readable String / Vec / HashMap values in the debugger", if ok { Ok } else { Warn }, if ok { "found" } else { "missing from the toolchain" }, None));
        }
    }

    // ---- profiler: the sampler is compiled into rusted at build time
    let prof_ok = !crate::profile::PRELOAD_SO.is_empty();
    let cc = first_line("cc", &["--version"]);
    v.push(if prof_ok {
        dep("Profiler sampler", "CPU profiler (Ctrl+Shift+F5)", Ok, "built into this rusted", None)
    } else {
        let fix = if cc.is_some() { "C compiler found now: rebuild rusted (cargo build --release)".to_string() } else { format!("{}, then rebuild rusted", pkg_install("gcc").unwrap_or("Install gcc or clang".into())) };
        dep("Profiler sampler", "CPU profiler (Ctrl+Shift+F5)", Missing, "rusted was built without a C compiler", Some(fix))
    });

    v.push(match first_line("git", &["--version"]) {
        Some(ver) => dep("git", "Change colours in the explorer", Ok, ver, None),
        None => dep("git", "Change colours in the explorer", Warn, "not found", pkg_install("git")),
    });
    v
}

// ---------------------------------------------------------------- about

/// The app icon as a texture (loaded once).
pub fn app_icon(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::unique("app_icon");
    if let Some(t) = ctx.data_mut(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return t;
    }
    let icon = eframe::icon_data::from_png_bytes(crate::ICON_PNG).unwrap_or_default();
    let img = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
    let t = ctx.load_texture("app_icon", img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

pub fn about_ui(ui: &mut egui::Ui) {
    let th = theme();
    let version = env!("RUSTED_VERSION");
    let commit = env!("RUSTED_GIT");
    let built = env!("RUSTED_BUILT");
    let rustc = env!("RUSTED_RUSTC");
    let os = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    ui.vertical_centered(|ui| {
        ui.add_space(6.0);
        ui.add(egui::Image::new((app_icon(ui.ctx()).id(), egui::vec2(88.0, 88.0))));
        ui.label(RichText::new("rusted").size(26.0).strong().color(th.accent));
        ui.label(RichText::new("A Rust IDE that feels at home").weak());
        ui.add_space(8.0);
    });
    egui::Grid::new("about").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
        let row = |ui: &mut egui::Ui, k: &str, v: &str| {
            ui.label(RichText::new(k).weak());
            ui.label(RichText::new(v).monospace());
            ui.end_row();
        };
        row(ui, "Version", version);
        row(ui, "Commit", commit);
        row(ui, "Built", built);
        row(ui, "Compiler", rustc);
        row(ui, "Platform", &os);
        if let Some(d) = config_dir() {
            row(ui, "Settings", &d.display().to_string());
        }
    });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.button("📋 Copy version info").on_hover_text("For bug reports").clicked() {
            ui.ctx().copy_text(format!("rusted {version} ({commit}, built {built})\n{rustc}\n{os}"));
        }
        if let Some(d) = config_dir() {
            if ui.button("📂 Open settings folder").clicked() {
                let _ = std::fs::create_dir_all(&d);
                let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                let _ = Command::new(opener).arg(&d).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            }
        }
    });
    ui.add_space(8.0);
    ui.separator();
    ui.label(RichText::new("Built on").strong());
    ui.label(
        RichText::new("egui / eframe · tree-sitter · ropey · alacritty_terminal · pulldown-cmark · rust-analyzer (LSP) · gdb / lldb (DAP)")
            .small()
            .color(Color32::from_gray(150).lerp_to_gamma(th.fg, 0.5)),
    );
}

#[cfg(test)]
mod tests {
    /// Prints what the Dependencies page would show on this machine. `cargo test deps_scan -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn deps_scan() {
        for d in super::scan() {
            let s = match d.state {
                super::State::Ok => "ok  ",
                super::State::Warn => "warn",
                super::State::Missing => "MISS",
            };
            println!("{s} {:22} {:50} fix={:?} run={}", d.name, d.detail, d.fix, d.runnable);
        }
    }

    #[test]
    fn pages_render_headless() {
        let ctx = egui::Context::default();
        let mut km = crate::keymap::Keymap::load();
        let mut p = super::Prefs::new();
        p.filter = "term".into();
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                p.keys_ui(ui, &mut km);
                super::about_ui(ui);
            })
            .textures_delta
            .clear();
        }
    }

    #[test]
    fn recording_takes_chord_from_other_command() {
        use crate::keymap::{Chord, Keymap};
        use crate::palette::Cmd;
        let ctx = egui::Context::default();
        let mut km = Keymap::load();
        km.reset_all();
        let mut p = super::Prefs::new();
        p.recording = Some(super::Rec::Replace(Cmd::SaveAll));
        let key = egui::Event::Key { key: egui::Key::B, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
        let input = egui::RawInput { events: vec![key], ..Default::default() };
        let mut changed = false;
        ctx.run_ui(input, |ui| changed = p.capture_key(ui.ctx(), &mut km)).textures_delta.clear();
        let ctrl_b = Chord::parse("Ctrl+B").unwrap();
        assert!(changed && !p.recording());
        assert_eq!(km.get(Cmd::SaveAll), &[ctrl_b]);
        assert!(km.get(Cmd::ToggleSidebar).is_empty());
        assert!(p.notice.as_deref().unwrap().contains("Toggle Sidebar"));
    }
}
