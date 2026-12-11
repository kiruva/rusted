//! Rebindable keyboard shortcuts for palette commands (`~/.config/rusted/keybindings.json`).
//!
//! The file only stores commands whose bindings differ from the defaults, as
//! `{"QuickOpen": ["Ctrl+P"], "cargo.build": ["Ctrl+Shift+B"], "Rename": []}`.
use crate::palette::{COMMANDS, Cmd};
use crate::theme::{read_json, write_json};
use egui::Key;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::RwLock;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl Chord {
    pub fn parse(s: &str) -> Option<Chord> {
        let s = s.trim();
        // the key itself may be "+" ("Ctrl++")
        let (mods, key) = if let Some(m) = s.strip_suffix("++") { (m, "+") } else { s.rsplit_once('+').unwrap_or(("", s)) };
        let mut c = Chord { ctrl: false, shift: false, alt: false, key: Key::from_name(key.trim())? };
        for m in mods.split('+').map(str::trim).filter(|m| !m.is_empty()) {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "cmd" | "command" | "⌘" => c.ctrl = true,
                "shift" | "⇧" => c.shift = true,
                "alt" | "option" | "opt" | "⌥" => c.alt = true,
                _ => return None,
            }
        }
        Some(c)
    }

    /// Stored form, e.g. `Ctrl+Shift+P`.
    pub fn id(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s += "Ctrl+";
        }
        if self.shift {
            s += "Shift+";
        }
        if self.alt {
            s += "Alt+";
        }
        // symbols where they're plain ASCII ("`", ","), names otherwise; egui shows Minus as "−"
        let k = match self.key {
            Key::Minus => "-",
            k if k.symbol_or_name().is_ascii() => k.symbol_or_name(),
            k => k.name(),
        };
        s + k
    }

    /// Shown form (macOS uses Cmd for what is Ctrl elsewhere).
    pub fn label(&self) -> String {
        let id = self.id();
        if cfg!(target_os = "macos") { id.replacen("Ctrl+", "Cmd+", 1) } else { id }
    }

    /// While the terminal has focus, Ctrl+letter and Alt chords belong to the shell
    /// (Ctrl+F, Ctrl+B, ...), except for a few that are global in every IDE.
    pub fn yields_to_terminal(&self, cmd: Cmd) -> bool {
        let letter = self.key.name().len() == 1 && self.key.name().chars().all(|c| c.is_ascii_alphabetic());
        let shellish = (self.ctrl && !self.shift && letter) || self.alt;
        // Ctrl+Shift+V pastes in terminals
        (shellish || cmd == Cmd::MarkdownPreview) && !matches!(cmd, Cmd::QuickOpen | Cmd::GoToAnything | Cmd::Save | Cmd::CloseTab)
    }
}

/// Factory bindings. A command may have several.
const DEFAULTS: &[(Cmd, &str)] = &[
    (Cmd::CommandPalette, "Ctrl+Shift+P"),
    (Cmd::CommandPalette, "F1"),
    (Cmd::FindInFiles, "Ctrl+Shift+F"),
    (Cmd::GoToSymbolInFile, "Ctrl+Shift+O"),
    (Cmd::ToggleProblems, "Ctrl+Shift+M"),
    (Cmd::Refactor, "Ctrl+Shift+R"),
    (Cmd::GotoDefinition, "F12"),
    (Cmd::FindReferences, "Shift+F12"),
    (Cmd::GoToImplementation, "Ctrl+F12"),
    (Cmd::GoToTypeDefinition, "Ctrl+Shift+F12"),
    (Cmd::FoldRegion, "Ctrl+Shift+["),
    (Cmd::UnfoldRegion, "Ctrl+Shift+]"),
    (Cmd::ProfileAtCursor, "Ctrl+Shift+F5"),
    (Cmd::DebugStart, "F5"),
    (Cmd::DebugStop, "Shift+F5"),
    (Cmd::RunAtCursor, "Ctrl+F5"),
    (Cmd::RunAtCursor, "Shift+F10"),
    (Cmd::ToggleBreakpoint, "F9"),
    (Cmd::DebugAtCursor, "Shift+F9"),
    (Cmd::DebugStepOver, "F10"),
    (Cmd::DebugStepIn, "F11"),
    (Cmd::DebugStepOut, "Shift+F11"),
    (Cmd::QuickOpen, "Ctrl+P"),
    (Cmd::GoToAnything, "Ctrl+T"),
    (Cmd::NewTerminal, "Ctrl+Shift+`"),
    (Cmd::ToggleTerminal, "Ctrl+`"),
    (Cmd::ToggleTerminal, "Ctrl+J"),
    (Cmd::FontBigger, "Ctrl+="),
    (Cmd::FontSmaller, "Ctrl+-"),
    (Cmd::Settings, "Ctrl+,"),
    (Cmd::Save, "Ctrl+S"),
    (Cmd::CloseTab, "Ctrl+W"),
    (Cmd::Rename, "F2"),
    (Cmd::QuickFix, "Ctrl+."),
    (Cmd::GoToLine, "Ctrl+G"),
    (Cmd::FindInFile, "Ctrl+F"),
    (Cmd::ReplaceInFile, "Ctrl+H"),
    (Cmd::ToggleSidebar, "Ctrl+B"),
    (Cmd::FormatDocument, "Shift+Alt+F"),
    (Cmd::MarkdownPreview, "Ctrl+Shift+V"),
];

