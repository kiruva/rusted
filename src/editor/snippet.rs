//! LSP/VS Code snippet syntax, tab-stop sessions, and the snippet library.
use super::{Editor, Sel};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

/// (tab stop number, start char, end char), offsets into the expanded text.
pub type Stop = (u32, usize, usize);

fn find_close(cs: &[char], from: usize) -> usize {
    let (mut depth, mut k) = (1, from);
    while k < cs.len() {
        match cs[k] {
            '\\' => k += 1,
            '$' if cs.get(k + 1) == Some(&'{') => {
                depth += 1;
                k += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return k;
                }
            }
            _ => {}
        }
        k += 1;
    }
    cs.len()
}

fn expand_into(cs: &[char], defaults: &HashMap<u32, String>, out: &mut String, n: &mut usize, stops: &mut Vec<Stop>) {
    let push = |out: &mut String, n: &mut usize, c: char| {
        out.push(c);
        *n += 1;
    };
    let digits = |from: usize| -> Option<(u32, usize)> {
        let mut j = from;
        let mut v: u32 = 0;
        while j < cs.len() && cs[j].is_ascii_digit() {
            v = v.saturating_mul(10).saturating_add(cs[j].to_digit(10).unwrap());
            j += 1;
        }
        (j > from).then_some((v, j))
    };
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '\\' if i + 1 < cs.len() && matches!(cs[i + 1], '$' | '}' | '\\') => {
                push(out, n, cs[i + 1]);
                i += 2;
            }
            '$' if i + 1 < cs.len() => {
                if let Some((num, j)) = digits(i + 1) {
                    let start = *n;
                    for c in defaults.get(&num).cloned().unwrap_or_default().chars() {
                        push(out, n, c);
                    }
                    stops.push((num, start, *n));
                    i = j;
                } else if cs[i + 1] == '{' {
                    let close = find_close(cs, i + 2);
                    let body = &cs[i + 2..close.min(cs.len())];
                    let next = close + 1;
                    if let Some((num, j)) = digits(i + 2) {
                        let rel = j - (i + 2);
                        let start = *n;
                        match body.get(rel) {
                            Some(':') => expand_into(&body[rel + 1..], defaults, out, n, stops),
                            Some('|') => {
                                let choices: String = body[rel + 1..].iter().collect();
                                let first = choices.trim_end_matches('|').split(',').next().unwrap_or("").to_string();
                                for c in first.chars() {
                                    push(out, n, c);
                                }
                            }
                            _ => {
                                for c in defaults.get(&num).cloned().unwrap_or_default().chars() {
                                    push(out, n, c);
                                }
                            }
                        }
                        stops.push((num, start, *n));
                    } else if let Some(p) = body.iter().position(|c| *c == ':') {
                        // ${VAR:default}: variables are not supported, keep the default
                        expand_into(&body[p + 1..], defaults, out, n, stops);
                    }
                    i = next;
                } else if cs[i + 1].is_alphabetic() || cs[i + 1] == '_' {
                    let mut j = i + 1;
                    while j < cs.len() && (cs[j].is_alphanumeric() || cs[j] == '_') {
                        j += 1;
                    }
                    i = j; // $VARIABLE: unsupported, expands to nothing
                } else {
                    push(out, n, '$');
                    i += 1;
                }
            }
            c => {
                push(out, n, c);
                i += 1;
            }
        }
    }
}

/// Expand snippet source into plain text plus tab stops. Mirrors share the placeholder text.
pub fn expand(src: &str) -> (String, Vec<Stop>) {
    let cs: Vec<char> = src.chars().collect();
    let run = |defaults: &HashMap<u32, String>| {
        let (mut out, mut n, mut stops) = (String::new(), 0, vec![]);
        expand_into(&cs, defaults, &mut out, &mut n, &mut stops);
        (out, stops)
    };
    let (text, stops) = run(&HashMap::new());
    let chars: Vec<char> = text.chars().collect();
    let mut defaults = HashMap::new();
    for &(num, s, e) in &stops {
        if e > s {
            defaults.entry(num).or_insert_with(|| chars[s..e].iter().collect::<String>());
        }
    }
    if defaults.is_empty() { (text, stops) } else { run(&defaults) }
}

