//! NDJSON stdio MCP server: one JSON-RPC message per line on stdin/stdout.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

use heddle_driver::{
    BuildError, BuildOptions, BuiltProject, ResolvedDependencyRoot, SourceFile, analyze_files,
    bench_sources, build_sources, check_workspace_files_with, collect_sources,
    dependency_roots_detailed, diagnostics_from_analysis, discover_manifest, formatted,
    manifest_dir_for, passes_from_manifest,
};
use serde_json::{Value, json};

const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
/// Virtual path for single-file `text` checks; diagnostics render against it.
const VIRTUAL_PATH: &str = "<mcp>.hd";
/// Largest accepted request line: reading stops at this many bytes plus one,
/// so an unterminated line cannot grow a buffer without bound.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Largest `steps` a `heddle_run` call may ask for. The VM harness has no
/// timeout of its own, so this bounds a runaway call.
const MAX_RUN_STEPS: u32 = 1_000_000;

/// Serves MCP requests read line by line until EOF, returning 0.
///
/// Malformed lines get a `-32700` parse-error response and the loop continues;
/// notifications (no `id` field) get no reply. Responses are flushed per
/// message. Lines over `MAX_LINE_BYTES` get the same parse-error response
/// without being buffered whole.
///
/// # Errors
///
/// Returns the first I/O error from reading requests or writing responses.
pub fn serve<R: BufRead, W: Write>(mut reader: R, mut writer: W) -> io::Result<i32> {
    loop {
        let mut line = String::new();
        let read = reader
            .by_ref()
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            // Capped read: the rest of this oversized line stays in the stream
            // and is read next iteration, where it fails JSON parsing on its
            // own. That is acceptable; the important part is not buffering or
            // acting on an unbounded line.
            write_response(
                &mut writer,
                &error_response(&Value::Null, -32700, "parse error"),
            )?;
            continue;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(_) => {
                write_response(
                    &mut writer,
                    &error_response(&Value::Null, -32700, "parse error"),
                )?;
                continue;
            }
        };
        let Some(request) = request.as_object() else {
            write_response(
                &mut writer,
                &error_response(&Value::Null, -32600, "invalid request: expected an object"),
            )?;
            continue;
        };
        // A request carries an `id` (echoed exactly, type preserved); anything
        // without one is a notification and gets no reply.
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        let response = match request.get("method").and_then(Value::as_str) {
            Some("initialize") => result_response(&id, initialize_result(request.get("params"))),
            Some("ping") => result_response(&id, json!({})),
            Some("tools/list") => result_response(&id, tools_list_result()),
            Some("tools/call") => result_response(&id, tools_call_result(request.get("params"))),
            Some(method) => error_response(&id, -32601, &format!("method not found: {method}")),
            None => error_response(&id, -32600, "invalid request: missing method"),
        };
        write_response(&mut writer, &response)?;
    }
    Ok(0)
}

fn write_response<W: Write>(writer: &mut W, response: &Value) -> io::Result<()> {
    let text = serde_json::to_string(response)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    writeln!(writer, "{text}")?;
    writer.flush()
}

fn result_response(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_response(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn initialize_result(params: Option<&Value>) -> Value {
    let requested = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str);
    let version = match requested {
        Some(version) if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => version,
        _ => DEFAULT_PROTOCOL_VERSION,
    };
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "heddle-mcp", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn tools_list_result() -> Value {
    json!({
        "tools": [
            {
                "name": "heddle_check",
                "description": "Check Heddle source with the whole-project analysis used by `heddle check`. \
                    Give `text` for a single in-memory file (named <mcp>.hd; imports and other modules \
                    cannot resolve in single-file mode, so use `path` for a project) or `path` for a \
                    file or directory checked as a whole workspace. `path` must be inside the current \
                    working directory. If both are given, `text` wins. \
                    Rendered diagnostics are the payload: they come back as text with isError false \
                    (isError true only when the check itself could not run). A clean check returns \
                    \"no errors\".",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": {
                            "type": "string",
                            "description": "Heddle source text to check as a single file."
                        },
                        "path": {
                            "type": "string",
                            "description": "Path to a .hd file or a directory inside the current working directory, checked as a whole workspace."
                        }
                    }
                }
            },
            {
                "name": "heddle_format",
                "description": "Format Heddle source text canonically (the `heddle fmt` formatting) \
                    and return the formatted text. Never writes files; `text` is required.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": {
                            "type": "string",
                            "description": "Heddle source text to format."
                        }
                    },
                    "required": ["text"]
                }
            },
            {
                "name": "heddle_build",
                "description": "Build Heddle source into a Scratch .sb3 (plus a .map.json source map),                     using the same driver pipeline as `heddle build`, and return the build summary.                     `path` (a .hd file or directory) is required and must be inside the current working                     directory; `out` (default dist/heddle.sb3) and an explicit `manifest` must also stay                     inside it. `optimize` defaults to true and `hoist` to false; `locked` defaults to false and,                     when true, the build refuses when heddle.lock next to the manifest is missing or                     does not match a fresh resolution. Build diagnostics come                     back as isError true (the build failed); a successful build returns isError false                     with the `wrote ...` summary.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Path to a .hd file or a directory inside the current working directory to build."
                        },
                        "out": {
                            "type": "string",
                            "description": "Where to write the .sb3 inside the current working directory (default dist/heddle.sb3)."
                        },
                        "manifest": {
                            "type": "string",
                            "description": "Explicit heddle.json manifest path inside the current working directory."
                        },
                        "optimize": {
                            "type": "boolean",
                            "description": "Fold constants and apply algebraic identities (default true)."
                        },
                        "hoist": {
                            "type": "boolean",
                            "description": "Hoist loop-invariant expressions out of loops (default false)."
                        },
                        "locked": {
                            "type": "boolean",
                            "description": "Require heddle.lock next to the manifest to match a fresh resolution (default false)."
                        }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "heddle_run",
                "description": "Execute a project in the headless Scratch VM and return the trace \
                    JSON (targets with x/y/direction/variables/lists). `path` (a directory, an .hd \
                    file, or an .sb3 project) is required and must be inside the current working \
                    directory. Source is compiled in memory through the same driver pipeline as \
                    `heddle build` (nothing is written); an .sb3 is run as-is. `steps` defaults to \
                    60 and is capped at 1000000; `optimize` defaults to true and `hoist` to false; \
                    an explicit `manifest` must also stay inside the working directory.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Path to a directory, an .hd file, or an .sb3 project inside the current working directory to run."
                        },
                        "steps": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 1000000,
                            "description": "Runtime steps to drive the VM for (default 60, maximum 1000000)."
                        },
                        "manifest": {
                            "type": "string",
                            "description": "Explicit heddle.json manifest path inside the current working directory (source builds only)."
                        },
                        "optimize": {
                            "type": "boolean",
                            "description": "Fold constants and apply algebraic identities (default true)."
                        },
                        "hoist": {
                            "type": "boolean",
                            "description": "Hoist loop-invariant expressions out of loops (default false)."
                        }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "heddle_diff",
                "description": "Structurally diff two Scratch .sb3 projects (targets, variables, lists, \
                    costumes and the multiset of block opcodes; block ids are build-specific and \
                    ignored). `a` and `b` are required and must stay inside the current working \
                    directory. Differences are the payload: they come back as text lines with \
                    isError false (the CLI `heddle diff` exits with failure instead), and \
                    identical projects return \"no structural differences\".",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "a": {
                            "type": "string",
                            "description": "Path to the first .sb3 project inside the current working directory."
                        },
                        "b": {
                            "type": "string",
                            "description": "Path to the second .sb3 project inside the current working directory."
                        }
                    },
                    "required": ["a", "b"]
                }
            },
            {
                "name": "heddle_bench",
                "description": "Compare optimised and unoptimised builds of Heddle source (the \
                    `heddle bench` comparison, always with hoisting) and return JSON with the \
                    block counts and optimiser statistics. `path` (a directory or an .hd file) \
                    is required and must be inside the current working directory, as must an \
                    explicit `manifest`. With `vm` true both builds also run in the headless \
                    Scratch VM and the JSON gains `optimised` and `raw` measurements; `steps` \
                    defaults to 60 and is capped at 1000000.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Path to a directory or an .hd file inside the current working directory to benchmark."
                        },
                        "steps": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 1000000,
                            "description": "Runtime steps for each VM measurement (default 60, maximum 1000000)."
                        },
                        "vm": {
                            "type": "boolean",
                            "description": "Also run both builds in the headless Scratch VM (default false)."
                        },
                        "manifest": {
                            "type": "string",
                            "description": "Explicit heddle.json manifest path inside the current working directory."
                        }
                    },
                    "required": ["path"]
                }
            }
        ]
    })
}

