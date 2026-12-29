//! JSON-RPC lifecycle and diagnostics server over the framed transport.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use heddle_driver::{
    Diagnostic, ParseCache, SourceFile, check_text, collect_sources, diagnostics_from_analysis,
    formatted,
};
use heddle_hir::{
    Analysis, BUILTINS, Def, FnDef, FnId, INTRINSICS, ModulePath, SpriteDef, StructDef, Ty,
};
use heddle_syntax::{KEYWORDS, SyntaxKind, SyntaxNode, TokenKind, lex, parse};
use serde_json::{Value, json};

use crate::transport::{FrameReader, write_message};

const DIAGNOSTIC_SOURCE: &str = "heddle";

/// LSP `SymbolKind` for a sprite declaration.
const SYMBOL_KIND_CLASS: u32 = 5;
/// LSP `SymbolKind` for a function declaration.
const SYMBOL_KIND_FUNCTION: u32 = 12;
/// LSP `SymbolKind` for a struct declaration.
const SYMBOL_KIND_STRUCT: u32 = 23;

/// Legend indices for `textDocument/semanticTokens/full`.
const SEMANTIC_COMMENT: u32 = 0;
const SEMANTIC_KEYWORD: u32 = 1;
const SEMANTIC_STRING: u32 = 2;
const SEMANTIC_NUMBER: u32 = 3;
const SEMANTIC_FUNCTION: u32 = 4;
const SEMANTIC_TYPE: u32 = 5;
const SEMANTIC_CLASS: u32 = 6;
const SEMANTIC_VARIABLE: u32 = 7;

/// LSP `CompletionItemKind` for a function declaration.
const COMPLETION_KIND_FUNCTION: u32 = 3;
/// LSP `CompletionItemKind` for a sprite declaration.
const COMPLETION_KIND_CLASS: u32 = 7;
/// LSP `CompletionItemKind` for a struct declaration.
const COMPLETION_KIND_STRUCT: u32 = 22;
/// LSP `CompletionItemKind` for a variable or local declaration.
const COMPLETION_KIND_VARIABLE: u32 = 6;

/// The last full token array for one open document.
#[derive(Clone)]
struct SemanticTokenState {
    result_id: String,
    data: Vec<u32>,
}

/// The last workspace analysis and the inputs it came from.
struct AnalysisCache {
    root: Option<PathBuf>,
    files: Vec<SourceFile>,
    analysis: Analysis,
}

