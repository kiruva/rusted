//! Colour themes and persisted user settings (`~/.config/rusted/settings.json`).
use egui::Color32;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::RwLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Nord,
    Tokyo,
    Light,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Nord, Kind::Tokyo, Kind::Light];
    pub fn id(self) -> &'static str {
        match self {
            Kind::Nord => "nord",
            Kind::Tokyo => "tokyo",
            Kind::Light => "light",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Kind::Nord => "Nord",
            Kind::Tokyo => "Tokyo Night",
            Kind::Light => "Light",
        }
    }
    pub fn parse(s: &str) -> Kind {
        match s {
            "tokyo" | "dark" => Kind::Tokyo,
            "light" => Kind::Light,
            _ => Kind::Nord,
        }
    }
    pub fn next(self) -> Kind {
        match self {
            Kind::Nord => Kind::Tokyo,
            Kind::Tokyo => Kind::Light,
            Kind::Light => Kind::Nord,
        }
    }
}

const fn rgb(h: u32) -> Color32 {
    Color32::from_rgb((h >> 16) as u8, (h >> 8) as u8, h as u8)
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub kind: Kind,
    pub light: bool,
    /// editor background
    pub bg: Color32,
    pub fg: Color32,
    pub sel: Color32,
    pub line_hl: Color32,
    pub gutter_fg: Color32,
    pub gutter_active: Color32,
    pub font: f32,
    /// window background seen between the panel cards
    pub chrome: Color32,
    /// card background (sidebar, editor, terminal)
    pub panel: Color32,
    /// buttons and inputs
    pub raised: Color32,
    pub hover: Color32,
    pub border: Color32,
    pub accent: Color32,
    /// fill of the primary (Run) button
    pub accent_strong: Color32,
    pub accent_fg: Color32,
    pub weak: Color32,
    pub term_bg: Color32,
    pub term_fg: Color32,
}

impl Theme {
    pub fn of(kind: Kind) -> Self {
        match kind {
            Kind::Nord => Self {
                kind,
                light: false,
                bg: rgb(0x2e3440),
                fg: rgb(0xd8dee9),
                sel: rgb(0x434c5e),
                line_hl: rgb(0x333a47),
                gutter_fg: rgb(0x4c566a),
                gutter_active: rgb(0x8a95ab),
                font: 14.0,
                chrome: rgb(0x272c37),
                panel: rgb(0x2e3440),
                raised: rgb(0x3b4252),
                hover: rgb(0x434c5e),
                border: rgb(0x3b4252),
                accent: rgb(0x88c0d0),
                accent_strong: rgb(0x5e81ac),
                accent_fg: rgb(0xeceff4),
                weak: rgb(0x8a95ab),
                term_bg: rgb(0x2a303b),
                term_fg: rgb(0xd8dee9),
            },
            Kind::Tokyo => Self {
                kind,
                light: false,
                bg: rgb(0x1a1b26),
                fg: rgb(0xc0caf5),
                sel: rgb(0x33467c),
                line_hl: rgb(0x1f202e),
                gutter_fg: rgb(0x3b4261),
                gutter_active: rgb(0x737aa2),
                font: 14.0,
                chrome: rgb(0x16171f),
                panel: rgb(0x1a1b26),
                raised: rgb(0x24283b),
                hover: rgb(0x2f334d),
                border: rgb(0x292e42),
                accent: rgb(0x7aa2f7),
                accent_strong: rgb(0x3d59a1),
                accent_fg: rgb(0xe6e9ff),
                weak: rgb(0x737aa2),
                term_bg: rgb(0x1a1b26),
                term_fg: rgb(0xc0caf5),
            },
            Kind::Light => Self {
                kind,
                light: true,
                bg: rgb(0xfafafc),
                fg: rgb(0x343b58),
                sel: rgb(0xb4c8f0),
                line_hl: rgb(0xeeeff5),
                gutter_fg: rgb(0xb0b4c8),
                gutter_active: rgb(0x6a7090),
                font: 14.0,
                chrome: rgb(0xe9ecf3),
                panel: rgb(0xfafafc),
                raised: rgb(0xeceef5),
                hover: rgb(0xdde2ee),
                border: rgb(0xd3d8e5),
                accent: rgb(0x3b6fd4),
                accent_strong: rgb(0x3b6fd4),
                accent_fg: rgb(0xffffff),
                weak: rgb(0x7a819c),
                term_bg: rgb(0x1a1b26),
                term_fg: rgb(0xc0caf5),
            },
        }
    }