/// Dispatches a `tools/call`; every failure here is a tool result with
/// `isError: true`, never a JSON-RPC error.
fn tools_call_result(params: Option<&Value>) -> Value {
    let Some(params) = params else {
        return tool_error("missing params: expected {name, arguments}");
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("missing or invalid tool name");
    };
    let arguments = params.get("arguments");
    match name {
        "heddle_check" => heddle_check(arguments),
        "heddle_format" => heddle_format(arguments),
        "heddle_build" => heddle_build(arguments),
        "heddle_run" => heddle_run(arguments),
        "heddle_diff" => heddle_diff(arguments),
        "heddle_bench" => heddle_bench(arguments),
        other => tool_error(&format!(
            "unknown tool: {other} (available: heddle_check, heddle_format, heddle_build, \
             heddle_run, heddle_diff, heddle_bench)"
        )),
    }
}

fn tool_text(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

fn tool_error(message: &str) -> Value {
    tool_text(message.to_owned(), true)
}

fn tool_ok(text: String) -> Value {
    tool_text(text, false)
}

/// Reads `arguments` as an object; a missing/non-object value reads as empty,
/// and each tool then reports its own missing-argument error.
fn argument<'a>(args: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    args.and_then(|args| args.get(key))
}

/// The `text`/`path` string argument: `Ok(None)` when absent, `Err` when
/// present but not a string.
fn string_argument<'a>(args: Option<&'a Value>, key: &str) -> Result<Option<&'a str>, String> {
    match argument(args, key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("argument {key} must be a string")),
    }
}

/// The boolean argument: `default` when absent, `Err` when present but not a boolean.
fn bool_argument(args: Option<&Value>, key: &str, default: bool) -> Result<bool, String> {
    match argument(args, key) {
        None => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("argument {key} must be a boolean")),
    }
}

fn heddle_check(args: Option<&Value>) -> Value {
    let text = match string_argument(args, "text") {
        Ok(text) => text,
        Err(message) => return tool_error(&message),
    };
    let path = match string_argument(args, "path") {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };
    // `text` takes precedence over `path` when both are given.
    if let Some(text) = text {
        return tool_ok(check_text(text));
    }
    let Some(path) = path else {
        return tool_error("provide text or path");
    };
    if let Err(message) = path_inside_current_dir(path) {
        return tool_error(&message);
    }
    // Path dependencies join the checked set. With none declared, the
    // workspace check below is unchanged; with some, the same sources are
    // gathered from each dependency root (confined to the working
    // directory first) and analysed here so the imported dependency
    // modules resolve.
    let root_path = PathBuf::from(path);
    let manifest = match discover_manifest(&root_path) {
        Ok(manifest) => manifest,
        Err(message) => return tool_error(&message),
    };
    let manifest_dir = manifest_dir_for(&root_path);
    let registry_root = registry_dir();
    let dep_roots = match dependency_roots_detailed(&manifest, &manifest_dir, Some(&registry_root))
    {
        Ok(roots) => roots,
        Err(message) => return tool_error(&format!("could not check {path}: {message}")),
    };
    let canonical_cwd = match canonical_current_dir() {
        Ok(cwd) => cwd,
        Err(message) => return tool_error(&format!("could not check {path}: {message}")),
    };
    let canonical_registry = std::fs::canonicalize(&registry_root).ok();
    if !dep_roots.is_empty() {
        // Dependency roots are not covered by the direct-path confinement
        // above: confine each root by kind (path roots inside the working
        // directory, registry roots inside the registry) before walking it,
        // and collect from exactly those validated roots.
        if let Err(message) =
            confine_dep_roots(&dep_roots, &canonical_cwd, canonical_registry.as_deref())
        {
            return tool_error(&format!("could not check {path}: {message}"));
        }
        let mut files = match collect_sources(&root_path) {
            Ok(files) => files,
            Err(error) => {
                return tool_error(&format!(
                    "could not check {path}: {}: {error}",
                    root_path.display()
                ));
            }
        };
        for dep_root in &dep_roots {
            match collect_sources(&dep_root.root) {
                Ok(mut dep_files) => files.append(&mut dep_files),
                Err(error) => {
                    return tool_error(&format!(
                        "could not check {path}: {}: {error}",
                        dep_root.root.display()
                    ));
                }
            }
        }
        files.sort();
        files.dedup();
        // A symlinked `.hd` file inside a validated root can still point
        // outside the working directory (or the registry); reject it before
        // reading sources.
        for file_path in &files {
            if let Err(message) = ensure_file_allowed(
                file_path,
                &canonical_cwd,
                canonical_registry.as_deref(),
                "source file",
            ) {
                return tool_error(&format!("could not check {path}: {message}"));
            }
        }
        let mut sources = Vec::with_capacity(files.len());
        for file_path in &files {
            match SourceFile::read(file_path) {
                Ok(file) => sources.push(file),
                Err(error) => {
                    return tool_error(&format!(
                        "could not check {path}: {}: {error}",
                        file_path.display()
                    ));
                }
            }
        }
        let analysis = analyze_files(&sources);
        let mut by_path: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        for diagnostic in diagnostics_from_analysis(&sources, &analysis) {
            let text = sources
                .iter()
                .find(|file| file.path == diagnostic.path)
                .map_or("", |file| file.text.as_str());
            by_path
                .entry(diagnostic.path.clone())
                .or_default()
                .push(diagnostic.render(text));
        }
        let mut rendered = Vec::new();
        for source in &sources {
            if let Some(lines) = by_path.get(&source.path) {
                rendered.extend(lines.iter().cloned());
            }
        }
        return tool_ok(join_diagnostics(rendered));
    }
    // No dependencies: still reject symlinked `.hd` files whose canonical
    // target escapes the working directory before the workspace check
    // reads them (the direct-path check above only sees `path` itself).
    let root_files = match collect_sources(&root_path) {
        Ok(files) => files,
        Err(error) => return tool_error(&format!("could not check {path}: {error}")),
    };
    for file_path in &root_files {
        if let Err(message) = ensure_inside_cwd(file_path, &canonical_cwd, "source file") {
            return tool_error(&format!("could not check {path}: {message}"));
        }
    }
    match check_workspace_files_with(PathBuf::from(path), &BTreeMap::new()) {
        Ok(files) => {
            let mut rendered = Vec::new();
            for (file, diagnostics) in &files {
                rendered.extend(
                    diagnostics
                        .iter()
                        .map(|diagnostic| diagnostic.render(&file.text)),
                );
            }
            tool_ok(join_diagnostics(rendered))
        }
        Err(error) => tool_error(&format!("could not check {path}: {error}")),
    }
}

/// Validates that `path` resolves inside the current working directory.
///
/// Both sides are canonicalized (on Windows that yields `\\?\` verbatim
/// paths on both sides), so a plain `starts_with` component check is sound.
/// A nonexistent path fails canonicalization and reports like a check that
/// could not run, matching the existing `could not check ...` wording.
fn path_inside_current_dir(path: &str) -> Result<(), String> {
    let canonical = std::fs::canonicalize(PathBuf::from(path))
        .map_err(|error| format!("could not check {path}: {error}"))?;
    let cwd =
        std::env::current_dir().map_err(|error| format!("could not check {path}: {error}"))?;
    let canonical_cwd =
        std::fs::canonicalize(&cwd).map_err(|error| format!("could not check {path}: {error}"))?;
    if canonical.starts_with(&canonical_cwd) {
        Ok(())
    } else {
        Err("path must be inside the current working directory".to_owned())
    }
}

fn check_text(text: &str) -> String {
    let file = SourceFile {
        path: PathBuf::from(VIRTUAL_PATH),
        text: text.to_owned(),
    };
    let analysis = analyze_files(std::slice::from_ref(&file));
    let diagnostics = diagnostics_from_analysis(std::slice::from_ref(&file), &analysis);
    join_diagnostics(
        diagnostics
            .iter()
            .map(|diagnostic| diagnostic.render(text))
            .collect(),
    )
}

fn join_diagnostics(rendered: Vec<String>) -> String {
    if rendered.is_empty() {
        "no errors".to_owned()
    } else {
        rendered.join("\n")
    }
}

fn heddle_format(args: Option<&Value>) -> Value {
    match string_argument(args, "text") {
        Ok(Some(text)) => tool_ok(formatted(text)),
        Ok(None) => tool_error("argument text is required"),
        Err(message) => tool_error(&message),
    }
}

