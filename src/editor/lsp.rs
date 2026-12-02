//! Editor-side LSP data (diagnostics, completion, hover) and helpers.
use super::{After, Editor, Kind, Sel, is_word};
use egui::Color32;
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Diag {
    pub sl: usize,
    pub sc: usize,
    pub el: usize,
    pub ec: usize,
    /// 1 error, 2 warning, 3 info, 4 hint
    pub severity: u8,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub sl: usize,
    pub sc: usize,
    pub el: usize,
    pub ec: usize,
    pub text: String,
}

/// (start line, start col, end line, end col, new text), LSP coordinates (UTF-16).
pub type LspEdit = (usize, usize, usize, usize, String);

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub detail: Option<String>,
    pub kind: u8,
    pub sort: String,
    pub filter: String,
    pub text_edit: Option<LspEdit>,
    pub insert_text: String,
    pub snippet: bool,
    pub additional: Vec<LspEdit>,
}

pub struct Completion {
    pub items: Vec<Item>,
    pub shown: Vec<usize>,
    pub prefix: Option<String>,
    pub selected: usize,
}

/// The active signature of a signatureHelp response.
pub struct SigHelp {
    pub label: String,
    /// Char ranges of each parameter within `label`.
    pub params: Vec<(usize, usize)>,
    pub active: Option<usize>,
    pub param_doc: Option<String>,
    pub doc: Option<String>,
    pub index: usize,
    pub total: usize,
}

pub enum Event {
    /// kind: 1 invoked, 2 trigger character, 3 content change / cursor move
    Signature { line: usize, col: usize, kind: u8, trigger: Option<char> },
    Completion { line: usize, col: usize, trigger: Option<char> },
    Hover { line: usize, col: usize, pos: usize },
    Definition { line: usize, col: usize },
}

pub struct HoverState {
    pub at: Option<(usize, std::time::Instant)>,
    pub requested: Option<usize>,
    pub text: Option<(usize, String)>,
}

impl Default for HoverState {
    fn default() -> Self {
        Self { at: None, requested: None, text: None }
    }
}

fn pos_of(v: &Value) -> (usize, usize) {
    (v["line"].as_u64().unwrap_or(0) as usize, v["character"].as_u64().unwrap_or(0) as usize)
}
fn range_of(v: &Value) -> (usize, usize, usize, usize) {
    let (a, b) = pos_of(&v["start"]);
    let (c, d) = pos_of(&v["end"]);
    (a, b, c, d)
}

