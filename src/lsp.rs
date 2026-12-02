//! Minimal LSP client transport: spawns a server, frames JSON-RPC over stdio.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

pub enum Incoming {
    Response { id: i64, result: Result<Value, Value> },
    Notification { method: String, params: Value },
}

pub struct Lsp {
    /// semantic token legend from the server's initialize response
    pub legend: Arc<crate::editor::semantic::Legend>,
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pub rx: mpsc::Receiver<Incoming>,
    next_id: i64,
}

impl Drop for Lsp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_msg(stdin: &Mutex<ChildStdin>, v: &Value) {
    let body = v.to_string();
    if let Ok(mut w) = stdin.lock() {
        let _ = write!(w, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = w.flush();
    }
}

impl Lsp {
    pub fn start(ctx: &egui::Context, root: &Path) -> anyhow::Result<Self> {
        let mut child = Command::new("rust-analyzer")
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let (ctx2, stdin2) = (ctx.clone(), stdin.clone());
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut len = None;
                loop {
                    let mut line = String::new();
                    match r.read_line(&mut line) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let line = line.trim();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.strip_prefix("Content-Length:") {
                        len = v.trim().parse::<usize>().ok();
                    }
                }
                let Some(len) = len else { continue };
                let mut buf = vec![0; len];
                if r.read_exact(&mut buf).is_err() {
                    return;
                }
                let Ok(msg) = serde_json::from_slice::<Value>(&buf) else { continue };
                let method = msg.get("method").and_then(|m| m.as_str()).map(str::to_owned);
                let id = msg.get("id").cloned();
                match (method, id) {
                    (Some(method), Some(id)) => {
                        // server -> client request: answer immediately
                        let result = match method.as_str() {
                            "workspace/configuration" => {
                                let n = msg["params"]["items"].as_array().map_or(0, |a| a.len());
                                Value::Array(vec![Value::Null; n])
                            }
                            _ => Value::Null,
                        };
                        write_msg(&stdin2, &json!({"jsonrpc":"2.0","id":id,"result":result}));
                    }
                    (Some(method), None) => {
                        let _ = tx.send(Incoming::Notification { method, params: msg["params"].clone() });
                    }
                    (None, Some(id)) => {
                        let result = match msg.get("error") {
                            Some(e) => Err(e.clone()),
                            None => Ok(msg["result"].clone()),
                        };
                        let _ = tx.send(Incoming::Response { id: id.as_i64().unwrap_or(-1), result });
                    }
                    _ => {}
                }
                ctx2.request_repaint();
            }
        });

        let mut lsp = Self { legend: Default::default(), child, stdin, rx, next_id: 1 };
        let init = lsp.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": path_to_uri(root),
                "initializationOptions": {
                    "workspace": {"symbol": {"search": {"kind": "all_symbols", "scope": "workspace"}}}
                },
                "workspaceFolders": [{"uri": path_to_uri(root), "name": "root"}],
                "capabilities": {
                    "experimental": {
                        "snippetTextEdit": true,
                        "commands": {"commands": ["rust-analyzer.rename", "rust-analyzer.triggerParameterHints"]}
                    },
                    "general": {"positionEncodings": ["utf-16"]},
                    "window": {"workDoneProgress": true},
                    "workspace": {
                        "symbol": {},
                        "workspaceEdit": {"documentChanges": true, "resourceOperations": ["create", "rename", "delete"]}
                    },
                    "textDocument": {
                        "synchronization": {"didSave": true},
                        "rename": {"prepareSupport": true},
                        "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                        "codeAction": {
                            "isPreferredSupport": true,
                            "disabledSupport": true,
                            "dataSupport": true,
                            "resolveSupport": {"properties": ["edit"]},
                            "codeActionLiteralSupport": {"codeActionKind": {"valueSet": [
                                "", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                                "refactor.rewrite", "source", "source.organizeImports"
                            ]}}
                        },
                        "publishDiagnostics": {},
                        "hover": {"contentFormat": ["markdown", "plaintext"]},
                        "completion": {"completionItem": {"snippetSupport": true}},
                        "signatureHelp": {
                            "contextSupport": true,
                            "signatureInformation": {
                                "documentationFormat": ["markdown", "plaintext"],
                                "parameterInformation": {"labelOffsetSupport": true},
                                "activeParameterSupport": true
                            }
                        },
                        "definition": {},
                        "references": {},
                        "implementation": {},
                        "typeDefinition": {},
                        "documentHighlight": {},
                        "inlayHint": {},
                        "semanticTokens": {
                            "requests": {"full": true},
                            "tokenTypes": ["namespace","type","class","enum","interface","struct","typeParameter","parameter","variable","property","enumMember","event","function","method","macro","keyword","modifier","comment","string","number","regexp","operator","decorator"],
                            "tokenModifiers": ["declaration","definition","readonly","static","deprecated","abstract","async","modification","documentation","defaultLibrary"],
                            "formats": ["relative"],
                            "overlappingTokenSupport": false,
                            "multilineTokenSupport": false
                        },
                        "formatting": {}
                    }
                }
            }),
        );
        // Wait for the initialize response; everything else is forwarded afterwards.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut stash = vec![];
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match lsp.rx.recv_timeout(left) {
                Ok(Incoming::Response { id, result }) if id == init => {
                    let r = result.map_err(|e| anyhow::anyhow!("initialize failed: {e}"))?;
                    lsp.legend = Arc::new(crate::editor::semantic::Legend::from_json(&r["capabilities"]["semanticTokensProvider"]["legend"]));
                    break;
                }
                Ok(other) => stash.push(other),
                Err(_) => anyhow::bail!("rust-analyzer did not answer initialize"),
            }
        }
        lsp.notify("initialized", json!({}));
        drop(stash);
        Ok(lsp)
    }

    pub fn request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        write_msg(&self.stdin, &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        id
    }

    pub fn notify(&self, method: &str, params: Value) {
        write_msg(&self.stdin, &json!({"jsonrpc":"2.0","method":method,"params":params}));
    }
}