/// Canonicalizes `path` and requires it inside the current working directory,
/// reporting failures as `could not {verb} {raw}: {error}`.
fn resolve_inside_cwd(raw: &str, verb: &str) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(PathBuf::from(raw))
        .map_err(|error| format!("could not {verb} {raw}: {error}"))?;
    let cwd =
        std::env::current_dir().map_err(|error| format!("could not {verb} {raw}: {error}"))?;
    let canonical_cwd =
        std::fs::canonicalize(&cwd).map_err(|error| format!("could not {verb} {raw}: {error}"))?;
    if canonical.starts_with(&canonical_cwd) {
        Ok(canonical)
    } else {
        Err("path must be inside the current working directory".to_owned())
    }
}

/// The canonical current working directory, for [`ensure_inside_cwd`]
/// confinement checks.
fn canonical_current_dir() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    std::fs::canonicalize(&cwd).map_err(|error| error.to_string())
}

/// Requires `path` (a manifest dependency root or a collected source file,
/// neither of which the direct-argument confinement in
/// [`resolve_inside_cwd`] ever sees) to canonicalise inside
/// `canonical_cwd`. Without this, a manifest inside the working directory
/// could name `../../outside` — or an absolute path — and the tools would
/// read, compile and run arbitrary `.hd` trees outside it. `what` labels the
/// path in the error (`dependency root`, `source file`).
fn ensure_inside_cwd(path: &Path, canonical_cwd: &Path, what: &str) -> Result<(), String> {
    ensure_inside_dir(path, canonical_cwd, what, "the working directory")
}

/// Requires `path` to canonicalise inside `canonical_dir`; `outside` names
/// the directory in the error (`the working directory`, `the registry`).
fn ensure_inside_dir(
    path: &Path,
    canonical_dir: &Path,
    what: &str,
    outside: &str,
) -> Result<(), String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| format!("{what} {}: {error}", path.display()))?;
    if canonical.starts_with(canonical_dir) {
        Ok(())
    } else {
        Err(format!(
            "{what} {} resolves outside {outside}",
            path.display()
        ))
    }
}

/// Requires a collected source file to canonicalise inside the working
/// directory or — for registry packages, whose roots legitimately live
/// outside it under the operator-configured registry — inside the canonical
/// registry root.
fn ensure_file_allowed(
    path: &Path,
    canonical_cwd: &Path,
    canonical_registry: Option<&Path>,
    what: &str,
) -> Result<(), String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| format!("{what} {}: {error}", path.display()))?;
    if canonical.starts_with(canonical_cwd)
        || canonical_registry.is_some_and(|registry| canonical.starts_with(registry))
    {
        Ok(())
    } else {
        Err(format!(
            "{what} {} resolves outside the working directory",
            path.display()
        ))
    }
}

/// The MCP registry directory: a non-empty `HEDDLE_REGISTRY_DIR`, else
/// `~/.heddle/registry` under `USERPROFILE`/`HOME`, else the relative
/// `.heddle/registry`. (The CLI's `--registry-dir` flag outranks the
/// environment there; MCP takes no registry argument.)
fn registry_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("HEDDLE_REGISTRY_DIR") {
        if !env_dir.trim().is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    match home {
        Some(home) => home.join(".heddle").join("registry"),
        None => PathBuf::from(".heddle").join("registry"),
    }
}

/// Confines resolved dependency roots by kind: path roots must stay inside
/// the working directory; registry roots may live outside it but must stay
/// inside the canonical registry root (already enforced by the driver —
/// this re-checks at the MCP boundary before anything is walked).
fn confine_dep_roots(
    dep_roots: &[ResolvedDependencyRoot],
    canonical_cwd: &Path,
    canonical_registry: Option<&Path>,
) -> Result<(), String> {
    for dep_root in dep_roots {
        if dep_root.registry {
            if let Some(registry_root) = canonical_registry {
                ensure_inside_dir(
                    &dep_root.root,
                    registry_root,
                    "dependency root",
                    "the registry",
                )?;
            }
        } else {
            ensure_inside_cwd(&dep_root.root, canonical_cwd, "dependency root")?;
        }
    }
    Ok(())
}

/// Resolves the `out` path: creates its parent directories, requires the
/// canonical parent inside the current working directory, then joins the file
/// name (which must be present). Returns the path to write and the display
/// string for the summary (the requested path as given).
fn resolve_out_inside_cwd(raw: &str) -> Result<PathBuf, String> {
    let raw_path = PathBuf::from(raw);
    let file_name = raw_path
        .file_name()
        .filter(|name| *name != ".." && *name != ".")
        .ok_or_else(|| format!("could not build {raw}: out path must name a file"))?
        .to_owned();
    let parent = raw_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| format!("could not build {raw}: {error}"))?;
    let canonical_parent =
        std::fs::canonicalize(parent).map_err(|error| format!("could not build {raw}: {error}"))?;
    let cwd = std::env::current_dir().map_err(|error| format!("could not build {raw}: {error}"))?;
    let canonical_cwd =
        std::fs::canonicalize(&cwd).map_err(|error| format!("could not build {raw}: {error}"))?;
    if !canonical_parent.starts_with(&canonical_cwd) {
        return Err("out must be inside the current working directory".to_owned());
    }
    Ok(canonical_parent.join(file_name))
}

/// Collects and reads the sources under `root` (plus its manifest's path
/// dependencies) and loads its manifest (the explicit `manifest` when given,
/// already resolved inside the working directory by the caller, otherwise the
/// discovered one). Dependency roots and collected source files are confined
/// to the working directory (see [`ensure_inside_cwd`]) before anything is
/// read. I/O and manifest failures come back as the message text
/// the tools return as their error payload.
fn collect_sources_and_manifest(
    root: &Path,
    manifest: Option<&Path>,
) -> Result<(Vec<SourceFile>, heddle_pkg::Manifest), String> {
    let manifest_obj = match manifest {
        Some(path) => heddle_pkg::Manifest::load(path).map_err(|error| error.to_string())?,
        None => discover_manifest(root)?,
    };
    let manifest_dir = match manifest {
        Some(path) => path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        None => manifest_dir_for(root),
    };
    // The manifest itself is inside the working directory (resolved by the
    // caller), but its dependencies need not be: confine path roots inside
    // the working directory and registry roots inside the registry before
    // walking them, then collect from exactly those validated roots (not a
    // second resolution).
    let registry_root = registry_dir();
    let dep_roots = dependency_roots_detailed(&manifest_obj, &manifest_dir, Some(&registry_root))?;
    let canonical_cwd = canonical_current_dir()?;
    let canonical_registry = std::fs::canonicalize(&registry_root).ok();
    confine_dep_roots(&dep_roots, &canonical_cwd, canonical_registry.as_deref())?;
    let mut files =
        collect_sources(root).map_err(|error| format!("{}: {error}", root.display()))?;
    for dep_root in &dep_roots {
        let dep_files = collect_sources(&dep_root.root)
            .map_err(|error| format!("{}: {error}", dep_root.root.display()))?;
        files.extend(dep_files);
    }
    files.sort();
    files.dedup();
    // A symlinked `.hd` file inside a validated root can still point
    // outside the working directory (or the registry); reject it before
    // reading any source.
    for file_path in &files {
        ensure_file_allowed(
            file_path,
            &canonical_cwd,
            canonical_registry.as_deref(),
            "source file",
        )?;
    }
    if files.is_empty() {
        return Err("no .hd files found".to_owned());
    }
    let mut sources = Vec::with_capacity(files.len());
    for file_path in &files {
        let file = SourceFile::read(file_path)
            .map_err(|error| format!("{}: {error}", file_path.display()))?;
        sources.push(file);
    }

    Ok((sources, manifest_obj))
}

/// Renders a driver build failure as the text the tools return as their error
/// payload: diagnostics rendered against the source they name, messages joined.
fn build_error_text(error: BuildError, sources: &[SourceFile]) -> String {
    match error {
        BuildError::Diagnostics(diagnostics) => diagnostics
            .iter()
            .map(|diagnostic| {
                let text = sources
                    .iter()
                    .find(|file| file.path == diagnostic.path)
                    .map_or("", |file| file.text.as_str());
                diagnostic.render(text)
            })
            .collect::<Vec<String>>()
            .join("\n"),
        BuildError::Messages(messages) => messages.join("\n"),
    }
}

