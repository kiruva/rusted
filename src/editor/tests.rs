use super::*;

fn ed(s: &str) -> Editor {
    Editor::new(s, "rs")
}
fn at(e: &mut Editor, l: usize, c: usize) {
    e.goto(l, c);
}

#[test]
fn type_and_undo_groups() {
    let mut e = ed("");
    for c in "hello".chars() {
        e.type_text(&c.to_string());
    }
    assert_eq!(e.text(), "hello");
    assert!(e.is_dirty());
    e.undo();
    assert_eq!(e.text(), "");
    assert!(!e.is_dirty());
    e.redo();
    assert_eq!(e.text(), "hello");
}

#[test]
fn clean_tracking() {
    let mut e = ed("a");
    e.move_doc(true, false);
    e.type_text("b");
    e.mark_clean();
    assert!(!e.is_dirty());
    e.type_text("c");
    assert!(e.is_dirty());
    e.undo();
    assert!(!e.is_dirty());
}

#[test]
fn multi_cursor_typing() {
    let mut e = ed("a\nb\nc");
    at(&mut e, 0, 1);
    e.add_cursor_vertical(1);
    e.add_cursor_vertical(1);
    e.type_text("X");
    assert_eq!(e.text(), "aX\nbX\ncX");
    e.undo();
    assert_eq!(e.text(), "a\nb\nc");
    assert_eq!(e.sels.len(), 3);
}

#[test]
fn newline_auto_indent_and_braces() {
    let mut e = ed("fn f() {}");
    e.move_doc(true, false);
    e.move_h(-1, false, false);
    e.newline();
    assert_eq!(e.text(), "fn f() {\n    \n}");
    assert_eq!(e.col_of(e.sels[0].head), 4);
}

#[test]
fn auto_pair_and_skip() {
    let mut e = ed("");
    e.type_text("(");
    assert_eq!(e.text(), "()");
    e.type_text(")");
    assert_eq!(e.text(), "()");
    assert_eq!(e.sels[0].head, 2);
    e.move_h(-1, false, false);
    e.backspace(false);
    assert_eq!(e.text(), "");
}

#[test]
fn smart_backspace_indent() {
    let mut e = ed("        x");
    at(&mut e, 0, 8);
    e.backspace(false);
    assert_eq!(e.text(), "    x");
}

#[test]
fn comment_toggle_and_indent() {
    let mut e = ed("a\n  b\n");
    e.select_all();
    e.toggle_comment();
    assert_eq!(e.text(), "// a\n//   b\n");
    e.toggle_comment();
    assert_eq!(e.text(), "a\n  b\n");
    e.indent_lines();
    assert_eq!(e.text(), "    a\n      b\n");
    e.outdent_lines();
    assert_eq!(e.text(), "a\n  b\n");
}

#[test]
fn move_and_delete_lines() {
    let mut e = ed("1\n2\n3");
    at(&mut e, 1, 0);
    e.move_lines(1);
    assert_eq!(e.text(), "1\n3\n2");
    assert_eq!(e.line_of(e.sels[0].head), 2);
    e.move_lines(-1);
    assert_eq!(e.text(), "1\n2\n3");
    e.delete_lines();
    assert_eq!(e.text(), "1\n3");
    at(&mut e, 1, 0);
    e.delete_lines();
    assert_eq!(e.text(), "1");
    e.duplicate_lines(false);
    assert_eq!(e.text(), "1\n1");
}

#[test]
fn next_occurrence_and_replace() {
    let mut e = ed("foo bar foo baz foo");
    e.select_next_occurrence();
    e.select_next_occurrence();
    e.select_next_occurrence();
    assert_eq!(e.sels.len(), 3);
    e.type_text("x");
    assert_eq!(e.text(), "x bar x baz x");
}

#[test]
fn crlf_roundtrip() {
    let e = ed("a\r\nb\r\n");
    assert_eq!(e.text(), "a\nb\n");
    assert_eq!(e.text_for_save(), "a\r\nb\r\n");
}

#[test]
fn vertical_movement_keeps_column() {
    let mut e = ed("abcdef\nab\nabcdef");
    at(&mut e, 0, 5);
    e.move_v(1, false);
    assert_eq!(e.col_of(e.sels[0].head), 2);
    e.move_v(1, false);
    assert_eq!(e.col_of(e.sels[0].head), 5);
}