/// Editor keys that are handled inside the text view and cannot be rebound; shown for reference.
pub const FIXED: &[(&str, &str)] = &[
    ("Copy / Cut / Paste", "Ctrl+C / Ctrl+X / Ctrl+V"),
    ("Undo / Redo", "Ctrl+Z / Ctrl+Shift+Z, Ctrl+Y"),
    ("Select All", "Ctrl+A"),
    ("Add cursor", "Alt+Click"),
    ("Next / previous tab", "Ctrl+Tab / Ctrl+Shift+Tab"),
    ("Next / previous match", "F3 / Shift+F3"),
    ("Go to definition", "Ctrl+Click"),
    ("Completion", "Ctrl+Space"),
];

pub fn cmd_id(c: Cmd) -> String {
    match c {
        Cmd::Cargo(s) => format!("cargo.{s}"),
        c => format!("{c:?}"),
    }
}

fn cmd_from_id(id: &str) -> Option<Cmd> {
    COMMANDS.iter().map(|&(c, ..)| c).find(|&c| cmd_id(c) == id)
}

pub fn defaults(c: Cmd) -> Vec<Chord> {
    DEFAULTS.iter().filter(|(d, _)| *d == c).filter_map(|(_, s)| Chord::parse(s)).collect()
}

#[derive(Clone)]
pub struct Keymap {
    map: HashMap<Cmd, Vec<Chord>>,
}

impl Keymap {
    pub fn load() -> Self {
        let mut map: HashMap<Cmd, Vec<Chord>> = HashMap::new();
        for &(c, s) in DEFAULTS {
            map.entry(c).or_default().extend(Chord::parse(s));
        }
        if let Value::Object(o) = read_json("keybindings.json") {
            for (id, v) in o {
                if let (Some(c), Some(a)) = (cmd_from_id(&id), v.as_array()) {
                    map.insert(c, a.iter().filter_map(|s| Chord::parse(s.as_str()?)).collect());
                }
            }
        }
        Self { map }
    }

    pub fn save(&self) {
        let mut o = Map::new();
        for &(c, ..) in COMMANDS {
            let cur = self.get(c);
            if cur != defaults(c).as_slice() {
                o.insert(cmd_id(c), cur.iter().map(|k| Value::from(k.id())).collect());
            }
        }
        write_json("keybindings.json", &Value::Object(o));
    }

    pub fn get(&self, c: Cmd) -> &[Chord] {
        self.map.get(&c).map_or(&[], |v| v.as_slice())
    }

    pub fn set(&mut self, c: Cmd, v: Vec<Chord>) {
        self.map.insert(c, v);
    }

    pub fn reset_all(&mut self) {
        *self = Self { map: HashMap::new() };
        for &(c, s) in DEFAULTS {
            self.map.entry(c).or_default().extend(Chord::parse(s));
        }
    }

    /// Commands (other than `except`) that already use this chord.
    pub fn users_of(&self, k: Chord, except: Cmd) -> Vec<Cmd> {
        COMMANDS.iter().map(|&(c, ..)| c).filter(|&c| c != except && self.get(c).contains(&k)).collect()
    }

    /// Every (chord, command) pair, most modifiers first so Ctrl+Shift+F wins over Ctrl+F.
    pub fn chords(&self) -> Vec<(Chord, Cmd)> {
        let mut v: Vec<(Chord, Cmd)> = COMMANDS.iter().flat_map(|&(c, ..)| self.get(c).iter().map(move |&k| (k, c))).collect();
        v.sort_by_key(|(k, _)| std::cmp::Reverse(k.ctrl as u8 + k.shift as u8 + k.alt as u8));
        v
    }

    /// Publish the labels for menus and the palette.
    pub fn publish(&self) {
        let labels = COMMANDS.iter().map(|&(c, ..)| (c, self.get(c).iter().map(Chord::label).collect::<Vec<_>>().join(", "))).collect();
        *LABELS.write().unwrap() = Some(labels);
    }
}

static LABELS: RwLock<Option<HashMap<Cmd, String>>> = RwLock::new(None);

/// The current shortcut(s) of a command as shown to the user ("" when unbound).
pub fn label(c: Cmd) -> String {
    let fixed = match c {
        Cmd::Undo => "Ctrl+Z",
        Cmd::Redo => "Ctrl+Y",
        Cmd::Cut => "Ctrl+X",
        Cmd::Copy => "Ctrl+C",
        Cmd::Paste => "Ctrl+V",
        Cmd::SelectAll => "Ctrl+A",
        Cmd::ToggleComment => "Ctrl+/",
        _ => return LABELS.read().unwrap().as_ref().and_then(|m| m.get(&c).cloned()).unwrap_or_default(),
    };
    if cfg!(target_os = "macos") { fixed.replace("Ctrl+", "Cmd+") } else { fixed.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_roundtrip() {
        for s in ["Ctrl+Shift+P", "F5", "Shift+Alt+F", "Ctrl+`", "Ctrl+=", "Ctrl+-", "Ctrl+,", "Ctrl+Shift+[", "Ctrl++"] {
            let c = Chord::parse(s).unwrap_or_else(|| panic!("parse {s}"));
            assert_eq!(c.id(), s);
        }
        assert!(Chord::parse("Hyper+X").is_none());
        assert!(Chord::parse("Ctrl+Nope").is_none());
    }

    #[test]
    fn every_default_parses() {
        for (_, s) in DEFAULTS {
            assert!(Chord::parse(s).is_some(), "{s}");
        }
    }

    #[test]
    fn terminal_keeps_shell_keys() {
        let f = Chord::parse("Ctrl+F").unwrap();
        assert!(f.yields_to_terminal(Cmd::FindInFile));
        assert!(!Chord::parse("Ctrl+P").unwrap().yields_to_terminal(Cmd::QuickOpen));
        assert!(!Chord::parse("Ctrl+Shift+F").unwrap().yields_to_terminal(Cmd::FindInFiles));
        assert!(!Chord::parse("F5").unwrap().yields_to_terminal(Cmd::DebugStart));
    }
}
