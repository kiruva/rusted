//! rust-analyzer semantic highlighting: token model, colour scheme, and position mapping.
use super::Editor;
use egui::Color32;
use serde_json::Value;
use std::sync::Arc;
use std::time::Instant;

#[derive(Default, Clone, Debug)]
pub struct Legend {
    pub types: Vec<String>,
    pub mods: Vec<String>,
}

impl Legend {
    pub fn from_json(v: &Value) -> Self {
        let list = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        Self { types: list("tokenTypes"), mods: list("tokenModifiers") }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tok {
    pub start: usize,
    pub end: usize,
    pub ty: u16,
    pub mods: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub color: Color32,
    pub underline: bool,
    pub italic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum K {
    Keyword,
    Function,
    Type,
    BuiltinType,
    EnumMember,
    Parameter,
    Variable,
    Property,
    SelfKw,
    SelfTy,
    Lifetime,
    Macro,
    Attribute,
    Namespace,
    TypeParam,
    Label,
    Str,
    Number,
    Comment,
    Escape,
    Unresolved,
    Const,
    /// punctuation, operators, brackets: left to the syntax highlighter
    Skip,
}

fn kind_of(name: &str) -> K {
    match name {
        "keyword" => K::Keyword,
        "function" | "method" => K::Function,
        "struct" | "enum" | "union" | "interface" | "class" | "typeAlias" | "trait" | "type" => K::Type,
        "builtinType" => K::BuiltinType,
        "enumMember" => K::EnumMember,
        "parameter" => K::Parameter,
        "variable" => K::Variable,
        "property" | "field" => K::Property,
        "selfKeyword" => K::SelfKw,
        "selfTypeKeyword" => K::SelfTy,
        "lifetime" => K::Lifetime,
        "macro" => K::Macro,
        "attribute" | "builtinAttribute" | "derive" | "deriveHelper" | "decorator" => K::Attribute,
        "namespace" => K::Namespace,
        "typeParameter" | "generic" => K::TypeParam,
        "label" => K::Label,
        "string" => K::Str,
        "number" | "boolean" => K::Number,
        "comment" => K::Comment,
        "escapeSequence" | "formatSpecifier" => K::Escape,
        "unresolvedReference" => K::Unresolved,
        "constant" | "const" => K::Const,
        _ => K::Skip,
    }
}

#[derive(Default)]
pub struct Semantic {
    kinds: Vec<K>,
    m_mutable: u32,
    m_unsafe: u32,
    m_control: u32,
    m_stdlib: u32,
    m_doc: u32,
    m_const: u32,
    pub legend: Option<Arc<Legend>>,
    pub toks: Vec<Tok>,
    /// document version the tokens were computed for (None = stale / never)
    pub for_version: Option<u64>,
    pub requested: Option<u64>,
}

fn c(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn dim(col: Color32) -> Color32 {
    let t = c(0x80, 0x88, 0xa8);
    let l = |a: u8, b: u8| (a as f32 * 0.78 + b as f32 * 0.22) as u8;
    c(l(col.r(), t.r()), l(col.g(), t.g()), l(col.b(), t.b()))
}

impl Semantic {
    pub fn set_legend(&mut self, legend: Arc<Legend>) {
        let bit = |n: &str| legend.mods.iter().position(|m| m == n).map_or(0, |i| 1u32 << i);
        self.kinds = legend.types.iter().map(|n| kind_of(n)).collect();
        self.m_mutable = bit("mutable");
        self.m_unsafe = bit("unsafe");
        self.m_control = bit("controlFlow");
        self.m_stdlib = bit("defaultLibrary");
        self.m_doc = bit("documentation");
        self.m_const = bit("constant") | bit("static");
        self.legend = Some(legend);
        self.for_version = None;
    }

    pub fn style(&self, t: &Tok) -> Option<Style> {
        let k = *self.kinds.get(t.ty as usize)?;
        let has = |m: u32| m != 0 && t.mods & m != 0;
        let st = |color, underline, italic| Some(Style { color, underline, italic });
        let s = match k {
            K::Skip => return None,
            K::Keyword if has(self.m_control) => st(c(0xd7, 0x8b, 0xff), false, true),
            K::Keyword if has(self.m_unsafe) => st(c(0xff, 0x7a, 0x93), false, false),
            K::Keyword => st(c(0xbb, 0x9a, 0xf7), false, false),
            K::Function if has(self.m_unsafe) => st(c(0xff, 0x7a, 0x93), false, false),
            K::Function => st(c(0x7a, 0xa2, 0xf7), false, false),
            K::Type => st(c(0x2a, 0xc3, 0xde), false, false),
            K::BuiltinType => st(c(0x4f, 0xd6, 0xbe), false, false),
            K::EnumMember => st(c(0xff, 0x9e, 0x64), false, false),
            K::Const => st(c(0xff, 0x9e, 0x64), false, false),
            K::Parameter => st(c(0xe0, 0xaf, 0x68), has(self.m_mutable), false),
            K::Variable if has(self.m_const) => st(c(0xff, 0x9e, 0x64), false, false),
            K::Variable => st(c(0xc0, 0xca, 0xf5), has(self.m_mutable), false),
            K::Property => st(c(0x73, 0xda, 0xca), has(self.m_mutable), false),
            K::SelfKw => st(c(0xf7, 0x76, 0x8e), has(self.m_mutable), false),
            K::SelfTy => st(c(0x2a, 0xc3, 0xde), false, false),
            K::Lifetime => st(c(0xff, 0x9e, 0x64), false, true),
            K::Macro => st(c(0x7d, 0xcf, 0xff), false, false),
            K::Attribute => st(c(0xe0, 0xaf, 0x68), false, false),
            K::Namespace => st(c(0x7d, 0xcf, 0xff), false, false),
            K::TypeParam => st(c(0x73, 0xda, 0xca), false, true),
            K::Label => st(c(0xe0, 0xaf, 0x68), false, true),
            K::Str => st(c(0x9e, 0xce, 0x6a), false, false),
            K::Number => st(c(0xff, 0x9e, 0x64), false, false),
            K::Comment if has(self.m_doc) => st(c(0x6b, 0x77, 0xa8), false, false),
            K::Comment => st(c(0x56, 0x5f, 0x89), false, false),
            K::Escape => st(c(0x89, 0xdd, 0xff), false, false),
            K::Unresolved => st(c(0xf7, 0x76, 0x8e), true, false),
        };
        // items from the standard library recede a little, like in RustRover
        let th = crate::theme::theme();
        match (s, has(self.m_stdlib)) {
            (Some(mut s), true) if matches!(k, K::Function | K::Type | K::Macro | K::Const | K::EnumMember | K::Namespace) => {
                s.color = th.adapt(dim(s.color));
                Some(s)
            }
            (Some(mut s), _) => {
                s.color = th.adapt(s.color);
                Some(s)
            }
            (s, _) => s,
        }
    }
}

impl Editor {
    /// Convert LSP relative-encoded tokens (UTF-16 columns) into char ranges.
    pub fn set_semantic_tokens(&mut self, data: &Value, version: u64) {
        let Some(arr) = data.as_array() else { return };
        let nums: Vec<u64> = arr.iter().filter_map(|v| v.as_u64()).collect();
        let mut toks = Vec::with_capacity(nums.len() / 5);
        let (mut line, mut col) = (0usize, 0usize);
        // per-line cache: (line, ascii?)
        for t in nums.chunks_exact(5) {
            let (dl, ds, len) = (t[0] as usize, t[1] as usize, t[2] as usize);
            if dl > 0 {
                line += dl;
                col = ds;
            } else {
                col += ds;
            }
            if line >= self.line_count() {
                break;
            }
            let ls = self.line_start(line);
            let (a, b) = (self.utf16_col_to_char(line, ls, col), self.utf16_col_to_char(line, ls, col + len));
            if b > a {
                toks.push(super::semantic::Tok { start: a, end: b, ty: t[3] as u16, mods: t[4] as u32 });
            }
        }
        self.sem.toks = toks;
        self.sem.for_version = Some(version);
        self.sem.requested = None;
    }

    fn utf16_col_to_char(&self, line: usize, ls: usize, units: usize) -> usize {
        let l = self.rope.line(line);
        if l.len_bytes() == l.len_chars() {
            return (ls + units).min(self.line_end(line));
        }
        let (mut u, mut n) = (0, 0);
        for ch in l.chars() {
            if u >= units || ch == '\n' {
                break;
            }
            u += ch.len_utf16();
            n += 1;
        }
        ls + n
    }

    /// `Some(version)` when fresh semantic tokens should be requested now.
    pub fn sem_due(&self) -> Option<u64> {
        if !self.lsp_on || self.sem.legend.is_none() {
            return None;
        }
        let stale = self.sem.for_version != Some(self.version);
        let pending = self.sem.requested == Some(self.version);
        (stale && !pending && self.version_changed.elapsed().as_millis() >= 120).then_some(self.version)
    }

    /// Keep tokens attached to their text while the user types, until the server catches up.
    pub(super) fn map_tokens(&mut self, edits: &[(usize, usize, String)]) {
        if self.sem.toks.is_empty() {
            return;
        }
        for t in &mut self.sem.toks {
            t.start = Self::map_range_start(edits, t.start);
            t.end = Self::map_pos(edits, t.end);
        }
    }

    pub fn mark_semantic_stale(&mut self) {
        self.sem.for_version = None;
        self.sem.requested = None;
        self.hint_cover = None;
        self.runnables_for = None;
        self.runnables_pending = None;
    }

    #[allow(dead_code)]
    pub fn touch_version_clock(&mut self) {
        self.version_changed = Instant::now();
    }
}