/// Collects and reads the sources under `root`, loads the manifest, and runs
/// the shared driver build pipeline.
fn build_from_root(
    root: &Path,
    manifest: Option<&Path>,
    optimize: bool,
    hoist: bool,
) -> Result<BuiltProject, String> {
    let (sources, manifest) = collect_sources_and_manifest(root, manifest)?;
    let passes = passes_from_manifest(&manifest, hoist);

    match build_sources(
        &sources,
        &BuildOptions {
            optimize,
            test_mode: false,
            test_filter: None,
            passes,
        },
    ) {
        Ok(built) => Ok(built),
        Err(error) => Err(build_error_text(error, &sources)),
    }
}

/// The `steps` argument: the VM default when absent, `Err` when present but
/// not a non-negative integer within the cap.
fn steps_argument(args: Option<&Value>) -> Result<u32, String> {
    match argument(args, "steps") {
        None => Ok(heddle_vmt::DEFAULT_STEPS),
        Some(value) => {
            let Some(steps) = value.as_u64() else {
                return Err("steps must be a non-negative integer".to_owned());
            };
            if steps > u64::from(MAX_RUN_STEPS) {
                return Err("steps exceeds the maximum of 1000000".to_owned());
            }
            u32::try_from(steps).map_err(|_| "steps exceeds the maximum of 1000000".to_owned())
        }
    }
}

/// The `locked` gate for `heddle_build`: the manifest for `root` (the
/// explicit `manifest` when given, already confined by the caller,
/// otherwise the discovered one) must have a `heddle.lock` next to it that
/// matches a fresh resolution. Dependency roots are confined to the
/// working directory before resolution walks them, exactly as
/// [`collect_sources_and_manifest`] confines them before reading sources.
/// On failure the returned message is the tool's error text: the shared
/// [`heddle_pkg::lock::differences`] lines name the stale packages the same
/// way the CLI's `lock --check` and `build --locked` do.
fn check_locked_for_build(root: &Path, manifest: Option<&Path>) -> Result<(), String> {
    let manifest_obj = match manifest {
        Some(path) => heddle_pkg::Manifest::load(path).map_err(|error| error.to_string())?,
        None => discover_manifest(root)?,
    };
    let manifest_dir = match manifest {
        Some(path) => path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        None => manifest_dir_for(root),
    };
    let registry_root = registry_dir();
    let dep_roots = dependency_roots_detailed(&manifest_obj, &manifest_dir, Some(&registry_root))?;
    let canonical_cwd = canonical_current_dir()?;
    let canonical_registry = std::fs::canonicalize(&registry_root).ok();
    confine_dep_roots(&dep_roots, &canonical_cwd, canonical_registry.as_deref())?;
    let local_registry = heddle_pkg::registry::LocalRegistry::new(registry_root);
    let fresh = heddle_pkg::lock::resolve(&manifest_obj, &manifest_dir, Some(&local_registry))
        .map_err(|error| error.to_string())?;
    let lock_path = manifest_dir.join(heddle_pkg::lock::LOCK_FILE);
    let existing_text = match std::fs::read_to_string(&lock_path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err("heddle.lock is missing (run `heddle lock`)".to_owned());
        }
        Err(error) => return Err(format!("{}: {error}", lock_path.display())),
    };
    let existing =
        heddle_pkg::lock::Lockfile::parse(&existing_text).map_err(|error| error.to_string())?;
    if existing_text != fresh.to_json() {
        let mut lines = vec!["heddle.lock is out of date".to_owned()];
        lines.extend(heddle_pkg::lock::differences(&existing, &fresh));
        return Err(lines.join("\n"));
    }
    Ok(())
}

fn heddle_build(args: Option<&Value>) -> Value {
    let path = match string_argument(args, "path") {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };
    let out = match string_argument(args, "out") {
        Ok(out) => out,
        Err(message) => return tool_error(&message),
    };
    let manifest_arg = match string_argument(args, "manifest") {
        Ok(manifest) => manifest,
        Err(message) => return tool_error(&message),
    };
    let optimize = match bool_argument(args, "optimize", true) {
        Ok(value) => value,
        Err(message) => return tool_error(&message),
    };
    let hoist = match bool_argument(args, "hoist", false) {
        Ok(value) => value,
        Err(message) => return tool_error(&message),
    };
    let locked = match bool_argument(args, "locked", false) {
        Ok(value) => value,
        Err(message) => return tool_error(&message),
    };
    let Some(path) = path else {
        return tool_error("argument path is required");
    };
    let source_root = match resolve_inside_cwd(path, "build") {
        Ok(root) => root,
        Err(message) => return tool_error(&message),
    };
    let out_display = out.unwrap_or("dist/heddle.sb3").to_owned();
    let out_path = match resolve_out_inside_cwd(&out_display) {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };

    let manifest_path = match manifest_arg {
        Some(manifest) => match resolve_inside_cwd(manifest, "build") {
            Ok(path) => Some(path),
            Err(message) => return tool_error(&message),
        },
        None => None,
    };
    // The lockfile gate runs before compilation, so a failed locked build
    // never reaches the pipeline or writes output.
    if locked {
        if let Err(message) = check_locked_for_build(&source_root, manifest_path.as_deref()) {
            return tool_error(&message);
        }
    }
    let built = match build_from_root(&source_root, manifest_path.as_deref(), optimize, hoist) {
        Ok(built) => built,
        Err(message) => return tool_error(&message),
    };

    if let Err(error) = built.sb3.write(&out_path) {
        return tool_error(&format!("{}: {error}", out_path.display()));
    }
    let map_path = PathBuf::from(format!("{}.map.json", out_path.display()));
    if let Err(error) = std::fs::write(&map_path, &built.map_json) {
        return tool_error(&format!("{}: {error}", map_path.display()));
    }

    tool_ok(format!(
        "wrote {} ({} blocks, {} targets; {} folded, {} simplified, {} inlined, {} hoisted, {} pruned)",
        out_display,
        built.blocks,
        built.sb3.project.targets.len(),
        built.stats.folded,
        built.stats.simplified,
        built.stats.inlined,
        built.hoisted,
        built.pruned
    ))
}

fn heddle_run(args: Option<&Value>) -> Value {
    let path = match string_argument(args, "path") {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };
    let manifest_arg = match string_argument(args, "manifest") {
        Ok(manifest) => manifest,
        Err(message) => return tool_error(&message),
    };
    let optimize = match bool_argument(args, "optimize", true) {
        Ok(value) => value,
        Err(message) => return tool_error(&message),
    };
    let hoist = match bool_argument(args, "hoist", false) {
        Ok(value) => value,
        Err(message) => return tool_error(&message),
    };
    let Some(path) = path else {
        return tool_error("argument path is required");
    };
    let steps = match steps_argument(args) {
        Ok(steps) => steps,
        Err(message) => return tool_error(&message),
    };
    let resolved = match resolve_inside_cwd(path, "run") {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };
    let extension = resolved
        .extension()
        .and_then(|extension| extension.to_str());

    // Mirrors the CLI's `run`: an `.sb3` is executed as-is, a directory is
    // built as a root, and an `.hd` file builds from its parent directory.
    let bytes = if extension == Some("sb3") {
        match std::fs::read(&resolved) {
            Ok(bytes) => bytes,
            Err(error) => return tool_error(&format!("{path}: {error}")),
        }
    } else {
        let root = if resolved.is_dir() {
            resolved.clone()
        } else if extension == Some("hd") {
            resolved
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        } else {
            return tool_error(&format!(
                "`{path}` is not a directory, an .hd file or an .sb3 project"
            ));
        };
        let manifest = match manifest_arg {
            Some(manifest) => match resolve_inside_cwd(manifest, "run") {
                Ok(path) => Some(path),
                Err(message) => return tool_error(&message),
            },
            None => None,
        };
        let built = match build_from_root(&root, manifest.as_deref(), optimize, hoist) {
            Ok(built) => built,
            Err(message) => return tool_error(&message),
        };
        match built.sb3.to_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                return tool_error(&format!("could not encode the project: {error}"));
            }
        }
    };

    match heddle_vmt::run(&bytes, steps) {
        Ok(trace) => match trace.to_json() {
            Ok(text) => tool_ok(text),
            Err(error) => tool_error(&format!("{error}")),
        },
        Err(error) => tool_error(&format!("{error}")),
    }
}