/// An active tab-stop session: groups of linked ranges in visiting order, last = final stop.
pub struct Session {
    pub groups: Vec<Vec<(usize, usize)>>,
    pub cur: usize,
}

impl Editor {
    /// Begin tab-stop navigation for a snippet whose expanded text starts at `base`.
    pub fn start_snippet(&mut self, base: usize, stops: &[Stop], total: usize) {
        let mut by: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
        for &(n, s, e) in stops {
            by.entry(n).or_default().push((base + s, base + e));
        }
        let fin = by.remove(&0).unwrap_or_else(|| vec![(base + total, base + total)]);
        let mut groups: Vec<Vec<(usize, usize)>> = by.into_values().collect();
        groups.push(fin);
        if groups.len() == 1 {
            self.snippet = None;
            self.sels = groups[0].iter().map(|&(a, b)| Sel { anchor: a, head: b }).collect();
            self.settle_after_snippet_move();
            return;
        }
        self.snippet = Some(Session { groups, cur: 0 });
        self.select_snippet_group(0);
    }

    fn settle_after_snippet_move(&mut self) {
        self.normalize();
        self.completion = None;
        self.group = None;
        self.want_col = None;
        self.reveal = true;
        self.last_input = std::time::Instant::now();
    }

    fn select_snippet_group(&mut self, g: usize) {
        let Some(s) = &mut self.snippet else { return };
        s.cur = g;
        let last = g + 1 == s.groups.len();
        let sels: Vec<Sel> = s.groups[g].iter().map(|&(a, b)| Sel { anchor: a, head: b }).collect();
        if last {
            self.snippet = None;
        }
        self.sels = sels;
        self.settle_after_snippet_move();
    }

    /// Tab / Shift+Tab inside a snippet. Returns false when no snippet is active.
    pub fn snippet_jump(&mut self, forward: bool) -> bool {
        let Some(s) = &self.snippet else { return false };
        let g = if forward { s.cur + 1 } else { s.cur.saturating_sub(1) };
        self.select_snippet_group(g);
        true
    }

    /// Drop the session when the cursors leave the current placeholder group.
    pub(super) fn validate_snippet(&mut self) {
        let Some(s) = &self.snippet else { return };
        let ok = self.sels.iter().all(|c| s.groups[s.cur].iter().any(|&(a, b)| a <= c.start() && c.end() <= b));
        if !ok {
            self.snippet = None;
        }
    }

    /// Replace `[a, b)` with a snippet (used by completion, snippets and tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn insert_snippet(&mut self, a: usize, b: usize, src: &str) {
        let indent = self.indent_of(self.line_of(a), self.col_of(a));
        let src = if src.contains('\n') { src.replace('\n', &format!("\n{indent}")) } else { src.to_string() };
        let (text, stops) = expand(&src);
        let n = text.chars().count();
        self.apply(super::Kind::Other, vec![(a, b, text)], super::After::Explicit(vec![Sel::caret(a + n)]));
        self.start_snippet(a, &stops, n);
    }
}

// ---------------- snippet library ----------------

#[derive(Clone, Debug)]
pub struct Snippet {
    pub prefix: String,
    pub description: String,
    pub body: String,
    /// File extensions this applies to; empty = all.
    pub langs: Vec<String>,
}

fn rs(prefix: &str, description: &str, body: &str) -> Snippet {
    Snippet { prefix: prefix.into(), description: description.into(), body: body.into(), langs: vec!["rs".into()] }
}