/// Deterministic content-derived id for a semantic token array.
fn semantic_token_result_id(data: &[u32]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for value in data {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Deterministic content-derived id for a pull diagnostic report.
fn diagnostic_result_id(text: &str, diagnostics: &[Diagnostic]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |hash: &mut u64, bytes: &[u8]| {
        for byte in bytes {
            *hash ^= u64::from(*byte);
            *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(&mut hash, text.as_bytes());
    for diagnostic in diagnostics {
        feed(&mut hash, diagnostic.message.as_bytes());
        feed(&mut hash, &diagnostic.span.start().to_le_bytes());
        feed(&mut hash, &diagnostic.span.end().to_le_bytes());
    }
    format!("{hash:016x}")
}

/// A single-splice edit turning `previous` token data into `current` token data.
///
/// Returns an empty list when both arrays are identical. Prefix and suffix comparison
/// run on whole five-integer tokens so an edit never splits a token.
fn semantic_token_edits(previous: &[u32], current: &[u32]) -> Vec<Value> {
    let old_tokens = previous.len() / 5;
    let new_tokens = current.len() / 5;
    let mut prefix = 0;
    while prefix < old_tokens
        && prefix < new_tokens
        && previous[prefix * 5..prefix * 5 + 5] == current[prefix * 5..prefix * 5 + 5]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_tokens - prefix
        && suffix < new_tokens - prefix
        && previous[(old_tokens - 1 - suffix) * 5..(old_tokens - suffix) * 5]
            == current[(new_tokens - 1 - suffix) * 5..(new_tokens - suffix) * 5]
    {
        suffix += 1;
    }
    let delete_count = (old_tokens - prefix - suffix) * 5;
    let inserted = &current[prefix * 5..(new_tokens - suffix) * 5];
    if delete_count == 0 && inserted.is_empty() {
        return Vec::new();
    }
    vec![json!({
        "start": prefix * 5,
        "deleteCount": delete_count,
        "data": inserted,
    })]
}

fn same_files(left: &[SourceFile], right: &[SourceFile]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.path == right.path && left.text == right.text)
}

fn is_valid_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && TokenKind::keyword(text).is_none()
}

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
    Server::new(reader, writer).run()
}

#[cfg(test)]
fn serve_counting<R: BufRead, W: Write>(reader: R, writer: W) -> io::Result<(i32, usize, usize)> {
    let mut server = Server::new(reader, writer);
    let code = server.run()?;
    Ok((
        code,
        server.analysis_builds,
        server.parse_cache.parse_count(),
    ))
}

struct Server<R, W> {
    reader: FrameReader<R>,
    writer: W,
    documents: BTreeMap<String, String>,
    published: BTreeMap<String, Vec<Value>>,
    workspace_root: Option<PathBuf>,
    cache: Option<AnalysisCache>,
    token_cache: BTreeMap<String, SemanticTokenState>,
    parse_cache: ParseCache,
    shutdown: bool,
    #[cfg(test)]
    analysis_builds: usize,
}

impl<R: BufRead, W: Write> Server<R, W> {
    fn new(reader: R, writer: W) -> Self {
        Self {
            reader: FrameReader::new(reader),
            writer,
            documents: BTreeMap::new(),
            published: BTreeMap::new(),
            workspace_root: None,
            cache: None,
            token_cache: BTreeMap::new(),
            parse_cache: ParseCache::new(),
            shutdown: false,
            #[cfg(test)]
            analysis_builds: 0,
        }
    }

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
                self.cache = None;
                let result = json!({
                    "capabilities": {
                        "textDocumentSync": 1,
                        "documentSymbolProvider": true,
                        "workspaceSymbolProvider": true,
                        "hoverProvider": true,
                        "completionProvider": {},
                        "signatureHelpProvider": {},
                        "inlayHintProvider": true,
                        "callHierarchyProvider": true,
                        "diagnosticProvider": {
                            "interFileDependencies": true,
                            "workspaceDiagnostics": true,
                        },
                        "documentHighlightProvider": true,
                        "linkedEditingRangeProvider": true,
                        "monikerProvider": true,
                        "foldingRangeProvider": true,
                        "documentLinkProvider": { "resolveProvider": false },
                        "selectionRangeProvider": true,
                        "documentFormattingProvider": true,
                        "definitionProvider": true,
                        "declarationProvider": true,
                        "typeDefinitionProvider": true,
                        "referencesProvider": true,
                        "renameProvider": { "prepareProvider": true },
                        "semanticTokensProvider": {
                            "legend": {
                                "tokenTypes": [
                                    "comment",
                                    "keyword",
                                    "string",
                                    "number",
                                    "function",
                                    "type",
                                    "class",
                                    "variable",
                                ],
                                "tokenModifiers": [],
                            },
                            "full": { "delta": true },
                            "range": true,
                        },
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
                    self.cache = None;
                    self.token_cache.remove(uri);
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
                    self.cache = None;
                    self.publish_diagnostics(uri)?;
                }
            }
            ("workspace/didChangeWorkspaceFolders", None) => {
                let folders = |pointer: &str| -> Vec<PathBuf> {
                    message
                        .pointer(pointer)
                        .and_then(Value::as_array)
                        .map(|folders| {
                            folders
                                .iter()
                                .filter_map(|folder| folder.get("uri").and_then(Value::as_str))
                                .map(uri_to_path)
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let added = folders("/params/event/added");
                let removed = folders("/params/event/removed");
                let mut changed = false;
                match self.workspace_root.clone() {
                    Some(root) if removed.iter().any(|path| same_path(path, &root)) => {
                        self.workspace_root = added.first().cloned();
                        changed = true;
                    }
                    None if !added.is_empty() => {
                        self.workspace_root = added.first().cloned();
                        changed = true;
                    }
                    _ => {}
                }
                if changed {
                    self.cache = None;
                    let open_uris: Vec<String> = self.documents.keys().cloned().collect();
                    for uri in open_uris {
                        self.publish_diagnostics(&uri)?;
                    }
                }
            }
            ("workspace/didChangeWatchedFiles", None) => {
                self.cache = None;
                let open_uris: Vec<String> = self.documents.keys().cloned().collect();
                for uri in open_uris {
                    self.publish_diagnostics(&uri)?;
                }
            }
            ("textDocument/documentLink", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let result = uri.map_or_else(|| json!([]), |uri| self.document_links(uri));
                self.send_result(id, result)?;
            }
            ("textDocument/documentSymbol", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let result = uri.map_or_else(|| json!([]), |uri| self.document_symbols(uri));
                self.send_result(id, result)?;
            }
            ("workspace/symbol", Some(id)) => {
                let query = message
                    .pointer("/params/query")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let result = self.workspace_symbols(query);
                self.send_result(id, result)?;
            }
            ("textDocument/completion", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.completions(uri, line, character)
                    }
                    _ => json!([]),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/definition" | "textDocument/declaration", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.definition(uri, line, character)
                    }
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/typeDefinition", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.type_definition(uri, line, character)
                    }
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/formatting", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let result = uri.map_or_else(|| json!([]), |uri| self.formatting(uri));
                self.send_result(id, result)?;
            }
            ("textDocument/references", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let include_declaration = message
                    .pointer("/params/context/includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.references(uri, line, character, include_declaration)
                    }
                    _ => json!([]),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/prepareRename", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.prepare_rename(uri, line, character)
                    }
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/rename", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let new_name = message.pointer("/params/newName").and_then(Value::as_str);
                let result = match (uri, line, character, new_name) {
                    (Some(uri), Some(line), Some(character), Some(new_name)) => {
                        self.rename(uri, line, character, new_name)
                    }
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/semanticTokens/full", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let result = match uri {
                    Some(uri) => self.semantic_tokens_full(uri),
                    None => json!({"data": []}),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/semanticTokens/full/delta", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let previous = message
                    .pointer("/params/previousResultId")
                    .and_then(Value::as_str);
                let result = match uri {
                    Some(uri) => self.semantic_tokens_delta(uri, previous),
                    None => json!({"data": []}),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/semanticTokens/range", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let bounds = message.pointer("/params/range").and_then(|range| {
                    let start = range.get("start")?;
                    let end = range.get("end")?;
                    Some((
                        (
                            start.get("line")?.as_u64()?,
                            start.get("character")?.as_u64()?,
                        ),
                        (end.get("line")?.as_u64()?, end.get("character")?.as_u64()?),
                    ))
                });
                let result = match (uri, bounds) {
                    (Some(uri), Some(bounds)) => self.semantic_tokens(uri, Some(bounds)),
                    _ => json!({"data": []}),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/selectionRange", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let positions = message
                    .pointer("/params/positions")
                    .and_then(Value::as_array);
                let request_positions: Vec<(u64, u64)> = positions
                    .map(|positions| {
                        positions
                            .iter()
                            .filter_map(|position| {
                                Some((
                                    position.get("line")?.as_u64()?,
                                    position.get("character")?.as_u64()?,
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let result = uri.map_or_else(
                    || json!([]),
                    |uri| self.selection_ranges(uri, &request_positions),
                );
                self.send_result(id, result)?;
            }
            ("textDocument/foldingRange", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let result = uri.map_or_else(|| json!([]), |uri| self.folding_ranges(uri));
                self.send_result(id, result)?;
            }
            ("textDocument/linkedEditingRange", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.linked_editing_range(uri, line, character)
                    }
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/moniker", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => self.moniker(uri, line, character),
                    _ => json!([]),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/documentHighlight", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.document_highlights(uri, line, character)
                    }
                    _ => json!([]),
                };
                self.send_result(id, result)?;
            }
            ("textDocument/inlayHint", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let result = uri.map_or_else(|| json!([]), |uri| self.inlay_hints(uri));
                self.send_result(id, result)?;
            }
            ("workspace/diagnostic", Some(id)) => {
                let result = self.workspace_diagnostics();
                self.send_result(id, result)?;
            }
            ("textDocument/diagnostic", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let previous = message
                    .pointer("/params/previousResultId")
                    .and_then(Value::as_str);
                let result = uri.map_or_else(
                    || {
                        json!({
                            "kind": "full",
                            "resultId": diagnostic_result_id("", &[]),
                            "items": [],
                        })
                    },
                    |uri| self.document_diagnostics(uri, previous),
                );
                self.send_result(id, result)?;
            }
            ("textDocument/prepareCallHierarchy", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.prepare_call_hierarchy(uri, line, character)
                    }
                    _ => json!([]),
                };
                self.send_result(id, result)?;
            }
            ("callHierarchy/incomingCalls", Some(id)) => {
                let item = message.pointer("/params/item");
                let result = item.map_or_else(|| json!([]), |item| self.incoming_calls(item));
                self.send_result(id, result)?;
            }
            ("callHierarchy/outgoingCalls", Some(id)) => {
                let item = message.pointer("/params/item");
                let result = item.map_or_else(|| json!([]), |item| self.outgoing_calls(item));
                self.send_result(id, result)?;
            }
            ("textDocument/signatureHelp", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => {
                        self.signature_help(uri, line, character)
                    }
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/hover", Some(id)) => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str);
                let line = message
                    .pointer("/params/position/line")
                    .and_then(Value::as_u64);
                let character = message
                    .pointer("/params/position/character")
                    .and_then(Value::as_u64);
                let result = match (uri, line, character) {
                    (Some(uri), Some(line), Some(character)) => self.hover(uri, line, character),
                    _ => Value::Null,
                };
                self.send_result(id, result)?;
            }
            ("textDocument/didClose", None) => {
                if let Some(uri) = message
                    .pointer("/params/textDocument/uri")
                    .and_then(Value::as_str)
                {
                    self.documents.remove(uri);
                    self.cache = None;
                    self.token_cache.remove(uri);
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

    /// Returns the cached workspace analysis for `files`, rebuilding it only when the
    /// workspace root or the analysed inputs changed.
    fn analysis_cache(&mut self, files: Vec<SourceFile>) -> Option<&AnalysisCache> {
        let root = self.workspace_root.clone();
        let reusable = self
            .cache
            .as_ref()
            .is_some_and(|cache| cache.root == root && same_files(&cache.files, &files));
        if !reusable {
            let analysis = self.parse_cache.analyze(&files);
            #[cfg(test)]
            {
                self.analysis_builds += 1;
            }
            self.cache = Some(AnalysisCache {
                root,
                files,
                analysis,
            });
        }
        self.cache.as_ref()
    }

    fn plan_diagnostics(&mut self, changed_uri: &str) -> Vec<(String, Vec<Value>)> {
        let Some(changed_text) = self.documents.get(changed_uri).cloned() else {
            return Vec::new();
        };
        let changed_path = uri_to_path(changed_uri);
        let files = self.workspace_sources();
        let covered_changed = files
            .iter()
            .any(|file| same_path(&file.path, &changed_path));
        let open_paths: Vec<(String, PathBuf)> = self
            .documents
            .keys()
            .map(|uri| (uri.clone(), uri_to_path(uri)))
            .collect();
        let mut fresh: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        if let Some(cache) = self.analysis_cache(files) {
            let mut by_path: BTreeMap<PathBuf, Vec<Diagnostic>> = BTreeMap::new();
            for diagnostic in diagnostics_from_analysis(&cache.files, &cache.analysis) {
                by_path
                    .entry(diagnostic.path.clone())
                    .or_default()
                    .push(diagnostic);
            }
            for file in &cache.files {
                let diagnostics = by_path.remove(&file.path).unwrap_or_default();
                let uri = open_paths
                    .iter()
                    .find(|(_, path)| same_path(path, &file.path))
                    .map(|(uri, _)| uri.clone())
                    .unwrap_or_else(|| path_to_uri(&file.path));
                fresh.insert(uri, lsp_diagnostics(&file.text, &diagnostics));
            }
        }
        if !covered_changed {
            fresh.insert(
                changed_uri.to_owned(),
                lsp_diagnostics(&changed_text, &check_text(&changed_path, &changed_text)),
            );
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

    /// Builds the `textDocument/documentLink` result for an open document.
    ///
    /// Each `use` module path that resolves to a workspace module links to that
    /// module's file URI over the path's zero-based UTF-16 range. Unresolved modules
    /// and documents without `use` declarations yield no links; an unknown URI yields
    /// an empty list.
    fn document_links(&mut self, uri: &str) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let parsed = parse(&text);
        let mut imports: Vec<(String, u32, u32)> = Vec::new();
        for node in parsed.syntax().descendants() {
            if node.kind() != SyntaxKind::UseDecl {
                continue;
            }
            let Some(path_node) = node
                .children()
                .find(|child| child.kind() == SyntaxKind::Path)
            else {
                continue;
            };
            let mut segments: Vec<String> = Vec::new();
            let mut range: Option<(u32, u32)> = None;
            for token in path_node
                .children_with_tokens()
                .filter_map(|element| element.into_token())
                .filter(|token| !token.kind().is_trivia())
            {
                let token_range = token.text_range();
                let start: u32 = token_range.start().into();
                let end: u32 = token_range.end().into();
                range = Some(match range {
                    None => (start, end),
                    Some((first, _)) => (first, end),
                });
                if token.kind() == SyntaxKind::Ident {
                    segments.push(token.text().to_owned());
                }
            }
            let key = segments.join("/");
            if let Some((start, end)) = range.filter(|_| !key.is_empty()) {
                imports.push((key, start, end));
            }
        }
        if imports.is_empty() {
            return json!([]);
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let targets: BTreeMap<String, PathBuf> = cache
            .analysis
            .project
            .modules
            .iter()
            .filter_map(|module| {
                cache
                    .files
                    .get(module.file)
                    .map(|file| (module.path.key(), file.path.clone()))
            })
            .collect();
        let links: Vec<Value> = imports
            .into_iter()
            .filter_map(|(key, start, end)| {
                let target = targets.get(&key)?;
                Some(json!({
                    "range": {
                        "start": position(&text, start),
                        "end": position(&text, end),
                    },
                    "target": path_to_uri(target),
                }))
            })
            .collect();
        json!(links)
    }

    /// Builds the `textDocument/documentSymbol` result for an open document.
    ///
    /// The symbols come from the same whole-workspace analysis diagnostics use:
    /// top-level structs, functions and sprites declared in this file, sorted by source
    /// position. A URI that is not open, or a document without declarations, yields an
    /// empty list.
    fn document_symbols(&mut self, uri: &str) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return json!([]);
        };
        let symbols = module_symbols(&cache.analysis, file_index);
        Value::Array(
            symbols
                .into_iter()
                .map(|symbol| {
                    document_symbol(&text, symbol.name, symbol.kind, symbol.start, symbol.end)
                })
                .collect(),
        )
    }

    /// Builds the `textDocument/hover` result for a zero-based UTF-16 position.
    ///
    /// The identifier at the position is resolved through the file's module (local
    /// declarations and resolved imports); a struct, function or sprite resolves to its
    /// declaration signature as markdown, anything else returns `null`.
    fn hover(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return Value::Null;
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return Value::Null;
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return Value::Null;
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return Value::Null;
        };
        let Some(name) = text.get(start..end) else {
            return Value::Null;
        };
        if let Some(signature) = local_hover_signature(&text, offset, name) {
            return hover_response(&text, start, end, &signature);
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return Value::Null;
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return Value::Null;
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return Value::Null;
        };
        let Some(definition) = module.lookup(name) else {
            return Value::Null;
        };
        let Some(signature) = definition_signature(&cache.analysis, definition) else {
            return Value::Null;
        };
        hover_response(&text, start, end, &signature)
    }

    /// Builds the `workspace/diagnostic` result for the workspace sources.
    ///
    /// Every analysed workspace file becomes one `{ uri, kind: "full", items }` report
    /// sorted by URI, using the open document's URI when open and the file URI otherwise;
    /// diagnostics come from the whole-workspace analysis with open-buffer overlays
    /// winning. An empty workspace yields `{ items: [] }`.
    fn workspace_diagnostics(&mut self) -> Value {
        let files = self.workspace_sources();
        if files.is_empty() {
            return json!({"items": []});
        }
        let open_paths = self.open_paths();
        let Some(cache) = self.analysis_cache(files) else {
            return json!({"items": []});
        };
        let mut by_path: BTreeMap<PathBuf, Vec<Diagnostic>> = BTreeMap::new();
        for diagnostic in diagnostics_from_analysis(&cache.files, &cache.analysis) {
            by_path
                .entry(diagnostic.path.clone())
                .or_default()
                .push(diagnostic);
        }
        let mut reports: Vec<(String, Value)> = Vec::new();
        for file in &cache.files {
            let uri = open_paths
                .iter()
                .find(|(_, path)| same_path(path, &file.path))
                .map(|(uri, _)| uri.clone())
                .unwrap_or_else(|| path_to_uri(&file.path));
            let diagnostics = by_path.remove(&file.path).unwrap_or_default();
            reports.push((
                uri.clone(),
                json!({
                    "uri": uri,
                    "kind": "full",
                    "items": lsp_diagnostics(&file.text, &diagnostics),
                }),
            ));
        }
        reports.sort_by(|left, right| left.0.cmp(&right.0));
        json!({
            "items": reports
                .into_iter()
                .map(|(_, report)| report)
                .collect::<Vec<_>>(),
        })
    }

    /// Builds the `textDocument/diagnostic` pull-diagnostics result for an open document.
    ///
    /// Uses the same inputs as the push path: when the document lies inside the
    /// workspace sources the whole-workspace analysis supplies this file's diagnostics
    /// (open-buffer overlays win); otherwise `check_text` analyses it alone. The reply is
    /// `{ kind: "full", resultId, items: [...] }` in LSP diagnostic shape, or
    /// `{ kind: "unchanged", resultId }` when `previous_result_id` matches the
    /// content-derived id; an unknown URI yields a full empty report with its resultId.
    fn document_diagnostics(&mut self, uri: &str, previous_result_id: Option<&str>) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!({
                "kind": "full",
                "resultId": diagnostic_result_id("", &[]),
                "items": [],
            });
        };
        let path = uri_to_path(uri);
        let files = self.workspace_sources();
        let covered = files.iter().any(|file| same_path(&file.path, &path));
        let diagnostics = if covered {
            let Some(cache) = self.analysis_cache(files) else {
                return json!({
                    "kind": "full",
                    "resultId": diagnostic_result_id(&text, &[]),
                    "items": [],
                });
            };
            diagnostics_from_analysis(&cache.files, &cache.analysis)
                .into_iter()
                .filter(|diagnostic| same_path(&diagnostic.path, &path))
                .collect()
        } else {
            check_text(&path, &text)
        };
        let result_id = diagnostic_result_id(&text, &diagnostics);
        if previous_result_id == Some(result_id.as_str()) {
            return json!({"kind": "unchanged", "resultId": result_id});
        }
        json!({
            "kind": "full",
            "resultId": result_id,
            "items": lsp_diagnostics(&text, &diagnostics),
        })
    }

    /// Builds the `textDocument/prepareCallHierarchy` result for a zero-based UTF-16
    /// position.
    ///
    /// The identifier at the position resolves through its file module to a workspace
    /// function; the result is one `CallHierarchyItem` whose `range` spans the
    /// declaration, whose `selectionRange` covers the function name and whose `data`
    /// names the declaring module and function. Non-function positions, unresolved
    /// names, builtins and unknown URIs yield `[]`.
    fn prepare_call_hierarchy(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return json!([]);
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return json!([]);
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return json!([]);
        };
        let Some(name) = text.get(start..end) else {
            return json!([]);
        };
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let open_paths = self.open_paths();
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return json!([]);
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return json!([]);
        };
        let Some(Def::Fn(id)) = module.lookup(name) else {
            return json!([]);
        };
        let roots: Vec<SyntaxNode> = cache
            .files
            .iter()
            .map(|file| parse(&file.text).syntax())
            .collect();
        let Some(item) =
            call_hierarchy_item(&cache.analysis, &cache.files, &roots, &open_paths, id)
        else {
            return json!([]);
        };
        json!([item])
    }

    /// Builds the `callHierarchy/incomingCalls` result for a `CallHierarchyItem`.
    ///
    /// Scans every workspace file for call expressions whose callee resolves through
    /// that file's module to the item's function and returns one entry per calling
    /// workspace function, with the call-site name ranges grouped under `fromRanges`.
    /// Calls outside a workspace function are ignored; an unresolved item yields `[]`.
    fn incoming_calls(&mut self, item: &Value) -> Value {
        let Some((module_key, name)) = hierarchy_target(item) else {
            return json!([]);
        };
        let files = self.workspace_sources();
        if files.is_empty() {
            return json!([]);
        }
        let open_paths = self.open_paths();
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(target) = hierarchy_fn_id(&cache.analysis, &module_key, &name) else {
            return json!([]);
        };
        let roots: Vec<SyntaxNode> = cache
            .files
            .iter()
            .map(|file| parse(&file.text).syntax())
            .collect();
        let mut callers: BTreeMap<FnId, Vec<(usize, u32, u32)>> = BTreeMap::new();
        for (file_index, _) in cache.files.iter().enumerate() {
            let Some(module) = cache
                .analysis
                .project
                .modules
                .iter()
                .find(|module| module.file == file_index)
            else {
                continue;
            };
            for call in roots[file_index].descendants() {
                if call.kind() != SyntaxKind::CallExpr {
                    continue;
                }
                let Some(callee) = callee_name(&call) else {
                    continue;
                };
                if module.lookup(&callee) != Some(Def::Fn(target)) {
                    continue;
                }
                let Some(enclosing) = call
                    .ancestors()
                    .skip(1)
                    .find(|node| node.kind() == SyntaxKind::FnDef)
                else {
                    continue;
                };
                let Some(caller) = fn_def_id(&cache.analysis, &module.path, &enclosing) else {
                    continue;
                };
                let Some((start, end)) = call_site_range(&call) else {
                    continue;
                };
                callers
                    .entry(caller)
                    .or_default()
                    .push((file_index, start, end));
            }
        }
        let mut results = Vec::new();
        for (caller, mut sites) in callers {
            let Some(from) =
                call_hierarchy_item(&cache.analysis, &cache.files, &roots, &open_paths, caller)
            else {
                continue;
            };
            sites.sort_by_key(|(file_index, start, _)| (*file_index, *start));
            let from_ranges: Vec<Value> = sites
                .into_iter()
                .filter_map(|(file_index, start, end)| {
                    let file = cache.files.get(file_index)?;
                    Some(json!({
                        "start": position(&file.text, start),
                        "end": position(&file.text, end),
                    }))
                })
                .collect();
            results.push(json!({"from": from, "fromRanges": from_ranges}));
        }
        Value::Array(results)
    }

    /// Builds the `callHierarchy/outgoingCalls` result for a `CallHierarchyItem`.
    ///
    /// Scans the item's function body for call expressions whose callee resolves
    /// through the declaring file module to a workspace function and returns one entry
    /// per called function, with the call-site name ranges grouped under `fromRanges`.
    /// Unresolved calls and builtins are ignored; an unresolved item yields `[]`.
    fn outgoing_calls(&mut self, item: &Value) -> Value {
        let Some((module_key, name)) = hierarchy_target(item) else {
            return json!([]);
        };
        let files = self.workspace_sources();
        if files.is_empty() {
            return json!([]);
        }
        let open_paths = self.open_paths();
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(target) = hierarchy_fn_id(&cache.analysis, &module_key, &name) else {
            return json!([]);
        };
        let Some(target_def) = cache.analysis.project.fns.get(target.0 as usize) else {
            return json!([]);
        };
        let target_start = target_def.span.start();
        let target_end = target_def.span.end();
        let Some(source_index) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.path == target_def.module)
            .map(|module| module.file)
        else {
            return json!([]);
        };
        let roots: Vec<SyntaxNode> = cache
            .files
            .iter()
            .map(|file| parse(&file.text).syntax())
            .collect();
        let Some(source_module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == source_index)
        else {
            return json!([]);
        };
        let Some(source_file) = cache.files.get(source_index) else {
            return json!([]);
        };
        let Some(fn_node) = fn_def_node(&roots[source_index], target_start, target_end) else {
            return json!([]);
        };
        let mut callees: BTreeMap<FnId, Vec<(u32, u32)>> = BTreeMap::new();
        for call in fn_node.descendants() {
            if call.kind() != SyntaxKind::CallExpr {
                continue;
            }
            let Some(callee) = callee_name(&call) else {
                continue;
            };
            let Some(Def::Fn(callee_id)) = source_module.lookup(&callee) else {
                continue;
            };
            let enclosed_by_target = call
                .ancestors()
                .skip(1)
                .find(|node| node.kind() == SyntaxKind::FnDef)
                .is_some_and(|enclosing| enclosing.text_range() == fn_node.text_range());
            if !enclosed_by_target {
                continue;
            }
            let Some((start, end)) = call_site_range(&call) else {
                continue;
            };
            callees.entry(callee_id).or_default().push((start, end));
        }
        let mut results = Vec::new();
        for (callee_id, mut sites) in callees {
            let Some(to) = call_hierarchy_item(
                &cache.analysis,
                &cache.files,
                &roots,
                &open_paths,
                callee_id,
            ) else {
                continue;
            };
            sites.sort_by_key(|(start, _)| *start);
            let from_ranges: Vec<Value> = sites
                .into_iter()
                .map(|(start, end)| {
                    json!({
                        "start": position(&source_file.text, start),
                        "end": position(&source_file.text, end),
                    })
                })
                .collect();
            results.push(json!({"to": to, "fromRanges": from_ranges}));
        }
        Value::Array(results)
    }

    /// Builds the `textDocument/inlayHint` result for an open document.
    ///
    /// Parses the document and, for every call expression whose callee resolves
    /// through the file module to a workspace function, returns one parameter hint
    /// labelled `name:` at the zero-based UTF-16 start of each argument expression
    /// that maps to a declared parameter, with `kind: 2` and `paddingRight: true`.
    /// Calls with no arguments, unresolved or builtin callees, arguments beyond the
    /// parameters and unknown URIs contribute no hints.
    fn inlay_hints(&mut self, uri: &str) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let parsed = parse(&text);
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return json!([]);
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return json!([]);
        };
        let mut hints: Vec<(u32, Value)> = Vec::new();
        for call in parsed.syntax().descendants() {
            if call.kind() != SyntaxKind::CallExpr {
                continue;
            }
            let Some(name) = callee_name(&call) else {
                continue;
            };
            let Some(Def::Fn(id)) = module.lookup(&name) else {
                continue;
            };
            let Some(item) = cache.analysis.project.fns.get(id.0 as usize) else {
                continue;
            };
            let Some(arguments) = call
                .children()
                .find(|child| child.kind() == SyntaxKind::ArgList)
            else {
                continue;
            };
            for (argument, parameter) in arguments.children().zip(item.params.iter()) {
                let Some(offset) = first_token_start(&argument) else {
                    continue;
                };
                hints.push((
                    offset,
                    json!({
                        "position": position(&text, offset),
                        "label": format!("{}:", parameter.name),
                        "kind": 2,
                        "paddingRight": true,
                    }),
                ));
            }
        }
        hints.sort_by_key(|(offset, _)| *offset);
        Value::Array(hints.into_iter().map(|(_, hint)| hint).collect())
    }

    /// Builds the `textDocument/signatureHelp` result for a zero-based UTF-16 position.
    ///
    /// The cursor must sit inside a function call's argument list: the enclosing `(` is
    /// found by scanning backwards, the identifier before it resolves through the file
    /// module to a function declaration, and the result carries that function's signature,
    /// one parameter per declared parameter, and the active parameter index (top-level
    /// commas between `(` and the cursor, clamped to the parameter count).
    fn signature_help(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return Value::Null;
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return Value::Null;
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return Value::Null;
        };
        let Some((name, active_parameter)) = call_context(&text, offset as usize) else {
            return Value::Null;
        };
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return Value::Null;
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return Value::Null;
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return Value::Null;
        };
        let Some(Def::Fn(id)) = module.lookup(&name) else {
            return Value::Null;
        };
        let Some(item) = cache.analysis.project.fns.get(id.0 as usize) else {
            return Value::Null;
        };
        let parameters: Vec<Value> = item
            .params
            .iter()
            .map(|param| {
                json!({
                    "label": format!("{}: {}", param.name, type_name(&cache.analysis, &param.ty)),
                })
            })
            .collect();
        let active = if item.params.is_empty() {
            0
        } else {
            active_parameter.min(item.params.len() - 1)
        };
        json!({
            "signatures": [{
                "label": fn_signature(&cache.analysis, item),
                "parameters": parameters,
            }],
            "activeSignature": 0,
            "activeParameter": active,
        })
    }

    /// Builds the `textDocument/definition` and `textDocument/declaration` result for a
    /// zero-based UTF-16 position.
    ///
    /// The identifier at the position is resolved through the file's module, including
    /// resolved imports, and its struct, function or sprite declaration becomes a
    /// `Location` in the declaring file. When the identifier matches a `let`/`var` local
    /// or parameter visible before it in the enclosing function or handler, the location
    /// is that declaration's identifier range in the open document.
    fn definition(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return Value::Null;
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return Value::Null;
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return Value::Null;
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return Value::Null;
        };
        let Some(name) = text.get(start..end) else {
            return Value::Null;
        };
        if let Some((_, (start, end))) = local_declaration(&text, offset, name) {
            return json!({
                "uri": uri,
                "range": {
                    "start": position(&text, start),
                    "end": position(&text, end),
                },
            });
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let (declaring_path, declaring_text, span) = {
            let Some(cache) = self.analysis_cache(files) else {
                return Value::Null;
            };
            let Some(file_index) = cache
                .files
                .iter()
                .position(|file| same_path(&file.path, &path))
            else {
                return Value::Null;
            };
            let Some(module) = cache
                .analysis
                .project
                .modules
                .iter()
                .find(|module| module.file == file_index)
            else {
                return Value::Null;
            };
            let Some(definition) = module.lookup(name) else {
                return Value::Null;
            };
            let (declaring_module, span) = match definition {
                Def::Struct(id) => {
                    let Some(item) = cache.analysis.project.structs.get(id.0 as usize) else {
                        return Value::Null;
                    };
                    (&item.module, item.span)
                }
                Def::Fn(id) => {
                    let Some(item) = cache.analysis.project.fns.get(id.0 as usize) else {
                        return Value::Null;
                    };
                    (&item.module, item.span)
                }
                Def::Sprite(id) => {
                    let Some(item) = cache.analysis.project.sprites.get(id.0 as usize) else {
                        return Value::Null;
                    };
                    (&item.module, item.span)
                }
                _ => return Value::Null,
            };
            let Some(declaring_index) = cache
                .analysis
                .project
                .modules
                .iter()
                .find(|module| module.path == *declaring_module)
                .map(|module| module.file)
            else {
                return Value::Null;
            };
            let Some(declaring_file) = cache.files.get(declaring_index) else {
                return Value::Null;
            };
            (
                declaring_file.path.clone(),
                declaring_file.text.clone(),
                span,
            )
        };
        let declaring_uri = self
            .documents
            .keys()
            .find(|doc_uri| same_path(&uri_to_path(doc_uri), &declaring_path))
            .cloned()
            .unwrap_or_else(|| path_to_uri(&declaring_path));
        json!({
            "uri": declaring_uri,
            "range": {
                "start": position(&declaring_text, span.start()),
                "end": position(&declaring_text, span.end()),
            },
        })
    }

    /// Builds the `textDocument/typeDefinition` result for a zero-based UTF-16 position.
    ///
    /// When the identifier at the position resolves to a `let`/`var` local or parameter
    /// with a `TypeRef` annotation naming a workspace struct, the struct declaration's
    /// name becomes a `Location` in the declaring file. When no such local annotation
    /// applies (for example the cursor is on a struct name in a `TypeRef` annotation
    /// itself), the identifier at the position resolves through the file module instead:
    /// a workspace struct (`Def::Struct`) yields the same declaration `Location`.
    /// Unannotated locals, non-struct types, keywords, unresolved names and unknown URIs
    /// return `null`.
    fn type_definition(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return Value::Null;
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return Value::Null;
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return Value::Null;
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return Value::Null;
        };
        let Some(name) = text.get(start..end) else {
            return Value::Null;
        };
        let annotation = local_type_annotation(&text, offset, name);
        let type_name = annotation
            .as_deref()
            .map(|annotation| annotation.rsplit("::").next().unwrap_or(annotation))
            .unwrap_or(name);
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let (declaring_path, declaring_text, span) = {
            let Some(cache) = self.analysis_cache(files) else {
                return Value::Null;
            };
            let Some(file_index) = cache
                .files
                .iter()
                .position(|file| same_path(&file.path, &path))
            else {
                return Value::Null;
            };
            let Some(module) = cache
                .analysis
                .project
                .modules
                .iter()
                .find(|module| module.file == file_index)
            else {
                return Value::Null;
            };
            let Some(Def::Struct(id)) = module.lookup(type_name) else {
                return Value::Null;
            };
            let Some(item) = cache.analysis.project.structs.get(id.0 as usize) else {
                return Value::Null;
            };
            let Some(declaring_index) = cache
                .analysis
                .project
                .modules
                .iter()
                .find(|module| module.path == item.module)
                .map(|module| module.file)
            else {
                return Value::Null;
            };
            let Some(declaring_file) = cache.files.get(declaring_index) else {
                return Value::Null;
            };
            (
                declaring_file.path.clone(),
                declaring_file.text.clone(),
                item.span,
            )
        };
        let declaring_uri = self
            .documents
            .keys()
            .find(|doc_uri| same_path(&uri_to_path(doc_uri), &declaring_path))
            .cloned()
            .unwrap_or_else(|| path_to_uri(&declaring_path));
        json!({
            "uri": declaring_uri,
            "range": {
                "start": position(&declaring_text, span.start()),
                "end": position(&declaring_text, span.end()),
            },
        })
    }

    /// Resolves the identifier at `uri`/`line`/`character` and collects every workspace
    /// identifier token that module lookup maps to the same struct, function or sprite
    /// declaration as `(uri, start, end)` LSP positions. When the identifier resolves to a
    /// visible `let`/`var` local or parameter, every same-name identifier in the enclosing
    /// function or handler becomes a location in the open document, omitting the
    /// declaration when `include_declaration` is false.
    fn reference_locations(
        &mut self,
        uri: &str,
        line: u64,
        character: u64,
        include_declaration: bool,
    ) -> Option<Vec<(String, Value, Value)>> {
        let text = self.documents.get(uri)?.clone();
        let line = usize::try_from(line).ok()?;
        let character = usize::try_from(character).ok()?;
        let offset = byte_offset(&text, line, character)?;
        let (start, end) = identifier_span(&text, offset as usize)?;
        let name = text.get(start..end)?;
        if let Some((_, declaration)) = local_declaration(&text, offset, name) {
            let ranges = local_identifier_ranges(&text, offset, name)?;
            return Some(
                ranges
                    .into_iter()
                    .filter(|range| include_declaration || *range != declaration)
                    .map(|(start, end)| {
                        (uri.to_owned(), position(&text, start), position(&text, end))
                    })
                    .collect(),
            );
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let open_paths: Vec<(String, PathBuf)> = self
            .documents
            .keys()
            .map(|uri| (uri.clone(), uri_to_path(uri)))
            .collect();
        let cache = self.analysis_cache(files)?;
        let file_index = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))?;
        let module = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)?;
        let target = module.lookup(name)?;
        let (declaring_module, declaration_span) = match target {
            Def::Struct(id) => {
                let item = cache.analysis.project.structs.get(id.0 as usize)?;
                (&item.module, item.span)
            }
            Def::Fn(id) => {
                let item = cache.analysis.project.fns.get(id.0 as usize)?;
                (&item.module, item.span)
            }
            Def::Sprite(id) => {
                let item = cache.analysis.project.sprites.get(id.0 as usize)?;
                (&item.module, item.span)
            }
            _ => return None,
        };
        let declaring_index = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.path == *declaring_module)
            .map(|module| module.file);
        let mut locations = Vec::new();
        for (candidate_index, file) in cache.files.iter().enumerate() {
            let Some(candidate_module) = cache
                .analysis
                .project
                .modules
                .iter()
                .find(|module| module.file == candidate_index)
            else {
                continue;
            };
            let candidate_uri = open_paths
                .iter()
                .find(|(_, candidate_path)| same_path(candidate_path, &file.path))
                .map(|(uri, _)| uri.clone())
                .unwrap_or_else(|| path_to_uri(&file.path));
            for token in lex(&file.text).tokens {
                if token.kind != TokenKind::Ident {
                    continue;
                }
                let token_text = token.text(&file.text);
                if token_text != name || candidate_module.lookup(token_text) != Some(target) {
                    continue;
                }
                if !include_declaration
                    && declaring_index == Some(candidate_index)
                    && token.span == declaration_span
                {
                    continue;
                }
                locations.push((
                    candidate_uri.clone(),
                    position(&file.text, token.span.start()),
                    position(&file.text, token.span.end()),
                ));
            }
        }
        Some(locations)
    }

    /// Builds the `textDocument/references` result for a zero-based UTF-16 position.
    ///
    /// Every identifier token in the workspace whose module lookup resolves to the same
    /// struct, function or sprite declaration becomes a `Location` with the open-buffer
    /// URI when the file is open. A visible local or parameter returns every same-name
    /// identifier in its enclosing function or handler. The declaration itself is included
    /// only when `include_declaration` is true.
    fn references(
        &mut self,
        uri: &str,
        line: u64,
        character: u64,
        include_declaration: bool,
    ) -> Value {
        let Some(locations) = self.reference_locations(uri, line, character, include_declaration)
        else {
            return json!([]);
        };
        Value::Array(
            locations
                .into_iter()
                .map(|(uri, start, end)| {
                    json!({
                        "uri": uri,
                        "range": {"start": start, "end": end},
                    })
                })
                .collect(),
        )
    }

    /// Builds the `textDocument/semanticTokens/full` result for an open document.
    ///
    /// Includes the `resultId` derived from the token array and caches the data under
    /// the document URI for `textDocument/semanticTokens/full/delta`.
    fn semantic_tokens_full(&mut self, uri: &str) -> Value {
        let Some(data) = self.compute_semantic_tokens(uri, None) else {
            return json!({"data": []});
        };
        let result_id = semantic_token_result_id(&data);
        self.token_cache.insert(
            uri.to_owned(),
            SemanticTokenState {
                result_id: result_id.clone(),
                data: data.clone(),
            },
        );
        json!({"resultId": result_id, "data": data})
    }

    /// Builds the `textDocument/semanticTokens/full/delta` result for an open document.
    ///
    /// When `previousResultId` matches the cached result for this document the reply is a
    /// single splice edit turning the cached token array into the current one (an empty
    /// `edits` array when unchanged); otherwise the full `{ resultId, data }` is returned.
    fn semantic_tokens_delta(&mut self, uri: &str, previous_result_id: Option<&str>) -> Value {
        let Some(data) = self.compute_semantic_tokens(uri, None) else {
            return json!({"data": []});
        };
        let result_id = semantic_token_result_id(&data);
        let previous = previous_result_id.and_then(|previous_id| {
            self.token_cache
                .get(uri)
                .filter(|state| state.result_id == previous_id)
                .map(|state| state.data.clone())
        });
        self.token_cache.insert(
            uri.to_owned(),
            SemanticTokenState {
                result_id: result_id.clone(),
                data: data.clone(),
            },
        );
        match previous {
            Some(previous) => json!({
                "resultId": result_id,
                "edits": semantic_token_edits(&previous, &data),
            }),
            None => json!({"resultId": result_id, "data": data}),
        }
    }

    /// Builds the `textDocument/semanticTokens` data array for an open document.
    ///
    /// Lexing the document with `heddle-syntax` yields every token; whitespace, EOF,
    /// errors and punctuation are skipped, comments are `comment`, keywords `keyword`,
    /// strings `string`, numbers `number`, and identifiers resolve through the file
    /// module to `function`/`type`/`class` for a function/struct/sprite or `variable`
    /// otherwise. Tokens are encoded as five integers (delta line, delta start character
    /// in UTF-16, UTF-16 length, legend index, 0 modifiers) in token order. When a
    /// requested range is given only tokens whose span lies inside it are kept. An
    /// unknown URI yields `None`.
    fn compute_semantic_tokens(
        &mut self,
        uri: &str,
        requested_range: Option<((u64, u64), (u64, u64))>,
    ) -> Option<Vec<u32>> {
        let text = self.documents.get(uri).cloned()?;
        let byte_range = match requested_range {
            None => None,
            Some(((start_line, start_character), (end_line, end_character))) => {
                let start = usize::try_from(start_line)
                    .ok()
                    .zip(usize::try_from(start_character).ok())
                    .and_then(|(line, character)| byte_offset(&text, line, character));
                let end = usize::try_from(end_line)
                    .ok()
                    .zip(usize::try_from(end_character).ok())
                    .and_then(|(line, character)| byte_offset(&text, line, character));
                let (Some(start), Some(end)) = (start, end) else {
                    return Some(Vec::new());
                };
                Some((start, end))
            }
        };
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let cache = self.analysis_cache(files)?;
        let module = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
            .and_then(|file_index| {
                cache
                    .analysis
                    .project
                    .modules
                    .iter()
                    .find(|module| module.file == file_index)
            });
        let mut data: Vec<u32> = Vec::new();
        let mut previous_line = 0u32;
        let mut previous_character = 0u32;
        for token in lex(&text).tokens {
            if let Some((range_start, range_end)) = byte_range {
                if token.span.start() < range_start || token.span.end() > range_end {
                    continue;
                }
            }
            let token_type = match token.kind {
                TokenKind::Whitespace | TokenKind::Eof | TokenKind::Error => continue,
                TokenKind::LineComment | TokenKind::BlockComment => SEMANTIC_COMMENT,
                TokenKind::Str => SEMANTIC_STRING,
                TokenKind::Int | TokenKind::Float => SEMANTIC_NUMBER,
                TokenKind::Ident => {
                    let name = token.text(&text);
                    match module.and_then(|module| module.lookup(name)) {
                        Some(Def::Fn(_)) => SEMANTIC_FUNCTION,
                        Some(Def::Struct(_)) => SEMANTIC_TYPE,
                        Some(Def::Sprite(_)) => SEMANTIC_CLASS,
                        _ => SEMANTIC_VARIABLE,
                    }
                }
                kind if kind.is_keyword() => SEMANTIC_KEYWORD,
                _ => continue,
            };
            let start = usize::try_from(token.span.start()).unwrap_or(text.len());
            let end = usize::try_from(token.span.end()).unwrap_or(text.len());
            let Some(token_text) = text.get(start..end) else {
                continue;
            };
            let length: u32 = token_text
                .chars()
                .map(|ch| u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX))
                .sum();
            let (line, character) = utf16_position(&text, token.span.start());
            let delta_line = line.saturating_sub(previous_line);
            let delta_start = if delta_line == 0 {
                character.saturating_sub(previous_character)
            } else {
                character
            };
            data.extend([delta_line, delta_start, length, token_type, 0]);
            previous_line = line;
            previous_character = character;
        }
        Some(data)
    }

    /// Builds a `textDocument/semanticTokens/range` result for an open document.
    fn semantic_tokens(
        &mut self,
        uri: &str,
        requested_range: Option<((u64, u64), (u64, u64))>,
    ) -> Value {
        let data = self
            .compute_semantic_tokens(uri, requested_range)
            .unwrap_or_default();
        json!({"data": data})
    }

    /// Builds the `textDocument/moniker` result for a zero-based UTF-16 position.
    ///
    /// The identifier at the position resolves through its file module to a struct,
    /// function or sprite declaration; the result is a one-element array carrying
    /// `scheme: "heddle"`, `identifier: "heddle/<declaring module path>/<kind>/<name>"`
    /// and `unique: "document"`. Unknown URIs, non-identifier positions, keywords,
    /// unresolved names and other definitions yield `[]`.
    fn moniker(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return json!([]);
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return json!([]);
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return json!([]);
        };
        let Some(name) = text.get(start..end) else {
            return json!([]);
        };
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return json!([]);
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return json!([]);
        };
        let Some(target) = module.lookup(name) else {
            return json!([]);
        };
        let (declaring_module, kind, item_name) = match target {
            Def::Struct(id) => {
                let Some(item) = cache.analysis.project.structs.get(id.0 as usize) else {
                    return json!([]);
                };
                (&item.module, "struct", item.name.as_str())
            }
            Def::Fn(id) => {
                let Some(item) = cache.analysis.project.fns.get(id.0 as usize) else {
                    return json!([]);
                };
                (&item.module, "function", item.name.as_str())
            }
            Def::Sprite(id) => {
                let Some(item) = cache.analysis.project.sprites.get(id.0 as usize) else {
                    return json!([]);
                };
                (&item.module, "sprite", item.name.as_str())
            }
            _ => return json!([]),
        };
        json!([{
            "scheme": "heddle",
            "identifier": format!("heddle/{}/{kind}/{item_name}", declaring_module.key()),
            "unique": "document",
        }])
    }

    /// Builds the `textDocument/linkedEditingRange` result for a zero-based UTF-16
    /// position.
    ///
    /// The identifier at the position resolves through its file module to a struct,
    /// function or sprite declaration; the result carries the zero-based UTF-16 range of
    /// every identifier token in the open document whose module lookup resolves to that
    /// same declaration, plus the identifier `wordPattern`. When the identifier resolves
    /// to a `let`/`var` local or parameter visible before it in the enclosing function or
    /// handler, the ranges cover every same-name identifier in that scope instead.
    /// Unknown URIs, non-identifier positions, keywords, unresolved names and other
    /// definitions return `null`.
    fn linked_editing_range(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return Value::Null;
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return Value::Null;
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return Value::Null;
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return Value::Null;
        };
        let Some(name) = text.get(start..end) else {
            return Value::Null;
        };
        if let Some(ranges) = local_identifier_ranges(&text, offset, name) {
            return json!({
                "ranges": ranges
                    .into_iter()
                    .map(|(start, end)| json!({
                        "start": position(&text, start),
                        "end": position(&text, end),
                    }))
                    .collect::<Vec<_>>(),
                "wordPattern": "[A-Za-z_][A-Za-z0-9_]*",
            });
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return Value::Null;
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return Value::Null;
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return Value::Null;
        };
        let Some(target) = module.lookup(name) else {
            return Value::Null;
        };
        if !matches!(target, Def::Struct(_) | Def::Fn(_) | Def::Sprite(_)) {
            return Value::Null;
        }
        let mut ranges = Vec::new();
        for token in lex(&text).tokens {
            if token.kind != TokenKind::Ident {
                continue;
            }
            let token_text = token.text(&text);
            if token_text != name || module.lookup(token_text) != Some(target) {
                continue;
            }
            ranges.push(json!({
                "start": position(&text, token.span.start()),
                "end": position(&text, token.span.end()),
            }));
        }
        json!({
            "ranges": ranges,
            "wordPattern": "[A-Za-z_][A-Za-z0-9_]*",
        })
    }

    /// Builds the `textDocument/selectionRange` result for the request positions.
    ///
    /// Lexing the open document matches `{`/`}` tokens into brace-block spans. For each
    /// zero-based UTF-16 position the innermost `SelectionRange` is the identifier token
    /// covering the position, otherwise the smallest brace block containing it, otherwise
    /// the whole-document range; `parent` climbs through every strictly larger enclosing
    /// brace block and ends at the whole-document range. An unknown URI yields `[]`.
    fn selection_ranges(&self, uri: &str, positions: &[(u64, u64)]) -> Value {
        let Some(text) = self.documents.get(uri) else {
            return json!([]);
        };
        let tokens = lex(text).tokens;
        let mut stack: Vec<u32> = Vec::new();
        let mut blocks: Vec<(u32, u32)> = Vec::new();
        for token in &tokens {
            match token.kind {
                TokenKind::LBrace => stack.push(token.span.start()),
                TokenKind::RBrace => {
                    if let Some(start) = stack.pop() {
                        blocks.push((start, token.span.end()));
                    }
                }
                _ => {}
            }
        }
        let document = (0u32, u32::try_from(text.len()).unwrap_or(u32::MAX));
        let mut result = Vec::with_capacity(positions.len());
        for &(line, character) in positions {
            let offset = usize::try_from(line)
                .ok()
                .zip(usize::try_from(character).ok())
                .and_then(|(line, character)| byte_offset(text, line, character))
                .unwrap_or(0);
            let mut chain: Vec<(u32, u32)> = Vec::new();
            if let Some(token) = tokens.iter().find(|token| {
                token.kind == TokenKind::Ident
                    && token.span.start() <= offset
                    && offset < token.span.end()
            }) {
                chain.push((token.span.start(), token.span.end()));
            }
            let mut containing: Vec<(u32, u32)> = blocks
                .iter()
                .copied()
                .filter(|(start, end)| *start <= offset && offset < *end)
                .collect();
            containing.sort_by_key(|(start, end)| end.saturating_sub(*start));
            for block in containing {
                if chain.last() != Some(&block) {
                    chain.push(block);
                }
            }
            if chain.last() != Some(&document) {
                chain.push(document);
            }
            let mut selection: Option<Value> = None;
            for (start, end) in chain.iter().rev() {
                let range = json!({
                    "start": position(text, *start),
                    "end": position(text, *end),
                });
                selection = Some(match selection {
                    Some(parent) => json!({"range": range, "parent": parent}),
                    None => json!({"range": range}),
                });
            }
            result.push(selection.unwrap_or(Value::Null));
        }
        Value::Array(result)
    }

    /// Builds the `textDocument/foldingRange` result for an open document.
    ///
    /// Lexing the document gives every `{` and `}` token; a stack matches them into one
    /// `FoldingRange` per block that spans more than one line. Runs of at least two
    /// consecutive line-leading `//` comments on adjacent lines add a `comment` range
    /// from the first to the last comment line. Ranges are sorted by `startLine`;
    /// one-line blocks, unclosed braces and isolated comments produce no range.
    fn folding_ranges(&self, uri: &str) -> Value {
        let Some(text) = self.documents.get(uri) else {
            return json!([]);
        };
        let tokens = lex(text).tokens;
        let mut stack: Vec<usize> = Vec::new();
        let mut ranges: Vec<(usize, usize, Option<&'static str>)> = Vec::new();
        for token in &tokens {
            match token.kind {
                TokenKind::LBrace => stack.push(line_number(text, token.span.start())),
                TokenKind::RBrace => {
                    if let Some(start) = stack.pop() {
                        let end = line_number(text, token.span.start());
                        if end > start {
                            ranges.push((start, end, None));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut run_start: Option<usize> = None;
        let mut run_end: Option<usize> = None;
        let flush = |run_start: &mut Option<usize>,
                     run_end: &mut Option<usize>,
                     ranges: &mut Vec<(usize, usize, Option<&'static str>)>| {
            if let (Some(start), Some(end)) = (*run_start, *run_end) {
                if end > start {
                    ranges.push((start, end, Some("comment")));
                }
            }
            *run_start = None;
            *run_end = None;
        };
        for token in &tokens {
            if token.kind != TokenKind::LineComment {
                continue;
            }
            let start = usize::try_from(token.span.start()).unwrap_or(text.len());
            let line = line_number(text, token.span.start());
            let line_start = if line == 0 {
                0
            } else {
                text.match_indices('\n')
                    .nth(line - 1)
                    .map_or(0, |(index, _)| index + 1)
            };
            let leading = text
                .get(line_start..start)
                .is_some_and(|prefix| prefix.trim().is_empty());
            if !leading {
                continue;
            }
            match (run_start, run_end) {
                (Some(_), Some(current_end)) if line == current_end + 1 => {
                    run_end = Some(line);
                }
                (Some(_), Some(_)) => {
                    flush(&mut run_start, &mut run_end, &mut ranges);
                    run_start = Some(line);
                    run_end = Some(line);
                }
                _ => {
                    run_start = Some(line);
                    run_end = Some(line);
                }
            }
        }
        flush(&mut run_start, &mut run_end, &mut ranges);
        ranges.sort_by_key(|(start, _, _)| *start);
        Value::Array(
            ranges
                .into_iter()
                .map(|(start, end, kind)| match kind {
                    Some(kind) => json!({"startLine": start, "endLine": end, "kind": kind}),
                    None => json!({"startLine": start, "endLine": end}),
                })
                .collect(),
        )
    }

    /// Builds the `textDocument/documentHighlight` result for a zero-based UTF-16 position.
    ///
    /// The identifier at the position resolves through its file module to a struct,
    /// function or sprite declaration; every identifier token in the open document whose
    /// module lookup resolves to the same declaration becomes a `DocumentHighlight` (text
    /// kind), including the declaration itself. A name that resolves to a local
    /// `let`/`var` or parameter highlights every same-name identifier in the enclosing
    /// function or handler. Non-identifier positions, unresolved names, builtins and
    /// unknown URIs return an empty array.
    fn document_highlights(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return json!([]);
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return json!([]);
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return json!([]);
        };
        let Some(name) = text.get(start..end) else {
            return json!([]);
        };
        if let Some(highlights) = local_highlights(&text, offset, name) {
            return highlights;
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return json!([]);
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return json!([]);
        };
        let Some(target) = module.lookup(name) else {
            return json!([]);
        };
        if !matches!(target, Def::Struct(_) | Def::Fn(_) | Def::Sprite(_)) {
            return json!([]);
        }
        let mut highlights = Vec::new();
        for token in lex(&text).tokens {
            if token.kind != TokenKind::Ident {
                continue;
            }
            let token_text = token.text(&text);
            if token_text != name || module.lookup(token_text) != Some(target) {
                continue;
            }
            highlights.push(json!({
                "range": {
                    "start": position(&text, token.span.start()),
                    "end": position(&text, token.span.end()),
                },
                "kind": 1,
            }));
        }
        Value::Array(highlights)
    }

    /// Builds the `textDocument/prepareRename` result for a zero-based UTF-16 position.
    ///
    /// The identifier at the position resolves through its file module to a struct,
    /// function or sprite declaration; that identifier becomes `range` plus `placeholder`.
    /// A visible `let`/`var` local or parameter at the position uses its declaration's
    /// identifier range and name instead. Unknown URIs, non-identifier positions,
    /// keywords, unresolved names and other definitions return `null`.
    fn prepare_rename(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return Value::Null;
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return Value::Null;
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return Value::Null;
        };
        let Some((start, end)) = identifier_span(&text, offset as usize) else {
            return Value::Null;
        };
        let Some(name) = text.get(start..end) else {
            return Value::Null;
        };
        if let Some((_, (local_start, local_end))) = local_declaration(&text, offset, name) {
            return json!({
                "range": {
                    "start": position(&text, local_start),
                    "end": position(&text, local_end),
                },
                "placeholder": name,
            });
        }
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return Value::Null;
        };
        let Some(file_index) = cache
            .files
            .iter()
            .position(|file| same_path(&file.path, &path))
        else {
            return Value::Null;
        };
        let Some(module) = cache
            .analysis
            .project
            .modules
            .iter()
            .find(|module| module.file == file_index)
        else {
            return Value::Null;
        };
        let Some(target) = module.lookup(name) else {
            return Value::Null;
        };
        if !matches!(target, Def::Struct(_) | Def::Fn(_) | Def::Sprite(_)) {
            return Value::Null;
        }
        let (start, end) = (
            u32::try_from(start).unwrap_or(u32::MAX),
            u32::try_from(end).unwrap_or(u32::MAX),
        );
        json!({
            "range": {
                "start": position(&text, start),
                "end": position(&text, end),
            },
            "placeholder": name,
        })
    }

    /// Builds the `textDocument/rename` result as a `WorkspaceEdit` replacing every
    /// resolved reference and the declaration with `new_name`, or `null` when the name
    /// is not an identifier or the cursor does not resolve to a supported declaration.
    fn rename(&mut self, uri: &str, line: u64, character: u64, new_name: &str) -> Value {
        if !is_valid_identifier(new_name) {
            return Value::Null;
        }
        let Some(locations) = self.reference_locations(uri, line, character, true) else {
            return Value::Null;
        };
        let mut changes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for (location_uri, start, end) in locations {
            changes.entry(location_uri).or_default().push(json!({
                "range": {"start": start, "end": end},
                "newText": new_name,
            }));
        }
        json!({ "changes": changes })
    }

    /// Builds the `textDocument/formatting` result: one whole-document edit when the
    /// canonical formatter changes the text, otherwise no edits.
    fn formatting(&mut self, uri: &str) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        if self.analysis_cache(files).is_none() {
            return json!([]);
        }
        let formatted_text = formatted(&text);
        if formatted_text == text {
            return json!([]);
        }
        let end = position(&text, u32::try_from(text.len()).unwrap_or(u32::MAX));
        json!([{
            "range": {
                "start": {"line": 0, "character": 0},
                "end": end,
            },
            "newText": formatted_text,
        }])
    }

    /// Builds the `textDocument/completion` result for a zero-based UTF-16 position.
    ///
    /// The identifier prefix ending at the position filters declared structs, functions
    /// and sprites from the workspace analysis, case-insensitively, followed by matching
    /// language builtins and keywords not already supplied by a workspace declaration or
    /// earlier item. After an `intrinsic::` namespace only matching math intrinsics are
    /// offered; after any other `::` namespace nothing is offered. A position inside a
    /// comment or string returns an empty array.
    fn completions(&mut self, uri: &str, line: u64, character: u64) -> Value {
        let Some(text) = self.documents.get(uri).cloned() else {
            return json!([]);
        };
        let (Ok(line), Ok(character)) = (usize::try_from(line), usize::try_from(character)) else {
            return json!([]);
        };
        let Some(offset) = byte_offset(&text, line, character) else {
            return json!([]);
        };
        if in_comment_or_string(&text, offset as usize) {
            return json!([]);
        }
        let prefix = identifier_prefix(&text, offset as usize);
        let path = uri_to_path(uri);
        let files = self.workspace_files(&path, &text);
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        if follows_intrinsic_namespace(&text, offset as usize, &prefix) {
            let items: Vec<Value> = INTRINSICS
                .iter()
                .filter(|name| name.to_lowercase().starts_with(&prefix))
                .map(|name| {
                    json!({
                        "label": name,
                        "kind": COMPLETION_KIND_FUNCTION,
                        "detail": "intrinsic",
                    })
                })
                .collect();
            return Value::Array(items);
        }
        if follows_unknown_namespace(&text, offset as usize, &prefix) {
            return json!([]);
        }
        let mut items = Vec::new();
        let mut declared = BTreeSet::new();
        for file_index in 0..cache.files.len() {
            for symbol in module_symbols(&cache.analysis, file_index) {
                if symbol.name.to_lowercase().starts_with(&prefix) {
                    declared.insert(symbol.name.to_lowercase());
                    items.push(json!({
                        "label": symbol.name,
                        "kind": completion_kind(symbol.kind),
                        "detail": symbol.signature,
                    }));
                }
            }
        }
        for (name, detail) in local_declarations(&text, offset) {
            let lower = name.to_lowercase();
            if lower.starts_with(&prefix) && !declared.contains(&lower) {
                declared.insert(lower);
                items.push(json!({
                    "label": name,
                    "kind": COMPLETION_KIND_VARIABLE,
                    "detail": detail,
                }));
            }
        }
        for builtin in BUILTINS {
            let name = builtin.to_lowercase();
            if name.starts_with(&prefix) && !declared.contains(&name) {
                declared.insert(name);
                items.push(json!({
                    "label": builtin,
                    "kind": COMPLETION_KIND_FUNCTION,
                    "detail": "builtin",
                }));
            }
        }
        for keyword in KEYWORDS {
            let name = keyword.to_lowercase();
            if name.starts_with(&prefix) && !declared.contains(&name) {
                declared.insert(name);
                items.push(json!({
                    "label": keyword,
                    "kind": COMPLETION_KIND_FUNCTION,
                    "detail": "keyword",
                }));
            }
        }
        Value::Array(items)
    }

    /// Builds the `workspace/symbol` result: every matching struct, function or sprite
    /// declared in the workspace (or in the open documents without a root).
    fn workspace_symbols(&mut self, query: &str) -> Value {
        let files = self.workspace_sources();
        if files.is_empty() {
            return json!([]);
        }
        let open_paths: Vec<(String, PathBuf)> = self
            .documents
            .keys()
            .map(|uri| (uri.clone(), uri_to_path(uri)))
            .collect();
        let Some(cache) = self.analysis_cache(files) else {
            return json!([]);
        };
        let needle = query.to_lowercase();
        let mut result = Vec::new();
        for (file_index, file) in cache.files.iter().enumerate() {
            let uri = open_paths
                .iter()
                .find(|(_, path)| same_path(path, &file.path))
                .map(|(uri, _)| uri.clone())
                .unwrap_or_else(|| path_to_uri(&file.path));
            for symbol in module_symbols(&cache.analysis, file_index) {
                if symbol.name.to_lowercase().contains(&needle) {
                    result.push(json!({
                        "name": symbol.name,
                        "kind": symbol.kind,
                        "location": {
                            "uri": uri,
                            "range": {
                                "start": position(&file.text, symbol.start),
                                "end": position(&file.text, symbol.end),
                            },
                        },
                    }));
                }
            }
        }
        Value::Array(result)
    }

    /// The open documents as `(uri, path)` pairs, in URI order.
    fn open_paths(&self) -> Vec<(String, PathBuf)> {
        self.documents
            .keys()
            .map(|uri| (uri.clone(), uri_to_path(uri)))
            .collect()
    }

    /// Loads every file the analysis should see: the workspace tree when a root is
    /// known, otherwise the open documents.
    fn workspace_sources(&self) -> Vec<SourceFile> {
        let overrides: BTreeMap<PathBuf, String> = self
            .documents
            .iter()
            .map(|(doc_uri, text)| (uri_to_path(doc_uri), text.clone()))
            .collect();
        if let Some(root) = &self.workspace_root {
            if let Ok(paths) = collect_sources(root) {
                let mut files = Vec::with_capacity(paths.len());
                for file_path in paths {
                    let file_text = overrides
                        .iter()
                        .find(|(key, _)| same_path(key, &file_path))
                        .map(|(_, text)| text.clone())
                        .or_else(|| std::fs::read_to_string(&file_path).ok());
                    if let Some(file_text) = file_text {
                        files.push(SourceFile {
                            path: file_path,
                            text: file_text,
                        });
                    }
                }
                if !files.is_empty() {
                    return files;
                }
            }
        }
        let mut files: Vec<SourceFile> = self
            .documents
            .iter()
            .map(|(doc_uri, text)| SourceFile {
                path: uri_to_path(doc_uri),
                text: text.clone(),
            })
            .collect();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        files
    }

    /// Loads the workspace files for analysis, overlaying open documents; the open
    /// document is appended when it is outside the workspace tree or there is no root.
    fn workspace_files(&self, path: &std::path::Path, text: &str) -> Vec<SourceFile> {
        let mut files = self.workspace_sources();
        if !files.iter().any(|file| same_path(&file.path, path)) {
            files.push(SourceFile {
                path: path.to_path_buf(),
                text: text.to_owned(),
            });
        }
        files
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

/// One top-level declaration in a source file.
struct FileSymbol<'a> {
    name: &'a str,
    kind: u32,
    start: u32,
    end: u32,
    signature: String,
}

/// Collects the structs, functions and sprites a module declares, in source order.
fn module_symbols<'a>(analysis: &'a Analysis, file_index: usize) -> Vec<FileSymbol<'a>> {
    let Some(module) = analysis
        .project
        .modules
        .iter()
        .find(|module| module.file == file_index)
    else {
        return Vec::new();
    };
    let mut symbols = Vec::new();
    for def in module.items.values() {
        match def {
            Def::Struct(id) => {
                if let Some(struct_def) = analysis.project.structs.get(id.0 as usize) {
                    symbols.push(FileSymbol {
                        name: &struct_def.name,
                        kind: SYMBOL_KIND_STRUCT,
                        start: struct_def.span.start(),
                        end: struct_def.span.end(),
                        signature: struct_signature(analysis, struct_def),
                    });
                }
            }
            Def::Fn(id) => {
                if let Some(fn_def) = analysis.project.fns.get(id.0 as usize) {
                    symbols.push(FileSymbol {
                        name: &fn_def.name,
                        kind: SYMBOL_KIND_FUNCTION,
                        start: fn_def.span.start(),
                        end: fn_def.span.end(),
                        signature: fn_signature(analysis, fn_def),
                    });
                }
            }
            _ => {}
        }
    }
    for sprite_id in &module.sprites {
        if let Some(sprite) = analysis.project.sprites.get(sprite_id.0 as usize) {
            symbols.push(FileSymbol {
                name: &sprite.name,
                kind: SYMBOL_KIND_CLASS,
                start: sprite.span.start(),
                end: sprite.span.end(),
                signature: sprite_signature(sprite),
            });
        }
    }
    symbols.sort_by_key(|symbol| symbol.start);
    symbols
}