pub fn parse_diags(v: &Value) -> Vec<Diag> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|d| {
                    let (sl, sc, el, ec) = range_of(&d["range"]);
                    Diag {
                        sl,
                        sc,
                        el,
                        ec,
                        severity: d["severity"].as_u64().unwrap_or(1) as u8,
                        message: d["message"].as_str().unwrap_or("").to_string(),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_edits(v: &Value) -> Vec<LspEdit> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|e| {
                    let (sl, sc, el, ec) = range_of(&e["range"]);
                    (sl, sc, el, ec, e["newText"].as_str().unwrap_or("").to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_completion(v: &Value) -> Vec<Item> {
    let arr = if v.is_array() { v.as_array() } else { v["items"].as_array() };
    arr.map(|a| {
        a.iter()
            .map(|i| {
                let label = i["label"].as_str().unwrap_or("").to_string();
                let te = &i["textEdit"];
                let text_edit = if te.is_object() {
                    let r = if te["range"].is_object() { &te["range"] } else { &te["replace"] };
                    let (sl, sc, el, ec) = range_of(r);
                    Some((sl, sc, el, ec, te["newText"].as_str().unwrap_or("").to_string()))
                } else {
                    None
                };
                Item {
                    detail: i["detail"].as_str().or(i["labelDetails"]["detail"].as_str()).map(str::to_owned),
                    kind: i["kind"].as_u64().unwrap_or(0) as u8,
                    sort: i["sortText"].as_str().unwrap_or(&label).to_string(),
                    filter: i["filterText"].as_str().unwrap_or(&label).to_string(),
                    insert_text: i["insertText"].as_str().unwrap_or(&label).to_string(),
                    snippet: i["insertTextFormat"].as_u64() == Some(2),
                    additional: parse_edits(&i["additionalTextEdits"]),
                    label,
                    text_edit,
                }
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Flatten hover contents (MarkupContent | MarkedString | [MarkedString]) to display text.
pub fn parse_hover(v: &Value) -> Option<String> {
    fn one(c: &Value) -> String {
        match c {
            Value::String(s) => s.clone(),
            Value::Object(o) => o.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            _ => String::new(),
        }
    }
    let c = &v["contents"];
    let s = match c {
        Value::Array(a) => a.iter().map(one).collect::<Vec<_>>().join("\n\n"),
        other => one(other),
    };
    let s: String = s.lines().filter(|l| !l.trim_start().starts_with("```")).collect::<Vec<_>>().join("\n");
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn doc_text(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.get("value")?.as_str()?.to_string(),
        _ => return None,
    };
    let s: String = s.lines().filter(|l| !l.trim_start().starts_with("```")).collect::<Vec<_>>().join("\n");
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

pub fn parse_signature(v: &Value) -> Option<SigHelp> {
    let sigs = v["signatures"].as_array()?;
    let index = (v["activeSignature"].as_u64().unwrap_or(0) as usize).min(sigs.len().checked_sub(1)?);
    let sig = &sigs[index];
    let label = sig["label"].as_str()?.to_string();
    // LSP offsets are UTF-16 code units into the label
    let to_char = |u: usize| {
        let (mut units, mut n) = (0, 0);
        for c in label.chars() {
            if units >= u {
                break;
            }
            units += c.len_utf16();
            n += 1;
        }
        n
    };
    let infos = sig["parameters"].as_array().cloned().unwrap_or_default();
    let params: Vec<(usize, usize)> = infos
        .iter()
        .map(|p| match &p["label"] {
            Value::Array(a) if a.len() == 2 => {
                (to_char(a[0].as_u64().unwrap_or(0) as usize), to_char(a[1].as_u64().unwrap_or(0) as usize))
            }
            Value::String(t) => label
                .find(t.as_str())
                .map(|b| {
                    let s = label[..b].chars().count();
                    (s, s + t.chars().count())
                })
                .unwrap_or((0, 0)),
            _ => (0, 0),
        })
        .collect();
    let active = sig["activeParameter"].as_u64().or(v["activeParameter"].as_u64()).map(|n| n as usize);
    let param_doc = active.and_then(|a| infos.get(a)).and_then(|p| doc_text(&p["documentation"]));
    Some(SigHelp { label, params, active, param_doc, doc: doc_text(&sig["documentation"]), index, total: sigs.len() })
}

/// First location of a definition response: (uri, line, col).
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_location(v: &Value) -> Option<(String, usize, usize)> {
    let l = if v.is_array() { v.get(0)? } else { v };
    if l.is_null() {
        return None;
    }
    let (uri, range) = if l["targetUri"].is_string() {
        (&l["targetUri"], &l["targetSelectionRange"])
    } else {
        (&l["uri"], &l["range"])
    };
    let (line, col) = pos_of(&range["start"]);
    Some((uri.as_str()?.to_string(), line, col))
}

fn fuzzy_rank(filter: &str, prefix: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(0);
    }
    let (f, p) = (filter.to_lowercase(), prefix.to_lowercase());
    if f.starts_with(&p) {
        return Some(0);
    }
    if f.contains(&p) {
        return Some(1);
    }
    let mut it = f.chars();
    p.chars().all(|c| it.any(|x| x == c)).then_some(2)
}

impl Editor {
    pub fn lsp_pos(&self, p: usize) -> (usize, usize) {
        let line = self.line_of(p);
        let ls = self.line_start(line);
        let col = self.rope.line(line).chars().take(p - ls).map(char::len_utf16).sum();
        (line, col)
    }

    pub fn from_lsp(&self, line: usize, col: usize) -> usize {
        if line >= self.line_count() {
            return self.len();
        }
        let ls = self.line_start(line);
        let (mut u, mut n) = (0, 0);
        for c in self.rope.line(line).chars() {
            if u >= col || c == '\n' {
                break;
            }
            u += c.len_utf16();
            n += 1;
        }
        (ls + n).min(self.line_end(line))
    }

    fn to_chars(&self, e: &LspEdit) -> (usize, usize, String) {
        let a = self.from_lsp(e.0, e.1);
        let b = self.from_lsp(e.2, e.3).max(a);
        (a, b, e.4.clone())
    }

    /// Apply server edits (e.g. formatting) as one undo step, keeping cursors mapped.
    pub fn apply_lsp_edits(&mut self, edits: &[LspEdit]) {
        self.apply_lsp_edits_snippet(edits, None);
    }

    /// Word prefix directly before the primary caret and its start.
    pub fn word_prefix(&self) -> (usize, String) {
        let h = self.sels.last().map_or(0, |s| s.head);
        let mut a = h;
        while a > 0 && is_word(self.rope.char(a - 1)) {
            a -= 1;
        }
        (a, self.rope.slice(a..h).to_string())
    }

    pub fn request_signature(&mut self, kind: u8, trigger: Option<char>) {
        if !self.lsp_on {
            return;
        }
        let h = self.sels.last().map_or(0, |s| s.head);
        let (line, col) = self.lsp_pos(h);
        self.events.push(super::lsp::Event::Signature { line, col, kind, trigger });
    }

    pub fn request_completion(&mut self, trigger: Option<char>) {
        if !self.lsp_on {
            // no language server: still offer snippets for this file type
            if trigger != Some('.') && !self.snippet_items().is_empty() {
                self.set_completion(vec![]);
            }
            return;
        }
        let h = self.sels.last().map_or(0, |s| s.head);
        let (line, col) = self.lsp_pos(h);
        self.events.push(super::lsp::Event::Completion { line, col, trigger });
    }

    fn snippet_items(&self) -> Vec<Item> {
        super::snippet::for_ext(&self.ext)
            .map(|s| Item {
                label: s.prefix.clone(),
                detail: Some(if s.description.is_empty() { "snippet".into() } else { format!("snippet · {}", s.description) }),
                kind: 15,
                sort: format!("zzz{}", s.prefix),
                filter: s.prefix.clone(),
                text_edit: None,
                insert_text: s.body.clone(),
                snippet: true,
                additional: vec![],
            })
            .collect()
    }

    pub fn set_completion(&mut self, mut items: Vec<Item>) {
        items.extend(self.snippet_items());
        if items.is_empty() {
            self.completion = None;
            return;
        }
        self.completion = Some(Completion { items, shown: vec![], prefix: None, selected: 0 });
        self.refilter_completion();
    }

    /// Recompute the visible, ranked list for the current word prefix.
    pub fn refilter_completion(&mut self) {
        let (_, prefix) = self.word_prefix();
        let Some(c) = &mut self.completion else { return };
        if c.prefix.as_deref() == Some(&prefix) {
            return;
        }
        let mut ranked: Vec<(u8, &str, usize)> = c
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| fuzzy_rank(&it.filter, &prefix).map(|r| (r, it.sort.as_str(), i)))
            .collect();
        ranked.sort();
        c.shown = ranked.into_iter().take(200).map(|r| r.2).collect();
        c.prefix = Some(prefix);
        c.selected = 0;
        if c.shown.is_empty() {
            self.completion = None;
        }
    }

    pub fn completion_move(&mut self, d: i32) {
        if let Some(c) = &mut self.completion {
            let n = c.shown.len() as i32;
            c.selected = (c.selected as i32 + d).rem_euclid(n) as usize;
        }
    }

    pub fn accept_completion(&mut self, which: Option<usize>) {
        let Some(c) = self.completion.take() else { return };
        let Some(&idx) = c.shown.get(which.unwrap_or(c.selected)) else { return };
        let item = &c.items[idx];
        let head = self.sels.last().unwrap().head;
        let (wstart, _) = self.word_prefix();
        let (mut a, mut b, raw) = match &item.text_edit {
            Some(e) => self.to_chars(e),
            None => (wstart, head, item.insert_text.clone()),
        };
        if b < head && self.line_of(b) == self.line_of(head) && a <= head {
            b = head; // user kept typing after the request was made
        }
        a = a.min(b);
        // servers expect the editor to re-indent continuation lines (insertTextMode: adjustIndentation)
        let indent = self.indent_of(self.line_of(a), self.col_of(a));
        let raw = if raw.contains('\n') { raw.replace('\n', &format!("\n{indent}")) } else { raw };
        let (text, stops) = if item.snippet { super::snippet::expand(&raw) } else { (raw, vec![]) };
        let n = text.chars().count();
        let mut edits: Vec<(usize, usize, String, bool)> = vec![(a, b, text, true)];
        for e in &item.additional {
            let (x, y, t) = self.to_chars(e);
            edits.push((x, y, t, false));
        }
        edits.sort_by_key(|e| e.0);
        let (mut d, mut base) = (0isize, a);
        for (s, e, t, primary) in &edits {
            if *primary {
                base = (*s as isize + d) as usize;
            }
            d += t.chars().count() as isize - (*e - *s) as isize;
        }
        let plain = edits.into_iter().map(|(s, e, t, _)| (s, e, t)).collect();
        self.apply(Kind::Other, plain, After::Explicit(vec![Sel::caret(base + n)]));
        if !stops.is_empty() {
            self.start_snippet(base, &stops, n);
        }
    }

    pub fn hover_text_for(&self, pos: usize) -> Option<&str> {
        let (start, text) = self.hover.text.as_ref()?;
        (self.word_range_at(pos).0 == *start).then_some(text.as_str())
    }
}

// ---------------- symbols ----------------

#[derive(Clone, Debug)]
pub struct Symbol {
    pub name: String,
    pub kind: u8,
    pub container: Option<String>,
    pub uri: String,
    pub line: usize,
    pub col: usize,
}

/// workspace/symbol: SymbolInformation[] | WorkspaceSymbol[]
pub fn parse_workspace_symbols(v: &Value) -> Vec<Symbol> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let loc = &s["location"];
                    let (line, col) = pos_of(&loc["range"]["start"]);
                    Some(Symbol {
                        name: s["name"].as_str()?.to_string(),
                        kind: s["kind"].as_u64().unwrap_or(0) as u8,
                        container: s["containerName"].as_str().filter(|c| !c.is_empty()).map(str::to_owned),
                        uri: loc["uri"].as_str()?.to_string(),
                        line,
                        col,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// textDocument/documentSymbol: DocumentSymbol[] (nested) | SymbolInformation[]
pub fn parse_document_symbols(v: &Value, uri: &str) -> Vec<Symbol> {
    fn walk(a: &[Value], parent: Option<&str>, uri: &str, out: &mut Vec<Symbol>) {
        for s in a {
            let Some(name) = s["name"].as_str() else { continue };
            let (line, col) = if s["selectionRange"].is_object() {
                pos_of(&s["selectionRange"]["start"])
            } else if s["location"].is_object() {
                pos_of(&s["location"]["range"]["start"])
            } else {
                pos_of(&s["range"]["start"])
            };
            out.push(Symbol {
                name: name.to_string(),
                kind: s["kind"].as_u64().unwrap_or(0) as u8,
                container: parent.map(str::to_owned).or_else(|| s["containerName"].as_str().filter(|c| !c.is_empty()).map(str::to_owned)),
                uri: uri.to_string(),
                line,
                col,
            });
            if let Some(ch) = s["children"].as_array() {
                walk(ch, Some(name), uri, out);
            }
        }
    }
    let mut out = vec![];
    if let Some(a) = v.as_array() {
        walk(a, None, uri, &mut out);
    }
    out
}

pub fn symbol_badge(kind: u8) -> (&'static str, Color32) {
    let c = |r, g, b| crate::theme::tk(r, g, b);
    match kind {
        2 | 3 => ("m", c(0x7d, 0xcf, 0xff)),
        5 | 23 => ("S", c(0x2a, 0xc3, 0xde)),
        6 | 9 | 12 => ("ƒ", c(0x7a, 0xa2, 0xf7)),
        7 | 8 => ("p", c(0x73, 0xda, 0xca)),
        10 | 22 => ("E", c(0xff, 0x9e, 0x64)),
        11 => ("T", c(0x2a, 0xc3, 0xde)),
        13 => ("v", c(0xc0, 0xca, 0xf5)),
        14 => ("c", c(0xff, 0x9e, 0x64)),
        26 => ("T", c(0xbb, 0x9a, 0xf7)),
        _ => ("·", c(0x9a, 0xa5, 0xce)),
    }
}

// ---------------- workspace edits, code actions, rename ----------------

pub enum FileOp {
    /// uri, edits, index of the edit whose text is snippet syntax (rust-analyzer refactors)
    Edits(String, Vec<LspEdit>, Option<usize>),
    Rename(String, String),
    Create(String),
    Delete(String),
}

pub fn parse_workspace_edit(v: &Value) -> Vec<FileOp> {
    let mut ops = vec![];
    if let Some(a) = v["documentChanges"].as_array() {
        for c in a {
            match c["kind"].as_str() {
                Some("rename") => {
                    if let (Some(o), Some(n)) = (c["oldUri"].as_str(), c["newUri"].as_str()) {
                        ops.push(FileOp::Rename(o.into(), n.into()));
                    }
                }
                Some("create") => ops.extend(c["uri"].as_str().map(|u| FileOp::Create(u.into()))),
                Some("delete") => ops.extend(c["uri"].as_str().map(|u| FileOp::Delete(u.into()))),
                _ => {
                    if let Some(u) = c["textDocument"]["uri"].as_str() {
                        let snip = c["edits"].as_array().and_then(|a| a.iter().position(|e| e["insertTextFormat"].as_u64() == Some(2)));
                        ops.push(FileOp::Edits(u.into(), parse_edits(&c["edits"]), snip));
                    }
                }
            }
        }
    } else if let Some(m) = v["changes"].as_object() {
        for (u, e) in m {
            ops.push(FileOp::Edits(u.clone(), parse_edits(e), None));
        }
    }
    ops
}

#[derive(Clone)]
pub struct Action {
    pub title: String,
    pub kind: String,
    pub preferred: bool,
    pub raw: Value,
}

/// textDocument/codeAction result; drops disabled and command-only entries.
pub fn parse_code_actions(v: &Value) -> Vec<Action> {
    let mut out: Vec<Action> = v
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|x| x["disabled"].is_null() && (x["edit"].is_object() || !x["data"].is_null()))
                .map(|x| Action {
                    title: x["title"].as_str().unwrap_or("").to_string(),
                    kind: x["kind"].as_str().unwrap_or("").to_string(),
                    preferred: x["isPreferred"].as_bool().unwrap_or(false),
                    raw: x.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|a| (!a.preferred, !a.kind.starts_with("quickfix")));
    out
}

/// textDocument/prepareRename: `None` = not renameable here. Otherwise (range, placeholder).
pub fn parse_prepare_rename(v: &Value) -> Option<(Option<(usize, usize, usize, usize)>, Option<String>)> {
    if v.is_null() {
        return None;
    }
    if v["defaultBehavior"].as_bool() == Some(true) {
        return Some((None, None));
    }
    if v["range"].is_object() {
        return Some((Some(range_of(&v["range"])), v["placeholder"].as_str().map(str::to_owned)));
    }
    if v["start"].is_object() {
        return Some((Some(range_of(v)), None));
    }
    None
}

pub fn diag_json(d: &Diag) -> Value {
    serde_json::json!({
        "range": {"start": {"line": d.sl, "character": d.sc}, "end": {"line": d.el, "character": d.ec}},
        "severity": d.severity,
        "message": d.message,
    })
}

/// textDocument/references: Location[] -> (uri, line, col)
pub fn parse_locations(v: &Value) -> Vec<(String, usize, usize)> {
    let single;
    let arr = if v.is_array() {
        v.as_array()
    } else if v.is_object() {
        single = vec![v.clone()];
        Some(&single)
    } else {
        None
    };
    arr.map(|a| {
            a.iter()
                .filter_map(|l| {
                    let (uri, range) = if l["targetUri"].is_string() { (&l["targetUri"], &l["targetSelectionRange"]) } else { (&l["uri"], &l["range"]) };
                    let (line, col) = pos_of(&range["start"]);
                    Some((uri.as_str()?.to_string(), line, col))
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Editor {
    /// Apply server edits; the edit at `snippet` (if any) is snippet syntax and starts a tab-stop session.
    pub fn apply_lsp_edits_snippet(&mut self, edits: &[LspEdit], snippet: Option<usize>) {
        let mut v: Vec<(usize, usize, String, bool)> = edits
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let (a, b, t) = self.to_chars(e);
                (a, b, t, Some(i) == snippet)
            })
            .collect();
        v.sort_by_key(|e| e.0);
        let mut out: Vec<(usize, usize, String, bool)> = vec![];
        for e in v {
            if out.last().is_none_or(|l| e.0 >= l.1) {
                out.push(e);
            }
        }
        let (mut stops, mut base, mut n, mut d) = (vec![], None, 0, 0isize);
        for e in out.iter_mut() {
            if e.3 {
                let (text, st) = super::snippet::expand(&e.2);
                n = text.chars().count();
                stops = st;
                e.2 = text;
                base = Some((e.0 as isize + d) as usize);
            }
            d += e.2.chars().count() as isize - (e.1 - e.0) as isize;
        }
        self.apply(Kind::Other, out.into_iter().map(|(a, b, t, _)| (a, b, t)).collect(), After::Map);
        if let (Some(b), false) = (base, stops.is_empty()) {
            self.start_snippet(b, &stops, n);
        }
    }
}

// ---------------- inlay hints & symbol highlights ----------------

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct HintData {
    pub pos: usize,
    pub label: String,
    /// 1 = type, 2 = parameter
    pub kind: u8,
}

impl Editor {
    pub fn set_hints(&mut self, v: &Value, version: u64, from: usize, to: usize) {
        let mut hints: Vec<HintData> = v
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|h| {
                        let (line, col) = pos_of(&h["position"]);
                        let label = match &h["label"] {
                            Value::String(s) => s.clone(),
                            Value::Array(parts) => parts.iter().filter_map(|p| p["value"].as_str()).collect::<String>(),
                            _ => return None,
                        };
                        if label.is_empty() {
                            return None;
                        }
                        let pad_l = if h["paddingLeft"].as_bool() == Some(true) && !label.starts_with(' ') { " " } else { "" };
                        Some(HintData {
                            pos: self.from_lsp(line, col),
                            label: format!("{pad_l}{label}"),
                            kind: h["kind"].as_u64().unwrap_or(1) as u8,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        hints.sort_by_key(|h| h.pos);
        self.hints = hints;
        self.hint_cover = Some((version, from, to));
        self.hint_pending = None;
    }

    /// `(first line, last line, version)` to request inlay hints for, when due.
    pub fn hints_due(&self) -> Option<(usize, usize, u64)> {
        if !self.lsp_on || !self.hints_on || self.version_changed.elapsed().as_millis() < 150 {
            return None;
        }
        let (vf, vl) = self.view_lines;
        let covered = |c: Option<(u64, usize, usize)>| c.is_some_and(|(v, a, b)| v == self.version && a <= vf && b >= vl);
        if covered(self.hint_cover) || covered(self.hint_pending) {
            return None;
        }
        Some((vf.saturating_sub(30), (vl + 30).min(self.line_count()), self.version))
    }

    pub fn hl_key(&self) -> (u64, usize) {
        (self.version, self.sels.last().map_or(0, |s| s.head))
    }

    /// LSP position to request document highlights for, once the caret has settled on an identifier.
    pub fn hl_due(&mut self) -> Option<(usize, usize)> {
        if !self.lsp_on || self.last_input.elapsed().as_millis() < 250 {
            return None;
        }
        let key = self.hl_key();
        if self.hl_done == Some(key) {
            return None;
        }
        self.hl_done = Some(key);
        let h = key.1;
        let on_ident = self.char_at(h).is_some_and(is_word) || self.before(h).is_some_and(is_word);
        if !on_ident {
            self.doc_hl.clear();
            return None;
        }
        Some(self.lsp_pos(h))
    }

    pub fn set_doc_highlights(&mut self, v: &Value, key: (u64, usize)) {
        if self.hl_key() != key {
            return;
        }
        self.doc_hl = v
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|h| {
                        let (sl, sc, el, ec) = range_of(&h["range"]);
                        (self.from_lsp(sl, sc), self.from_lsp(el, ec), h["kind"].as_u64().unwrap_or(1) as u8)
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
}

// ---------------- runnables (▶ run / test / debug) ----------------

#[derive(Clone, Debug, Default)]
pub struct Runnable {
    /// 0-based line of the item (fn main, #[test] fn, mod tests)
    pub line: usize,
    pub label: String,
    pub cargo_args: Vec<String>,
    pub exec_args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub is_test: bool,
}

/// `experimental/runnables` result: the cargo runnables of a file.
pub fn parse_runnables(v: &Value) -> Vec<Runnable> {
    let strs = |x: &Value| -> Vec<String> { x.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default() };
    v.as_array()
        .map(|a| {
            a.iter()
                .filter(|r| r["kind"] == "cargo")
                .filter_map(|r| {
                    let args = &r["args"];
                    let mut cargo_args = strs(&args["cargoArgs"]);
                    cargo_args.extend(strs(&args["cargoExtraArgs"]));
                    let range = if r["location"]["targetSelectionRange"].is_object() { &r["location"]["targetSelectionRange"] } else { &r["location"]["targetRange"] };
                    let line = range["start"]["line"].as_u64()? as usize;
                    let env = args["environment"]
                        .as_object()
                        .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
                        .unwrap_or_default();
                    Some(Runnable {
                        line,
                        label: r["label"].as_str().unwrap_or("").to_string(),
                        is_test: cargo_args.first().is_some_and(|c| c == "test"),
                        cargo_args,
                        exec_args: strs(&args["executableArgs"]),
                        cwd: args["cwd"].as_str().map(str::to_owned),
                        env,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Runnable {
    /// Short name for menus: the test path, or "main"/package.
    pub fn short(&self) -> String {
        if let Some(t) = self.exec_args.first().filter(|_| self.is_test) {
            return t.clone();
        }
        let pkg = self.cargo_args.iter().position(|a| a == "--package" || a == "-p").and_then(|i| self.cargo_args.get(i + 1));
        let bin = self.cargo_args.iter().position(|a| a == "--bin").and_then(|i| self.cargo_args.get(i + 1));
        match (self.cargo_args.first().map(String::as_str), bin.or(pkg)) {
            (Some("test"), Some(p)) => format!("tests of {p}"),
            (_, Some(p)) => p.clone(),
            _ => self.label.clone(),
        }
    }

    /// Arguments to build this target without running it (for the debugger and profiler).
    pub fn build_args(&self) -> Vec<String> {
        let mut a = self.cargo_args.clone();
        match a.first().map(String::as_str) {
            Some("run") => a[0] = "build".into(),
            Some("test") => a.insert(1, "--no-run".into()),
            Some("bench") => a.insert(1, "--no-run".into()),
            _ => {}
        }
        a
    }
}

impl Editor {
    /// Runnable at or closest above `line` (a test inside `mod tests` wins over the module).
    pub fn runnable_at(&self, line: usize) -> Option<usize> {
        self.runnables.iter().enumerate().filter(|(_, r)| r.line <= line).max_by_key(|(_, r)| r.line).map(|(i, _)| i)
    }

    pub fn runnable_on_line(&self, line: usize) -> Option<usize> {
        self.runnables.iter().position(|r| r.line == line)
    }

    pub fn runnables_due(&self) -> Option<u64> {
        let stale = self.runnables_for != Some(self.version);
        (self.lsp_on && stale && self.runnables_pending != Some(self.version) && self.version_changed.elapsed().as_millis() >= 300)
            .then_some(self.version)
    }

    /// Breakpoint lines (0-based, sorted).
    pub fn breakpoint_lines(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.breakpoints.iter().map(|&a| self.line_of(a)).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn has_breakpoint(&self, line: usize) -> bool {
        self.breakpoints.iter().any(|&a| self.line_of(a) == line)
    }

    pub fn toggle_breakpoint(&mut self, line: usize) {
        if self.has_breakpoint(line) {
            let l = |a: &usize| self.rope.char_to_line((*a).min(self.rope.len_chars()));
            let keep: Vec<usize> = self.breakpoints.iter().copied().filter(|a| l(a) != line).collect();
            self.breakpoints = keep;
        } else if line < self.line_count() {
            self.breakpoints.push(self.line_start(line));
        }
    }
}

impl Runnable {
    /// Arguments to build this target optimized (with debug info added via env) for profiling.
    pub fn profile_args(&self) -> Vec<String> {
        let mut a = self.build_args();
        if !a.iter().any(|x| x == "--release") {
            let at = if a.get(1).is_some_and(|x| x == "--no-run") { 2 } else { 1 };
            a.insert(at.min(a.len()), "--release".into());
        }
        a
    }
}