#[test]
fn bracket_matching() {
    let mut e = ed("f(a, (b))");
    at(&mut e, 0, 1);
    assert_eq!(e.matching_bracket(), Some((1, 8)));
}

#[test]
fn incremental_highlight_after_edits() {
    let mut e = ed("fn main() {}\n");
    e.syntax.as_mut().unwrap().reparse(&e.rope);
    e.move_doc(true, false);
    e.type_text("struct S;\n");
    e.syntax.as_mut().unwrap().reparse(&e.rope);
    let n = e.rope.len_bytes();
    let c = e.syntax.as_mut().unwrap().highlight(&e.rope, 0..n);
    assert!(c[0].is_some(), "`fn` keyword should be highlighted");
    let i = e.text().find("struct").unwrap();
    assert!(c[i].is_some(), "`struct` keyword should be highlighted");
}

#[test]
fn every_language_highlights() {
    let samples: &[(&str, &str)] = &[
        ("rs", "fn main() { let x = 1; }"),
        ("toml", "[package]\nname = \"x\"\nn = 1\n"),
        ("lock", "[[package]]\nname = \"x\"\n"),
        ("json", "{\"a\": [1, true, null, \"s\"]}"),
        ("yaml", "key: value\nlist:\n  - 1\n  - true\n"),
        ("sh", "if [ -f x ]; then echo \"hi\"; fi\n"),
        ("md", "# Title\n\n```rust\nfn x() {}\n```\n- item\n"),
        ("py", "def f(x):\n    return x + 1\n"),
        ("js", "function f(x) { return x + 1; }\n"),
        ("ts", "interface A { x: number }\nfunction f(a: A): number { return a.x; }\n"),
        ("tsx", "const a = <div className=\"x\">hi</div>;\n"),
        ("html", "<div class=\"a\">hi</div>\n"),
        ("css", "a { color: red; }\n"),
        ("c", "int main(void) { return 0; }\n"),
        ("cpp", "class A { public: int f() { return 1; } };\n"),
        ("go", "package main\nfunc main() {}\n"),
    ];
    for (ext, src) in samples {
        let mut e = Editor::new(src, ext);
        let s = e.syntax.as_mut().unwrap_or_else(|| panic!("no syntax for .{ext} (grammar or query failed to load)"));
        s.reparse(&e.rope);
        let n = e.rope.len_bytes();
        let colors = s.highlight(&e.rope, 0..n);
        assert!(colors.iter().any(|c| c.is_some()), "nothing highlighted for .{ext}");
    }
    assert!(Editor::new("x", "txt").syntax.is_none());
}

#[test]
fn comment_toggle_respects_language() {
    let mut e = Editor::new("a = 1\n", "toml");
    e.select_all();
    e.toggle_comment();
    assert_eq!(e.text(), "# a = 1\n");
    let mut j = Editor::new("{}\n", "json");
    j.select_all();
    j.toggle_comment();
    assert_eq!(j.text(), "{}\n");
}

#[test]
fn find_navigation_and_replace() {
    let mut e = ed("foo bar foo\nfoo");
    e.find.query = "foo".into();
    e.find_refresh();
    assert_eq!(e.find.matches.len(), 3);
    e.find_step_from_start();
    assert_eq!(e.sels[0].start(), 0);
    e.find_step(true);
    assert_eq!(e.sels[0].start(), 8);
    e.find_step(true);
    e.find_step(true); // wraps
    assert_eq!(e.sels[0].start(), 0);
    e.find_step(false); // wraps backwards
    assert_eq!(e.sels[0].start(), 12);
    e.find.replace = "x".into();
    assert_eq!(e.replace_all(), 3);
    assert_eq!(e.text(), "x bar x\nx");
    e.undo();
    assert_eq!(e.text(), "foo bar foo\nfoo");
}

#[test]
fn find_regex_replace_with_captures() {
    let mut e = ed("a b, c d");
    e.find.query = r"(\w) (\w)".into();
    e.find.regex = true;
    e.find.replace = "$2-$1".into();
    e.replace_all();
    assert_eq!(e.text(), "b-a, d-c");
    let mut bad = ed("x");
    bad.find.query = "(".into();
    bad.find.regex = true;
    bad.find_refresh();
    assert!(bad.find.error.is_some() && bad.find.matches.is_empty());
}

#[test]
fn replace_current_advances() {
    let mut e = ed("aa aa aa");
    e.find.query = "aa".into();
    e.find.replace = "b".into();
    e.find_step_from_start();
    e.replace_current();
    assert_eq!(e.text(), "b aa aa");
    assert_eq!(e.sels[0].start(), 2);
}