fn heddle_diff(args: Option<&Value>) -> Value {
    let a = match string_argument(args, "a") {
        Ok(a) => a,
        Err(message) => return tool_error(&message),
    };
    let b = match string_argument(args, "b") {
        Ok(b) => b,
        Err(message) => return tool_error(&message),
    };
    let Some(a) = a else {
        return tool_error("argument a is required");
    };
    let Some(b) = b else {
        return tool_error("argument b is required");
    };
    let left = match diff_project_argument(a) {
        Ok(project) => project,
        Err(message) => return tool_error(&message),
    };
    let right = match diff_project_argument(b) {
        Ok(project) => project,
        Err(message) => return tool_error(&message),
    };
    let changes = heddle_sb3::diff_projects(&left, &right);
    if changes.is_empty() {
        tool_ok("no structural differences".to_owned())
    } else {
        tool_ok(
            changes
                .iter()
                .map(|change| change.render())
                .collect::<Vec<String>>()
                .join("\n"),
        )
    }
}

/// Reads and parses one `heddle_diff` argument: confined to the working
/// directory, then read and parsed with the CLI's `{arg}: {error}` wording.
fn diff_project_argument(raw: &str) -> Result<heddle_sb3::Project, String> {
    let path = resolve_inside_cwd(raw, "diff")?;
    let bytes = std::fs::read(&path).map_err(|error| format!("{raw}: {error}"))?;
    heddle_sb3::Sb3::project_from_bytes(&bytes).map_err(|error| format!("{raw}: {error}"))
}

