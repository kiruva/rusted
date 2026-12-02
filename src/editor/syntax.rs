//! Incremental tree-sitter highlighting over a rope.
use egui::Color32;
use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Node, Parser, Query, QueryCursor, Tree};

pub struct Syntax {
    parser: Parser,
    tree: Option<Tree>,
    query: Query,
    colors: Vec<Option<Color32>>,
    cursor: QueryCursor,
    dirty: bool,
    /// Line-comment prefix, if the language has one.
    pub comment: Option<&'static str>,
}

impl Syntax {
    pub fn for_extension(ext: &str) -> Option<Self> {
        let (lang, q, comment) = language_spec(&ext.to_ascii_lowercase())?;
        let mut parser = Parser::new();
        parser.set_language(&lang).ok()?;
        let query = Query::new(&lang, &q).ok()?;
        let colors = query.capture_names().iter().map(|n| color_for(n)).collect();
        Some(Self { parser, tree: None, query, colors, cursor: QueryCursor::new(), dirty: true, comment })
    }

    /// Multi-line constructs that can be folded: (start row, end row), outermost per start row.
    pub fn fold_ranges(&self) -> Vec<(usize, usize)> {
        let Some(tree) = &self.tree else { return vec![] };
        let mut out: Vec<(usize, usize)> = vec![];
        let mut cur = tree.walk();
        let mut descended = true;
        loop {
            if descended {
                let n = cur.node();
                if n.is_named() && is_fold_kind(n.kind()) {
                    let (s, e) = (n.start_position().row, n.end_position().row);
                    if e > s {
                        out.push((s, e));
                    }
                }
                if cur.goto_first_child() {
                    continue;
                }
            }
            if cur.goto_next_sibling() {
                descended = true;
            } else if cur.goto_parent() {
                descended = false;
            } else {
                break;
            }
        }
        out.sort_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
        out.dedup_by_key(|r| r.0);
        out
    }

    pub fn edit(&mut self, e: &InputEdit) {
        if let Some(t) = &mut self.tree {
            t.edit(e);
        }
        self.dirty = true;
    }

    pub fn reparse(&mut self, rope: &Rope) {
        if !self.dirty {
            return;
        }
        let len = rope.len_bytes();
        let mut cb = |byte: usize, _p: tree_sitter::Point| -> &[u8] {
            if byte >= len {
                return &[];
            }
            let (chunk, start, _, _) = rope.chunk_at_byte(byte);
            &chunk.as_bytes()[byte - start..]
        };
        self.tree = self.parser.parse_with_options(&mut cb, self.tree.as_ref(), None);
        self.dirty = false;
    }

    /// Colors for each byte in `range` (None = default text color).
    pub fn highlight(&mut self, rope: &Rope, range: std::ops::Range<usize>) -> Vec<Option<Color32>> {
        let mut out = vec![None; range.len()];
        let th = crate::theme::theme();
        let Some(tree) = &self.tree else { return out };
        self.cursor.set_byte_range(range.clone());
        let mut caps = self.cursor.captures(&self.query, tree.root_node(), |n: Node| {
            rope.byte_slice(n.byte_range()).chunks().map(str::as_bytes)
        });
        while let Some((m, ci)) = caps.next() {
            let cap = m.captures()[*ci];
            let Some(color) = self.colors[cap.index as usize] else { continue };
            let r = cap.node.byte_range();
            let (s, e) = (r.start.max(range.start), r.end.min(range.end));
            if s < e {
                out[s - range.start..e - range.start].fill(Some(th.adapt(color)));
            }
        }
        out
    }
}

