//! JSON-RPC lifecycle and diagnostics server over the framed transport.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use heddle_driver::{Diagnostic, check_text, check_workspace_files_with};
use serde_json::{Value, json};

use crate::transport::{FrameReader, write_message};

const DIAGNOSTIC_SOURCE: &str = "heddle";

/// Runs the language server until `exit` or end of stream.
///
/// Returns the process exit code: `0` after a `shutdown` request, `1` when `exit`
/// arrives without one (the LSP contract). End of stream before `exit` returns `0`.
///
/// # Errors
///
/// Returns an I/O error if the transport fails or a message body is malformed JSON
/// that cannot be answered.
pub fn serve<R: BufRead, W: Write>(reader: R, writer: W) -> io::Result<i32> {
    let mut server = Server {
        reader: FrameReader::new(reader),
        writer,
        documents: BTreeMap::new(),
        published: BTreeMap::new(),
        workspace_root: None,
        shutdown: false,
    };
    server.run()
}

struct Server<R, W> {
    reader: FrameReader<R>,
    writer: W,
    documents: BTreeMap<String, String>,
    published: BTreeMap<String, Vec<Value>>,
    workspace_root: Option<PathBuf>,
    shutdown: bool,
}

impl<R: BufRead, W: Write> Server<R, W> {
    fn run(&mut self) -> io::Result<i32> {
        while let Some(body) = self.reader.read_message()? {
            let message: Value = match serde_json::from_str(&body) {
                Ok(value) => value,
                Err(_) => {
                    self.send_error(Value::Null, -32700, "parse error")?;
                    continue;
                }
            };
            if let Some(code) = self.handle(&message)? {
                return Ok(code);
            }
        }
        Ok(0)
    }