fn heddle_bench(args: Option<&Value>) -> Value {
    let path = match string_argument(args, "path") {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };
    let manifest_arg = match string_argument(args, "manifest") {
        Ok(manifest) => manifest,
        Err(message) => return tool_error(&message),
    };
    let vm = match bool_argument(args, "vm", false) {
        Ok(value) => value,
        Err(message) => return tool_error(&message),
    };
    let Some(path) = path else {
        return tool_error("argument path is required");
    };
    let steps = match steps_argument(args) {
        Ok(steps) => steps,
        Err(message) => return tool_error(&message),
    };
    let resolved = match resolve_inside_cwd(path, "bench") {
        Ok(path) => path,
        Err(message) => return tool_error(&message),
    };
    let extension = resolved
        .extension()
        .and_then(|extension| extension.to_str());
    // Like `heddle_run` minus the .sb3 case: bench compares compiles of
    // source, so a directory is the root and an .hd file builds from its parent.
    let root = if resolved.is_dir() {
        resolved.clone()
    } else if extension == Some("hd") {
        resolved
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    } else {
        return tool_error(&format!("`{path}` is not a directory or an .hd file"));
    };
    let manifest_path = match manifest_arg {
        Some(manifest) => match resolve_inside_cwd(manifest, "bench") {
            Ok(path) => Some(path),
            Err(message) => return tool_error(&message),
        },
        None => None,
    };
    let (sources, manifest) = match collect_sources_and_manifest(&root, manifest_path.as_deref()) {
        Ok(collected) => collected,
        Err(message) => return tool_error(&message),
    };
    let report = match bench_sources(&sources, &manifest, true, vm, steps) {
        Ok(report) => report,
        Err(error) => return tool_error(&build_error_text(error, &sources)),
    };

    let mut value = json!({
        "input": path,
        "blocks": report.blocks,
        "raw_blocks": report.raw_blocks,
        "folded": report.folded,
        "simplified": report.simplified,
        "hoisted": report.hoisted,
        "pruned": report.pruned,
    });
    if let Some(trace) = &report.optimised_vm {
        if let Ok(trace) = serde_json::to_value(trace) {
            value["optimised"] = trace;
        }
    }
    if let Some(trace) = &report.raw_vm {
        if let Ok(trace) = serde_json::to_value(trace) {
            value["raw"] = trace;
        }
    }
    match serde_json::to_string_pretty(&value) {
        Ok(text) => tool_ok(text),
        Err(error) => tool_error(&format!("{error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::serve;
    use serde_json::{Value, json};
    use std::io::Cursor;

    /// Runs NDJSON lines (a blank line is skipped by the server) to EOF and
    /// returns the exit code plus the parsed response lines.
    fn run(lines: &[&str]) -> (i32, Vec<Value>) {
        let mut input = String::new();
        for line in lines {
            input.push_str(line);
            input.push('\n');
        }
        run_input(&input)
    }

    fn run_messages(messages: &[Value]) -> (i32, Vec<Value>) {
        let lines: Vec<String> = messages.iter().map(|message| message.to_string()).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        run(&refs)
    }

    fn run_input(input: &str) -> (i32, Vec<Value>) {
        let mut output = Vec::new();
        let code = serve(Cursor::new(input.as_bytes()), &mut output).expect("serve");
        let text = String::from_utf8(output).expect("utf8 output");
        let responses = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect();
        (code, responses)
    }

    fn call(id: i32, name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        })
    }

    fn tool_text(response: &Value) -> &str {
        response["result"]["content"][0]["text"]
            .as_str()
            .expect("text content")
    }

    #[test]
    fn initialize_echoes_supported_version_and_server_info() {
        let (code, responses) = run_messages(&[
            json!({
                "jsonrpc": "2.0",
                "id": "init-1",
                "method": "initialize",
                "params": {"protocolVersion": "2024-11-05"},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": {"protocolVersion": "1999-01-01"},
            }),
        ]);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 2);
        // The id is echoed exactly, preserving its type.
        assert_eq!(responses[0]["id"], "init-1");
        assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(
            responses[0]["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert_eq!(responses[0]["result"]["serverInfo"]["name"], "heddle-mcp");
        assert_eq!(
            responses[0]["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        // An unsupported requested version falls back to the default.
        assert_eq!(responses[1]["result"]["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn tools_list_has_exactly_check_format_build_run_diff_and_bench() {
        let (code, responses) = run_messages(&[json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/list"
        })]);
        assert_eq!(code, 0);
        let tools = responses[0]["result"]["tools"]
            .as_array()
            .expect("tools array");
        assert_eq!(tools.len(), 6);
        assert_eq!(tools[0]["name"], "heddle_check");
        assert_eq!(tools[1]["name"], "heddle_format");
        assert_eq!(tools[2]["name"], "heddle_build");
        assert_eq!(tools[3]["name"], "heddle_run");
        assert_eq!(tools[4]["name"], "heddle_diff");
        assert_eq!(tools[5]["name"], "heddle_bench");
        let check_schema = &tools[0]["inputSchema"];
        assert_eq!(check_schema["type"], "object");
        assert!(check_schema["properties"]["text"].is_object());
        assert!(check_schema["properties"]["path"].is_object());
        let format_schema = &tools[1]["inputSchema"];
        assert_eq!(format_schema["required"], json!(["text"]));
        assert!(format_schema["properties"]["text"].is_object());
        let build_schema = &tools[2]["inputSchema"];
        assert_eq!(build_schema["required"], json!(["path"]));
        for key in ["path", "out", "manifest", "optimize", "hoist"] {
            assert!(build_schema["properties"][key].is_object(), "{key}");
        }
        let run_schema = &tools[3]["inputSchema"];
        assert_eq!(run_schema["required"], json!(["path"]));
        for key in ["path", "steps", "manifest", "optimize", "hoist"] {
            assert!(run_schema["properties"][key].is_object(), "{key}");
        }
        assert_eq!(run_schema["properties"]["steps"]["maximum"], json!(1000000));
        let diff_schema = &tools[4]["inputSchema"];
        assert_eq!(diff_schema["required"], json!(["a", "b"]));
        for key in ["a", "b"] {
            assert!(diff_schema["properties"][key].is_object(), "{key}");
        }
        let bench_schema = &tools[5]["inputSchema"];
        assert_eq!(bench_schema["required"], json!(["path"]));
        for key in ["path", "steps", "vm", "manifest"] {
            assert!(bench_schema["properties"][key].is_object(), "{key}");
        }
        assert_eq!(
            bench_schema["properties"]["steps"]["maximum"],
            json!(1000000)
        );
    }

    #[test]
    fn format_formats_a_snippet_and_is_idempotent() {
        let messy = "module demo\nfn f() -> f64 {1}\n";
        let (code, responses) = run_messages(&[call(1, "heddle_format", json!({"text": messy}))]);
        assert_eq!(code, 0);
        assert_eq!(responses[0]["result"]["isError"], false);
        let formatted = tool_text(&responses[0]).to_owned();
        assert_ne!(formatted, messy);
        assert!(formatted.contains("fn f() -> f64 {"), "{formatted}");

        let (_, again) = run_messages(&[call(1, "heddle_format", json!({"text": formatted}))]);
        assert_eq!(tool_text(&again[0]), formatted);
    }

    #[test]
    fn check_clean_snippet_reports_no_errors() {
        let (code, responses) = run_messages(&[call(
            1,
            "heddle_check",
            json!({"text": "module demo\nfn f() -> f64 { 1 }\n"}),
        )]);
        assert_eq!(code, 0);
        assert_eq!(responses[0]["result"]["isError"], false);
        assert_eq!(tool_text(&responses[0]), "no errors");
    }

    #[test]
    fn check_broken_snippet_reports_a_diagnostic() {
        let (code, responses) = run_messages(&[call(
            1,
            "heddle_check",
            json!({"text": "module demo\nfn f() -> f64 { \"?\" }\n"}),
        )]);
        assert_eq!(code, 0);
        // Diagnostics are the payload, so the call itself did not fail.
        assert_eq!(responses[0]["result"]["isError"], false);
        let text = tool_text(&responses[0]);
        assert!(text.contains("error"), "expected a diagnostic, got: {text}");
    }

    #[test]
    fn check_without_text_or_path_is_a_tool_error() {
        let (_, responses) = run_messages(&[call(1, "heddle_check", json!({}))]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(tool_text(&responses[0]).contains("provide text or path"));
    }

    #[test]
    fn unknown_tool_is_a_tool_error_not_a_protocol_error() {
        let (_, responses) = run_messages(&[call(7, "heddle_nope", json!({}))]);
        assert_eq!(responses[0]["id"], 7);
        assert!(responses[0]["error"].is_null(), "{:?}", responses[0]);
        assert_eq!(responses[0]["result"]["isError"], true);
        let text = tool_text(&responses[0]);
        assert!(text.contains("unknown tool"), "{text}");
        for name in [
            "heddle_check",
            "heddle_format",
            "heddle_build",
            "heddle_run",
            "heddle_diff",
            "heddle_bench",
        ] {
            assert!(text.contains(name), "{text}");
        }
    }

    #[test]
    fn unknown_method_is_a_json_rpc_error() {
        let (_, responses) = run_messages(&[json!({
            "jsonrpc": "2.0", "id": 3, "method": "resources/list"
        })]);
        assert_eq!(responses[0]["id"], 3);
        assert_eq!(responses[0]["error"]["code"], -32601);
    }

    #[test]
    fn notification_gets_no_response() {
        let (code, responses) = run_messages(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
        ]);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[1]["id"], 2);
        assert_eq!(responses[1]["result"], json!({}));
    }

    #[test]
    fn oversized_line_is_a_parse_error_and_the_loop_continues() {
        // The capped first read is a parse error, the leftover bytes plus
        // newline are a second parse error, then a normal request answers.
        let mut input = "x".repeat(super::MAX_LINE_BYTES + 2);
        input.push('\n');
        let ping = json!({"jsonrpc": "2.0", "id": 9, "method": "ping"}).to_string();
        input.push_str(&ping);
        input.push('\n');
        let (code, responses) = run_input(&input);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 3);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[1]["error"]["code"], -32700);
        assert_eq!(responses[2]["id"], 9);
        assert_eq!(responses[2]["result"], json!({}));
    }

    #[test]
    fn check_path_outside_current_dir_is_rejected() {
        let outside = std::env::temp_dir();
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_check",
            json!({"path": outside.to_string_lossy()}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(tool_text(&responses[0]).contains("inside the current working directory"));
    }

    #[test]
    fn check_path_inside_current_dir_is_accepted() {
        // The test process runs in the crate directory, so "." is inside it.
        let (_, responses) = run_messages(&[call(1, "heddle_check", json!({"path": "."}))]);
        assert_eq!(responses[0]["result"]["isError"], false);
    }

    #[test]
    fn malformed_line_is_a_parse_error_and_the_loop_continues() {
        let ping = json!({"jsonrpc": "2.0", "id": 9, "method": "ping"}).to_string();
        let (code, responses) = run(&["", "{not json", &ping]);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], Value::Null);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[1]["id"], 9);
        assert_eq!(responses[1]["result"], json!({}));
    }

    const HELLO_SOURCE: &str = "sprite Cat {\n    costume \"costume1\"\n\n    fn drift(steps: f64) {\n        change_x(steps)\n    }\n\n    when flag {\n        say(\"hello from heddle\")\n        drift(2.0)\n    }\n}\n";

    /// Like `HELLO_SOURCE`, but drifts by 10 so the traced x is exact.
    const RUN_SOURCE: &str = "sprite Cat {\n    costume \"costume1\"\n\n    fn drift(steps: f64) {\n        change_x(steps)\n    }\n\n    when flag {\n        say(\"hello from heddle\")\n        drift(10.0)\n    }\n}\n";

    /// Creates a tiny project under `target/` in the crate (working) directory and
    /// returns `(relative path for the tool, absolute dir)`.
    fn temp_project(tag: &str, source: &str) -> (String, std::path::PathBuf) {
        let relative = format!("target/mcp-build-test-{tag}-{}", std::process::id());
        let dir = std::env::current_dir().expect("cwd").join(&relative);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create project dir");
        std::fs::write(dir.join("main.hd"), source).expect("write main.hd");
        (relative, dir)
    }

    fn cleanup(dir: &std::path::Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn build_writes_an_sb3_and_source_map() {
        let (relative, dir) = temp_project("ok", HELLO_SOURCE);
        let out_relative = format!("{relative}/out/result.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": out_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert!(
            tool_text(&responses[0]).contains("wrote"),
            "{}",
            tool_text(&responses[0])
        );
        let out = dir.join("out/result.sb3");
        let bytes = std::fs::read(&out).expect("out sb3 exists");
        assert!(bytes.starts_with(b"PK"), "sb3 is a zip");
        assert!(
            dir.join("out/result.sb3.map.json").exists(),
            "source map exists"
        );
        cleanup(&dir);
    }

    #[test]
    fn build_broken_source_is_a_tool_error_with_diagnostics() {
        let (relative, dir) = temp_project("broken", "module demo\nfn f() -> f64 { \"?\" }\n");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": format!("{relative}/out.sb3")}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("error:"),
            "{}",
            tool_text(&responses[0])
        );
        cleanup(&dir);
    }

    #[test]
    fn build_outside_the_working_directory_is_rejected() {
        let (relative, dir) = temp_project("outside", HELLO_SOURCE);
        let outside = std::env::temp_dir().join(format!(
            "heddle-mcp-outside-{}-{}.sb3",
            std::process::id(),
            "test"
        ));
        let _ = std::fs::remove_file(&outside);
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": outside.to_string_lossy()}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("inside the current working directory"),
            "{}",
            tool_text(&responses[0])
        );
        assert!(
            !outside.exists(),
            "nothing written outside the working directory"
        );
        cleanup(&dir);
    }

    #[test]
    fn build_without_a_path_is_a_tool_error() {
        let (_, responses) = run_messages(&[call(1, "heddle_build", json!({}))]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(tool_text(&responses[0]).contains("path"));
    }

    #[test]
    fn build_rejects_non_boolean_flags() {
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": ".", "optimize": "yes"}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("boolean"),
            "{}",
            tool_text(&responses[0])
        );
    }

    #[test]
    fn build_locked_requires_a_fresh_lockfile() {
        let app_source = "module app\n\nuse dep/lib.{answer}\n\nsprite Cat {\n    costume \"costume1\"\n\n    var total: f64 = 0.0\n\n    when flag {\n        total = answer()\n    }\n}\n";
        let (relative, dir) = temp_project("locked", app_source);
        let dep_name = format!("mcp-build-test-locked-dep-{}", std::process::id());
        let dep_dir = dir.parent().expect("project parent").join(&dep_name);
        let _ = std::fs::remove_dir_all(&dep_dir);
        std::fs::create_dir_all(&dep_dir).expect("dep dir");
        std::fs::write(
            dep_dir.join("lib.hd"),
            "module dep/lib\n\nfn answer() -> f64 {\n    42.0\n}\n",
        )
        .expect("dep source");
        std::fs::write(
            dir.join("heddle.json"),
            format!("{{\"dependencies\":{{\"dep\":{{\"path\":\"../{dep_name}\"}}}}}}\n"),
        )
        .expect("app manifest");

        // No lockfile: locked refuses (and writes nothing); the default
        // unlocked build is unaffected.
        let missing_out = format!("{relative}/missing.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": missing_out, "locked": true}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true, "{responses:?}");
        assert!(
            tool_text(&responses[0]).contains("heddle.lock is missing"),
            "{}",
            tool_text(&responses[0])
        );
        assert!(
            !dir.join("missing.sb3").exists(),
            "no output without a lockfile"
        );

        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": format!("{relative}/unlocked.sb3")}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert!(dir.join("unlocked.sb3").exists());

        // A fresh lockfile lets the locked build through.
        let manifest = heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest");
        let fresh = heddle_pkg::lock::resolve(&manifest, &dir, None).expect("resolve");
        std::fs::write(dir.join("heddle.lock"), fresh.to_json()).expect("write lockfile");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": format!("{relative}/locked.sb3"), "locked": true}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert!(dir.join("locked.sb3").exists());

        // Editing the dependency makes the lockfile stale: locked refuses
        // naming the changed package; unlocked still builds.
        std::fs::write(
            dep_dir.join("lib.hd"),
            "module dep/lib\n\nfn answer() -> f64 {\n    43.0\n}\n",
        )
        .expect("edit dep source");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": format!("{relative}/stale.sb3"), "locked": true}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true, "{responses:?}");
        let text = tool_text(&responses[0]);
        assert!(text.contains("heddle.lock is out of date"), "{text}");
        assert!(text.contains("changed: dep"), "{text}");
        assert!(!dir.join("stale.sb3").exists(), "no output when stale");

        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": format!("{relative}/stale.sb3"), "locked": false}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert!(dir.join("stale.sb3").exists());

        // A non-boolean `locked` is a tool error naming the argument.
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "locked": "yes"}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true, "{responses:?}");
        assert!(
            tool_text(&responses[0]).contains("boolean"),
            "{}",
            tool_text(&responses[0])
        );

        cleanup(&dir);
        cleanup(&dep_dir);
    }

    #[test]
    fn build_output_matches_the_driver_pipeline_byte_for_byte() {
        let (relative, dir) = temp_project("parity", HELLO_SOURCE);
        let tool_out_relative = format!("{relative}/tool.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": tool_out_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");

        // The same project through the driver directly (what the CLI now uses).
        let files = heddle_driver::collect_sources(&dir).expect("collect");
        let sources: Vec<heddle_driver::SourceFile> = files
            .iter()
            .map(|path| heddle_driver::SourceFile::read(path).expect("read"))
            .collect();
        let manifest = heddle_driver::discover_manifest(&dir).expect("manifest");
        let built = heddle_driver::build_sources(
            &sources,
            &heddle_driver::BuildOptions {
                optimize: true,
                test_mode: false,
                test_filter: None,
                passes: heddle_driver::passes_from_manifest(&manifest, false),
            },
        )
        .expect("driver build");
        let driver_out = dir.join("driver.sb3");
        built.sb3.write(&driver_out).expect("write driver sb3");

        let tool_bytes = std::fs::read(dir.join("tool.sb3")).expect("tool sb3");
        let driver_bytes = std::fs::read(&driver_out).expect("driver sb3");
        assert_eq!(
            tool_bytes, driver_bytes,
            "MCP and driver builds are byte-identical"
        );
        cleanup(&dir);
    }

    /// Whether the scratch-vm harness dependencies are installed. The gate job
    /// runs `cargo test --workspace` without `npm ci`, and heddle-vmt's own unit
    /// tests never spawn Node; these run tests are the exception, so they skip
    /// there and execute for real in the e2e job after `npm ci`.
    fn vm_harness_ready() -> bool {
        heddle_vmt::harness_dir()
            .ok()
            .is_some_and(|dir| dir.join("node_modules").join("scratch-vm").exists())
    }

    fn trace_cat_x(text: &str) -> f64 {
        let trace: Value = serde_json::from_str(text).expect("trace is JSON");
        trace["targets"]["Cat"]["x"]
            .as_f64()
            .expect("Cat x in trace")
    }

    #[test]
    fn run_hd_directory_returns_a_trace() {
        if !vm_harness_ready() {
            eprintln!("skipping: scratch-vm not installed (npm ci in tools/vm-probe)");
            return;
        }
        let (relative, dir) = temp_project("run-hd", RUN_SOURCE);
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_run",
            json!({"path": relative, "steps": 60}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert_eq!(trace_cat_x(tool_text(&responses[0])), 10.0);
        cleanup(&dir);
    }

    #[test]
    fn run_sb3_returns_a_trace() {
        if !vm_harness_ready() {
            eprintln!("skipping: scratch-vm not installed (npm ci in tools/vm-probe)");
            return;
        }
        let (relative, dir) = temp_project("run-sb3", RUN_SOURCE);
        let built_relative = format!("{relative}/built.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": built_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");

        let (_, responses) = run_messages(&[call(
            1,
            "heddle_run",
            json!({"path": format!("{relative}/built.sb3"), "steps": 60}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert_eq!(trace_cat_x(tool_text(&responses[0])), 10.0);
        cleanup(&dir);
    }

    #[test]
    fn run_steps_must_be_a_bounded_non_negative_integer() {
        for steps in [json!("60"), json!(1.5), json!(1000001), json!(-1)] {
            let (_, responses) =
                run_messages(&[call(1, "heddle_run", json!({"path": ".", "steps": steps}))]);
            assert_eq!(
                responses[0]["result"]["isError"], true,
                "steps {steps}: {responses:?}"
            );
            let expected = if steps == json!(1000001) {
                "maximum"
            } else {
                "non-negative integer"
            };
            assert!(tool_text(&responses[0]).contains(expected), "{steps}");
        }
    }

    #[test]
    fn run_missing_path_is_a_tool_error() {
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_run",
            json!({"path": "target/mcp-run-does-not-exist"}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("could not run"),
            "{}",
            tool_text(&responses[0])
        );
    }

    #[test]
    fn run_outside_current_dir_is_rejected() {
        let outside = std::env::temp_dir();
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_run",
            json!({"path": outside.to_string_lossy()}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(tool_text(&responses[0]).contains("inside the current working directory"));
    }

    #[test]
    fn run_bad_extension_is_a_tool_error() {
        let (relative, dir) = temp_project("run-txt", RUN_SOURCE);
        std::fs::write(dir.join("notes.txt"), "not a project").expect("write notes.txt");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_run",
            json!({"path": format!("{relative}/notes.txt")}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("not a directory"),
            "{}",
            tool_text(&responses[0])
        );
        cleanup(&dir);
    }

    /// Builds `source` as a temp project through `heddle_build` and returns the
    /// project dir plus the built file's path relative to the working directory.
    fn built_project(tag: &str, source: &str) -> (std::path::PathBuf, String) {
        let (relative, dir) = temp_project(tag, source);
        let out_relative = format!("{relative}/built.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": relative, "out": out_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        (dir, out_relative)
    }

    #[test]
    fn diff_identical_builds_reports_no_differences() {
        let (dir_a, a_relative) = built_project("diff-same-a", RUN_SOURCE);
        let (dir_b, b_relative) = built_project("diff-same-b", RUN_SOURCE);
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_diff",
            json!({"a": a_relative, "b": b_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert_eq!(tool_text(&responses[0]), "no structural differences");
        cleanup(&dir_a);
        cleanup(&dir_b);
    }

    #[test]
    fn diff_different_builds_reports_the_difference() {
        // The extra handler adds blocks, so the opcode counts differ.
        let variant = RUN_SOURCE.replace(
            "    when flag {\n        say(\"hello from heddle\")\n        drift(10.0)\n    }\n",
            "    when flag {\n        say(\"hello from heddle\")\n        drift(10.0)\n    }\n\n    when flag {\n        say(\"goodbye\")\n    }\n",
        );
        assert_ne!(variant, RUN_SOURCE);
        let (dir_a, a_relative) = built_project("diff-a", RUN_SOURCE);
        let (dir_b, b_relative) = built_project("diff-b", &variant);
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_diff",
            json!({"a": a_relative, "b": b_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        let text = tool_text(&responses[0]);
        assert_ne!(text, "no structural differences", "{text}");
        assert!(text.contains("Cat"), "{text}");
        cleanup(&dir_a);
        cleanup(&dir_b);
    }

    #[test]
    fn diff_unparseable_sb3_is_a_tool_error() {
        let (relative, dir) = temp_project("diff-bad", RUN_SOURCE);
        std::fs::write(dir.join("bad.sb3"), "not a zip").expect("write bad.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_diff",
            json!({"a": format!("{relative}/bad.sb3"), "b": format!("{relative}/bad.sb3")}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        cleanup(&dir);
    }

    #[test]
    fn diff_outside_current_dir_is_rejected() {
        let outside = std::env::temp_dir();
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_diff",
            json!({"a": outside.to_string_lossy(), "b": "x.sb3"}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(tool_text(&responses[0]).contains("inside the current working directory"));
    }

    #[test]
    fn diff_missing_or_non_string_arguments_are_tool_errors() {
        for arguments in [json!({"a": "x.sb3"}), json!({"a": 1, "b": "y.sb3"})] {
            let (_, responses) = run_messages(&[call(1, "heddle_diff", arguments.clone())]);
            assert_eq!(
                responses[0]["result"]["isError"], true,
                "{arguments}: {responses:?}"
            );
        }
    }

    #[test]
    fn bench_without_vm_returns_block_counts() {
        let (relative, dir) = temp_project("bench-plain", RUN_SOURCE);
        let (_, responses) = run_messages(&[call(1, "heddle_bench", json!({"path": relative}))]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        let report: Value = serde_json::from_str(tool_text(&responses[0])).expect("bench JSON");
        let blocks = report["blocks"].as_u64().expect("blocks");
        let raw_blocks = report["raw_blocks"].as_u64().expect("raw_blocks");
        assert!(raw_blocks > 0, "{report}");
        assert!(blocks <= raw_blocks, "{report}");
        assert!(report["optimised"].is_null(), "{report}");
        assert!(report["raw"].is_null(), "{report}");
        cleanup(&dir);
    }

    #[test]
    fn bench_missing_path_is_a_tool_error() {
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_bench",
            json!({"path": "target/mcp-bench-does-not-exist"}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("could not bench"),
            "{}",
            tool_text(&responses[0])
        );
    }

    #[test]
    fn bench_steps_must_be_a_bounded_non_negative_integer() {
        for steps in [json!("60"), json!(1.5), json!(1000001), json!(-1)] {
            let (_, responses) = run_messages(&[call(
                1,
                "heddle_bench",
                json!({"path": ".", "steps": steps}),
            )]);
            assert_eq!(
                responses[0]["result"]["isError"], true,
                "steps {steps}: {responses:?}"
            );
            let expected = if steps == json!(1000001) {
                "maximum"
            } else {
                "non-negative integer"
            };
            assert!(tool_text(&responses[0]).contains(expected), "{steps}");
        }
    }

    #[test]
    fn bench_outside_current_dir_is_rejected() {
        let outside = std::env::temp_dir();
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_bench",
            json!({"path": outside.to_string_lossy()}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(tool_text(&responses[0]).contains("inside the current working directory"));
    }

    #[test]
    fn bench_sb3_input_is_a_tool_error() {
        let (dir, built_relative) = built_project("bench-sb3", RUN_SOURCE);
        let (_, responses) =
            run_messages(&[call(1, "heddle_bench", json!({"path": built_relative}))]);
        assert_eq!(responses[0]["result"]["isError"], true);
        assert!(
            tool_text(&responses[0]).contains("not a directory"),
            "{}",
            tool_text(&responses[0])
        );
        cleanup(&dir);
    }

    #[test]
    fn build_check_and_bench_resolve_a_path_dependency() {
        let (dep_relative, dep_dir) = temp_project(
            "dep-lib",
            "module dep/lib\nfn answer() -> f64 {\n    42.0\n}\n",
        );
        let app_source = "module app\nuse dep/lib.{answer}\nsprite Cat {\n    costume \"costume1\"\n\n    var total: f64 = 0.0\n\n    when flag {\n        total = answer()\n    }\n}\n";
        let (app_relative, app_dir) = temp_project("dep-app", app_source);
        let dep_basename = dep_relative.rsplit('/').next().expect("dep basename");
        std::fs::write(
            app_dir.join("heddle.json"),
            format!("{{\"dependencies\":{{\"dep\":{{\"path\":\"../{dep_basename}\"}}}}}}"),
        )
        .expect("write app heddle.json");

        let (_, responses) =
            run_messages(&[call(1, "heddle_check", json!({"path": app_relative}))]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert_eq!(tool_text(&responses[0]), "no errors");

        let out_relative = format!("{app_relative}/out.sb3");
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_build",
            json!({"path": app_relative, "out": out_relative}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        assert!(app_dir.join("out.sb3").exists(), "built .sb3 exists");

        let (_, responses) =
            run_messages(&[call(1, "heddle_bench", json!({"path": app_relative}))]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        let report: Value = serde_json::from_str(tool_text(&responses[0])).expect("bench JSON");
        assert!(report["blocks"].as_u64().expect("blocks") > 0, "{report}");

        cleanup(&app_dir);
        cleanup(&dep_dir);
    }

    #[test]
    fn dependency_outside_current_dir_is_rejected_by_all_path_tools() {
        let outside_dir =
            std::env::temp_dir().join(format!("heddle-mcp-dep-escape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside_dir);
        std::fs::create_dir_all(&outside_dir).expect("create outside dep dir");
        std::fs::write(
            outside_dir.join("lib.hd"),
            "module dep/lib\nfn secret_answer() -> f64 {\n    42.0\n}\n",
        )
        .expect("write outside lib.hd");
        let app_source = "module app\nuse dep/lib.{secret_answer}\nsprite Cat {\n    costume \"costume1\"\n\n    var total: f64 = 0.0\n\n    when flag {\n        total = secret_answer()\n    }\n}\n";
        let (app_relative, app_dir) = temp_project("dep-escape-app", app_source);
        std::fs::write(
            app_dir.join("heddle.json"),
            json!({"dependencies": {"dep": {"path": outside_dir.to_string_lossy().into_owned()}}})
                .to_string(),
        )
        .expect("write app heddle.json");

        for (tool, arguments) in [
            ("heddle_check", json!({"path": app_relative})),
            (
                "heddle_build",
                json!({"path": app_relative, "out": format!("{app_relative}/out.sb3")}),
            ),
            ("heddle_run", json!({"path": app_relative})),
            ("heddle_bench", json!({"path": app_relative})),
        ] {
            let (_, responses) = run_messages(&[call(1, tool, arguments.clone())]);
            assert_eq!(
                responses[0]["result"]["isError"], true,
                "{tool} {arguments}: {responses:?}"
            );
            let text = tool_text(&responses[0]);
            assert!(
                text.contains("outside the working directory"),
                "{tool} {arguments}: {text}"
            );
            assert!(!text.contains("secret_answer"), "{tool}: {text}");
        }
        assert!(
            !app_dir.join("out.sb3").exists(),
            "escape dep must not build"
        );
        cleanup(&app_dir);
        cleanup(&outside_dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_source_file_outside_current_dir_is_rejected() {
        let outside_file = std::env::temp_dir().join(format!(
            "heddle-mcp-symlink-escape-{}.hd",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&outside_file);
        std::fs::write(
            &outside_file,
            "module linked\nfn f() -> f64 {\n    1.0\n}\n",
        )
        .expect("write outside file");
        let (app_relative, app_dir) = temp_project(
            "symlink-escape-app",
            "module app\nfn g() -> f64 {\n    0.0\n}\n",
        );
        std::fs::remove_file(app_dir.join("main.hd")).expect("remove main.hd");
        std::os::unix::fs::symlink(&outside_file, app_dir.join("linked.hd"))
            .expect("symlink outside source into app");

        for (tool, arguments) in [
            ("heddle_check", json!({"path": app_relative})),
            (
                "heddle_build",
                json!({"path": app_relative, "out": format!("{app_relative}/out.sb3")}),
            ),
        ] {
            let (_, responses) = run_messages(&[call(1, tool, arguments.clone())]);
            assert_eq!(
                responses[0]["result"]["isError"], true,
                "{tool}: {responses:?}"
            );
            let text = tool_text(&responses[0]);
            assert!(
                text.contains("outside the working directory"),
                "{tool}: {text}"
            );
        }
        cleanup(&app_dir);
        let _ = std::fs::remove_file(&outside_file);
    }

    #[test]
    fn bench_with_vm_returns_both_measurements() {
        if !vm_harness_ready() {
            eprintln!("skipping: scratch-vm not installed (npm ci in tools/vm-probe)");
            return;
        }
        let (relative, dir) = temp_project("bench-vm", RUN_SOURCE);
        let (_, responses) = run_messages(&[call(
            1,
            "heddle_bench",
            json!({"path": relative, "vm": true, "steps": 60}),
        )]);
        assert_eq!(responses[0]["result"]["isError"], false, "{responses:?}");
        let text = tool_text(&responses[0]);
        assert!(text.contains("\"optimised\""), "{text}");
        assert!(text.contains("\"raw\""), "{text}");
        cleanup(&dir);
    }
}