#[test]
fn duplicate_up_and_down_place_cursor_like_vscode() {
    let mut e = ed("a\nb\nc");
    at(&mut e, 1, 0);
    e.duplicate_lines(true);
    assert_eq!(e.text(), "a\nb\nb\nc");
    assert_eq!(e.line_of(e.sels[0].head), 2);
    let mut e = ed("a\nb\nc");
    at(&mut e, 1, 0);
    e.duplicate_lines(false);
    assert_eq!(e.text(), "a\nb\nb\nc");
    assert_eq!(e.line_of(e.sels[0].head), 1);
    let mut e = ed("a\nb");
    at(&mut e, 1, 0);
    e.duplicate_lines(true);
    assert_eq!(e.text(), "a\nb\nb");
}

#[test]
fn insert_line_and_select_line() {
    let mut e = ed("    fn f() {\n    }");
    at(&mut e, 0, 6);
    e.insert_line(true);
    assert_eq!(e.text(), "    fn f() {\n        \n    }");
    assert_eq!(e.line_of(e.sels[0].head), 1);
    at(&mut e, 0, 6);
    e.insert_line(false);
    assert_eq!(e.text(), "    \n    fn f() {\n        \n    }");
    assert_eq!(e.sels[0].head, 4);
    let mut e = ed("a\nb\nc");
    at(&mut e, 0, 0);
    e.select_line_expand();
    assert_eq!((e.sels[0].start(), e.sels[0].end()), (0, 2));
    e.select_line_expand();
    assert_eq!((e.sels[0].start(), e.sels[0].end()), (0, 4));
}

// ---------------- snippets ----------------
use super::snippet;

#[test]
fn snippet_expansion() {
    let (t, stops) = snippet::expand("fn ${1:name}($2) {\n    $0\n}");
    assert_eq!(t, "fn name() {\n    \n}");
    assert!(stops.contains(&(1, 3, 7)) && stops.contains(&(2, 8, 8)));
    // mirrors repeat the placeholder text
    let (t, stops) = snippet::expand("${1:x} = $1;");
    assert_eq!(t, "x = x;");
    assert_eq!(stops.iter().filter(|s| s.0 == 1).count(), 2);
    // nested placeholders
    let (t, stops) = snippet::expand("${1:a ${2:b}}$0");
    assert_eq!(t, "a b");
    assert!(stops.contains(&(2, 2, 3)) && stops.contains(&(1, 0, 3)));
    // escapes, choices, variables
    assert_eq!(snippet::expand("\\$1 \\} \\\\").0, "$1 } \\");
    assert_eq!(snippet::expand("${1|one,two|}").0, "one");
    assert_eq!(snippet::expand("a$TM_FILENAME b${UNKNOWN:dflt}").0, "a bdflt");
    assert_eq!(snippet::expand("cost: $").0, "cost: $");
}

#[test]
fn snippet_tab_stop_navigation() {
    let mut e = ed("");
    e.insert_snippet(0, 0, "fn ${1:name}($2) {\n    $0\n}");
    assert_eq!(e.text(), "fn name() {\n    \n}");
    // first placeholder is selected, typing replaces it
    assert_eq!(e.rope.slice(e.sels[0].start()..e.sels[0].end()).to_string(), "name");
    e.type_text("foo");
    assert_eq!(e.text(), "fn foo() {\n    \n}");
    assert!(e.snippet.is_some());
    e.tab(false);
    e.type_text("x: i32");
    assert_eq!(e.text(), "fn foo(x: i32) {\n    \n}");
    // shift+tab goes back to the previous stop
    e.tab(true);
    assert_eq!(e.rope.slice(e.sels[0].start()..e.sels[0].end()).to_string(), "foo");
    e.tab(false);
    e.tab(false); // -> final stop, session ends
    assert!(e.snippet.is_none());
    assert_eq!(e.line_of(e.sels[0].head), 1);
    assert_eq!(e.col_of(e.sels[0].head), 4);
    // Tab is a normal tab again
    e.tab(false);
    assert_eq!(e.col_of(e.sels[0].head), 8);
}

#[test]
fn snippet_mirrors_edit_together() {
    let mut e = ed("");
    e.insert_snippet(0, 0, "let ${1:v} = ${2:0}; // $1$0");
    assert_eq!(e.text(), "let v = 0; // v");
    assert_eq!(e.sels.len(), 2);
    e.type_text("count");
    assert_eq!(e.text(), "let count = 0; // count");
    e.tab(false);
    e.type_text("7");
    assert_eq!(e.text(), "let count = 7; // count");
}