pub fn path_to_uri(p: &Path) -> String {
    let mut s = String::from("file://");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => s.push(b as char),
            _ => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

pub fn uri_to_path(u: &str) -> Option<PathBuf> {
    let rest = u.strip_prefix("file://")?;
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && i + 2 <= b.len() - 1 {
            if let Ok(v) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::lsp as el;

    fn wait(lsp: &mut Lsp, secs: u64, mut f: impl FnMut(&Incoming) -> bool) -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
            match lsp.rx.recv_timeout(left) {
                Ok(m) if f(&m) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
        false
    }

    #[test]
    fn uri_roundtrip() {
        let p = Path::new("/a b/c#d/é.rs");
        assert_eq!(uri_to_path(&path_to_uri(p)).unwrap(), p);
    }

    /// Needs rust-analyzer installed; slow. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn rust_analyzer_end_to_end() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lsp-test-proj");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname=\"t\"\nversion=\"0.1.0\"\nedition=\"2021\"\n").unwrap();
        let src = "fn helper() -> i32 { 1 }\nfn main() {\n    let x: i32 = \"a\";\n    let v = helper();\n    let s = String::new();\n    s.len\n}\nfn add(a: i32, b: i32) -> i32 { a + b }\nfn z() { add(1, ) }\nmod util;\nfn y() { let _ = util::shared(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn it_works() {}\n}\n";
        let file = root.join("src/main.rs");
        std::fs::write(&file, src).unwrap();
        std::fs::write(root.join("src/util.rs"), "pub fn shared() -> i32 { 42 }\npub fn user() -> i32 { shared() }\n").unwrap();
        let mut lsp = Lsp::start(&egui::Context::default(), &root).expect("start");
        let uri = path_to_uri(&file);
        lsp.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "rust", "version": 1, "text": src}}),
        );
        // diagnostics (type mismatch)
        let mut diags = vec![];
        let got = wait(&mut lsp, 240, |m| {
            if let Incoming::Notification { method, params } = m {
                if method == "textDocument/publishDiagnostics" && params["uri"] == uri {
                    let d = el::parse_diags(&params["diagnostics"]);
                    if d.iter().any(|d| d.message.contains("mismatched")) {
                        diags = d;
                        return true;
                    }
                }
            }
            false
        });
        assert!(got, "no type-mismatch diagnostic received");
        assert!(diags.iter().any(|d| d.sl == 2));

        // completion after `s.`
        let id = lsp.request(
            "textDocument/completion",
            json!({"textDocument": {"uri": uri}, "position": {"line": 5, "character": 9}, "context": {"triggerKind": 1}}),
        );
        let mut items = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                items = el::parse_completion(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        assert!(items.iter().any(|i| i.filter == "len"), "len not offered: {:?}", items.iter().filter(|i| i.label.contains("len")).map(|i| (&i.label, &i.filter, &i.insert_text, &i.text_edit)).collect::<Vec<_>>());

        // hover on `helper`
        let id = lsp.request(
            "textDocument/hover",
            json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 14}}),
        );
        let mut hover = None;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                hover = el::parse_hover(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        assert!(hover.unwrap_or_default().contains("helper"));

        // signature help inside `add(1, |)` -> second parameter active
        let id = lsp.request(
            "textDocument/signatureHelp",
            json!({"textDocument": {"uri": uri}, "position": {"line": 8, "character": 16}, "context": {"triggerKind": 2, "triggerCharacter": ",", "isRetrigger": false}}),
        );
        let mut sig = None;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                sig = el::parse_signature(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        let sig = sig.expect("signature help");
        assert!(sig.label.contains("add"), "{}", sig.label);
        assert_eq!(sig.params.len(), 2);
        assert_eq!(sig.active, Some(1));
        let (a, b) = sig.params[1];
        assert_eq!(sig.label.chars().skip(a).take(b - a).collect::<String>(), "b: i32");

        // workspace symbols: functions must be searchable (Ctrl+T)
        let id = lsp.request("workspace/symbol", json!({"query": "helper"}));
        let mut syms = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                syms = el::parse_workspace_symbols(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        assert!(syms.iter().any(|s| s.name == "helper" && s.kind == 12), "no function symbol: {syms:?}");

        // document symbols
        let id = lsp.request("textDocument/documentSymbol", json!({"textDocument": {"uri": uri}}));
        let mut dsyms = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                dsyms = el::parse_document_symbols(result.as_ref().unwrap(), &uri);
                true
            }
            _ => false,
        }));
        for n in ["helper", "main", "add", "z"] {
            assert!(dsyms.iter().any(|s| s.name == n), "missing {n}: {dsyms:?}");
        }

        // prepareRename + rename `helper` -> `helper2`: definition and use site
        let id = lsp.request(
            "textDocument/prepareRename",
            json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 14}}),
        );
        let mut prep = None;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                prep = Some(el::parse_prepare_rename(result.as_ref().unwrap()));
                true
            }
            _ => false,
        }));
        assert!(prep.unwrap().is_some(), "prepareRename refused");
        let id = lsp.request(
            "textDocument/rename",
            json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 14}, "newName": "helper2"}),
        );
        let mut ops = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                ops = el::parse_workspace_edit(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        let total: usize = ops.iter().map(|o| if let el::FileOp::Edits(_, e, _) = o { e.len() } else { 0 }).sum();
        assert_eq!(total, 2, "expected def + use edits");

        // THE refactor: rename a function used across files. `shared` is defined in util.rs,
        // used in util.rs itself and in main.rs (line 10) -> edits must span both files.
        let id = lsp.request(
            "textDocument/prepareRename",
            json!({"textDocument": {"uri": uri}, "position": {"line": 10, "character": 25}}),
        );
        let mut prep = None;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                prep = Some(el::parse_prepare_rename(result.as_ref().unwrap()));
                true
            }
            _ => false,
        }));
        assert!(prep.unwrap().is_some(), "prepareRename refused for cross-file function");
        let id = lsp.request(
            "textDocument/rename",
            json!({"textDocument": {"uri": uri}, "position": {"line": 10, "character": 25}, "newName": "common"}),
        );
        let mut ops = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                ops = el::parse_workspace_edit(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        let mut per_file: Vec<(String, usize)> = ops
            .iter()
            .filter_map(|o| if let el::FileOp::Edits(u, e, _) = o { Some((u.clone(), e.len())) } else { None })
            .collect();
        per_file.sort();
        assert_eq!(per_file.len(), 2, "expected edits in two files: {per_file:?}");
        assert!(per_file.iter().any(|(u, n)| u.ends_with("util.rs") && *n == 2), "{per_file:?}");
        assert!(per_file.iter().any(|(u, n)| u.ends_with("main.rs") && *n == 1), "{per_file:?}");

        // semantic highlighting: the server's real legend + tokens, mapped by our Editor
        assert!(
            ["function", "keyword", "variable", "struct"].iter().all(|n| lsp.legend.types.iter().any(|t| t == n)),
            "legend: {:?}",
            lsp.legend
        );
        let id = lsp.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
        let mut data = Value::Null;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                data = result.as_ref().unwrap()["data"].clone();
                true
            }
            _ => false,
        }));
        let mut ed = crate::editor::Editor::new(src, "rs");
        ed.sem.set_legend(lsp.legend.clone());
        ed.set_semantic_tokens(&data, 0);
        let at = |line: usize, col: usize| {
            let p = ed.line_start(line) + col;
            ed.sem.toks.iter().find(|t| t.start == p).copied().unwrap_or_else(|| panic!("no token at {line}:{col}; {} tokens", ed.sem.toks.len()))
        };
        let name = |t: crate::editor::semantic::Tok| lsp.legend.types[t.ty as usize].clone();
        assert_eq!(name(at(3, 12)), "function", "call of helper()");
        assert_eq!(name(at(3, 8)), "variable", "binding v");
        let string = at(4, 12);
        assert_eq!(name(string), "struct", "String");
        let plain_fn = ed.sem.style(&at(3, 12)).unwrap().color;
        assert_eq!(plain_fn, ed.sem.style(&at(0, 3)).unwrap().color, "definition and call share a colour");
        assert!(ed.sem.style(&string).is_some());

        // inlay hints: `let v = helper();` should show `: i32`
        let (el, ec) = ed.lsp_pos(ed.len()); // same end-of-document handling as the app
        let id = lsp.request(
            "textDocument/inlayHint",
            json!({"textDocument": {"uri": uri}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": el, "character": ec}}}),
        );
        let mut hints = Value::Null;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                hints = result.as_ref().unwrap().clone();
                true
            }
            _ => false,
        }));
        ed.lsp_on = true;
        ed.set_hints(&hints, 0, 0, 12);
        assert!(
            ed.hints.iter().any(|h| h.label.contains("i32") && ed.line_of(h.pos) == 3),
            "no `: i32` hint on line 3: {:?}",
            ed.hints
        );

        // document highlight: definition and use of `helper`
        let id = lsp.request(
            "textDocument/documentHighlight",
            json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 14}}),
        );
        let mut hl = Value::Null;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                hl = result.as_ref().unwrap().clone();
                true
            }
            _ => false,
        }));
        ed.goto(3, 14);
        let key = ed.hl_key();
        ed.set_doc_highlights(&hl, key);
        let lines: Vec<usize> = ed.doc_hl.iter().map(|h| ed.line_of(h.0)).collect();
        assert!(lines.contains(&0) && lines.contains(&3), "highlights: {lines:?}");

        // runnables: the ▶ buttons (main + a test)
        let id = lsp.request("experimental/runnables", json!({"textDocument": {"uri": uri}, "position": null}));
        let mut raw = Value::Null;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                raw = result.as_ref().unwrap().clone();
                true
            }
            _ => false,
        }));
        let runs = el::parse_runnables(&raw);
        let main = runs.iter().find(|r| r.cargo_args.first().map(String::as_str) == Some("run")).unwrap_or_else(|| panic!("no run target: {raw}"));
        assert_eq!(main.line, 1, "fn main is on line 1");
        assert_eq!(main.build_args()[0], "build");
        let test = runs.iter().find(|r| r.is_test && r.exec_args.iter().any(|a| a.contains("it_works"))).unwrap_or_else(|| panic!("no test runnable: {raw}"));
        assert_eq!(test.line, 14, "the ▶ sits on the `fn` line of the test");
        assert!(test.build_args().contains(&"--no-run".to_string()));
        assert!(test.short().contains("it_works"), "{}", test.short());
        let ed_runs = {
            let mut e = crate::editor::Editor::new(src, "rs");
            e.runnables = runs.clone();
            (e.runnable_at(14), e.runnable_at(15), e.runnable_on_line(1))
        };
        assert!(ed_runs.0.is_some() && ed_runs.1.is_some() && ed_runs.2.is_some());

        // find all references to `helper`: its definition and the call in main
        let id = lsp.request(
            "textDocument/references",
            json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 14}, "context": {"includeDeclaration": true}}),
        );
        let mut locs = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                locs = el::parse_locations(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        let lines: Vec<usize> = locs.iter().map(|l| l.1).collect();
        assert!(lines.contains(&0) && lines.contains(&3), "references: {locs:?}");

        // refactor-only code actions: no quick fixes, extract-variable edit carries a snippet name
        let id = lsp.request(
            "textDocument/codeAction",
            json!({"textDocument": {"uri": uri},
                   "range": {"start": {"line": 3, "character": 12}, "end": {"line": 3, "character": 20}},
                   "context": {"diagnostics": [], "triggerKind": 1, "only": ["refactor"]}}),
        );
        let mut ref_acts = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                ref_acts = el::parse_code_actions(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        assert!(!ref_acts.is_empty(), "no refactorings offered");
        assert!(ref_acts.iter().all(|a| a.kind.starts_with("refactor")), "{:?}", ref_acts.iter().map(|a| (&a.title, &a.kind)).collect::<Vec<_>>());
        let extract = ref_acts.iter().find(|a| a.title.contains("Extract into variable")).unwrap_or_else(|| panic!("no extract variable: {:?}", ref_acts.iter().map(|a| &a.title).collect::<Vec<_>>())).clone();
        let (edit, command) = if extract.raw["edit"].is_object() {
            (extract.raw["edit"].clone(), extract.raw["command"].clone())
        } else {
            let id = lsp.request("codeAction/resolve", extract.raw.clone());
            let (mut e, mut c) = (Value::Null, Value::Null);
            assert!(wait(&mut lsp, 60, |m| match m {
                Incoming::Response { id: i, result } if *i == id => {
                    e = result.as_ref().unwrap()["edit"].clone();
                    c = result.as_ref().unwrap()["command"].clone();
                    true
                }
                _ => false,
            }));
            (e, c)
        };
        assert_eq!(command["command"], "rust-analyzer.rename", "extract should ask the client to rename: {command}");
        let ops = el::parse_workspace_edit(&edit);
        assert!(
            ops.iter().any(|o| matches!(o, el::FileOp::Edits(_, _, Some(_)))),
            "extract-variable should carry a snippet edit (cursor on the new name): {edit}"
        );

        // code actions on the `helper()` call expression, then resolve one to get its edit
        let id = lsp.request(
            "textDocument/codeAction",
            json!({"textDocument": {"uri": uri},
                   "range": {"start": {"line": 3, "character": 12}, "end": {"line": 3, "character": 20}},
                   "context": {"diagnostics": [], "triggerKind": 1}}),
        );
        let mut acts = vec![];
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                acts = el::parse_code_actions(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        assert!(!acts.is_empty(), "no code actions offered");
        let pick = acts.iter().find(|a| a.title.to_lowercase().contains("variable")).unwrap_or(&acts[0]).clone();
        let edit = if pick.raw["edit"].is_object() {
            pick.raw["edit"].clone()
        } else {
            let id = lsp.request("codeAction/resolve", pick.raw.clone());
            let mut e = Value::Null;
            assert!(wait(&mut lsp, 60, |m| match m {
                Incoming::Response { id: i, result } if *i == id => {
                    e = result.as_ref().unwrap()["edit"].clone();
                    true
                }
                _ => false,
            }));
            e
        };
        assert!(!el::parse_workspace_edit(&edit).is_empty(), "action '{}' produced no edit", pick.title);

        // definition of `helper` use -> line 0
        let id = lsp.request(
            "textDocument/definition",
            json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 14}}),
        );
        let mut loc = None;
        assert!(wait(&mut lsp, 60, |m| match m {
            Incoming::Response { id: i, result } if *i == id => {
                loc = el::parse_location(result.as_ref().unwrap());
                true
            }
            _ => false,
        }));
        let (u, line, _) = loc.expect("definition");
        assert_eq!(u, uri);
        assert_eq!(line, 0);
    }
}