    /// Handles one message; `Some(code)` means the process should exit with `code`.
    fn handle(&mut self, message: &Value) -> io::Result<Option<i32>> {
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").cloned();

        let Some(method) = method else {
            if let Some(id) = id {
                self.send_error(id, -32600, "invalid request")?;
            }
            return Ok(None);
        };

        match (method, id) {
            ("initialize", Some(id)) => {
                let root = message
                    .pointer("/params/rootUri")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        message
                            .pointer("/params/workspaceFolders/0/uri")
                            .and_then(Value::as_str)
                    })
                    .or_else(|| message.pointer("/params/rootPath").and_then(Value::as_str));
                if let Some(root) = root {
                    self.workspace_root = Some(uri_to_path(root));
                }
                let result = json!({
                    "capabilities": {
                        "textDocumentSync": 1,
                    },
                    "serverInfo": {
                        "name": "heddle-lsp",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                });
                self.send_result(id, result)?;
            }
            ("initialized", None) => {}
            ("shutdown", Some(id)) => {
                self.shutdown = true;
                self.send_result(id, Value::Null)?;
            }
            ("exit", None) => {
                return Ok(Some(if self.shutdown { 0 } else { 1 }));
            }
            ("textDocument/didOpen", None) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let text = message
                    .pointer("/params/textDocument/text")
                    .and_then(Value::as_str);
                if let (Some(uri), Some(text)) = (uri, text) {
                    self.documents.insert(uri.to_owned(), text.to_owned());
                    self.publish_diagnostics(uri)?;
                }
            }
            ("textDocument/didChange", None) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let text = message
                    .pointer("/params/contentChanges")
                    .and_then(Value::as_array)
                    .and_then(|changes| changes.last())
                    .and_then(|change| change.get("text"))
                    .and_then(Value::as_str);
                if let (Some(uri), Some(text)) = (uri, text) {
                    self.documents.insert(uri.to_owned(), text.to_owned());
                    self.publish_diagnostics(uri)?;
                }
            }
            ("textDocument/didClose", None) => {
                if let Some(uri) = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str)
                {
                    self.documents.remove(uri);
                    if let Some(previous) = self.published.remove(uri) {
                        if !previous.is_empty() {
                            self.publish(uri, Vec::new())?;
                        }
                    }
                }
            }
            (_, Some(id)) => {
                self.send_error(id, -32601, "method not found")?;
            }
            (_, None) => {}
        }
        Ok(None)
    }

    fn publish_diagnostics(&mut self, changed_uri: &str) -> io::Result<()> {
        let plan = self.plan_diagnostics(changed_uri);
        for (uri, diagnostics) in plan {
            self.published.insert(uri.clone(), diagnostics.clone());
            self.publish(&uri, diagnostics)?;
        }
        Ok(())
    }

    fn publish(&mut self, uri: &str, diagnostics: Vec<Value>) -> io::Result<()> {
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "diagnostics": diagnostics,
            }
        });
        write_message(&mut self.writer, &notification)
    }

    fn plan_diagnostics(&self, changed_uri: &str) -> Vec<(String, Vec<Value>)> {
        let Some(changed_text) = self.documents.get(changed_uri) else {
            return Vec::new();
        };
        let changed_path = uri_to_path(changed_uri);
        let mut fresh: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        match &self.workspace_root {
            Some(root) => {
                let overrides: BTreeMap<PathBuf, String> = self
                    .documents
                    .iter()
                    .map(|(doc_uri, text)| (uri_to_path(doc_uri), text.clone()))
                    .collect();
                match check_workspace_files_with(root, &overrides) {
                    Ok(checked) => {
                        let mut covered_changed = false;
                        for (file, diagnostics) in checked {
                            if same_path(&file.path, &changed_path) {
                                covered_changed = true;
                            }
                            let uri = self
                                .documents
                                .keys()
                                .find(|doc_uri| same_path(&uri_to_path(doc_uri), &file.path))
                                .cloned()
                                .unwrap_or_else(|| path_to_uri(&file.path));
                            fresh.insert(uri, lsp_diagnostics(&file.text, &diagnostics));
                        }
                        if !covered_changed {
                            fresh.insert(
                                changed_uri.to_owned(),
                                lsp_diagnostics(
                                    changed_text,
                                    &check_text(&changed_path, changed_text),
                                ),
                            );
                        }
                    }
                    Err(_) => {
                        fresh.insert(
                            changed_uri.to_owned(),
                            lsp_diagnostics(changed_text, &check_text(&changed_path, changed_text)),
                        );
                    }
                }
            }
            None => {
                fresh.insert(
                    changed_uri.to_owned(),
                    lsp_diagnostics(changed_text, &check_text(&changed_path, changed_text)),
                );
            }
        }

        let mut plan = Vec::new();
        for (uri, diagnostics) in &fresh {
            let report =
                uri == changed_uri || !diagnostics.is_empty() || self.published.contains_key(uri);
            if report && self.published.get(uri) != Some(diagnostics) {
                plan.push((uri.clone(), diagnostics.clone()));
            }
        }
        for (uri, diagnostics) in &self.published {
            if !fresh.contains_key(uri) && !diagnostics.is_empty() {
                plan.push((uri.clone(), Vec::new()));
            }
        }
        plan
    }

    fn send_result(&mut self, id: Value, result: Value) -> io::Result<()> {
        let response = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        write_message(&mut self.writer, &response)
    }

    fn send_error(&mut self, id: Value, code: i32, message: &str) -> io::Result<()> {
        let response = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            }
        });
        write_message(&mut self.writer, &response)
    }
}

/// Converts `heddle-driver` diagnostics for a document into LSP diagnostics.
fn lsp_diagnostics(text: &str, diagnostics: &[Diagnostic]) -> Vec<Value> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            json!({
                "range": {
                    "start": position(text, diagnostic.span.start()),
                    "end": position(text, diagnostic.span.end()),
                },
                "severity": 1,
                "source": DIAGNOSTIC_SOURCE,
                "message": diagnostic.message,
            })
        })
        .collect()
}

fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Converts a byte offset to a zero-based LSP position (`character` in UTF-16 units).
fn position(text: &str, offset: u32) -> Value {
    let mut offset = usize::try_from(offset)
        .unwrap_or(text.len())
        .min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count();
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let character: usize = text[line_start..offset].chars().map(char::len_utf16).sum();
    json!({ "line": line, "character": character })
}

/// Encodes a filesystem path as a `file://` URI.
fn path_to_uri(path: &std::path::Path) -> String {
    let rendered = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::new();
    for byte in rendered.bytes() {
        match byte {
            b' ' => encoded.push_str("%20"),
            b'%' => encoded.push_str("%25"),
            b'#' => encoded.push_str("%23"),
            b'?' => encoded.push_str("%3F"),
            byte if byte.is_ascii_graphic() => encoded.push(char::from(byte)),
            byte => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Best-effort conversion of a `file://` URI to a path for diagnostics.
fn uri_to_path(uri: &str) -> PathBuf {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    if cfg!(windows) {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return PathBuf::from(&decoded[1..]);
        }
    }
    PathBuf::from(decoded)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[index + 1..index + 3]) {
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    out.push(value);
                    index += 3;
                    continue;
                }
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{position, serve, uri_to_path};
    use crate::transport::{FrameReader, write_message};
    use serde_json::{Value, json};
    use std::io::{BufReader, Cursor};

    fn run_until_exit(messages: &[Value]) -> (i32, Vec<Value>) {
        let mut input = Vec::new();
        for message in messages {
            write_message(&mut input, message).expect("write");
        }
        let mut output = Vec::new();
        let code = serve(BufReader::new(Cursor::new(input)), &mut output).expect("serve");
        let mut stream = Cursor::new(output);
        let mut reader = FrameReader::new(BufReader::new(&mut stream));
        let mut responses = Vec::new();
        while let Some(body) = reader.read_message().expect("read") {
            responses.push(serde_json::from_str::<Value>(&body).expect("json"));
        }
        (code, responses)
    }

    #[test]
    fn initialize_shutdown_exit_returns_zero() {
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(
            responses[0]["result"]["capabilities"]["textDocumentSync"],
            1
        );
        assert_eq!(responses[1]["id"], 2);
        assert!(responses[1]["result"].is_null());
    }

    #[test]
    fn exit_without_shutdown_returns_one() {
        let (code, _) = run_until_exit(&[json!({"jsonrpc": "2.0", "method": "exit"})]);
        assert_eq!(code, 1);
    }

    #[test]
    fn did_open_publishes_diagnostics_and_did_change_clears_them() {
        let uri = "file:///tmp/broken.hd";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": "module demo\nfn f() {\n  let = 1\n}\n"}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": "module demo\nfn f() -> f64 { 1 }\n"}]
                }
            }),
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let published: Vec<&Value> = responses
            .iter()
            .filter(|message| message["method"] == "textDocument/publishDiagnostics")
            .collect();
        assert_eq!(published.len(), 2);
        let first = published[0]["params"]["diagnostics"]
            .as_array()
            .expect("diagnostics");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["severity"], 1);
        assert_eq!(first[0]["source"], "heddle");
        assert_eq!(first[0]["range"]["start"]["line"], 2);
        assert_eq!(first[0]["range"]["start"]["character"], 6);
        let second = published[1]["params"]["diagnostics"]
            .as_array()
            .expect("diagnostics");
        assert!(second.is_empty());
    }

    fn path_to_uri(path: &std::path::Path) -> String {
        let rendered = path.to_string_lossy().replace('\\', "/");
        if rendered.starts_with('/') {
            format!("file://{rendered}")
        } else {
            format!("file:///{rendered}")
        }
    }

    #[test]
    fn workspace_diagnostics_include_cross_file_errors() {
        let dir = std::env::temp_dir().join(format!("heddle-lsp-ws-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("a.hd"), "module dup\nfn f() {}\n").expect("write");
        std::fs::write(dir.join("b.hd"), "module dup\nfn g() {}\n").expect("write");
        let root_uri = path_to_uri(&dir);
        let uri = path_to_uri(&dir.join("b.hd"));

        let (code, responses) = run_until_exit(&[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"rootUri": root_uri}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": "module dup\nfn g() {}\n"}}
            }),
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let published = responses
            .iter()
            .filter(|message| message["method"] == "textDocument/publishDiagnostics")
            .find(|message| message["params"]["uri"] == uri)
            .expect("publishDiagnostics");
        assert_eq!(published["params"]["uri"], uri);
        let diagnostics = published["params"]["diagnostics"]
            .as_array()
            .expect("diagnostics");
        assert!(
            diagnostics.iter().any(|diagnostic| diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("already declared"))),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn editing_one_file_clears_another_files_diagnostic() {
        let dir = std::env::temp_dir().join(format!("heddle-lsp-clear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("a.hd"),
            "module a\nuse b.{f}\nfn g() -> f64 {\n f(1)\n 1\n}\n",
        )
        .expect("write");
        std::fs::write(dir.join("b.hd"), "module b\nfn f() {}\n").expect("write");
        let root_uri = path_to_uri(&dir);
        let a_uri = path_to_uri(&dir.join("a.hd"));
        let b_uri = path_to_uri(&dir.join("b.hd"));

        let (code, responses) = run_until_exit(&[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"rootUri": root_uri}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {
                    "uri": a_uri,
                    "text": "module a\nuse b.{f}\nfn g() -> f64 {\n f(1)\n 1\n}\n"
                }}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": b_uri, "version": 1},
                    "contentChanges": [{"text": "module b\nfn f(x: f64) {}\n"}]
                }
            }),
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let a_diagnostics: Vec<&Value> = responses
            .iter()
            .filter(|message| {
                message["method"] == "textDocument/publishDiagnostics"
                    && message["params"]["uri"] == a_uri
            })
            .collect();
        assert!(
            a_diagnostics.len() >= 2,
            "expected an error then a clear: {a_diagnostics:?}"
        );
        assert!(
            !a_diagnostics[0]["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics")
                .is_empty()
        );
        assert!(
            a_diagnostics
                .last()
                .expect("last")
                .get("params")
                .is_some_and(|params| params["diagnostics"].as_array().is_some_and(Vec::is_empty))
        );
    }

    #[test]
    fn did_close_clears_published_diagnostics() {
        let uri = "file:///tmp/closing.hd";
        let (code, responses) = run_until_exit(&[
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {
                    "uri": uri,
                    "text": "module demo\nfn f() {\n let = 1\n}\n"
                }}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didClose",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({"jsonrpc": "2.0", "id": 1, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let published: Vec<&Value> = responses
            .iter()
            .filter(|message| message["method"] == "textDocument/publishDiagnostics")
            .collect();
        assert_eq!(published.len(), 2);
        assert!(
            !published[0]["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics")
                .is_empty()
        );
        assert!(
            published[1]["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics")
                .is_empty()
        );
    }

    #[test]
    fn unknown_request_gets_method_not_found() {
        let (_, responses) = run_until_exit(&[json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "textDocument/completion"
        })]);
        assert_eq!(responses[0]["error"]["code"], -32601);
    }

    #[test]
    fn positions_are_zero_based_utf16() {
        let text = "a\né😀b";
        let offset = text.find('b').expect("needle");
        let offset = u32::try_from(offset).expect("fits");
        assert_eq!(position(text, offset), json!({"line": 1, "character": 3}));
    }

    #[test]
    fn file_uri_becomes_a_path() {
        let path = uri_to_path("file:///tmp/a%20b.hd");
        assert_eq!(path, std::path::PathBuf::from("/tmp/a b.hd"));
    }
}