#[test]
fn snippet_indents_continuation_lines_and_ends_when_cursor_leaves() {
    let mut e = ed("    ");
    e.move_doc(true, false);
    e.insert_snippet(4, 4, "if ${1:c} {\n    $0\n}");
    assert_eq!(e.text(), "    if c {\n        \n    }");
    assert!(e.snippet.is_some());
    e.set_caret(0, false); // moving elsewhere cancels the session
    assert!(e.snippet.is_none());

    let mut e = ed("");
    e.insert_snippet(0, 0, "f(${1:a}, ${2:b})");
    e.escape();
    assert!(e.snippet.is_none() || e.sels.len() == 1);
    e.undo();
    assert!(e.snippet.is_none());
}

#[test]
fn snippet_only_final_stop_places_caret() {
    let mut e = ed("");
    e.insert_snippet(0, 0, "vec![$0]");
    assert_eq!(e.text(), "vec![]");
    assert!(e.snippet.is_none());
    assert_eq!(e.sels[0].head, 5);
}

#[test]
fn user_snippets_parse_and_library_has_builtins() {
    let u = snippet::parse_user(
        "[[snippet]]\nprefix='tfn'\ndescription='d'\nlang=['rs']\nbody=['fn ${1:n}() {','    $0','}']\n[[snippet]]\nprefix='x'\nbody='hello'\n",
    );
    assert_eq!(u.len(), 2);
    assert_eq!(u[0].body, "fn ${1:n}() {\n    $0\n}");
    assert!(u[1].langs.is_empty());
    assert!(snippet::for_ext("rs").any(|s| s.prefix == "match"));
    assert!(snippet::for_ext("md").next().is_none());
}

#[test]
fn builtin_snippets_all_expand() {
    for s in snippet::for_ext("rs") {
        let (text, stops) = snippet::expand(&s.body);
        let n = text.chars().count();
        assert!(stops.iter().all(|&(_, a, b)| a <= b && b <= n), "bad stops in {}", s.prefix);
    }
}

#[test]
fn replace_with_scopes_and_captures() {
    let re = regex::Regex::new("foo").unwrap();
    let mut e = ed("foo foo\nfoo");
    // only the second match on line 0 (chars 4..7)
    assert_eq!(e.replace_with(&re, "bar", false, Some((4, 7))), 1);
    assert_eq!(e.text(), "foo bar\nfoo");
    assert_eq!(e.replace_with(&re, "x", false, None), 2);
    assert_eq!(e.text(), "x bar\nx");
    e.undo();
    assert_eq!(e.text(), "foo bar\nfoo");
    // regex captures expand only in regex mode
    let re = regex::Regex::new(r"(\w+)\((\w+)\)").unwrap();
    let mut e = ed("a(b) c(d)");
    e.replace_with(&re, "$2.$1", true, None);
    assert_eq!(e.text(), "b.a d.c");
    let mut e = ed("a(b)");
    e.replace_with(&re, "$2.$1", false, None);
    assert_eq!(e.text(), "$2.$1");
}

#[test]
fn snippet_workspace_edit_selects_the_name_to_type() {
    // what rust-analyzer's "Extract into variable" looks like: insert a binding, replace the expr
    let mut e = ed("fn main() {\n    foo(1 + 2);\n}\n");
    // positions are in original-document coordinates; the snippet edit is index 1
    let edits = vec![
        (1usize, 8usize, 1usize, 13usize, "var_name".to_string()),
        (1, 4, 1, 4, "let ${0:var_name} = 1 + 2;\n    ".to_string()),
    ];
    e.apply_lsp_edits_snippet(&edits, Some(1));
    assert_eq!(e.text(), "fn main() {\n    let var_name = 1 + 2;\n    foo(var_name);\n}\n");
    // the placeholder is selected, ready to be typed over
    assert_eq!(e.rope.slice(e.sels[0].start()..e.sels[0].end()).to_string(), "var_name");
    e.type_text("total");
    assert_eq!(e.text(), "fn main() {\n    let total = 1 + 2;\n    foo(var_name);\n}\n");
    e.undo();
    e.undo();
    assert!(e.snippet.is_none());
}