/// Renders a struct declaration signature.
fn struct_signature(analysis: &Analysis, item: &StructDef) -> String {
    let mut signature = format!("struct {} {{", item.name);
    for field in &item.fields {
        signature.push_str(&format!(
            "\n    {}: {}",
            field.name,
            type_name(analysis, &field.ty)
        ));
    }
    signature.push_str("\n}");
    signature
}

/// Renders a function declaration signature.
fn fn_signature(analysis: &Analysis, item: &FnDef) -> String {
    let params: Vec<String> = item
        .params
        .iter()
        .map(|param| format!("{}: {}", param.name, type_name(analysis, &param.ty)))
        .collect();
    let mut signature = format!("fn {}({})", item.name, params.join(", "));
    if item.ret != Ty::Unit {
        signature.push_str(&format!(" -> {}", type_name(analysis, &item.ret)));
    }
    signature
}

/// Renders a sprite or stage declaration signature.
fn sprite_signature(item: &SpriteDef) -> String {
    if item.is_stage {
        "stage".to_owned()
    } else {
        format!("sprite {}", item.name)
    }
}

/// Renders the signature of a resolved declaration, if it has one.
fn definition_signature(analysis: &Analysis, definition: Def) -> Option<String> {
    match definition {
        Def::Struct(id) => analysis
            .project
            .structs
            .get(id.0 as usize)
            .map(|item| struct_signature(analysis, item)),
        Def::Fn(id) => analysis
            .project
            .fns
            .get(id.0 as usize)
            .map(|item| fn_signature(analysis, item)),
        Def::Sprite(id) => analysis
            .project
            .sprites
            .get(id.0 as usize)
            .map(sprite_signature),
        _ => None,
    }
}