fn builtin() -> Vec<Snippet> {
    vec![
        rs("fn", "function", "fn ${1:name}($2) {\n    $0\n}"),
        rs("pfn", "public function", "pub fn ${1:name}($2) {\n    $0\n}"),
        rs("main", "main function", "fn main() {\n    $0\n}"),
        rs("impl", "impl block", "impl ${1:Type} {\n    $0\n}"),
        rs("implt", "trait impl", "impl ${1:Trait} for ${2:Type} {\n    $0\n}"),
        rs("struct", "struct", "struct ${1:Name} {\n    ${2:field}: ${3:Type},\n}$0"),
        rs("enum", "enum", "enum ${1:Name} {\n    ${2:Variant},\n}$0"),
        rs("trait", "trait", "trait ${1:Name} {\n    $0\n}"),
        rs("derive", "derive attribute", "#[derive(${1:Debug, Clone})]\n$0"),
        rs("match", "match expression", "match ${1:expr} {\n    ${2:pattern} => ${3:expr},\n    _ => $0,\n}"),
        rs("iflet", "if let", "if let ${1:Some(x)} = ${2:expr} {\n    $0\n}"),
        rs("whlet", "while let", "while let ${1:Some(x)} = ${2:expr} {\n    $0\n}"),
        rs("for", "for loop", "for ${1:item} in ${2:iter} {\n    $0\n}"),
        rs("while", "while loop", "while ${1:cond} {\n    $0\n}"),
        rs("loop", "loop", "loop {\n    $0\n}"),
        rs("test", "test function", "#[test]\nfn ${1:name}() {\n    $0\n}"),
        rs("tmod", "test module", "#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn ${1:name}() {\n        $0\n    }\n}"),
        rs("pln", "println!", "println!(\"$1\"$2);$0"),
        rs("eln", "eprintln!", "eprintln!(\"$1\"$2);$0"),
        rs("dbg", "dbg!", "dbg!($1);$0"),
        rs("asr", "assert_eq!", "assert_eq!(${1:left}, ${2:right});$0"),
        rs("res", "Result type", "Result<${1:T}, ${2:Error}>$0"),
        rs("closure", "closure", "|${1:x}| ${2:expr}$0"),
    ]
}

/// `~/.config/rusted/snippets.toml`:
/// ```toml
/// [[snippet]]
/// prefix = "tfn"
/// description = "test fn"
/// lang = ["rs"]            # optional
/// body = ["fn ${1:name}() {", "    $0", "}"]   # string or list of lines
/// ```
pub fn parse_user(text: &str) -> Vec<Snippet> {
    let Ok(t) = text.parse::<toml::Table>() else { return vec![] };
    let Some(arr) = t.get("snippet").and_then(|v| v.as_array()) else { return vec![] };
    arr.iter()
        .filter_map(|s| {
            let prefix = s.get("prefix")?.as_str()?.to_string();
            let body = match s.get("body")? {
                toml::Value::String(b) => b.clone(),
                toml::Value::Array(a) => a.iter().filter_map(|l| l.as_str()).collect::<Vec<_>>().join("\n"),
                _ => return None,
            };
            let langs = match s.get("lang") {
                Some(toml::Value::Array(a)) => a.iter().filter_map(|l| l.as_str().map(str::to_owned)).collect(),
                Some(toml::Value::String(l)) => vec![l.clone()],
                _ => vec![],
            };
            Some(Snippet {
                prefix,
                description: s.get("description").and_then(|d| d.as_str()).unwrap_or("").to_string(),
                body,
                langs,
            })
        })
        .collect()
}

pub fn config_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("rusted/snippets.toml"))
}

static ALL: OnceLock<Vec<Snippet>> = OnceLock::new();

/// Built-ins plus user snippets (user entries override built-ins with the same prefix/language).
pub fn all() -> &'static [Snippet] {
    ALL.get_or_init(|| {
        let user = config_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse_user(&t)).unwrap_or_default();
        let mut v: Vec<Snippet> = builtin()
            .into_iter()
            .filter(|b| !user.iter().any(|u| u.prefix == b.prefix && (u.langs.is_empty() || u.langs.iter().any(|l| b.langs.contains(l)))))
            .collect();
        v.extend(user);
        v
    })
}

pub fn for_ext(ext: &str) -> impl Iterator<Item = &'static Snippet> + '_ {
    all().iter().filter(move |s| s.langs.is_empty() || s.langs.iter().any(|l| l.eq_ignore_ascii_case(ext)))
}