// ---------------- semantic tokens, folds, hints, highlights ----------------
use super::semantic::Legend;
use serde_json::json;
use std::sync::Arc;

fn legend() -> Arc<Legend> {
    Arc::new(Legend {
        types: ["function", "variable", "keyword", "struct", "operator"].map(String::from).to_vec(),
        mods: ["mutable", "unsafe", "controlFlow", "defaultLibrary"].map(String::from).to_vec(),
    })
}

#[test]
fn semantic_tokens_convert_and_style() {
    let mut e = ed("fn a() {}\nlet x = 1;\n");
    e.sem.set_legend(legend());
    // keyword `fn`, function `a`, then on line 1 a *mutable* variable `x`, then an operator
    let data = json!([0, 0, 2, 2, 0, 0, 3, 1, 0, 0, 1, 4, 1, 1, 1, 0, 2, 1, 4, 0]);
    e.set_semantic_tokens(&data, 0);
    assert_eq!(e.sem.toks.len(), 4);
    assert_eq!((e.sem.toks[1].start, e.sem.toks[1].end), (3, 4));
    assert_eq!((e.sem.toks[2].start, e.sem.toks[2].end), (14, 15)); // line 1 starts at char 10
    let x = e.sem.style(&e.sem.toks[2]).unwrap();
    assert!(x.underline, "mutable variables are underlined");
    assert!(!e.sem.style(&e.sem.toks[1]).unwrap().underline);
    assert!(e.sem.style(&e.sem.toks[3]).is_none(), "operators stay with the syntax highlighter");
    assert_eq!(e.sem.for_version, Some(0));
}

#[test]
fn semantic_style_encodes_meaning() {
    let mut e = ed("");
    e.sem.set_legend(legend());
    let t = |ty, mods| super::semantic::Tok { start: 0, end: 1, ty, mods };
    let plain = e.sem.style(&t(0, 0)).unwrap().color;
    assert_ne!(plain, e.sem.style(&t(0, 0b10)).unwrap().color, "unsafe calls stand out");
    assert_ne!(plain, e.sem.style(&t(0, 0b1000)).unwrap().color, "std items are dimmed");
    assert!(e.sem.style(&t(2, 0b100)).unwrap().italic, "control-flow keywords are italic");
}

#[test]
fn semantic_tokens_follow_edits_until_the_server_answers() {
    let mut e = ed("fn a() {}\n");
    e.sem.set_legend(legend());
    e.set_semantic_tokens(&json!([0, 3, 1, 0, 0]), 0);
    e.type_text("// hi\n"); // caret is at 0: everything moves down
    assert_eq!((e.sem.toks[0].start, e.sem.toks[0].end), (9, 10));
    e.move_doc(true, false);
    e.type_text("z"); // typing after the token must not stretch it
    assert_eq!((e.sem.toks[0].start, e.sem.toks[0].end), (9, 10));
    assert!(e.sem_due().is_none(), "not due while lsp is off");
    e.lsp_on = true;
    assert_eq!(e.sem_due(), None, "debounced right after an edit");
}

#[test]
fn folds_hide_rows_and_navigation_skips_them() {
    let src = "fn main() {\n    let a = 1;\n    if a > 0 {\n        go();\n    }\n}\nfn z() {}\n";
    let mut e = ed(src);
    e.syntax.as_mut().unwrap().reparse(&e.rope);
    e.refresh_folds();
    assert!(e.is_fold_start(0) && e.is_fold_start(2) && !e.is_fold_start(1));
    // fold the inner `if` while the caret is inside it
    e.goto(3, 4);
    e.fold_at_caret();
    e.refresh_folds();
    assert!(e.is_folded(2) && e.is_hidden(3) && e.is_hidden(4) && !e.is_hidden(5));
    assert_eq!(e.rows.as_ref().unwrap().as_slice(), &[0, 1, 2, 5, 6, 7]); // 7 = the empty line after the final newline
    assert_eq!(e.line_of(e.sels[0].head), 2, "caret moves to the fold header");
    // moving down from the header skips the hidden lines
    e.move_v(1, false);
    assert_eq!(e.line_of(e.sels[0].head), 5);
    e.move_v(-1, false);
    assert_eq!(e.line_of(e.sels[0].head), 2);
    // fold survives edits above it
    e.goto(0, 0);
    e.type_text("// new\n");
    e.syntax.as_mut().unwrap().reparse(&e.rope);
    e.refresh_folds();
    assert!(e.is_folded(3) && e.is_hidden(4));
    // unfold
    e.goto(3, 0);
    e.unfold_at_caret();
    e.refresh_folds();
    assert!(e.rows.is_none());
}