/// Renders a type as Heddle source spells it.
fn type_name(analysis: &Analysis, ty: &Ty) -> String {
    match ty {
        Ty::Error => "error".to_owned(),
        Ty::Unknown => "_".to_owned(),
        Ty::Unit => "unit".to_owned(),
        Ty::Bool => "bool".to_owned(),
        Ty::I64 => "i64".to_owned(),
        Ty::F64 => "f64".to_owned(),
        Ty::Str => "str".to_owned(),
        Ty::List(inner) => format!("list<{}>", type_name(analysis, inner)),
        Ty::Struct(id) => analysis
            .project
            .structs
            .get(id.0 as usize)
            .map_or_else(|| "struct".to_owned(), |item| item.name.clone()),
        Ty::Enum(id) => analysis
            .project
            .enums
            .get(id.0 as usize)
            .map_or_else(|| "enum".to_owned(), |item| item.name.clone()),
        Ty::Sprite(id) => analysis
            .project
            .sprites
            .get(id.0 as usize)
            .map_or_else(|| "sprite".to_owned(), |item| item.name.clone()),
    }
}

/// Maps a document-symbol kind to a completion-item kind.
fn completion_kind(symbol_kind: u32) -> u32 {
    match symbol_kind {
        SYMBOL_KIND_STRUCT => COMPLETION_KIND_STRUCT,
        SYMBOL_KIND_FUNCTION => COMPLETION_KIND_FUNCTION,
        _ => COMPLETION_KIND_CLASS,
    }
}

/// The declaring module key and function name carried in a call hierarchy item's `data`.
fn hierarchy_target(item: &Value) -> Option<(String, String)> {
    Some((
        item.pointer("/data/module")?.as_str()?.to_owned(),
        item.pointer("/data/name")?.as_str()?.to_owned(),
    ))
}

/// Resolves a hierarchy item's module path key and name to a workspace function id.
fn hierarchy_fn_id(analysis: &Analysis, module_key: &str, name: &str) -> Option<FnId> {
    let module = analysis
        .project
        .modules
        .iter()
        .find(|module| module.path.key() == module_key)?;
    match module.lookup(name)? {
        Def::Fn(id) => Some(id),
        _ => None,
    }
}

/// Builds one `CallHierarchyItem` for a workspace function.
///
/// `range` spans the whole declaration, `selectionRange` covers the function name and
/// `data` carries the declaring module path key plus the name so later hierarchy
/// requests can resolve the item.
fn call_hierarchy_item(
    analysis: &Analysis,
    files: &[SourceFile],
    roots: &[SyntaxNode],
    open_paths: &[(String, PathBuf)],
    id: FnId,
) -> Option<Value> {
    let item = analysis.project.fns.get(id.0 as usize)?;
    let declaring_index = analysis
        .project
        .modules
        .iter()
        .find(|module| module.path == item.module)
        .map(|module| module.file)?;
    let file = files.get(declaring_index)?;
    let root = roots.get(declaring_index)?;
    let uri = open_paths
        .iter()
        .find(|(_, path)| same_path(path, &file.path))
        .map(|(uri, _)| uri.clone())
        .unwrap_or_else(|| path_to_uri(&file.path));
    let name_start = item.span.start();
    let name_end = item.span.end();
    let (range_start, range_end) = fn_def_node(root, name_start, name_end)
        .and_then(|node| trimmed_token_range(&node))
        .unwrap_or((name_start, name_end));
    Some(json!({
        "name": item.name,
        "kind": SYMBOL_KIND_FUNCTION,
        "uri": uri,
        "range": {
            "start": position(&file.text, range_start),
            "end": position(&file.text, range_end),
        },
        "selectionRange": {
            "start": position(&file.text, name_start),
            "end": position(&file.text, name_end),
        },
        "data": {
            "module": item.module.key(),
            "name": item.name,
        },
    }))
}

/// Finds the `FnDef` node in `root` whose name token spans `start..end`.
fn fn_def_node(root: &SyntaxNode, start: u32, end: u32) -> Option<SyntaxNode> {
    root.descendants().find(|node| {
        node.kind() == SyntaxKind::FnDef
            && fn_name_span(node).is_some_and(|span| span == (start, end))
    })
}

/// The byte range of a `FnDef` node's name token.
fn fn_name_span(node: &SyntaxNode) -> Option<(u32, u32)> {
    let token = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)?;
    let range = token.text_range();
    Some((range.start().into(), range.end().into()))
}

/// Resolves a `FnDef` syntax node to the workspace function it declares.
fn fn_def_id(analysis: &Analysis, module: &ModulePath, node: &SyntaxNode) -> Option<FnId> {
    let (start, end) = fn_name_span(node)?;
    let index = analysis.project.fns.iter().position(|item| {
        item.module == *module && item.span.start() == start && item.span.end() == end
    })?;
    u32::try_from(index).ok().map(FnId)
}

/// The byte range of the callee identifier naming a call.
fn call_site_range(call: &SyntaxNode) -> Option<(u32, u32)> {
    let callee = call.children().next()?;
    if callee.kind() != SyntaxKind::PathExpr {
        return None;
    }
    let token = callee
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::Ident)
        .last()?;
    let range = token.text_range();
    Some((range.start().into(), range.end().into()))
}

/// The byte range from a syntax node's first to last non-trivia token.
fn trimmed_token_range(node: &SyntaxNode) -> Option<(u32, u32)> {
    let mut range: Option<(u32, u32)> = None;
    for token in node
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| {
            !matches!(
                token.kind(),
                SyntaxKind::Whitespace | SyntaxKind::LineComment | SyntaxKind::BlockComment
            )
        })
    {
        let token_range = token.text_range();
        let start: u32 = token_range.start().into();
        let end: u32 = token_range.end().into();
        range = Some(match range {
            None => (start, end),
            Some((first, _)) => (first, end),
        });
    }
    range
}

/// The identifier naming a call's callee: the last `Ident` token of a leading
/// `PathExpr`, or `None` for any other callee shape.
fn callee_name(call: &SyntaxNode) -> Option<String> {
    let callee = call.children().next()?;
    if callee.kind() != SyntaxKind::PathExpr {
        return None;
    }
    callee
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::Ident)
        .last()
        .map(|token| token.text().to_owned())
}

/// The byte start of a syntax node's first non-trivia token.
fn first_token_start(node: &SyntaxNode) -> Option<u32> {
    node.descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| {
            !matches!(
                token.kind(),
                SyntaxKind::Whitespace | SyntaxKind::LineComment | SyntaxKind::BlockComment
            )
        })
        .map(|token| token.text_range().start().into())
}

/// Finds the call whose argument list contains `offset`: the identifier before the
/// enclosing unmatched `(` and the number of top-level commas between `(` and the cursor.
/// Returns `None` for positions outside any call, for `fn name(...)` declarations and for
/// positions inside a bracket index expression.
fn call_context(text: &str, offset: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut cursor = offset.min(bytes.len());
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut commas = 0usize;
    let mut open = None;
    while cursor > 0 {
        cursor -= 1;
        match bytes[cursor] {
            b')' => paren_depth += 1,
            b'(' => {
                if paren_depth > 0 {
                    paren_depth -= 1;
                } else if bracket_depth == 0 {
                    open = Some(cursor);
                    break;
                }
            }
            b']' => bracket_depth += 1,
            b'[' => {
                if bracket_depth > 0 {
                    bracket_depth -= 1;
                } else if paren_depth == 0 {
                    return None;
                }
            }
            b',' if paren_depth == 0 && bracket_depth == 0 => commas += 1,
            _ => {}
        }
    }
    let open = open?;
    let mut end = open;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    if start == end {
        return None;
    }
    let name = text.get(start..end)?.to_owned();
    let mut before = start;
    while before > 0 && bytes[before - 1].is_ascii_whitespace() {
        before -= 1;
    }
    let mut word_start = before;
    while word_start > 0
        && (bytes[word_start - 1].is_ascii_alphanumeric() || bytes[word_start - 1] == b'_')
    {
        word_start -= 1;
    }
    if text.get(word_start..before) == Some("fn") {
        return None;
    }
    Some((name, commas))
}

/// Builds one hover response around an identifier range.
fn hover_response(text: &str, start: usize, end: usize, signature: &str) -> Value {
    let (start, end) = (
        u32::try_from(start).unwrap_or(u32::MAX),
        u32::try_from(end).unwrap_or(u32::MAX),
    );
    json!({
        "contents": {
            "kind": "markdown",
            "value": format!("```heddle\n{signature}\n```"),
        },
        "range": {
            "start": position(text, start),
            "end": position(text, end),
        },
    })
}

/// The enclosing function or handler syntax node containing `offset`.
fn enclosing_scope(text: &str, offset: u32) -> Option<SyntaxNode> {
    parse(text)
        .syntax()
        .descendants()
        .filter(|node| {
            matches!(node.kind(), SyntaxKind::FnDef | SyntaxKind::HandlerDef)
                && u32::from(node.text_range().start()) <= offset
                && offset <= u32::from(node.text_range().end())
        })
        .max_by_key(|node| node.text_range().start())
}

/// The declared name and type detail of a `Param`, `LetStmt`, `VarDecl` or `ForExpr`
/// node.
fn declaration_name_type(node: &SyntaxNode) -> Option<(String, String)> {
    let name = node
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)
        .map(|token| token.text().to_owned())?;
    let detail = if node.kind() == SyntaxKind::ForExpr {
        for_binding_detail(node)
    } else {
        node.children()
            .find(|child| child.kind() == SyntaxKind::TypeRef)
            .map(|child| child.text().to_string().trim().to_owned())
            .unwrap_or_else(|| initialiser_type(node))
    };
    Some((name, detail))
}

/// The type detail of a `for` loop binding: `f64` for a range iterable, `unknown`
/// otherwise.
fn for_binding_detail(node: &SyntaxNode) -> String {
    let iterable = node
        .children()
        .find(|child| child.kind() != SyntaxKind::Block);
    let is_range = iterable.is_some_and(|iterable| {
        iterable
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .any(|token| token.kind() == SyntaxKind::DotDot)
    });
    if is_range {
        "f64".into()
    } else {
        "unknown".into()
    }
}

/// Every same-name identifier range inside the enclosing function or handler when
/// `name` resolves to a local declaration or parameter before `offset`.
fn local_identifier_ranges(text: &str, offset: u32, name: &str) -> Option<Vec<(u32, u32)>> {
    local_hover_signature(text, offset, name)?;
    let enclosing = enclosing_scope(text, offset)?;
    let ranges = enclosing
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::Ident && token.text() == name)
        .map(|token| {
            let range = token.text_range();
            (u32::from(range.start()), u32::from(range.end()))
        })
        .collect();
    Some(ranges)
}

/// Every identifier token named `name` inside the enclosing function or handler when
/// `name` resolves to a local declaration or parameter before `offset`.
fn local_highlights(text: &str, offset: u32, name: &str) -> Option<Value> {
    let ranges = local_identifier_ranges(text, offset, name)?;
    let highlights: Vec<Value> = ranges
        .into_iter()
        .map(|(start, end)| {
            json!({
                "range": {
                    "start": position(text, start),
                    "end": position(text, end),
                },
                "kind": 1,
            })
        })
        .collect();
    Some(Value::Array(highlights))
}

/// The local declaration or parameter signature `hover` shows when `name` resolves
/// locally before `offset` in the enclosing function or handler.
fn local_hover_signature(text: &str, offset: u32, name: &str) -> Option<String> {
    local_declaration(text, offset, name).map(|(signature, _)| signature)
}

/// The `TypeRef` annotation text of the visible local declaration or parameter named
/// `name` before `offset` in the enclosing function or handler.
fn local_type_annotation(text: &str, offset: u32, name: &str) -> Option<String> {
    let enclosing = enclosing_scope(text, offset)?;
    let mut found: Option<(u32, String)> = None;
    for node in enclosing.descendants() {
        if u32::from(node.text_range().start()) > offset {
            continue;
        }
        if !matches!(
            node.kind(),
            SyntaxKind::Param | SyntaxKind::LetStmt | SyntaxKind::VarDecl
        ) {
            continue;
        }
        let Some((declared, _)) = declaration_name_type(&node) else {
            continue;
        };
        if declared != name {
            continue;
        }
        let Some(type_ref) = node
            .children()
            .find(|child| child.kind() == SyntaxKind::TypeRef)
        else {
            continue;
        };
        let start = u32::from(node.text_range().start());
        if found
            .as_ref()
            .is_none_or(|(previous, _)| start >= *previous)
        {
            found = Some((start, type_ref.text().to_string().trim().to_owned()));
        }
    }
    found.map(|(_, annotation)| annotation)
}