/// Grammar, highlight query and line-comment prefix for a (lowercase) file extension.
fn language_spec(ext: &str) -> Option<(Language, String, Option<&'static str>)> {
    use tree_sitter_language::LanguageFn;
    let l = |f: LanguageFn| Language::new(f);
    Some(match ext {
        "rs" => (l(tree_sitter_rust::LANGUAGE), tree_sitter_rust::HIGHLIGHTS_QUERY.into(), Some("//")),
        "toml" | "lock" => (l(tree_sitter_toml_ng::LANGUAGE), tree_sitter_toml_ng::HIGHLIGHTS_QUERY.into(), Some("#")),
        "json" | "jsonc" | "geojson" => (l(tree_sitter_json::LANGUAGE), tree_sitter_json::HIGHLIGHTS_QUERY.into(), None),
        "yaml" | "yml" => (l(tree_sitter_yaml::LANGUAGE), tree_sitter_yaml::HIGHLIGHTS_QUERY.into(), Some("#")),
        "sh" | "bash" | "zsh" => (l(tree_sitter_bash::LANGUAGE), tree_sitter_bash::HIGHLIGHT_QUERY.into(), Some("#")),
        "md" | "markdown" => (l(tree_sitter_md::LANGUAGE), tree_sitter_md::HIGHLIGHT_QUERY_BLOCK.into(), None),
        "py" | "pyi" => (l(tree_sitter_python::LANGUAGE), tree_sitter_python::HIGHLIGHTS_QUERY.into(), Some("#")),
        "js" | "mjs" | "cjs" | "jsx" => {
            (l(tree_sitter_javascript::LANGUAGE), tree_sitter_javascript::HIGHLIGHT_QUERY.into(), Some("//"))
        }
        "ts" | "mts" | "cts" => (
            l(tree_sitter_typescript::LANGUAGE_TYPESCRIPT),
            format!("{}\n{}", tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_typescript::HIGHLIGHTS_QUERY),
            Some("//"),
        ),
        "tsx" => (
            l(tree_sitter_typescript::LANGUAGE_TSX),
            format!("{}\n{}", tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_typescript::HIGHLIGHTS_QUERY),
            Some("//"),
        ),
        "html" | "htm" => (l(tree_sitter_html::LANGUAGE), tree_sitter_html::HIGHLIGHTS_QUERY.into(), None),
        "css" => (l(tree_sitter_css::LANGUAGE), tree_sitter_css::HIGHLIGHTS_QUERY.into(), None),
        "c" | "h" => (l(tree_sitter_c::LANGUAGE), tree_sitter_c::HIGHLIGHT_QUERY.into(), Some("//")),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => (
            l(tree_sitter_cpp::LANGUAGE),
            format!("{}\n{}", tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY),
            Some("//"),
        ),
        "go" => (l(tree_sitter_go::LANGUAGE), tree_sitter_go::HIGHLIGHTS_QUERY.into(), Some("//")),
        _ => return None,
    })
}

fn is_fold_kind(k: &str) -> bool {
    (k.ends_with("block") && !k.contains("comment"))
        || k.ends_with("_body")
        || k.ends_with("declaration_list")
        || k.ends_with("field_list")
        || k.ends_with("variant_list")
        || k.ends_with("initializer_list")
        || matches!(k, "object" | "array" | "use_list" | "token_tree" | "compound_statement" | "statement_block" | "class_body")
}

fn color_for(name: &str) -> Option<Color32> {
    let c = |r, g, b| Some(Color32::from_rgb(r, g, b));
    if name.starts_with("function.macro") {
        return c(0x7d, 0xcf, 0xff);
    }
    let head = name.split('.').next().unwrap_or(name);
    match (head, name) {
        (_, "constant.builtin") => c(0xff, 0x9e, 0x64),
        (_, "string.special.key") => c(0x73, 0xda, 0xca),
        (_, "string.escape") => c(0x89, 0xdd, 0xff),
        (_, "text.title") => c(0x7a, 0xa2, 0xf7),
        (_, "text.literal") => c(0x9e, 0xce, 0x6a),
        (_, "text.uri") | (_, "text.reference") => c(0x7d, 0xcf, 0xff),
        ("tag", _) => c(0xf7, 0x76, 0x8e),
        ("import", _) | ("media", _) | ("supports", _) | ("keyframes", _) | ("charset", _) => c(0xbb, 0x9a, 0xf7),
        ("delimiter", _) => c(0x9a, 0xa5, 0xce),
        (_, "variable.builtin") => c(0xf7, 0x76, 0x8e),
        (_, "variable.parameter") => c(0xe0, 0xaf, 0x68),
        (_, "comment.documentation") => c(0x6b, 0x77, 0xa8),
        ("keyword", _) => c(0xbb, 0x9a, 0xf7),
        ("function", _) => c(0x7a, 0xa2, 0xf7),
        ("type", _) | ("constructor", _) => c(0x2a, 0xc3, 0xde),
        ("string", _) => c(0x9e, 0xce, 0x6a),
        ("escape", _) => c(0x89, 0xdd, 0xff),
        ("comment", _) => c(0x56, 0x5f, 0x89),
        ("constant", _) | ("number", _) | ("boolean", _) => c(0xff, 0x9e, 0x64),
        ("property", _) | ("field", _) => c(0x73, 0xda, 0xca),
        ("attribute", _) | ("label", _) => c(0xe0, 0xaf, 0x68),
        ("operator", _) => c(0x89, 0xdd, 0xff),
        ("punctuation", _) => c(0x9a, 0xa5, 0xce),
        ("module", _) | ("namespace", _) => c(0x7d, 0xcf, 0xff),
        _ => None,
    }
}