#[test]
fn fold_all_and_unfold_all_and_caret_reveal() {
    let src = "fn a() {\n    1;\n}\nfn b() {\n    2;\n}\n";
    let mut e = ed(src);
    e.syntax.as_mut().unwrap().reparse(&e.rope);
    e.refresh_folds();
    e.fold_all();
    assert_eq!(e.rows.as_ref().unwrap().as_slice(), &[0, 3, 6]);
    // jumping into hidden code (e.g. go to definition / search hit) reveals it
    e.goto(4, 4);
    e.refresh_folds();
    assert!(e.is_folded(0) && !e.is_folded(3));
    e.unfold_all();
    e.refresh_folds();
    assert!(e.rows.is_none());
}

#[test]
fn inlay_hints_track_edits_and_are_requested_per_view() {
    let mut e = ed("let x = f();\n");
    e.lsp_on = true;
    e.set_hints(&json!([{"position": {"line": 0, "character": 5}, "label": ": i32", "kind": 1}]), 0, 0, 10);
    assert_eq!(e.hints[0].pos, 5);
    e.type_text("ab");
    assert_eq!(e.hints[0].pos, 7, "hint moves with the text");
    assert!(e.hints_due().is_none(), "debounced after edit");
    e.version_changed = std::time::Instant::now() - std::time::Duration::from_secs(1);
    e.view_lines = (0, 1);
    let (a, z, v) = e.hints_due().expect("due once the text settled");
    assert_eq!((a, v), (0, e.version));
    assert!(z >= 1);
    e.hint_pending = Some((v, a, z));
    assert!(e.hints_due().is_none(), "not requested twice");
    e.hints_on = false;
    e.hint_pending = None;
    assert!(e.hints_due().is_none());
}

#[test]
fn document_highlights_clear_when_the_caret_moves() {
    let mut e = ed("let foo = foo + 1;\n");
    e.lsp_on = true;
    e.goto(0, 5);
    e.last_input = std::time::Instant::now() - std::time::Duration::from_secs(1);
    assert_eq!(e.hl_due(), Some((0, 5)));
    assert_eq!(e.hl_due(), None, "asked once per caret position");
    let key = e.hl_key();
    e.set_doc_highlights(&json!([{"range": {"start": {"line":0,"character":4}, "end": {"line":0,"character":7}}, "kind": 3},
                                 {"range": {"start": {"line":0,"character":10}, "end": {"line":0,"character":13}}, "kind": 2}]), key);
    assert_eq!(e.doc_hl.len(), 2);
    e.move_h(1, false, false);
    assert!(e.doc_hl.is_empty());
    // a response for an old caret position is ignored
    e.set_doc_highlights(&json!([{"range": {"start": {"line":0,"character":4}, "end": {"line":0,"character":7}}}]), key);
    assert!(e.doc_hl.is_empty());
}

#[test]
fn reload_from_disk() {
    let mut e = ed("fn a() {}\nfn b() {}\nfn c() {}\n");
    at(&mut e, 2, 3); // caret in `fn c`
    assert!(e.reload("fn a() {}\nfn bee() { 1 }\nfn c() {}\n"));
    assert_eq!(e.text(), "fn a() {}\nfn bee() { 1 }\nfn c() {}\n");
    assert!(!e.is_dirty(), "a reload matches the file on disk");
    assert_eq!(e.line_of(e.sels[0].head), 2, "caret stays on its line");
    // one undo step brings the old text back (and the buffer is then dirty)
    e.undo();
    assert_eq!(e.text(), "fn a() {}\nfn b() {}\nfn c() {}\n");
    assert!(e.is_dirty());
    // identical text: nothing to do
    e.redo();
    assert!(!e.reload("fn a() {}\nfn bee() { 1 }\nfn c() {}\n"));
    // CRLF files keep their line endings
    assert!(e.reload("x\r\ny\r\n"));
    assert_eq!(e.text(), "x\ny\n");
    assert_eq!(e.text_for_save(), "x\r\ny\r\n");
    // repeated chars at the seam: prefix and suffix must not overlap
    let mut e = ed("aaa");
    assert!(e.reload("aa"));
    assert_eq!(e.text(), "aa");
    assert!(e.reload("aaaa"));
    assert_eq!(e.text(), "aaaa");
}