/// The signature and identifier range of the visible local declaration or parameter
/// named `name` before `offset` in the enclosing function or handler.
fn local_declaration(text: &str, offset: u32, name: &str) -> Option<(String, (u32, u32))> {
    let enclosing = enclosing_scope(text, offset)?;
    let mut found: Option<(u32, String, (u32, u32))> = None;
    for node in enclosing.descendants() {
        if u32::from(node.text_range().start()) > offset {
            continue;
        }
        if !matches!(
            node.kind(),
            SyntaxKind::Param | SyntaxKind::LetStmt | SyntaxKind::VarDecl | SyntaxKind::ForExpr
        ) {
            continue;
        }
        let Some((declared, detail)) = declaration_name_type(&node) else {
            continue;
        };
        if declared != name {
            continue;
        }
        let signature = match node.kind() {
            SyntaxKind::Param => format!("{declared}: {detail}"),
            SyntaxKind::LetStmt | SyntaxKind::ForExpr => format!("let {declared}: {detail}"),
            _ => format!("var {declared}: {detail}"),
        };
        let Some(range) = node
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| token.kind() == SyntaxKind::Ident)
            .map(|token| {
                let range = token.text_range();
                (u32::from(range.start()), u32::from(range.end()))
            })
        else {
            continue;
        };
        let start = u32::from(node.text_range().start());
        if found
            .as_ref()
            .is_none_or(|(previous, _, _)| start >= *previous)
        {
            found = Some((start, signature, range));
        }
    }
    found.map(|(_, signature, range)| (signature, range))
}

/// Local parameter and `let`/`var` declarations visible before `offset` in the
/// enclosing function or handler, in source order as `(name, type)`.
fn local_declarations(text: &str, offset: u32) -> Vec<(String, String)> {
    let Some(enclosing) = enclosing_scope(text, offset) else {
        return Vec::new();
    };
    let mut locals: Vec<(u32, String, String)> = Vec::new();
    for node in enclosing.descendants() {
        if u32::from(node.text_range().start()) > offset {
            continue;
        }
        if !matches!(
            node.kind(),
            SyntaxKind::Param | SyntaxKind::LetStmt | SyntaxKind::VarDecl | SyntaxKind::ForExpr
        ) {
            continue;
        }
        let Some((name, detail)) = declaration_name_type(&node) else {
            continue;
        };
        locals.push((u32::from(node.text_range().start()), name, detail));
    }
    locals.sort_by_key(|(start, _, _)| *start);
    locals
        .into_iter()
        .map(|(_, name, detail)| (name, detail))
        .collect()
}

/// The declared type from an initialiser, falling back to `unknown`.
fn initialiser_type(node: &SyntaxNode) -> String {
    let mut after_eq = false;
    for token in node
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
    {
        if token.kind() == SyntaxKind::Eq {
            after_eq = true;
        } else if after_eq && token.kind() != SyntaxKind::Whitespace {
            return match token.kind() {
                SyntaxKind::Int | SyntaxKind::Float => "f64".into(),
                SyntaxKind::Str => "str".into(),
                SyntaxKind::True | SyntaxKind::False => "bool".into(),
                _ => "unknown".into(),
            };
        }
    }
    "unknown".into()
}

/// True when the byte `offset` lies inside a comment or string token.
fn in_comment_or_string(text: &str, offset: usize) -> bool {
    let offset = u32::try_from(offset).unwrap_or(u32::MAX);
    lex(text).tokens.iter().any(|token| {
        matches!(
            token.kind,
            TokenKind::LineComment | TokenKind::BlockComment | TokenKind::Str
        ) && token.span.start() <= offset
            && offset <= token.span.end()
    })
}

/// True when the identifier prefix ending at `offset` is preceded by `intrinsic::`.
fn follows_intrinsic_namespace(text: &str, offset: usize, prefix: &str) -> bool {
    text_before_prefix(text, offset, prefix).ends_with("intrinsic::")
}

/// True when the identifier prefix ending at `offset` is preceded by a `::` that is not
/// the `intrinsic::` namespace.
fn follows_unknown_namespace(text: &str, offset: usize, prefix: &str) -> bool {
    let before = text_before_prefix(text, offset, prefix);
    before.ends_with("::") && !before.ends_with("intrinsic::")
}

/// The source before the identifier prefix ending at `offset`.
fn text_before_prefix<'a>(text: &'a str, offset: usize, prefix: &str) -> &'a str {
    let offset = offset.min(text.len());
    let start = offset.saturating_sub(prefix.len());
    &text[..start]
}

/// The `[A-Za-z0-9_]` characters ending at `offset`, lowercased for filtering.
fn identifier_prefix(text: &str, offset: usize) -> String {
    let offset = offset.min(text.len());
    let before = &text[..offset];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_ascii_alphanumeric() || *ch == '_')
        .last()
        .map_or(offset, |(index, _)| index);
    before[start..].to_ascii_lowercase()
}

/// The byte range of the `[A-Za-z0-9_]` identifier containing `offset`, or ending
/// just before it.
fn identifier_span(text: &str, offset: usize) -> Option<(usize, usize)> {
    fn is_ident(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || byte == b'_'
    }
    let bytes = text.as_bytes();
    let offset = offset.min(bytes.len());
    let mut start = offset;
    while start > 0 && is_ident(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && is_ident(bytes[end]) {
        end += 1;
    }
    (start != end).then_some((start, end))
}

/// Converts a zero-based UTF-16 LSP position to a byte offset in `text`.
fn byte_offset(text: &str, line: usize, character: usize) -> Option<u32> {
    let mut line_start = 0usize;
    for (index, content) in text.split_inclusive('\n').enumerate() {
        if index == line {
            let mut units = 0usize;
            let mut offset = 0usize;
            for ch in content.chars() {
                if units >= character || ch == '\n' || ch == '\r' {
                    break;
                }
                let next = units + ch.len_utf16();
                if next > character {
                    break;
                }
                units = next;
                offset += ch.len_utf8();
            }
            return u32::try_from(line_start + offset).ok();
        }
        line_start += content.len();
    }
    None
}

/// Builds one LSP `DocumentSymbol`.
fn document_symbol(text: &str, name: &str, kind: u32, start: u32, end: u32) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "range": {
            "start": position(text, start),
            "end": position(text, end),
        },
        "selectionRange": {
            "start": position(text, start),
            "end": position(text, end),
        },
    })
}

/// The zero-based line containing `offset`.
fn line_number(text: &str, offset: u32) -> usize {
    let mut offset = usize::try_from(offset)
        .unwrap_or(text.len())
        .min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    text[..offset].bytes().filter(|byte| *byte == b'\n').count()
}