    pub fn visuals(&self) -> egui::Visuals {
        use egui::{CornerRadius, Stroke};
        let mut v = if self.light { egui::Visuals::light() } else { egui::Visuals::dark() };
        v.panel_fill = self.chrome;
        v.window_fill = self.panel;
        v.extreme_bg_color = if self.light { Color32::WHITE } else { self.chrome };
        v.faint_bg_color = self.raised;
        v.code_bg_color = self.raised;
        v.window_stroke = Stroke::new(1.0, self.border);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.hyperlink_color = self.accent;
        v.selection.bg_fill = self.accent.gamma_multiply(0.30);
        v.selection.stroke = Stroke::new(1.0, self.accent);
        v.override_text_color = Some(self.fg);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = self.panel;
        w.noninteractive.bg_stroke = Stroke::new(1.0, self.border);
        w.noninteractive.fg_stroke = Stroke::new(1.0, self.fg);
        w.inactive.bg_fill = self.raised;
        w.inactive.weak_bg_fill = Color32::TRANSPARENT;
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0, self.fg);
        w.hovered.bg_fill = self.hover;
        w.hovered.weak_bg_fill = self.hover;
        w.hovered.bg_stroke = Stroke::NONE;
        w.hovered.fg_stroke = Stroke::new(1.0, self.fg);
        w.active.bg_fill = self.hover;
        w.active.weak_bg_fill = self.hover;
        w.active.bg_stroke = Stroke::new(1.0, self.accent);
        w.active.fg_stroke = Stroke::new(1.0, self.fg);
        w.open.bg_fill = self.hover;
        w.open.weak_bg_fill = self.hover;
        for x in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            x.corner_radius = CornerRadius::same(6);
            x.expansion = 0.0;
        }
        v
    }

    /// Map a Tokyo-Night syntax colour (what the highlighters emit) to the current theme.
    pub fn adapt(&self, c: Color32) -> Color32 {
        match self.kind {
            Kind::Tokyo => c,
            Kind::Light => {
                let k = |v: u8| (v as f32 * 0.55) as u8;
                Color32::from_rgb(k(c.r()), k(c.g()), k(c.b()))
            }
            Kind::Nord => {
                let key = ((c.r() as u32) << 16) | ((c.g() as u32) << 8) | c.b() as u32;
                rgb(match key {
                    0xbb9af7 | 0xd78bff => 0x81a1c1, // keywords
                    0x7aa2f7 => 0x88c0d0,            // functions
                    0x2ac3de | 0x4fd6be => 0x8fbcbb, // types
                    0xff9e64 => 0xb48ead,            // numbers, constants
                    0x9ece6a => 0xa3be8c,            // strings
                    0xe0af68 => 0xebcb8b,            // params, attributes
                    0xf7768e | 0xff7a93 => 0xbf616a, // self, unresolved, unsafe
                    0x73daca => 0x8fbcbb,            // fields
                    0x7dcfff => 0x81a1c1,            // macros, modules
                    0x89ddff => 0xebcb8b,            // escapes, operators
                    0x9aa5ce => 0xa7b1c4,            // punctuation
                    0x565f89 => 0x6b7791,            // comments
                    0x6b77a8 => 0x7f8ba5,            // doc comments
                    0xc0caf5 => 0xd8dee9,            // plain identifiers
                    _ => key,
                })
            }
        }
    }
}

static THEME: RwLock<Option<Theme>> = RwLock::new(None);

pub fn theme() -> Theme {
    THEME.read().unwrap().unwrap_or_else(|| Theme::of(Kind::Nord))
}

pub fn set_theme(t: Theme) {
    *THEME.write().unwrap() = Some(t);
}

pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("rusted"))
}

pub fn read_json(name: &str) -> Value {
    config_dir()
        .and_then(|d| std::fs::read_to_string(d.join(name)).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

pub fn write_json(name: &str, v: &Value) {
    if let Some(d) = config_dir() {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join(name), serde_json::to_string_pretty(v).unwrap_or_default());
    }
}

pub struct Settings {
    pub kind: Kind,
    pub font: f32,
    pub inlay_hints: bool,
    /// Use the desktop's window title bar instead of rusted's own (VS Code style) one.
    pub native_titlebar: bool,
}

impl Settings {
    pub fn load() -> Self {
        let v = read_json("settings.json");
        Self {
            kind: Kind::parse(v["theme"].as_str().unwrap_or("nord")),
            font: v["font_size"].as_f64().map_or(14.0, |f| (f as f32).clamp(8.0, 32.0)),
            inlay_hints: v["inlay_hints"].as_bool().unwrap_or(true),
            native_titlebar: v["native_titlebar"].as_bool().unwrap_or(false),
        }
    }
    pub fn save(&self) {
        write_json("settings.json", &json!({"theme": self.kind.id(), "font_size": self.font, "inlay_hints": self.inlay_hints, "native_titlebar": self.native_titlebar}));
    }
    pub fn theme(&self) -> Theme {
        let mut t = Theme::of(self.kind);
        t.font = self.font;
        t
    }
}

/// A Tokyo-Night-authored colour, mapped to the active theme.
pub fn tk(r: u8, g: u8, b: u8) -> Color32 {
    theme().adapt(Color32::from_rgb(r, g, b))
}