/// Returns the zero-based line and UTF-16 `character` of a byte offset.
fn utf16_position(text: &str, offset: u32) -> (u32, u32) {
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
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(character).unwrap_or(u32::MAX),
    )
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
    use super::{Server, position, serve_counting, uri_to_path};
    use crate::transport::{FrameReader, write_message};
    use heddle_hir::BUILTINS;
    use heddle_syntax::KEYWORDS;
    use serde_json::{Value, json};
    use std::io::{BufReader, Cursor};

    fn run_until_exit(messages: &[Value]) -> (i32, Vec<Value>) {
        let (code, responses, _, _) = run_until_exit_counting(messages);
        (code, responses)
    }

    fn run_until_exit_counting(messages: &[Value]) -> (i32, Vec<Value>, usize, usize) {
        let mut input = Vec::new();
        for message in messages {
            write_message(&mut input, message).expect("write");
        }
        let mut output = Vec::new();
        let (code, builds, parses) =
            serve_counting(BufReader::new(Cursor::new(input)), &mut output).expect("serve");
        let mut stream = Cursor::new(output);
        let mut reader = FrameReader::new(BufReader::new(&mut stream));
        let mut responses = Vec::new();
        while let Some(body) = reader.read_message().expect("read") {
            responses.push(serde_json::from_str::<Value>(&body).expect("json"));
        }
        (code, responses, builds, parses)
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
        assert_eq!(
            responses[0]["result"]["capabilities"]["documentSymbolProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["workspaceSymbolProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["hoverProvider"],
            true
        );
        assert!(responses[0]["result"]["capabilities"]["completionProvider"].is_object());
        assert!(responses[0]["result"]["capabilities"]["signatureHelpProvider"].is_object());
        assert_eq!(
            responses[0]["result"]["capabilities"]["inlayHintProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["callHierarchyProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["diagnosticProvider"],
            json!({"interFileDependencies": true, "workspaceDiagnostics": true})
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["documentHighlightProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["linkedEditingRangeProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["monikerProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["foldingRangeProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["documentLinkProvider"]["resolveProvider"],
            false
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["selectionRangeProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["documentFormattingProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["definitionProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["referencesProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["renameProvider"]["prepareProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["semanticTokensProvider"]["legend"]["tokenTypes"],
            json!([
                "comment", "keyword", "string", "number", "function", "type", "class", "variable"
            ])
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["semanticTokensProvider"]["legend"]["tokenModifiers"],
            json!([])
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["semanticTokensProvider"]["full"],
            json!({"delta": true})
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["semanticTokensProvider"]["range"],
            true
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
    fn watched_file_change_invalidates_cache_and_republishes_open_document_diagnostics() {
        let dir = std::env::temp_dir().join(format!("heddle-lsp-watched-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let a_text = "module a\nuse b.{f}\nfn g() -> f64 {\n    f()\n}\n";
        std::fs::write(dir.join("a.hd"), a_text).expect("write");
        std::fs::write(dir.join("b.hd"), "module b\nfn f() -> f64 {\n    1\n}\n").expect("write");
        let root_uri = path_to_uri(&dir);
        let a_uri = path_to_uri(&dir.join("a.hd"));
        let b_uri = path_to_uri(&dir.join("b.hd"));

        let mut output = Vec::new();
        let mut server = Server::new(BufReader::new(Cursor::new(Vec::<u8>::new())), &mut output);
        let handled = server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"rootUri": root_uri}
            }))
            .expect("initialize");
        assert_eq!(handled, None);
        let handled = server
            .handle(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }))
            .expect("didOpen");
        assert_eq!(handled, None);
        std::fs::write(
            dir.join("b.hd"),
            "module b\nfn other() -> f64 {\n    1\n}\n",
        )
        .expect("rewrite");
        let handled = server
            .handle(&json!({
                "jsonrpc": "2.0",
                "method": "workspace/didChangeWatchedFiles",
                "params": {"changes": [{"uri": b_uri, "type": 2}]}
            }))
            .expect("didChangeWatchedFiles");
        assert_eq!(handled, None);
        let handled = server
            .handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}))
            .expect("shutdown");
        assert_eq!(handled, None);
        let exit = server
            .handle(&json!({"jsonrpc": "2.0", "method": "exit"}))
            .expect("exit");
        assert_eq!(exit, Some(0));
        assert_eq!(
            server.analysis_builds, 2,
            "one analysis on open, one after the watched file changed"
        );
        drop(server);

        let mut stream = Cursor::new(output);
        let mut reader = FrameReader::new(BufReader::new(&mut stream));
        let mut responses = Vec::new();
        while let Some(body) = reader.read_message().expect("read") {
            responses.push(serde_json::from_str::<Value>(&body).expect("json"));
        }
        std::fs::remove_dir_all(&dir).expect("cleanup");
        let published: Vec<&Value> = responses
            .iter()
            .filter(|message| {
                message["method"] == "textDocument/publishDiagnostics"
                    && message["params"]["uri"] == a_uri
            })
            .collect();
        assert_eq!(
            published.len(),
            2,
            "expected a clean publish then an error: {published:?}"
        );
        assert!(
            published[0]["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics")
                .is_empty(),
            "{:?}",
            published[0]
        );
        let diagnostics = published[1]["params"]["diagnostics"]
            .as_array()
            .expect("diagnostics");
        assert!(
            diagnostics.iter().any(|diagnostic| diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("cannot find `f` in module `b`"))),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn document_links_resolve_use_module_paths_to_workspace_files() {
        let dir = std::env::temp_dir().join(format!("heddle-lsp-links-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("p")).expect("temp dir");
        let a_text = "module a\nuse b.{f}\nuse p/c.{g}\nuse ghost.{h}\nfn run() -> f64 {\n    f() + g()\n}\n";
        std::fs::write(dir.join("a.hd"), a_text).expect("write");
        std::fs::write(dir.join("b.hd"), "module b\nfn f() -> f64 {\n    1\n}\n").expect("write");
        std::fs::write(
            dir.join("p").join("c.hd"),
            "module p/c\nfn g() -> f64 {\n    2\n}\n",
        )
        .expect("write");
        let root_uri = path_to_uri(&dir);
        let a_uri = path_to_uri(&dir.join("a.hd"));
        let b_uri = path_to_uri(&dir.join("b.hd"));
        let c_uri = path_to_uri(&dir.join("p").join("c.hd"));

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
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentLink",
                "params": {"textDocument": {"uri": a_uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/documentLink",
                "params": {"textDocument": {"uri": "file:///tmp/missing-links.hd"}}
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let response = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("documentLink response");
        let links = response["result"].as_array().expect("links");
        assert_eq!(links.len(), 2, "{links:?}");
        assert_eq!(
            links[0]["range"]["start"],
            json!({"line": 1, "character": 4})
        );
        assert_eq!(links[0]["range"]["end"], json!({"line": 1, "character": 5}));
        assert_eq!(links[0]["target"], b_uri);
        assert_eq!(
            links[1]["range"]["start"],
            json!({"line": 2, "character": 4})
        );
        assert_eq!(links[1]["range"]["end"], json!({"line": 2, "character": 7}));
        assert_eq!(links[1]["target"], c_uri);
        let unknown = responses
            .iter()
            .find(|message| message["id"] == 3)
            .expect("unknown documentLink response");
        assert_eq!(unknown["result"], json!([]));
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
    fn document_symbols_lists_structs_functions_and_sprites() {
        let uri = "file:///tmp/symbols.hd";
        let text = "module demo\n\
                    struct Point {\n    x: f64\n    y: f64\n}\n\n\
                    fn add(a: f64, b: f64) -> f64 {\n    a + b\n}\n\n\
                    sprite Cat {\n    costume \"costume1\"\n    when flag {\n        say(\"hi\")\n    }\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("documentSymbol response");
        let symbols = response["result"].as_array().expect("symbol array");
        assert_eq!(symbols.len(), 3, "{symbols:?}");
        assert_eq!(symbols[0]["name"], "Point");
        assert_eq!(symbols[0]["kind"], 23);
        assert_eq!(
            symbols[0]["range"]["start"],
            json!({"line": 1, "character": 7})
        );
        assert_eq!(
            symbols[0]["range"]["end"],
            json!({"line": 1, "character": 12})
        );
        assert_eq!(symbols[1]["name"], "add");
        assert_eq!(symbols[1]["kind"], 12);
        assert_eq!(
            symbols[1]["range"]["start"],
            json!({"line": 6, "character": 3})
        );
        assert_eq!(
            symbols[1]["range"]["end"],
            json!({"line": 6, "character": 6})
        );
        assert_eq!(symbols[2]["name"], "Cat");
        assert_eq!(symbols[2]["kind"], 5);
        assert_eq!(
            symbols[2]["range"]["start"],
            json!({"line": 10, "character": 7})
        );
        assert_eq!(
            symbols[2]["range"]["end"],
            json!({"line": 10, "character": 10})
        );
    }

    #[test]
    fn document_symbols_use_workspace_analysis_and_unsaved_overlay() {
        let dir = std::env::temp_dir().join(format!("heddle-lsp-symbols-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("a.hd"), "module demo\nstruct A {\n    x: f64\n}\n")
            .expect("write");
        let root_uri = path_to_uri(&dir);
        let uri = path_to_uri(&dir.join("a.hd"));
        let text = "module demo\nstruct A {\n    x: f64\n}\nfn f() {}\n";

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
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let response = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("documentSymbol response");
        let symbols = response["result"].as_array().expect("symbol array");
        let names: Vec<&str> = symbols
            .iter()
            .filter_map(|symbol| symbol["name"].as_str())
            .collect();
        assert_eq!(names, vec!["A", "f"]);
    }

    #[test]
    fn workspace_symbols_filter_workspace_declarations() {
        let dir = std::env::temp_dir().join(format!(
            "heddle-lsp-workspace-symbols-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("a.hd"),
            "module alpha\nstruct Vec2 {\n    x: f64\n}\n\nfn helper() {}\n",
        )
        .expect("write");
        std::fs::write(
            dir.join("b.hd"),
            "module beta\nsprite Cat {\n    costume \"costume1\"\n    when flag {\n        say(\"hi\")\n    }\n}\n",
        )
        .expect("write");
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
                "id": 2,
                "method": "workspace/symbol",
                "params": {"query": "HE"}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "workspace/symbol",
                "params": {"query": "c"}
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "workspace/symbol", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };

        let helper = by_id(2);
        let symbols = helper["result"].as_array().expect("symbol array");
        assert_eq!(symbols.len(), 1, "{symbols:?}");
        assert_eq!(symbols[0]["name"], "helper");
        assert_eq!(symbols[0]["kind"], 12);
        assert_eq!(symbols[0]["location"]["uri"], a_uri);
        assert_eq!(
            symbols[0]["location"]["range"]["start"],
            json!({"line": 5, "character": 3})
        );
        assert_eq!(
            symbols[0]["location"]["range"]["end"],
            json!({"line": 5, "character": 9})
        );

        let matched = by_id(3);
        let symbols = matched["result"].as_array().expect("symbol array");
        let names: Vec<&str> = symbols
            .iter()
            .filter_map(|symbol| symbol["name"].as_str())
            .collect();
        assert_eq!(names, vec!["Vec2", "Cat"]);
        assert_eq!(symbols[0]["kind"], 23);
        assert_eq!(symbols[0]["location"]["uri"], a_uri);
        assert_eq!(symbols[1]["kind"], 5);
        assert_eq!(symbols[1]["location"]["uri"], b_uri);

        let all = by_id(4);
        let symbols = all["result"].as_array().expect("symbol array");
        let names: Vec<&str> = symbols
            .iter()
            .filter_map(|symbol| symbol["name"].as_str())
            .collect();
        assert_eq!(names, vec!["Vec2", "helper", "Cat"]);
    }

    #[test]
    fn workspace_symbols_without_root_scans_open_documents() {
        let alpha = "file:///tmp/ws-alpha.hd";
        let beta = "file:///tmp/ws-beta.hd";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": alpha, "text": "module alpha\nfn alpha_fn() {}\n"}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": beta, "text": "module beta\nfn beta_fn() {}\n"}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "workspace/symbol",
                "params": {"query": "fn"}
            }),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("workspace/symbol response");
        let symbols = response["result"].as_array().expect("symbol array");
        let names: Vec<&str> = symbols
            .iter()
            .filter_map(|symbol| symbol["name"].as_str())
            .collect();
        assert_eq!(names, vec!["alpha_fn", "beta_fn"]);
    }

    #[test]
    fn hover_shows_declaration_signatures() {
        let uri = "file:///tmp/hover.hd";
        let text = "module demo\n\
                    struct Vec2 {\n    x: f64\n    y: f64\n}\n\n\
                    fn add(a: f64, b: f64) -> f64 {\n    a + b\n}\n\n\
                    sprite Cat {\n    costume \"costume1\"\n    when flag {\n        say(\"hi\")\n    }\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 1, "character": 8}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 6, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 10, "character": 8}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": "file:///tmp/not-open.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };

        let structure = by_id(2);
        assert_eq!(structure["result"]["contents"]["kind"], "markdown");
        assert_eq!(
            structure["result"]["contents"]["value"],
            "```heddle\nstruct Vec2 {\n    x: f64\n    y: f64\n}\n```"
        );
        assert_eq!(
            structure["result"]["range"]["start"],
            json!({"line": 1, "character": 7})
        );

        let function = by_id(3);
        assert_eq!(
            function["result"]["contents"]["value"],
            "```heddle\nfn add(a: f64, b: f64) -> f64\n```"
        );

        let sprite = by_id(4);
        assert_eq!(
            sprite["result"]["contents"]["value"],
            "```heddle\nsprite Cat\n```"
        );

        assert!(by_id(5)["result"].is_null());
        assert!(by_id(6)["result"].is_null());
    }

    #[test]
    fn completions_filter_by_identifier_prefix() {
        let uri = "file:///tmp/completion.hd";
        let text = "module demo\n\
                    struct Vec2 {\n    x: f64\n}\n\
                    fn add(a: f64, b: f64) -> f64 {\n    a + b\n}\n\
                    sprite Cat {\n    costume \"costume1\"\n    when flag {\n        say(\"hi\")\n    }\n}\n";
        let completion = |id: i64, uri: &str, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            completion(2, uri, 1, 8),
            completion(3, uri, 4, 5),
            completion(4, uri, 7, 8),
            completion(5, uri, 0, 0),
            completion(6, uri, 0, 6),
            completion(7, uri, 1, 12),
            completion(8, "file:///tmp/not-open.hd", 0, 0),
            json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        let structure = by_id(2);
        assert_eq!(labels(&structure), vec!["Vec2", "var"]);
        assert_eq!(structure["result"][0]["kind"], 22);
        assert_eq!(structure["result"][1]["detail"], "keyword");
        assert_eq!(
            structure["result"][0]["detail"],
            "struct Vec2 {\n    x: f64\n}"
        );

        let function = by_id(3);
        assert_eq!(labels(&function), vec!["add", "add_to"]);
        assert_eq!(function["result"][0]["kind"], 3);
        assert_eq!(
            function["result"][0]["detail"],
            "fn add(a: f64, b: f64) -> f64"
        );
        assert_eq!(function["result"][1]["detail"], "builtin");

        let sprite = by_id(4);
        let mut sprite_labels: Vec<String> = vec!["Cat".into()];
        sprite_labels.extend(
            BUILTINS
                .iter()
                .filter(|name| name.starts_with('c'))
                .map(|name| (*name).to_owned()),
        );
        sprite_labels.extend(
            KEYWORDS
                .iter()
                .filter(|name| name.starts_with('c') && !BUILTINS.contains(name))
                .map(|name| (*name).to_owned()),
        );
        assert_eq!(labels(&sprite), sprite_labels);
        assert_eq!(sprite["result"][0]["kind"], 7);
        assert_eq!(sprite["result"][0]["detail"], "sprite Cat");

        let all_labels = || {
            let mut expected: Vec<String> = vec!["Vec2".into(), "add".into(), "Cat".into()];
            expected.extend(BUILTINS.iter().map(|name| (*name).to_owned()));
            expected.extend(
                KEYWORDS
                    .iter()
                    .filter(|name| !BUILTINS.contains(name))
                    .map(|name| (*name).to_owned()),
            );
            expected
        };
        assert_eq!(labels(&by_id(5)), all_labels());
        let keyword = by_id(6);
        assert_eq!(labels(&keyword), vec!["module"]);
        assert_eq!(keyword["result"][0]["kind"], 3);
        assert_eq!(keyword["result"][0]["detail"], "keyword");
        assert_eq!(labels(&by_id(7)), all_labels());
        assert!(labels(&by_id(8)).is_empty());
    }

    #[test]
    fn completions_include_builtins_and_deduplicate_declarations() {
        let uri = "file:///tmp/builtin_completion.hd";
        let declared = "module demo\nfn square(x: f64) -> f64 {\n    x\n}\n";
        let shadowed = "module demo\nfn sqrt(x: f64) -> f64 {\n    x\n}\n";
        let completion = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": declared}}
            }),
            completion(2, 1, 5),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": shadowed}]
                }
            }),
            completion(3, 1, 5),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        let with_builtin = by_id(2);
        assert_eq!(labels(&with_builtin), vec!["square", "sqrt"]);
        let items = with_builtin["result"].as_array().expect("completion array");
        assert_eq!(items[0]["kind"], 3);
        assert_eq!(items[1]["kind"], 3);
        assert_eq!(items[1]["detail"], "builtin");

        let deduplicated = by_id(3);
        assert_eq!(labels(&deduplicated), vec!["sqrt"]);
        let items = deduplicated["result"].as_array().expect("completion array");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["detail"], "fn sqrt(x: f64) -> f64");
    }

    #[test]
    fn completions_offer_intrinsics_after_namespace() {
        let uri = "file:///tmp/intrinsic_completion.hd";
        let text = "module demo\n\
                    fn square(x: f64) -> f64 {\n    x\n}\n\
                    fn sqrt(x: f64) -> f64 {\n    x\n}\n\
                    fn use_intrinsic() -> f64 {\n    intrinsic::sq\n}\n";
        let completion = |id: i64, uri: &str, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            completion(2, uri, 8, 17),
            completion(3, uri, 1, 5),
            completion(4, "file:///tmp/not-open.hd", 0, 0),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        let intrinsic = by_id(2);
        assert_eq!(labels(&intrinsic), vec!["sqrt"]);
        assert_eq!(intrinsic["result"][0]["kind"], 3);
        assert_eq!(intrinsic["result"][0]["detail"], "intrinsic");

        let plain = by_id(3);
        assert_eq!(labels(&plain), vec!["square", "sqrt"]);
        assert_eq!(plain["result"][1]["kind"], 3);
        assert_eq!(plain["result"][1]["detail"], "fn sqrt(x: f64) -> f64");

        assert!(labels(&by_id(4)).is_empty());
    }

    #[test]
    fn completions_include_keywords_and_skip_builtin_duplicates() {
        let uri = "file:///tmp/keyword_completion.hd";
        let text = "module demo\n\
                    fn format(x: f64) -> f64 {\n    x\n}\n\
                    fn start(x: f64) -> f64 {\n    x\n}\n";
        let completion = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            completion(2, 1, 5),
            completion(3, 4, 5),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        let keyword = by_id(2);
        assert_eq!(labels(&keyword), vec!["format", "forever", "for"]);
        assert_eq!(keyword["result"][1]["kind"], 3);
        assert_eq!(keyword["result"][1]["detail"], "keyword");

        let shared = by_id(3);
        assert_eq!(
            labels(&shared),
            vec!["start", "stage", "stop_all", "stop_this_script", "struct"]
        );
        assert_eq!(shared["result"][1]["detail"], "builtin");
        assert_eq!(shared["result"][4]["detail"], "keyword");
    }

    #[test]
    fn completions_skip_comments_and_strings() {
        let uri = "file:///tmp/trivia_completion.hd";
        let text = "module demo\n\
                    fn format(x: f64) -> f64 {\n\
                        // sq\n\
                        let s = \"sq\"\n\
                        x\n\
                    }\n";
        let completion = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            completion(2, 2, 9),
            completion(3, 3, 15),
            completion(4, 1, 5),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        assert!(labels(&by_id(2)).is_empty());
        assert!(labels(&by_id(3)).is_empty());
        assert_eq!(labels(&by_id(4)), vec!["format", "forever", "for"]);
    }

    #[test]
    fn completions_include_local_declarations() {
        let uri = "file:///tmp/local_completion.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                        let value: f64 = 1\n\
                        let second: str = \"x\"\n\
                        val\n\
                        al\n\
                        value\n\
                    }\n";
        let completion = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            completion(2, 4, 7),
            completion(3, 5, 6),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        let value = by_id(2);
        assert_eq!(labels(&value), vec!["value"]);
        assert_eq!(value["result"][0]["kind"], 6);
        assert_eq!(value["result"][0]["detail"], "f64");

        let parameter = by_id(3);
        assert_eq!(labels(&parameter), vec!["alpha"]);
        assert_eq!(parameter["result"][0]["kind"], 6);
        assert_eq!(parameter["result"][0]["detail"], "f64");
    }

    #[test]
    fn hover_shows_local_declaration_signatures() {
        let uri = "file:///tmp/local_hover.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                        let value: f64 = 1\n\
                        value + alpha\n\
                    }\n";
        let hover = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            hover(2, 1, 12),
            hover(3, 3, 5),
            hover(4, 3, 13),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        assert_eq!(
            by_id(2)["result"]["contents"]["value"],
            "```heddle\nalpha: f64\n```"
        );
        assert_eq!(
            by_id(3)["result"]["contents"]["value"],
            "```heddle\nlet value: f64\n```"
        );
        assert_eq!(
            by_id(4)["result"]["contents"]["value"],
            "```heddle\nalpha: f64\n```"
        );
    }

    #[test]
    fn completions_skip_unknown_namespaces() {
        let uri = "file:///tmp/namespace_completion.hd";
        let text = "module demo\n\
                    fn square(x: f64) -> f64 {\n    x\n}\n\
                    fn use_demo() -> f64 {\n    demo::sq\n}\n";
        let completion = |id: i64, uri: &str, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            completion(2, uri, 5, 12),
            completion(3, uri, 1, 5),
            completion(4, "file:///tmp/not-open.hd", 0, 0),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let labels = |response: &Value| -> Vec<String> {
            response["result"]
                .as_array()
                .expect("completion array")
                .iter()
                .filter_map(|item| item["label"].as_str().map(str::to_owned))
                .collect()
        };

        assert!(labels(&by_id(2)).is_empty());
        assert_eq!(labels(&by_id(3)), vec!["square", "sqrt"]);
        assert!(labels(&by_id(4)).is_empty());
    }

    #[test]
    fn document_highlight_resolves_local_variables() {
        let uri = "file:///tmp/local_highlight.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                        let value: f64 = alpha\n\
                        value + alpha\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentHighlight",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 10}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/documentHighlight",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 2, "character": 6}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };
        let alpha = by_id(2);
        let ranges = alpha["result"].as_array().expect("highlight array");
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0]["range"]["start"]["line"], 1);
        assert_eq!(ranges[0]["range"]["start"]["character"], 11);
        assert_eq!(ranges[0]["range"]["end"]["character"], 16);
        assert_eq!(ranges[1]["range"]["start"]["line"], 2);
        assert_eq!(ranges[1]["range"]["start"]["character"], 17);
        assert_eq!(ranges[2]["range"]["start"]["line"], 3);
        assert_eq!(ranges[2]["range"]["start"]["character"], 8);
        assert_eq!(ranges[2]["range"]["end"]["character"], 13);

        let value = by_id(3);
        assert_eq!(
            value["result"].as_array().expect("highlight array").len(),
            2
        );
    }

    #[test]
    fn formatting_edits_an_unformatted_document_and_skips_clean_ones() {
        let dirty = "file:///tmp/dirty.hd";
        let clean = "file:///tmp/clean.hd";
        let unknown = "file:///tmp/not-open.hd";
        let dirty_text = "module demo\nstruct Vec2 {\n  x: f64\n}\n";
        let clean_text = "module demo\nfn f() {}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": dirty, "text": dirty_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": clean, "text": clean_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/formatting",
                "params": {"textDocument": {"uri": dirty}, "options": {"tabSize": 4, "insertSpaces": true}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/formatting",
                "params": {"textDocument": {"uri": clean}, "options": {"tabSize": 4, "insertSpaces": true}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/formatting",
                "params": {"textDocument": {"uri": unknown}}
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };

        let edits = by_id(2);
        let edits = edits["result"].as_array().expect("edit array");
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!(
            edits[0]["newText"],
            "module demo\nstruct Vec2 {\n    x: f64\n}\n"
        );
        assert_eq!(
            edits[0]["range"]["start"],
            json!({"line": 0, "character": 0})
        );
        assert_eq!(edits[0]["range"]["end"], json!({"line": 4, "character": 0}));

        assert_eq!(by_id(3)["result"], json!([]));
        assert_eq!(by_id(4)["result"], json!([]));
    }

    #[test]
    fn definition_resolves_same_file_and_imported_declarations() {
        let dir =
            std::env::temp_dir().join(format!("heddle-lsp-definition-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let a_text =
            "module alpha\nstruct Vec2 {\n    x: f64\n}\nfn helper() -> f64 {\n    1.0\n}\n";
        let b_text = "module beta\nuse alpha.{Vec2, helper}\nsprite Cat {\n    when flag {\n        let v: Vec2 = .{ x: helper() }\n    }\n}\n";
        std::fs::write(dir.join("a.hd"), a_text).expect("write");
        std::fs::write(dir.join("b.hd"), b_text).expect("write");
        let root_uri = path_to_uri(&dir);
        let a_uri = path_to_uri(&dir.join("a.hd"));
        let b_uri = path_to_uri(&dir.join("b.hd"));
        let definition = |id: i64, uri: &str, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/definition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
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
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            definition(2, &b_uri, 4, 16),
            definition(3, &b_uri, 4, 29),
            definition(4, &a_uri, 1, 8),
            definition(5, &b_uri, 4, 9),
            definition(6, &b_uri, 3, 0),
            definition(7, "file:///tmp/not-open.hd", 0, 0),
            definition(8, &b_uri, 2, 8),
            json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };

        let struct_reference = by_id(2);
        assert_eq!(struct_reference["result"]["uri"], a_uri);
        assert_eq!(
            struct_reference["result"]["range"]["start"],
            json!({"line": 1, "character": 7})
        );
        assert_eq!(
            struct_reference["result"]["range"]["end"],
            json!({"line": 1, "character": 11})
        );

        let function_reference = by_id(3);
        assert_eq!(function_reference["result"]["uri"], a_uri);
        assert_eq!(
            function_reference["result"]["range"]["start"],
            json!({"line": 4, "character": 3})
        );
        assert_eq!(
            function_reference["result"]["range"]["end"],
            json!({"line": 4, "character": 9})
        );

        let declaration = by_id(4);
        assert_eq!(declaration["result"]["uri"], a_uri);
        assert_eq!(
            declaration["result"]["range"]["start"],
            json!({"line": 1, "character": 7})
        );

        let sprite_declaration = by_id(8);
        assert_eq!(sprite_declaration["result"]["uri"], b_uri);
        assert_eq!(
            sprite_declaration["result"]["range"]["start"],
            json!({"line": 2, "character": 7})
        );
        assert_eq!(
            sprite_declaration["result"]["range"]["end"],
            json!({"line": 2, "character": 10})
        );

        assert!(by_id(5)["result"].is_null());
        assert!(by_id(6)["result"].is_null());
        assert!(by_id(7)["result"].is_null());
    }

    #[test]
    fn type_definition_resolves_struct_annotations() {
        let uri = "file:///tmp/type_definition.hd";
        let text = "module demo\n\
                    struct Vec2 {\n\
                    \x20   x: f64\n\
                    }\n\
                    fn move(p: Vec2) -> f64 {\n\
                    \x20   let limit: f64 = 1.0\n\
                    \x20   p.x + limit\n\
                    }\n";
        let type_definition = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/typeDefinition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            type_definition(2, 6, 4),
            type_definition(3, 6, 10),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/typeDefinition",
                "params": {
                    "textDocument": {"uri": "file:///tmp/type-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "uri": uri,
                "range": {
                    "start": {"line": 1, "character": 7},
                    "end": {"line": 1, "character": 11},
                },
            })
        );
        assert!(response(3)["result"].is_null());
        assert!(response(4)["result"].is_null());
    }

    #[test]
    fn type_definition_resolves_struct_names() {
        let uri = "file:///tmp/type_definition_struct_name.hd";
        let text = "module demo\n\
                    struct Vec2 {\n\
                    \x20   x: f64\n\
                    }\n\
                    fn move(p: Vec2) -> f64 {\n\
                    \x20   let v: Vec2 = p\n\
                    \x20   let plain = 1.0\n\
                    \x20   let w: Nope = p\n\
                    \x20   p.x + plain\n\
                    }\n";
        let type_definition = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/typeDefinition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            type_definition(2, 4, 11),
            type_definition(3, 5, 11),
            type_definition(4, 7, 11),
            type_definition(5, 8, 10),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/typeDefinition",
                "params": {
                    "textDocument": {"uri": "file:///tmp/type-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let struct_location = json!({
            "uri": uri,
            "range": {
                "start": {"line": 1, "character": 7},
                "end": {"line": 1, "character": 11},
            },
        });
        assert_eq!(response(2)["result"], struct_location);
        assert_eq!(response(3)["result"], struct_location);
        assert!(response(4)["result"].is_null());
        assert!(response(5)["result"].is_null());
        assert!(response(6)["result"].is_null());
    }

    #[test]
    fn locals_include_for_loop_bindings() {
        let uri = "file:///tmp/for_local.hd";
        let text = "module demo\n\
                    fn total(xs: f64) -> f64 {\n\
                    \x20   let sum: f64 = 0.0\n\
                    \x20   for i in 0..xs {\n\
                    \x20       sum = sum + i\n\
                    \x20   }\n\
                    \x20   sum\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 4, "character": 20}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/definition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 4, "character": 20}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"]["contents"]["value"],
            "```heddle\nlet i: f64\n```"
        );
        assert_eq!(
            response(3)["result"],
            json!({
                "uri": uri,
                "range": {
                    "start": {"line": 3, "character": 8},
                    "end": {"line": 3, "character": 9},
                },
            })
        );
    }

    #[test]
    fn declaration_resolves_local_and_workspace_targets() {
        let uri = "file:///tmp/declaration.hd";
        let text = "module demo\n\
                    fn helper() -> f64 {\n\
                    \x20   1.0\n\
                    }\n\
                    fn compute(alpha: f64) -> f64 {\n\
                    \x20   let value: f64 = alpha\n\
                    \x20   helper() + value + alpha\n\
                    }\n";
        let declaration = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/declaration",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            declaration(2, 6, 17),
            declaration(3, 6, 5),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/declaration",
                "params": {
                    "textDocument": {"uri": "file:///tmp/declaration-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "uri": uri,
                "range": {
                    "start": {"line": 5, "character": 8},
                    "end": {"line": 5, "character": 13},
                },
            })
        );
        assert_eq!(
            response(3)["result"],
            json!({
                "uri": uri,
                "range": {
                    "start": {"line": 1, "character": 3},
                    "end": {"line": 1, "character": 9},
                },
            })
        );
        assert!(response(4)["result"].is_null());
    }

    #[test]
    fn definition_resolves_local_variables() {
        let uri = "file:///tmp/local_definition.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                    \x20   let value: f64 = alpha\n\
                    \x20   value + alpha\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/definition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/definition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 15}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/definition",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 2, "character": 5}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "uri": uri,
                "range": {
                    "start": {"line": 2, "character": 8},
                    "end": {"line": 2, "character": 13},
                },
            })
        );
        assert_eq!(
            response(3)["result"],
            json!({
                "uri": uri,
                "range": {
                    "start": {"line": 1, "character": 11},
                    "end": {"line": 1, "character": 16},
                },
            })
        );
        assert!(response(4)["result"].is_null());
    }

    #[test]
    fn hover_resolves_local_and_imported_references() {
        let dir =
            std::env::temp_dir().join(format!("heddle-lsp-hover-refs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let a_text = "module alpha\nfn helper() -> f64 {\n    1.0\n}\n";
        let b_text = "module beta\nuse alpha.{helper}\nfn local() -> f64 {\n    2.0\n}\nsprite Cat {\n    when flag {\n        say(helper() + local())\n    }\n}\n";
        std::fs::write(dir.join("a.hd"), a_text).expect("write");
        std::fs::write(dir.join("b.hd"), b_text).expect("write");
        let root_uri = path_to_uri(&dir);
        let b_uri = path_to_uri(&dir.join("b.hd"));
        let hover = |id: i64, line: u64, character: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": b_uri},
                    "position": {"line": line, "character": character}
                }
            })
        };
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
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            hover(2, 7, 13),
            hover(3, 7, 24),
            hover(4, 0, 0),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let by_id = |id: i64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
                .clone()
        };

        let imported = by_id(2);
        assert_eq!(
            imported["result"]["contents"]["value"],
            "```heddle\nfn helper() -> f64\n```"
        );
        assert_eq!(
            imported["result"]["range"]["start"],
            json!({"line": 7, "character": 12})
        );
        assert_eq!(
            imported["result"]["range"]["end"],
            json!({"line": 7, "character": 18})
        );

        let local = by_id(3);
        assert_eq!(
            local["result"]["contents"]["value"],
            "```heddle\nfn local() -> f64\n```"
        );
        assert_eq!(
            local["result"]["range"]["start"],
            json!({"line": 7, "character": 23})
        );

        assert!(by_id(4)["result"].is_null());
    }

    #[test]
    fn document_symbols_empty_for_unknown_uri_and_symbolless_document() {
        let uri = "file:///tmp/empty.hd";
        let unknown = "file:///tmp/not-open.hd";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": "module empty\n"}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": unknown}}
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let empty_document = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("empty document response");
        assert_eq!(empty_document["result"], json!([]));
        let unknown_uri = responses
            .iter()
            .find(|message| message["id"] == 3)
            .expect("unknown uri response");
        assert_eq!(unknown_uri["result"], json!([]));
    }

    #[test]
    fn caches_workspace_analysis_between_requests_and_invalidates_on_edit() {
        let uri = "file:///tmp/cached.hd";
        let (code, responses, builds, _) = run_until_exit_counting(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {
                    "uri": uri,
                    "text": "module demo\nfn first() {}\n"
                }}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 1, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/formatting",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": "module demo\nfn second() {}\n"}]
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        assert_eq!(
            builds, 2,
            "one build for diagnostics before the read requests, one after the edit"
        );
        let first = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("first symbols response");
        assert_eq!(first["result"][0]["name"], "first");
        let hover = responses
            .iter()
            .find(|message| message["id"] == 3)
            .expect("hover response");
        assert!(
            hover["result"]["contents"]["value"]
                .as_str()
                .is_some_and(|value| value.contains("fn first()")),
            "{hover}"
        );
        let second = responses
            .iter()
            .find(|message| message["id"] == 4)
            .expect("second symbols response");
        assert_eq!(second["result"][0]["name"], "second");
    }

    #[test]
    fn editing_one_file_reparses_only_that_file_and_reads_see_new_text() {
        let dir =
            std::env::temp_dir().join(format!("heddle-lsp-parsecache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let a_text = "module a\nuse b.{helper}\nfn first() -> f64 {\n    helper() + 1\n}\n";
        let b_text = "module b\nfn helper() -> f64 {\n    42\n}\n";
        std::fs::write(dir.join("a.hd"), a_text).expect("write");
        std::fs::write(dir.join("b.hd"), b_text).expect("write");
        let root_uri = path_to_uri(&dir);
        let a_uri = path_to_uri(&dir.join("a.hd"));
        let edited = "module a\nuse b.{helper}\nfn second() -> f64 {\n    helper() + 1\n}\n";

        let (code, responses, builds, parses) = run_until_exit_counting(&[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"rootUri": root_uri}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": a_uri, "version": 2},
                    "contentChanges": [{"text": edited}]
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": a_uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/hover",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 4}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        assert_eq!(builds, 2, "one analysis before the edit, one after");
        assert_eq!(
            parses, 3,
            "two workspace files parsed once, then only the edited file"
        );
        let symbols = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("symbols response");
        assert_eq!(symbols["result"][0]["name"], "second");
        let hover = responses
            .iter()
            .find(|message| message["id"] == 3)
            .expect("hover response");
        assert!(
            hover["result"]["contents"]["value"]
                .as_str()
                .is_some_and(|value| value.contains("fn second() -> f64")),
            "{hover}"
        );
    }

    #[test]
    fn references_resolve_local_variables_and_parameters() {
        let uri = "file:///tmp/local_refs.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                    \x20   let value: f64 = alpha\n\
                    \x20   value + alpha\n\
                    }\n";
        let references = |id: i64, line: u64, character: u64, include_declaration: bool| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/references",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character},
                    "context": {"includeDeclaration": include_declaration}
                }
            })
        };
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            references(2, 3, 5, true),
            references(3, 3, 5, false),
            references(4, 3, 14, true),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let result = |id: i64| -> Vec<Value> {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .and_then(|message| message["result"].as_array())
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(
            result(2),
            vec![
                json!({
                    "uri": uri,
                    "range": {
                        "start": {"line": 2, "character": 8},
                        "end": {"line": 2, "character": 13},
                    },
                }),
                json!({
                    "uri": uri,
                    "range": {
                        "start": {"line": 3, "character": 4},
                        "end": {"line": 3, "character": 9},
                    },
                }),
            ]
        );
        assert_eq!(
            result(3),
            vec![json!({
                "uri": uri,
                "range": {
                    "start": {"line": 3, "character": 4},
                    "end": {"line": 3, "character": 9},
                },
            })]
        );
        assert_eq!(
            result(4),
            vec![
                json!({
                    "uri": uri,
                    "range": {
                        "start": {"line": 1, "character": 11},
                        "end": {"line": 1, "character": 16},
                    },
                }),
                json!({
                    "uri": uri,
                    "range": {
                        "start": {"line": 2, "character": 21},
                        "end": {"line": 2, "character": 26},
                    },
                }),
                json!({
                    "uri": uri,
                    "range": {
                        "start": {"line": 3, "character": 12},
                        "end": {"line": 3, "character": 17},
                    },
                }),
            ]
        );
    }

    #[test]
    fn references_list_local_and_imported_uses() {
        let a_uri = "file:///tmp/refs-a.hd";
        let b_uri = "file:///tmp/refs-b.hd";
        let a_text = "module a\nuse b.{helper}\nfn local() -> f64 {\n  helper() + 1\n}\nfn caller() -> f64 {\n  local()\n}\n";
        let b_text = "module b\nfn helper() -> f64 {\n  42\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/references",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 2},
                    "context": {"includeDeclaration": true}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/references",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 2},
                    "context": {"includeDeclaration": false}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/references",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 6, "character": 2},
                    "context": {"includeDeclaration": false}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/references",
                "params": {
                    "textDocument": {"uri": "file:///tmp/refs-missing.hd"},
                    "position": {"line": 0, "character": 0},
                    "context": {"includeDeclaration": true}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/references",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 0, "character": 0},
                    "context": {"includeDeclaration": false}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let result = |id: i64| -> Vec<Value> {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .and_then(|message| message["result"].as_array())
                .cloned()
                .unwrap_or_default()
        };
        let with_declaration = result(2);
        assert_eq!(with_declaration.len(), 3, "{with_declaration:?}");
        assert!(
            with_declaration
                .iter()
                .any(|location| location["uri"] == b_uri
                    && location["range"]["start"] == json!({"line": 1, "character": 3}))
        );
        assert!(
            with_declaration
                .iter()
                .any(|location| location["uri"] == a_uri
                    && location["range"]["start"] == json!({"line": 1, "character": 7}))
        );
        assert!(
            with_declaration
                .iter()
                .any(|location| location["uri"] == a_uri
                    && location["range"]["start"] == json!({"line": 3, "character": 2}))
        );

        let without_declaration = result(3);
        assert_eq!(without_declaration.len(), 2, "{without_declaration:?}");
        assert!(
            without_declaration
                .iter()
                .all(|location| location["uri"] == a_uri)
        );

        let local_uses = result(4);
        assert_eq!(local_uses.len(), 1, "{local_uses:?}");
        assert_eq!(local_uses[0]["uri"], a_uri);
        assert_eq!(
            local_uses[0]["range"]["start"],
            json!({"line": 6, "character": 2})
        );

        let unresolved = result(5);
        assert!(unresolved.is_empty(), "{unresolved:?}");

        let unresolved_name = result(6);
        assert!(unresolved_name.is_empty(), "{unresolved_name:?}");
    }

    #[test]
    fn rename_edits_local_and_imported_uses() {
        let a_uri = "file:///tmp/rename-a.hd";
        let b_uri = "file:///tmp/rename-b.hd";
        let a_text = "module a\nuse b.{helper}\nfn local() -> f64 {\n  helper() + 1\n}\nfn caller() -> f64 {\n  local()\n}\n";
        let b_text = "module b\nfn helper() -> f64 {\n  42\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/rename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 2},
                    "newName": "assist"
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/rename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 6, "character": 2},
                    "newName": "mine"
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/rename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 2},
                    "newName": "1bad"
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/rename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 2},
                    "newName": "fn"
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/rename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 0, "character": 0},
                    "newName": "renamed"
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: i64| -> Value {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .map(|message| message["result"].clone())
                .unwrap_or(Value::Null)
        };

        let imported = response(2);
        let a_edits = imported["changes"][a_uri].as_array().expect("a edits");
        assert_eq!(a_edits.len(), 2, "{a_edits:?}");
        assert!(a_edits.iter().all(|edit| edit["newText"] == "assist"));
        assert!(a_edits.iter().any(|edit| edit["range"]["start"]
            == json!({"line": 1, "character": 7})
            && edit["range"]["end"] == json!({"line": 1, "character": 13})));
        assert!(a_edits.iter().any(|edit| edit["range"]["start"]
            == json!({"line": 3, "character": 2})
            && edit["range"]["end"] == json!({"line": 3, "character": 8})));
        let b_edits = imported["changes"][b_uri].as_array().expect("b edits");
        assert_eq!(b_edits.len(), 1, "{b_edits:?}");
        assert_eq!(b_edits[0]["newText"], "assist");
        assert_eq!(
            b_edits[0]["range"]["start"],
            json!({"line": 1, "character": 3})
        );
        assert_eq!(
            b_edits[0]["range"]["end"],
            json!({"line": 1, "character": 9})
        );

        let local = response(3);
        let local_edits = local["changes"][a_uri].as_array().expect("local edits");
        assert_eq!(local_edits.len(), 2, "{local_edits:?}");
        assert!(local_edits.iter().all(|edit| edit["newText"] == "mine"));
        assert!(local_edits.iter().any(|edit| edit["range"]["start"]
            == json!({"line": 2, "character": 3})
            && edit["range"]["end"] == json!({"line": 2, "character": 8})));
        assert!(local_edits.iter().any(|edit| edit["range"]["start"]
            == json!({"line": 6, "character": 2})
            && edit["range"]["end"] == json!({"line": 6, "character": 7})));
        assert!(local["changes"].get(b_uri).is_none());

        assert!(response(4).is_null(), "invalid identifier should be null");
        assert!(response(5).is_null(), "keyword should be null");
        assert!(response(6).is_null(), "unresolved name should be null");
    }

    #[test]
    fn prepare_rename_resolves_local_variables_and_parameters() {
        let uri = "file:///tmp/local_prepare.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                    \x20   let value: f64 = alpha\n\
                    \x20   value + alpha\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 14}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "range": {
                    "start": {"line": 2, "character": 8},
                    "end": {"line": 2, "character": 13},
                },
                "placeholder": "value",
            })
        );
        assert_eq!(
            response(3)["result"],
            json!({
                "range": {
                    "start": {"line": 1, "character": 11},
                    "end": {"line": 1, "character": 16},
                },
                "placeholder": "alpha",
            })
        );
    }

    #[test]
    fn prepare_rename_returns_identifier_range_for_resolved_symbols() {
        let a_uri = "file:///tmp/prepare-a.hd";
        let b_uri = "file:///tmp/prepare-b.hd";
        let a_text = "module a\nuse b.{helper}\nfn local() -> f64 {\n  helper() + 1\n}\nfn other() -> f64 {\n  missing\n}\n";
        let b_text = "module b\nfn helper() -> f64 {\n  42\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 3}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 1}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 6, "character": 3}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/prepareRename",
                "params": {
                    "textDocument": {"uri": "file:///tmp/prepare-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "range": {
                    "start": {"line": 2, "character": 3},
                    "end": {"line": 2, "character": 8},
                },
                "placeholder": "local",
            })
        );
        assert_eq!(
            response(3)["result"],
            json!({
                "range": {
                    "start": {"line": 3, "character": 2},
                    "end": {"line": 3, "character": 8},
                },
                "placeholder": "helper",
            })
        );
        assert!(response(4)["result"].is_null());
        assert!(response(5)["result"].is_null());
        assert!(response(6)["result"].is_null());
    }

    #[test]
    fn semantic_tokens_classify_keywords_comments_literals_and_declarations() {
        let uri = "file:///tmp/semantic.hd";
        let text = "module demo\n\
                    // a note\n\
                    struct Point {\n\
                    \x20   x: f64\n\
                    }\n\
                    fn make(p: Point) -> f64 {\n\
                    \x20   say(\"hi\")\n\
                    \x20   42\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/semanticTokens/full",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/semanticTokens/full",
                "params": {"textDocument": {"uri": "file:///tmp/semantic-unknown.hd"}}
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let data = response(2)["result"]["data"]
            .as_array()
            .expect("data")
            .iter()
            .map(|value| value.as_u64().expect("u32"))
            .collect::<Vec<u64>>();
        assert_eq!(data.len() % 5, 0);
        let mut line = 0u64;
        let mut character = 0u64;
        let mut decoded = Vec::new();
        for chunk in data.chunks(5) {
            let delta_line = chunk[0];
            let delta_start = chunk[1];
            if delta_line == 0 {
                character += delta_start;
            } else {
                line += delta_line;
                character = delta_start;
            }
            decoded.push((line, character, chunk[2], chunk[3], chunk[4]));
        }
        assert_eq!(
            decoded,
            vec![
                (0, 0, 6, 1, 0),
                (0, 7, 4, 7, 0),
                (1, 0, 9, 0, 0),
                (2, 0, 6, 1, 0),
                (2, 7, 5, 5, 0),
                (3, 4, 1, 7, 0),
                (3, 7, 3, 7, 0),
                (5, 0, 2, 1, 0),
                (5, 3, 4, 4, 0),
                (5, 8, 1, 7, 0),
                (5, 11, 5, 5, 0),
                (5, 21, 3, 7, 0),
                (6, 4, 3, 7, 0),
                (6, 8, 4, 2, 0),
                (7, 4, 2, 3, 0),
            ]
        );
        assert_eq!(response(3)["result"], json!({"data": []}));
    }

    #[test]
    fn semantic_tokens_delta_edits_and_falls_back_to_full() {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct SharedWriter(Rc<RefCell<Vec<u8>>>);
        impl std::io::Write for SharedWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let messages = |buffer: &Rc<RefCell<Vec<u8>>>| -> Vec<Value> {
            let bytes = std::mem::take(&mut *buffer.borrow_mut());
            let mut reader = FrameReader::new(BufReader::new(Cursor::new(bytes)));
            let mut parsed = Vec::new();
            while let Some(body) = reader.read_message().expect("read") {
                parsed.push(serde_json::from_str::<Value>(&body).expect("json"));
            }
            parsed
        };

        let uri = "file:///tmp/semantic-delta.hd";
        let first = "module demo\nfn a() {}\n";
        let second = "module demo\nfn b() -> f64 {\n    42\n}\n";
        let buffer = Rc::new(RefCell::new(Vec::new()));
        let mut server = Server::new(
            BufReader::new(Cursor::new(Vec::<u8>::new())),
            SharedWriter(Rc::clone(&buffer)),
        );
        server
            .handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .expect("initialize");
        let _ = messages(&buffer);
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": first}}
            }))
            .expect("didOpen");
        let _ = messages(&buffer);
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/semanticTokens/full",
                "params": {"textDocument": {"uri": uri}}
            }))
            .expect("full");
        let responses = messages(&buffer);
        let full = &responses[0]["result"];
        let first_id = full["resultId"]
            .as_str()
            .expect("first resultId")
            .to_owned();
        assert!(!first_id.is_empty());
        let first_data = full["data"].as_array().expect("first data").clone();
        assert!(!first_data.is_empty());

        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": second}]
                }
            }))
            .expect("didChange");
        let _ = messages(&buffer);
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/semanticTokens/full/delta",
                "params": {"textDocument": {"uri": uri}, "previousResultId": first_id}
            }))
            .expect("delta");
        let responses = messages(&buffer);
        let delta = &responses[0]["result"];
        let second_id = delta["resultId"]
            .as_str()
            .expect("delta resultId")
            .to_owned();
        assert_ne!(second_id, first_id);
        assert!(delta.get("data").is_none(), "{delta}");
        let edits = delta["edits"].as_array().expect("edits");
        assert!(!edits.is_empty(), "{delta}");
        let mut applied: Vec<u64> = first_data
            .iter()
            .map(|value| value.as_u64().expect("u32"))
            .collect();
        for edit in edits {
            let start = usize::try_from(edit["start"].as_u64().expect("start")).expect("start");
            let delete_count = usize::try_from(edit["deleteCount"].as_u64().expect("deleteCount"))
                .expect("deleteCount");
            let inserted: Vec<u64> = edit["data"]
                .as_array()
                .expect("edit data")
                .iter()
                .map(|value| value.as_u64().expect("u32"))
                .collect();
            applied.splice(start..start + delete_count, inserted);
        }

        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/semanticTokens/full/delta",
                "params": {"textDocument": {"uri": uri}, "previousResultId": "stale"}
            }))
            .expect("stale delta");
        let responses = messages(&buffer);
        let stale = &responses[0]["result"];
        assert_eq!(stale["resultId"], second_id);
        let stale_data: Vec<u64> = stale["data"]
            .as_array()
            .expect("stale full data")
            .iter()
            .map(|value| value.as_u64().expect("u32"))
            .collect();
        assert_eq!(
            applied, stale_data,
            "applying the delta must match the full data"
        );
        assert!(stale.get("edits").is_none(), "{stale}");

        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/semanticTokens/full",
                "params": {"textDocument": {"uri": uri}}
            }))
            .expect("second full");
        let responses = messages(&buffer);
        assert_eq!(responses[0]["result"]["resultId"], second_id);
        assert_eq!(responses[0]["result"]["data"], json!(stale_data));

        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/semanticTokens/full/delta",
                "params": {"textDocument": {"uri": uri}, "previousResultId": second_id}
            }))
            .expect("unchanged delta");
        let responses = messages(&buffer);
        assert_eq!(responses[0]["result"]["resultId"], second_id);
        assert_eq!(responses[0]["result"]["edits"], json!([]));
    }

    #[test]
    fn semantic_tokens_range_keeps_only_tokens_inside_the_range() {
        let uri = "file:///tmp/semantic-range.hd";
        let text = "module demo\n\
                    // note\n\
                    fn run() -> f64 {\n\
                    \x20   42\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/semanticTokens/range",
                "params": {
                    "textDocument": {"uri": uri},
                    "range": {
                        "start": {"line": 1, "character": 0},
                        "end": {"line": 2, "character": 6}
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/semanticTokens/range",
                "params": {
                    "textDocument": {"uri": uri},
                    "range": {
                        "start": {"line": 3, "character": 4},
                        "end": {"line": 3, "character": 4}
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/semanticTokens/range",
                "params": {
                    "textDocument": {"uri": "file:///tmp/semantic-range-unknown.hd"},
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 1, "character": 0}
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/semanticTokens/range",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({"jsonrpc": "2.0", "id": 6, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({"data": [1, 0, 7, 0, 0, 1, 0, 2, 1, 0, 0, 3, 3, 4, 0]})
        );
        assert_eq!(response(3)["result"], json!({"data": []}));
        assert_eq!(response(4)["result"], json!({"data": []}));
        assert_eq!(response(5)["result"], json!({"data": []}));
    }

    #[test]
    fn moniker_returns_heddle_identifiers_for_resolved_declarations() {
        let a_uri = "file:///tmp/moniker-a.hd";
        let b_uri = "file:///tmp/moniker-b.hd";
        let a_text = "module a\nuse b.{helper}\nfn local() -> f64 { helper() }\nfn other() -> f64 {\n    missing\n}\n";
        let b_text = "module b\nfn helper() -> f64 {\n    42\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/moniker",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/moniker",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 23}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/moniker",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 0}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/moniker",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 4, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/moniker",
                "params": {
                    "textDocument": {"uri": "file:///tmp/moniker-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!([{
                "scheme": "heddle",
                "identifier": "heddle/a/function/local",
                "unique": "document",
            }])
        );
        assert_eq!(
            response(3)["result"],
            json!([{
                "scheme": "heddle",
                "identifier": "heddle/b/function/helper",
                "unique": "document",
            }])
        );
        assert_eq!(response(4)["result"], json!([]));
        assert_eq!(response(5)["result"], json!([]));
        assert_eq!(response(6)["result"], json!([]));
    }

    #[test]
    fn linked_editing_range_resolves_local_variables() {
        let uri = "file:///tmp/local_linked.hd";
        let text = "module demo\n\
                    fn compute(alpha: f64) -> f64 {\n\
                    \x20   let value: f64 = alpha\n\
                    \x20   value + alpha\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 3, "character": 14}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "ranges": [
                    {
                        "start": {"line": 2, "character": 8},
                        "end": {"line": 2, "character": 13},
                    },
                    {
                        "start": {"line": 3, "character": 4},
                        "end": {"line": 3, "character": 9},
                    },
                ],
                "wordPattern": "[A-Za-z_][A-Za-z0-9_]*",
            })
        );
        assert_eq!(
            response(3)["result"],
            json!({
                "ranges": [
                    {
                        "start": {"line": 1, "character": 11},
                        "end": {"line": 1, "character": 16},
                    },
                    {
                        "start": {"line": 2, "character": 21},
                        "end": {"line": 2, "character": 26},
                    },
                    {
                        "start": {"line": 3, "character": 12},
                        "end": {"line": 3, "character": 17},
                    },
                ],
                "wordPattern": "[A-Za-z_][A-Za-z0-9_]*",
            })
        );
    }

    #[test]
    fn linked_editing_range_lists_same_file_resolved_occurrences() {
        let uri = "file:///tmp/linked.hd";
        let text = "module demo\n\
                    fn local() -> f64 {\n\
                    \x20   local() + 1\n\
                    }\n\
                    fn other() -> f64 {\n\
                    \x20   missing\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 1, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 2, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 1, "character": 0}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": 5, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/linkedEditingRange",
                "params": {
                    "textDocument": {"uri": "file:///tmp/linked-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let expected = json!({
            "ranges": [
                {
                    "start": {"line": 1, "character": 3},
                    "end": {"line": 1, "character": 8},
                },
                {
                    "start": {"line": 2, "character": 4},
                    "end": {"line": 2, "character": 9},
                },
            ],
            "wordPattern": "[A-Za-z_][A-Za-z0-9_]*",
        });
        assert_eq!(response(2)["result"], expected);
        assert_eq!(response(3)["result"], expected);
        assert!(response(4)["result"].is_null());
        assert!(response(5)["result"].is_null());
        assert!(response(6)["result"].is_null());
    }

    #[test]
    fn selection_ranges_climb_identifiers_blocks_and_the_document() {
        let uri = "file:///tmp/selection.hd";
        let text = "module demo\n\
                    fn run() {\n\
                    \x20   if x > 0 {\n\
                    \x20       say(\"hi\")\n\
                    \x20   }\n\
                    }\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/selectionRange",
                "params": {
                    "textDocument": {"uri": uri},
                    "positions": [
                        {"line": 3, "character": 9},
                        {"line": 2, "character": 13},
                        {"line": 0, "character": 0}
                    ]
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/selectionRange",
                "params": {
                    "textDocument": {"uri": "file:///tmp/selection-unknown.hd"},
                    "positions": [{"line": 0, "character": 0}]
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let range = |sl: u64, sc: u64, el: u64, ec: u64| {
            json!({
                "start": {"line": sl, "character": sc},
                "end": {"line": el, "character": ec},
            })
        };
        assert_eq!(
            response(2)["result"],
            json!([
                {
                    "range": range(3, 8, 3, 11),
                    "parent": {
                        "range": range(2, 13, 4, 5),
                        "parent": {
                            "range": range(1, 9, 5, 1),
                            "parent": {"range": range(0, 0, 6, 0)}
                        }
                    }
                },
                {
                    "range": range(2, 13, 4, 5),
                    "parent": {
                        "range": range(1, 9, 5, 1),
                        "parent": {"range": range(0, 0, 6, 0)}
                    }
                },
                {"range": range(0, 0, 6, 0)}
            ])
        );
        assert_eq!(response(3)["result"], json!([]));
    }

    #[test]
    fn folding_ranges_fold_consecutive_line_comment_runs() {
        let uri = "file:///tmp/fold-comments.hd";
        let text = "// one\n// two\n// three\n\n// single\n\n// first\n\n// second\nfn f() {}\nfn g() {} // inline\n// after inline\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/foldingRange",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("response");
        assert_eq!(
            response["result"],
            json!([{"startLine": 0, "endLine": 2, "kind": "comment"}])
        );
    }

    #[test]
    fn folding_ranges_span_multiline_brace_blocks() {
        let uri = "file:///tmp/fold.hd";
        let bad_uri = "file:///tmp/fold-bad.hd";
        let text = "module demo\nsprite Cat {\n    when flag {\n        if x > 0 {\n            say(\"hi\")\n        }\n    }\n}\nfn one() {}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {
                    "uri": bad_uri,
                    "text": "module bad\nfn f() {\n    let x = 1\n"
                }}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/foldingRange",
                "params": {"textDocument": {"uri": uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/foldingRange",
                "params": {"textDocument": {"uri": bad_uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/foldingRange",
                "params": {"textDocument": {"uri": "file:///tmp/fold-unknown.hd"}}
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let ranges = response(2)["result"].as_array().expect("ranges");
        assert_eq!(
            ranges,
            &vec![
                json!({"startLine": 1, "endLine": 7}),
                json!({"startLine": 2, "endLine": 6}),
                json!({"startLine": 3, "endLine": 5}),
            ]
        );
        assert_eq!(response(3)["result"], json!([]));
        assert_eq!(response(4)["result"], json!([]));
    }

    #[test]
    fn document_highlight_lists_same_file_occurrences() {
        let a_uri = "file:///tmp/highlight-a.hd";
        let b_uri = "file:///tmp/highlight-b.hd";
        let a_text = "module a\nuse b.{helper}\nfn local() -> f64 {\n    helper() + local()\n}\nfn other() -> f64 {\n    missing\n}\n";
        let b_text = "module b\nfn helper() -> f64 {\n    42\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/documentHighlight",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 3}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/documentHighlight",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/documentHighlight",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 6, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/documentHighlight",
                "params": {
                    "textDocument": {"uri": "file:///tmp/highlight-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 6, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let local = response(2)["result"].as_array().expect("local highlights");
        assert_eq!(local.len(), 2, "{local:?}");
        assert_eq!(
            local[0]["range"]["start"],
            json!({"line": 2, "character": 3})
        );
        assert_eq!(local[0]["range"]["end"], json!({"line": 2, "character": 8}));
        assert_eq!(local[1]["range"]["start"]["line"], 3);
        assert_eq!(local[0]["kind"], 1);
        let imported = response(3)["result"]
            .as_array()
            .expect("imported highlights");
        assert_eq!(imported.len(), 2, "{imported:?}");
        assert_eq!(
            imported[0]["range"]["start"],
            json!({"line": 1, "character": 7})
        );
        assert_eq!(
            imported[1]["range"]["start"],
            json!({"line": 3, "character": 4})
        );
        assert_eq!(response(4)["result"], json!([]));
        assert_eq!(response(5)["result"], json!([]));
    }

    #[test]
    fn signature_help_reports_function_signatures_and_active_parameter() {
        let a_uri = "file:///tmp/sig-a.hd";
        let b_uri = "file:///tmp/sig-b.hd";
        let a_text = "module a\nuse b.{add}\nfn helper(first: f64, second: str) -> f64 {\n    first\n}\nsprite Cat {\n    when flag {\n        say(add(helper(1, \"x\"), 2))\n    }\n}\n";
        let b_text = "module b\nfn add(x: f64, y: f64) -> f64 {\n    x + y\n}\n";
        let call_line = a_text.lines().nth(7).expect("call line");
        let nested_column = call_line.find("helper(").expect("helper call") + "helper(".len();
        let imported_column = call_line.find(", 2").expect("second arg") + 2;
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/signatureHelp",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 7, "character": nested_column}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/signatureHelp",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 7, "character": imported_column}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/signatureHelp",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 3, "character": 5}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/signatureHelp",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 12}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/signatureHelp",
                "params": {
                    "textDocument": {"uri": "file:///tmp/sig-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        let nested = response(2);
        assert_eq!(
            nested["result"]["signatures"][0]["label"],
            "fn helper(first: f64, second: str) -> f64"
        );
        assert_eq!(
            nested["result"]["signatures"][0]["parameters"][0]["label"],
            "first: f64"
        );
        assert_eq!(nested["result"]["activeParameter"], 0);
        let imported = response(3);
        assert_eq!(
            imported["result"]["signatures"][0]["label"],
            "fn add(x: f64, y: f64) -> f64"
        );
        assert_eq!(
            imported["result"]["signatures"][0]["parameters"][1]["label"],
            "y: f64"
        );
        assert_eq!(imported["result"]["activeParameter"], 1);
        assert!(response(4)["result"].is_null());
        assert!(response(5)["result"].is_null());
        assert!(response(6)["result"].is_null());
    }

    #[test]
    fn inlay_hints_label_call_arguments_with_parameter_names() {
        let uri = "file:///tmp/hints.hd";
        let text = "module hints\nfn scale(value: f64, factor: f64) -> f64 {\n    value * factor\n}\nfn extra(value: f64) -> f64 {\n    value\n}\nfn nothing() -> f64 {\n    0\n}\nsprite Cat {\n    when flag {\n        say(scale(2, 3))\n        say(extra(1, 4))\n        say(missing(5, 6))\n        say(nothing())\n    }\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/inlayHint",
                "params": {
                    "textDocument": {"uri": uri},
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 17, "character": 0}
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/inlayHint",
                "params": {
                    "textDocument": {"uri": "file:///tmp/hints-unknown.hd"},
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 0, "character": 0}
                    }
                }
            }),
            json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!([
                {
                    "position": {"line": 12, "character": 18},
                    "label": "value:",
                    "kind": 2,
                    "paddingRight": true
                },
                {
                    "position": {"line": 12, "character": 21},
                    "label": "factor:",
                    "kind": 2,
                    "paddingRight": true
                },
                {
                    "position": {"line": 13, "character": 18},
                    "label": "value:",
                    "kind": 2,
                    "paddingRight": true
                }
            ])
        );
        assert_eq!(response(3)["result"], json!([]));
    }

    #[test]
    fn call_hierarchy_prepares_functions_and_lists_incoming_outgoing_calls() {
        let a_uri = "file:///tmp/call-a.hd";
        let b_uri = "file:///tmp/call-b.hd";
        let a_text = "module a\nuse b.{scale}\nfn helper(x: f64) -> f64 {\n    x + 1\n}\nfn caller(n: f64) -> f64 {\n    helper(n) + helper(n + 1) + scale(n)\n}\nsprite Cat {\n    when flag {\n        say(helper(1))\n        say(missing(2))\n    }\n}\n";
        let b_text = "module b\nfn scale(x: f64) -> f64 {\n    x * 2\n}\n";
        let helper_item = json!({
            "name": "helper",
            "kind": 12,
            "uri": a_uri,
            "range": {
                "start": {"line": 2, "character": 0},
                "end": {"line": 4, "character": 1}
            },
            "selectionRange": {
                "start": {"line": 2, "character": 3},
                "end": {"line": 2, "character": 9}
            },
            "data": {"module": "a", "name": "helper"}
        });
        let caller_item = json!({
            "name": "caller",
            "kind": 12,
            "uri": a_uri,
            "range": {
                "start": {"line": 5, "character": 0},
                "end": {"line": 7, "character": 1}
            },
            "selectionRange": {
                "start": {"line": 5, "character": 3},
                "end": {"line": 5, "character": 9}
            },
            "data": {"module": "a", "name": "caller"}
        });
        let scale_item = json!({
            "name": "scale",
            "kind": 12,
            "uri": b_uri,
            "range": {
                "start": {"line": 1, "character": 0},
                "end": {"line": 3, "character": 1}
            },
            "selectionRange": {
                "start": {"line": 1, "character": 3},
                "end": {"line": 1, "character": 8}
            },
            "data": {"module": "b", "name": "scale"}
        });
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/prepareCallHierarchy",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 2, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/prepareCallHierarchy",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 6, "character": 4}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/prepareCallHierarchy",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 10, "character": 9}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "textDocument/prepareCallHierarchy",
                "params": {
                    "textDocument": {"uri": a_uri},
                    "position": {"line": 11, "character": 14}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "textDocument/prepareCallHierarchy",
                "params": {
                    "textDocument": {"uri": "file:///tmp/call-unknown.hd"},
                    "position": {"line": 0, "character": 0}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "callHierarchy/incomingCalls",
                "params": {"item": helper_item.clone()}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "callHierarchy/outgoingCalls",
                "params": {"item": caller_item.clone()}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "callHierarchy/outgoingCalls",
                "params": {"item": helper_item.clone()}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "callHierarchy/incomingCalls",
                "params": {"item": scale_item.clone()}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "callHierarchy/incomingCalls",
                "params": {"item": {"data": {"module": "a", "name": "missing"}}}
            }),
            json!({"jsonrpc": "2.0", "id": 12, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(response(2)["result"], json!([helper_item.clone()]));
        assert_eq!(response(3)["result"], json!([helper_item.clone()]));
        assert_eq!(response(4)["result"], json!([]));
        assert_eq!(response(5)["result"], json!([]));
        assert_eq!(response(6)["result"], json!([]));
        assert_eq!(
            response(7)["result"],
            json!([{
                "from": caller_item.clone(),
                "fromRanges": [
                    {
                        "start": {"line": 6, "character": 4},
                        "end": {"line": 6, "character": 10}
                    },
                    {
                        "start": {"line": 6, "character": 16},
                        "end": {"line": 6, "character": 22}
                    }
                ]
            }])
        );
        assert_eq!(
            response(8)["result"],
            json!([
                {
                    "to": helper_item.clone(),
                    "fromRanges": [
                        {
                            "start": {"line": 6, "character": 4},
                            "end": {"line": 6, "character": 10}
                        },
                        {
                            "start": {"line": 6, "character": 16},
                            "end": {"line": 6, "character": 22}
                        }
                    ]
                },
                {
                    "to": scale_item.clone(),
                    "fromRanges": [
                        {
                            "start": {"line": 6, "character": 32},
                            "end": {"line": 6, "character": 37}
                        }
                    ]
                }
            ])
        );
        assert_eq!(response(9)["result"], json!([]));
        assert_eq!(
            response(10)["result"],
            json!([{
                "from": caller_item.clone(),
                "fromRanges": [
                    {
                        "start": {"line": 6, "character": 32},
                        "end": {"line": 6, "character": 37}
                    }
                ]
            }])
        );
        assert_eq!(response(11)["result"], json!([]));
    }

    #[test]
    fn document_diagnostic_pulls_cross_file_errors() {
        let a_uri = "file:///tmp/pull-a.hd";
        let b_uri = "file:///tmp/pull-b.hd";
        let a_text =
            "module a\nuse b.{f}\nsprite Cat {\n    when flag {\n        say(f(1))\n    }\n}\n";
        let b_text = "module b\nfn f() -> str {\n    \"x\"\n}\n";
        let (code, responses) = run_until_exit(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": b_uri, "text": b_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/diagnostic",
                "params": {"textDocument": {"uri": a_uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/diagnostic",
                "params": {"textDocument": {"uri": b_uri}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "textDocument/diagnostic",
                "params": {"textDocument": {"uri": "file:///tmp/pull-unknown.hd"}}
            }),
            json!({"jsonrpc": "2.0", "id": 5, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(response(2)["result"]["kind"], "full");
        assert_eq!(
            response(2)["result"]["items"],
            json!([{
                "range": {
                    "start": {"line": 4, "character": 12},
                    "end": {"line": 4, "character": 16}
                },
                "severity": 1,
                "source": "heddle",
                "message": "`f` takes 0 argument(s), found 1"
            }])
        );
        for id in [3, 4] {
            let report = response(id);
            assert_eq!(report["result"]["kind"], "full");
            assert_eq!(report["result"]["items"], json!([]));
            assert!(
                report["result"]["resultId"]
                    .as_str()
                    .is_some_and(|result_id| !result_id.is_empty())
            );
        }
    }

    #[test]
    fn document_diagnostic_result_id_caches_until_buffer_changes() {
        let uri = "file:///tmp/pull-cache.hd";
        let broken = "module demo\nfn f(x: f64) -> f64 {\n    x\n}\nfn g() -> f64 {\n    f()\n}\n";
        let fixed = "module demo\nfn f(x: f64) -> f64 {\n    x\n}\nfn g() -> f64 {\n    f(1)\n}\n";
        let mut output = Vec::new();
        let mut server = Server::new(BufReader::new(Cursor::new(Vec::<u8>::new())), &mut output);
        server
            .handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
            .expect("initialize");
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "text": broken}}
            }))
            .expect("didOpen");
        let first = server.document_diagnostics(uri, None);
        assert_eq!(first["kind"], "full");
        assert!(!first["items"].as_array().expect("items").is_empty());
        let result_id = first["resultId"].as_str().expect("resultId").to_owned();
        let unknown = server.document_diagnostics("file:///tmp/pull-cache-unknown.hd", None);
        assert_eq!(unknown["kind"], "full");
        assert!(
            unknown["resultId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        );
        assert_eq!(unknown["items"], json!([]));
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/diagnostic",
                "params": {
                    "textDocument": {"uri": uri},
                    "previousResultId": result_id.clone()
                }
            }))
            .expect("unchanged");
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": uri},
                    "contentChanges": [{"text": fixed}]
                }
            }))
            .expect("didChange");
        server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "textDocument/diagnostic",
                "params": {
                    "textDocument": {"uri": uri},
                    "previousResultId": result_id.clone()
                }
            }))
            .expect("stale");
        server
            .handle(&json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}))
            .expect("shutdown");
        drop(server);
        let mut stream = Cursor::new(output);
        let mut reader = FrameReader::new(BufReader::new(&mut stream));
        let mut responses = Vec::new();
        while let Some(body) = reader.read_message().expect("read") {
            responses.push(serde_json::from_str::<Value>(&body).expect("json"));
        }
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({"kind": "unchanged", "resultId": result_id.clone()})
        );
        let stale = &response(3)["result"];
        assert_eq!(stale["kind"], "full");
        let new_id = stale["resultId"].as_str().expect("new resultId");
        assert_ne!(new_id, result_id);
        assert_eq!(stale["items"], json!([]));
    }

    #[test]
    fn workspace_diagnostic_reports_every_workspace_file() {
        let dir = std::env::temp_dir().join(format!("heddle-lsp-pull-ws-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let a_text = "module a\nuse b.{f}\nfn g() -> str {f(1)}\n";
        let b_text = "module b\nfn f() -> str {\n    \"x\"\n}\n";
        std::fs::write(dir.join("a.hd"), a_text).expect("write");
        std::fs::write(dir.join("b.hd"), b_text).expect("write");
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
                "params": {"textDocument": {"uri": a_uri, "text": a_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "workspace/diagnostic"
            }),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(code, 0);
        let response = |id: u64| {
            responses
                .iter()
                .find(|message| message["id"] == id)
                .expect("response")
        };
        assert_eq!(
            response(2)["result"],
            json!({
                "items": [
                    {
                        "uri": a_uri,
                        "kind": "full",
                        "items": [{
                            "range": {
                                "start": {"line": 2, "character": 15},
                                "end": {"line": 2, "character": 19}
                            },
                            "severity": 1,
                            "source": "heddle",
                            "message": "`f` takes 0 argument(s), found 1"
                        }]
                    },
                    {
                        "uri": b_uri,
                        "kind": "full",
                        "items": []
                    }
                ]
            })
        );
        let (empty_code, empty_responses) = run_until_exit(&[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "workspace/diagnostic"
            }),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(empty_code, 0);
        let empty = empty_responses
            .iter()
            .find(|message| message["id"] == 2)
            .expect("response");
        assert_eq!(empty["result"], json!({"items": []}));
    }

    #[test]
    fn workspace_folder_changes_update_root_and_republish_diagnostics() {
        let base = std::env::temp_dir().join(format!("heddle-lsp-folders-{}", std::process::id()));
        let root_a = base.join("a");
        let root_b = base.join("b");
        std::fs::create_dir_all(&root_a).expect("root a");
        std::fs::create_dir_all(&root_b).expect("root b");
        let main_text = "module a\nuse m.{f}\nfn g() -> str {f(1)}\n";
        std::fs::write(root_b.join("main.hd"), main_text).expect("write main");
        std::fs::write(
            root_b.join("m.hd"),
            "module m\nfn f() -> str {\n    \"x\"\n}\n",
        )
        .expect("write m");
        let a_root_uri = path_to_uri(&root_a);
        let b_root_uri = path_to_uri(&root_b);
        let main_uri = path_to_uri(&root_b.join("main.hd"));
        let expected_after = json!([{
            "range": {
                "start": {"line": 2, "character": 15},
                "end": {"line": 2, "character": 19}
            },
            "severity": 1,
            "source": "heddle",
            "message": "`f` takes 0 argument(s), found 1"
        }]);

        let (code, responses) = run_until_exit(&[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"rootUri": a_root_uri}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": main_uri, "text": main_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "workspace/didChangeWorkspaceFolders",
                "params": {
                    "event": {
                        "removed": [{"uri": a_root_uri, "name": "a"}],
                        "added": [{"uri": b_root_uri, "name": "b"}]
                    }
                }
            }),
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        assert_eq!(code, 0);
        let published: Vec<&Value> = responses
            .iter()
            .filter(|message| {
                message["method"] == "textDocument/publishDiagnostics"
                    && message["params"]["uri"] == main_uri
            })
            .collect();
        assert!(published.len() >= 2, "{published:?}");
        let before = published[0]["params"]["diagnostics"]
            .as_array()
            .expect("before diagnostics");
        assert!(
            before.iter().any(|diagnostic| diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("cannot find module"))),
            "{before:?}"
        );
        assert_eq!(
            published.last().expect("last")["params"]["diagnostics"],
            expected_after
        );

        let (no_root_code, no_root_responses) = run_until_exit(&[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": main_uri, "text": main_text}}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "workspace/didChangeWorkspaceFolders",
                "params": {"event": {"added": [{"uri": b_root_uri, "name": "b"}], "removed": []}}
            }),
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ]);
        std::fs::remove_dir_all(&base).expect("cleanup");
        assert_eq!(no_root_code, 0);
        let published: Vec<&Value> = no_root_responses
            .iter()
            .filter(|message| {
                message["method"] == "textDocument/publishDiagnostics"
                    && message["params"]["uri"] == main_uri
            })
            .collect();
        assert!(published.len() >= 2, "{published:?}");
        assert_eq!(
            published.last().expect("last")["params"]["diagnostics"],
            expected_after
        );
    }

    #[test]
    fn unknown_request_gets_method_not_found() {
        let (_, responses) = run_until_exit(&[json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "textDocument/codeAction"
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
