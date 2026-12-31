//! Incremental compilation driver and query database.
//!
//! For now this crate owns the pieces that touch the outside world: reading files,
//! collecting them, and turning spans into rendered diagnostics. The incremental query
//! database (salsa) lands in M8; keeping I/O here means the compiler crates stay pure.

pub mod line_index;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use heddle_hir::{Analysis, ParsedSource, Source as HirSource, analyze, analyze_parsed};
use heddle_syntax::{SyntaxError, SyntaxNode, format, parse};

pub use line_index::LineIndex;

/// A source file read from disk.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Path as the user referred to it.
    pub path: PathBuf,
    /// File contents.
    pub text: String,
}

impl SourceFile {
    /// Reads a file.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error if the file cannot be read as UTF-8.
    pub fn read(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let text = fs::read_to_string(&path)?;
        Ok(Self { path, text })
    }
}

/// A diagnostic attached to a file and a span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// File the span belongs to.
    pub path: PathBuf,
    /// Byte range.
    pub span: heddle_syntax::Span,
    /// What went wrong.
    pub message: String,
}

impl Diagnostic {
    /// Renders the diagnostic as `path:line:col: error: message`.
    #[must_use]
    pub fn render(&self, text: &str) -> String {
        let (line, column) = LineIndex::new(text).line_col(text, self.span.start());
        format!(
            "{}:{line}:{column}: error: {}",
            self.path.display(),
            self.message
        )
    }
}

fn diagnostics(path: &Path, text: &str) -> Vec<Diagnostic> {
    parse(text)
        .errors()
        .iter()
        .map(|error| to_diagnostic(path, error))
        .collect()
}

fn to_diagnostic(path: &Path, error: &SyntaxError) -> Diagnostic {
    Diagnostic {
        path: path.to_path_buf(),
        span: error.span,
        message: error.message.clone(),
    }
}

/// Parses and checks a single file, returning diagnostics in source order.
///
/// # Errors
///
/// Returns the underlying I/O error if the file cannot be read.
pub fn check_file(path: impl AsRef<Path>) -> io::Result<Vec<Diagnostic>> {
    let file = SourceFile::read(path)?;
    Ok(diagnostics(&file.path, &file.text))
}

/// Parses and checks in-memory source as if it were the file at `path`,
/// returning diagnostics in source order.
///
/// Editors use this on unsaved document contents, so it never touches the filesystem.
#[must_use]
pub fn check_text(path: impl AsRef<Path>, text: &str) -> Vec<Diagnostic> {
    diagnostics(path.as_ref(), text)
}

/// Runs whole-project HIR analysis over already-loaded source files.
#[must_use]
pub fn analyze_files(files: &[SourceFile]) -> Analysis {
    let sources: Vec<HirSource<'_>> = files
        .iter()
        .map(|file| HirSource {
            path: file.path.to_str().unwrap_or(""),
            text: &file.text,
        })
        .collect();
    analyze(&sources)
}

/// One cached syntax tree plus the text it was parsed from.
#[derive(Debug)]
struct CachedParse {
    text: String,
    root: SyntaxNode,
    errors: Vec<SyntaxError>,
}

/// Caches each file's parsed syntax tree by path and text so an edit re-parses only the
/// files whose path is new or whose text changed.
///
/// The resolver and type checker still run over every supplied root; only parsing is
/// skipped for unchanged files.
#[derive(Debug, Default)]
pub struct ParseCache {
    entries: BTreeMap<PathBuf, CachedParse>,
    parses: usize,
}

impl ParseCache {
    /// Creates an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses new or changed files, reuses the cached trees for unchanged files, drops
    /// entries no longer in `files`, and analyses all files in order.
    pub fn analyze(&mut self, files: &[SourceFile]) -> Analysis {
        for file in files {
            let unchanged = self
                .entries
                .get(&file.path)
                .is_some_and(|cached| cached.text == file.text);
            if unchanged {
                continue;
            }
            let parsed = parse(&file.text);
            let errors = parsed.errors().to_vec();
            self.entries.insert(
                file.path.clone(),
                CachedParse {
                    text: file.text.clone(),
                    root: parsed.syntax(),
                    errors,
                },
            );
            self.parses += 1;
        }

        let paths: BTreeSet<&PathBuf> = files.iter().map(|file| &file.path).collect();
        self.entries.retain(|path, _| paths.contains(path));

        let parsed: Vec<ParsedSource<'_>> = files
            .iter()
            .filter_map(|file| {
                let cached = self.entries.get(&file.path)?;
                Some(ParsedSource {
                    path: file.path.to_str().unwrap_or(""),
                    root: cached.root.clone(),
                    errors: &cached.errors,
                })
            })
            .collect();
        analyze_parsed(&parsed)
    }

    /// Number of file parses this cache has performed.
    #[must_use]
    pub fn parse_count(&self) -> usize {
        self.parses
    }
}

/// Turns an analysis's diagnostics into file-attached diagnostics, in source order.
#[must_use]
pub fn diagnostics_from_analysis(files: &[SourceFile], analysis: &Analysis) -> Vec<Diagnostic> {
    analysis
        .diagnostics
        .iter()
        .filter_map(|diagnostic| {
            let file = files.get(diagnostic.file)?;
            Some(Diagnostic {
                path: file.path.clone(),
                span: diagnostic.span,
                message: diagnostic.message.clone(),
            })
        })
        .collect()
}

/// Parses and checks every `.hd` file under `root` as one project, returning
/// diagnostics in file and source order.
///
/// # Errors
///
/// Returns the first I/O error encountered while walking or reading files.
pub fn check_workspace(root: impl AsRef<Path>) -> io::Result<Vec<Diagnostic>> {
    check_workspace_with(root, &BTreeMap::new())
}

/// Like [`check_workspace`], but uses `overrides` (keyed by path) instead of the
/// contents on disk for matching files, so unsaved editor buffers participate in
/// the whole-project analysis.
///
/// # Errors
///
/// Returns the first I/O error encountered while walking or reading files.
pub fn check_workspace_with(
    root: impl AsRef<Path>,
    overrides: &BTreeMap<PathBuf, String>,
) -> io::Result<Vec<Diagnostic>> {
    let checked = check_workspace_files_with(root, overrides)?;
    Ok(checked
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect())
}

/// Like [`check_workspace_with`], but keeps each file's text and diagnostics grouped
/// per file so an editor can publish a diagnostic list per document.
///
/// # Errors
///
/// Returns the first I/O error encountered while walking or reading files.
pub fn check_workspace_files_with(
    root: impl AsRef<Path>,
    overrides: &BTreeMap<PathBuf, String>,
) -> io::Result<Vec<(SourceFile, Vec<Diagnostic>)>> {
    let paths = collect_sources(root)?;
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let text = match override_text(&path, overrides) {
            Some(text) => text.to_owned(),
            None => fs::read_to_string(&path)?,
        };
        files.push(SourceFile { path, text });
    }
    let analysis = analyze_files(&files);
    let mut by_path: BTreeMap<PathBuf, Vec<Diagnostic>> = BTreeMap::new();
    for diagnostic in diagnostics_from_analysis(&files, &analysis) {
        by_path
            .entry(diagnostic.path.clone())
            .or_default()
            .push(diagnostic);
    }
    Ok(files
        .into_iter()
        .map(|file| {
            let diagnostics = by_path.remove(&file.path).unwrap_or_default();
            (file, diagnostics)
        })
        .collect())
}

fn override_text<'a>(path: &Path, overrides: &'a BTreeMap<PathBuf, String>) -> Option<&'a str> {
    if let Some(text) = overrides.get(path) {
        return Some(text);
    }
    let canonical = fs::canonicalize(path).ok()?;
    overrides.iter().find_map(|(key, text)| {
        let key_canonical = fs::canonicalize(key).ok()?;
        (key_canonical == canonical).then_some(text.as_str())
    })
}

/// Formats a file's contents without writing.
#[must_use]
pub fn formatted(text: &str) -> String {
    format(text)
}

/// Deepest directory nesting [`collect_sources`] will walk below its root.
const MAX_WALK_DEPTH: usize = 32;
/// Most entries (directories and files together) [`collect_sources`] will visit.
const MAX_WALK_ENTRIES: usize = 20_000;
/// Most `.hd` files [`collect_sources`] will return for one root.
const MAX_SOURCE_FILES: usize = 2_000;
/// Largest single `.hd` file [`collect_sources`] accepts, in bytes.
const MAX_SOURCE_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Largest total size of the `.hd` files under one root, in bytes.
const MAX_SOURCE_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Bounds for one [`collect_sources`] walk (see [`collect_sources_with_limits`]).
#[derive(Debug, Clone, Copy)]
struct CollectLimits {
    max_depth: usize,
    max_entries: usize,
    max_files: usize,
    max_file_bytes: u64,
    max_total_bytes: u64,
}

impl Default for CollectLimits {
    fn default() -> Self {
        Self {
            max_depth: MAX_WALK_DEPTH,
            max_entries: MAX_WALK_ENTRIES,
            max_files: MAX_SOURCE_FILES,
            max_file_bytes: MAX_SOURCE_FILE_BYTES,
            max_total_bytes: MAX_SOURCE_TOTAL_BYTES,
        }
    }
}

/// Counters threaded through one bounded walk.
#[derive(Default)]
struct WalkState {
    entries: usize,
    files: usize,
    total_bytes: u64,
}

fn limit_error(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Recursively collects `.hd` files under `root`.
///
/// Directories that never hold source (`target`, `.git`, `node_modules`, `dist`) are
/// skipped, so running a command at a repository root stays fast. The walk is
/// bounded (depth, visited entries, file count and sizes; see the `MAX_*`
/// constants) so a hostile or stray root — a filesystem root or a huge tree
/// named by a manifest dependency — fails fast instead of walking a whole disk.
///
/// # Errors
///
/// Returns the first I/O error encountered while walking, or an
/// [`io::ErrorKind::InvalidData`] error when a walk limit is exceeded.
pub fn collect_sources(root: impl AsRef<Path>) -> io::Result<Vec<PathBuf>> {
    collect_sources_with_limits(root.as_ref(), CollectLimits::default())
}

fn skip_dir(name: &str) -> bool {
    matches!(
        name,
        "target" | ".git" | "node_modules" | "dist" | ".heddle"
    )
}

/// [`collect_sources`] with explicit limits, so tests can exercise each cap
/// with small fixtures instead of huge trees.
fn collect_sources_with_limits(root: &Path, limits: CollectLimits) -> io::Result<Vec<PathBuf>> {
    fn check_file_size(
        path: &Path,
        root: &Path,
        limits: CollectLimits,
        state: &mut WalkState,
    ) -> io::Result<()> {
        let len = fs::metadata(path)?.len();
        if len > limits.max_file_bytes {
            return Err(limit_error(format!(
                "source file too large: {} ({} bytes, limit {} bytes)",
                path.display(),
                len,
                limits.max_file_bytes
            )));
        }
        state.total_bytes = state.total_bytes.saturating_add(len);
        if state.total_bytes > limits.max_total_bytes {
            return Err(limit_error(format!(
                "total source size too large under {} (limit {} bytes)",
                root.display(),
                limits.max_total_bytes
            )));
        }
        Ok(())
    }

    fn walk(
        dir: &Path,
        depth: usize,
        root: &Path,
        limits: CollectLimits,
        state: &mut WalkState,
        out: &mut Vec<PathBuf>,
    ) -> io::Result<()> {
        let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|entry| entry.path());

        for entry in entries {
            state.entries += 1;
            if state.entries > limits.max_entries {
                return Err(limit_error(format!(
                    "too many entries under {} (limit {})",
                    root.display(),
                    limits.max_entries
                )));
            }
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                if !skip_dir(&entry.file_name().to_string_lossy()) {
                    if depth + 1 > limits.max_depth {
                        return Err(limit_error(format!(
                            "directory nesting too deep under {} (limit {})",
                            root.display(),
                            limits.max_depth
                        )));
                    }
                    walk(&path, depth + 1, root, limits, state, out)?;
                }
            } else if path.extension().is_some_and(|ext| ext == "hd") {
                state.files += 1;
                if state.files > limits.max_files {
                    return Err(limit_error(format!(
                        "too many files under {} (limit {})",
                        root.display(),
                        limits.max_files
                    )));
                }
                check_file_size(&path, root, limits, state)?;
                out.push(path);
            }
        }
        Ok(())
    }

    if root.is_file() {
        let mut state = WalkState::default();
        check_file_size(root, root, limits, &mut state)?;
        return Ok(vec![root.to_path_buf()]);
    }
    let mut out = Vec::new();
    let mut state = WalkState::default();
    walk(root, 0, root, limits, &mut state, &mut out)?;
    Ok(out)
}

/// Options for [`build_sources`].
#[derive(Debug, Clone)]
pub struct BuildOptions {
    /// Fold constants, apply algebraic identities, and drop constant branches.
    pub optimize: bool,
    /// Emit the `test` blocks (with the assertion harness) and nothing else.
    pub test_mode: bool,
    /// Run only the tests whose name contains this substring.
    pub test_filter: Option<String>,
    /// Which IR passes to run after code generation.
    pub passes: heddle_opt::Passes,
}

/// One `test` block in a built project: what to report and how long it may run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltTest {
    /// The name the test records in `heddle_tests_run`.
    pub name: String,
    /// Steps the test declared with `steps N`, or `None` for the default.
    pub steps: Option<u32>,
}

/// A compiled project, before anything is written to disk.
#[derive(Debug)]
pub struct BuiltProject {
    /// The project, ready to write.
    pub sb3: heddle_sb3::Sb3,
    /// The source map, already serialised.
    pub map_json: String,
    /// Number of blocks emitted.
    pub blocks: usize,
    /// What code generation's optimiser did.
    pub stats: heddle_codegen::Stats,
    /// Expressions moved out of loops by the IR pass.
    pub hoisted: u64,
    /// Private variables and lists dropped by the IR pass.
    pub pruned: u64,
    /// The `test` blocks selected by the filter, in source order.
    pub tests: Vec<BuiltTest>,
}

/// Why [`build_sources`] stopped.
#[derive(Debug)]
pub enum BuildError {
    /// Analysis or code generation diagnostics, each attached to its file.
    Diagnostics(Vec<Diagnostic>),
    /// Plain failure messages (no test matched, unknown manifest marks).
    Messages(Vec<String>),
}

/// Builds the IR pass configuration from a manifest.
#[must_use]
pub fn passes_from_manifest(manifest: &heddle_pkg::Manifest, hoist: bool) -> heddle_opt::Passes {
    let mut private_variables = heddle_opt::PrivateVariables::new();
    for (target, variable) in manifest.private_variables() {
        private_variables.insert(target, variable);
    }
    let mut private_lists = heddle_opt::PrivateLists::new();
    for (target, list) in manifest.private_lists() {
        private_lists.insert(target, list);
    }
    heddle_opt::Passes {
        hoist,
        private_variables,
        private_lists,
    }
}

/// Adds `message` unless the same diagnostic was already recorded.
fn push_unique(messages: &mut Vec<String>, message: String) {
    if !messages.contains(&message) {
        messages.push(message);
    }
}

/// Manifest marks that name no target, variable or list in the compiled project.
///
/// A typo in `private_variables` or `private_lists` must not silently leave a declaration
/// public, so every mark is checked against the emitted targets and their declared names.
#[must_use]
pub fn unknown_manifest_marks(
    project: &heddle_ir::ProjectIr,
    passes: &heddle_opt::Passes,
) -> Vec<String> {
    let mut messages = Vec::new();
    for (target_name, variable_name) in passes.private_variables.iter() {
        let matching_targets: Vec<&heddle_ir::TargetIr> = project
            .targets
            .iter()
            .filter(|target| target.name == target_name)
            .collect();
        if matching_targets.is_empty() {
            push_unique(
                &mut messages,
                format!("manifest marks unknown target `{target_name}`"),
            );
            continue;
        }
        let declared = matching_targets.iter().any(|target| {
            target
                .variables
                .values()
                .any(|variable| variable.name == variable_name)
        });
        if !declared {
            push_unique(
                &mut messages,
                format!("manifest marks unknown variable `{target_name}.{variable_name}`"),
            );
        }
    }
    for (target_name, list_name) in passes.private_lists.iter() {
        let matching_targets: Vec<&heddle_ir::TargetIr> = project
            .targets
            .iter()
            .filter(|target| target.name == target_name)
            .collect();
        if matching_targets.is_empty() {
            push_unique(
                &mut messages,
                format!("manifest marks unknown target `{target_name}`"),
            );
            continue;
        }
        let declared = matching_targets
            .iter()
            .any(|target| target.lists.values().any(|list| list.name == list_name));
        if !declared {
            push_unique(
                &mut messages,
                format!("manifest marks unknown list `{target_name}.{list_name}`"),
            );
        }
    }
    messages
}

/// Runs the IR pipeline over a compiled project and returns what the passes changed, plus
/// the source map that describes the graph the pipeline emitted.
///
/// The emitter builds the IR directly, so there is nothing to convert on the way in and no
/// fallback for a project the IR cannot represent: the graph a pass rewrites is the graph
/// codegen made. The source map travels on the IR rather than beside it, so a pass can
/// attach a span to a block it creates; after the passes the table is pruned to the blocks
/// that survived, which keeps "one entry per emitted block" true of the file that is written.
pub fn optimize_ir(
    project: &mut heddle_ir::ProjectIr,
    passes: heddle_opt::Passes,
) -> (heddle_opt::PassStats, heddle_ir::SourceMap) {
    let stats = heddle_opt::run(project, passes);
    project.retain_sources();
    (stats, project.source_map.clone())
}

fn selected_tests(tests: &[heddle_hir::TestDef], filter: Option<&str>) -> Vec<BuiltTest> {
    tests
        .iter()
        .filter(|test| heddle_codegen::test_matches_filter(&test.name, filter))
        .map(|test| BuiltTest {
            name: test.name.clone(),
            steps: test.steps,
        })
        .collect()
}

/// Analyses and compiles already-loaded sources into a project without writing anything.
///
/// This is the pipeline `heddle build`/`run`/`test` share (and the MCP `heddle_build`
/// tool): whole-project analysis, the test-filter selection check, code generation, the
/// unknown-manifest-marks check, then the IR passes. It never prints and never touches
/// the filesystem beyond what the caller already read.
///
/// # Errors
///
/// Returns [`BuildError::Diagnostics`] when analysis or code generation produced
/// diagnostics, and [`BuildError::Messages`] for a filter that matches no test or a
/// manifest mark naming nothing in the emitted project.
pub fn build_sources(
    sources: &[SourceFile],
    options: &BuildOptions,
) -> Result<BuiltProject, BuildError> {
    let analysis = analyze_files(sources);
    if !analysis.diagnostics.is_empty() {
        return Err(BuildError::Diagnostics(diagnostics_from_analysis(
            sources, &analysis,
        )));
    }

    if let Some(filter) = &options.test_filter {
        let selected = selected_tests(&analysis.project.tests, Some(filter));
        if !analysis.project.tests.is_empty() && selected.is_empty() {
            return Err(BuildError::Messages(vec![format!(
                "no test name contains `{filter}`"
            )]));
        }
    }

    let parses: Vec<heddle_syntax::Parse> = sources.iter().map(|file| parse(&file.text)).collect();
    let output = heddle_codegen::compile_with(
        &analysis.project,
        &parses,
        heddle_codegen::Options {
            optimize: options.optimize,
            test_mode: options.test_mode,
            test_filter: options.test_filter.clone(),
        },
    );

    if !output.diagnostics.is_empty() {
        return Err(BuildError::Diagnostics(codegen_diagnostics(
            sources,
            &output.diagnostics,
        )));
    }

    let map_files: Vec<String> = sources
        .iter()
        .map(|file| file.path.display().to_string())
        .collect();

    let mut project = output.project;
    let unknown = unknown_manifest_marks(&project, &options.passes);
    if !unknown.is_empty() {
        return Err(BuildError::Messages(unknown));
    }
    let (pass_stats, source_map) = optimize_ir(&mut project, options.passes.clone());
    let blocks = project.block_count();
    let sb3 = heddle_sb3::Sb3 {
        project: project.to_project(),
        assets: output.assets,
    };

    Ok(BuiltProject {
        sb3,
        map_json: source_map.to_json(&map_files),
        blocks,
        stats: output.stats,
        hoisted: pass_stats.hoisted,
        pruned: pass_stats.pruned_variables + pass_stats.pruned_lists,
        tests: selected_tests(&analysis.project.tests, options.test_filter.as_deref()),
    })
}

/// Attaches code generation diagnostics to the source file each one names.
fn codegen_diagnostics(
    sources: &[SourceFile],
    diagnostics: &[heddle_codegen::CodegenDiagnostic],
) -> Vec<Diagnostic> {
    diagnostics
        .iter()
        .filter_map(|diagnostic| {
            let file = sources.get(diagnostic.file)?;
            Some(Diagnostic {
                path: file.path.clone(),
                span: diagnostic.span,
                message: diagnostic.message.clone(),
            })
        })
        .collect()
}

/// What one optimised-vs-unoptimised comparison observed.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchReport {
    /// Blocks in the optimised build, after the IR passes.
    pub blocks: usize,
    /// Blocks the unoptimised compile emitted.
    pub raw_blocks: usize,
    /// Expressions the optimiser replaced by a literal.
    pub folded: u64,
    /// Blocks the optimiser removed by an identity or a constant branch.
    pub simplified: u64,
    /// Expressions the IR passes moved out of loops.
    pub hoisted: u64,
    /// Private variables and lists the IR passes dropped.
    pub pruned: u64,
    /// The optimised build measured in the headless VM, when asked for.
    pub optimised_vm: Option<heddle_vmt::BenchTrace>,
    /// The unoptimised build measured in the headless VM, when asked for.
    pub raw_vm: Option<heddle_vmt::BenchTrace>,
}

/// Compiles `sources` optimised and unoptimised and compares them: block counts and
/// optimiser statistics, and (when `run_vm`) both builds measured in the headless
/// Scratch VM for `steps` runtime steps each. This is the single-root comparison
/// `heddle bench` performs, shared so callers do not reimplement it.
///
/// Diagnostics from the unoptimised compile are ignored, mirroring `heddle bench`,
/// which only fails when the optimised build cannot be produced.
///
/// # Errors
///
/// Returns [`BuildError::Diagnostics`] when analysis or the optimised code generation
/// produced diagnostics, and [`BuildError::Messages`] for a manifest mark naming
/// nothing in the emitted project, a project that cannot be encoded, or a VM
/// benchmark that could not run.
pub fn bench_sources(
    sources: &[SourceFile],
    manifest: &heddle_pkg::Manifest,
    hoist: bool,
    run_vm: bool,
    steps: u32,
) -> Result<BenchReport, BuildError> {
    let analysis = analyze_files(sources);
    if !analysis.diagnostics.is_empty() {
        return Err(BuildError::Diagnostics(diagnostics_from_analysis(
            sources, &analysis,
        )));
    }

    let parses: Vec<heddle_syntax::Parse> = sources.iter().map(|file| parse(&file.text)).collect();
    let mut optimised = heddle_codegen::compile_with(
        &analysis.project,
        &parses,
        heddle_codegen::Options {
            optimize: true,
            test_mode: false,
            test_filter: None,
        },
    );
    let raw = heddle_codegen::compile_with(
        &analysis.project,
        &parses,
        heddle_codegen::Options {
            optimize: false,
            test_mode: false,
            test_filter: None,
        },
    );
    if !optimised.diagnostics.is_empty() {
        return Err(BuildError::Diagnostics(codegen_diagnostics(
            sources,
            &optimised.diagnostics,
        )));
    }

    let passes = passes_from_manifest(manifest, hoist);
    let unknown = unknown_manifest_marks(&optimised.project, &passes);
    if !unknown.is_empty() {
        return Err(BuildError::Messages(unknown));
    }
    let (pass_stats, _) = optimize_ir(&mut optimised.project, passes);

    let (optimised_vm, raw_vm) = if run_vm {
        let encode = |project: &heddle_ir::ProjectIr,
                      assets: &std::collections::BTreeMap<String, Vec<u8>>|
         -> Result<Vec<u8>, BuildError> {
            heddle_sb3::Sb3 {
                project: project.to_project(),
                assets: assets.clone(),
            }
            .to_bytes()
            .map_err(|error| {
                BuildError::Messages(vec![format!("could not encode the project: {error}")])
            })
        };
        let optimised_bench =
            heddle_vmt::bench(&encode(&optimised.project, &optimised.assets)?, steps)
                .map_err(|error| BuildError::Messages(vec![format!("{error}")]))?;
        let raw_bench = heddle_vmt::bench(&encode(&raw.project, &raw.assets)?, steps)
            .map_err(|error| BuildError::Messages(vec![format!("{error}")]))?;
        (Some(optimised_bench), Some(raw_bench))
    } else {
        (None, None)
    };

    Ok(BenchReport {
        blocks: optimised.project.block_count(),
        raw_blocks: raw.blocks,
        folded: optimised.stats.folded,
        simplified: optimised.stats.simplified,
        hoisted: pass_stats.hoisted,
        pruned: pass_stats.pruned_variables + pass_stats.pruned_lists,
        optimised_vm,
        raw_vm,
    })
}

/// The directory a single-root build looks in for `heddle.json` when no manifest was named:
/// the root itself when it is a directory, otherwise its parent, otherwise `.`.
#[must_use]
pub fn manifest_dir_for(root: &Path) -> PathBuf {
    if root.is_dir() {
        root.to_path_buf()
    } else {
        root.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }
}

/// Loads the manifest for a single source root: `heddle.json` in [`manifest_dir_for`],
/// or an empty manifest when there is none.
///
/// # Errors
///
/// Returns the manifest error's message (the same string the CLI prints) when a present
/// manifest cannot be read or parsed.
pub fn discover_manifest(root: &Path) -> Result<heddle_pkg::Manifest, String> {
    heddle_pkg::Manifest::discover(&manifest_dir_for(root)).map_err(|error| error.to_string())
}

/// Normalises `.` and `..` components lexically, without touching the file
/// system, so a dependency written as `app/../vec` collects files as `vec/...`
/// (deterministic and portable, unlike a canonicalised absolute path, whose
/// verbatim `\\?\` form would otherwise leak into diagnostics and source maps).
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut out = PathBuf::new();
    let mut rooted = false;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => {
                rooted = true;
                out.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let last_is_normal =
                    matches!(out.components().next_back(), Some(Component::Normal(_)));
                if last_is_normal {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            Component::Normal(name) => out.push(name),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Whether `path` is a filesystem root: nothing beyond a prefix and the
/// root directory (`C:\` on Windows, `/` on Unix, `\\?\C:\` verbatim).
fn is_filesystem_root(path: &Path) -> bool {
    use std::path::Component;

    let mut components = path.components();
    let first = components.next();
    first.is_some()
        && first
            .is_some_and(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
        && components
            .all(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
}

/// Rejects dependency roots that would make collection walk the whole disk
/// or pull the project itself back in: a filesystem root, or a directory
/// containing (or equal to) the manifest directory — the latter also rejects
/// a self-dependency (`.`), which would just re-collect the project as its
/// own "dependency".
fn validate_dependency_root(
    name: &str,
    resolved: &Path,
    canonical_root: &Path,
    canonical_manifest_dir: &Path,
) -> Result<(), String> {
    if is_filesystem_root(canonical_root) {
        return Err(format!(
            "dependency `{name}`: {} is a filesystem root",
            resolved.display()
        ));
    }
    if canonical_manifest_dir.starts_with(canonical_root) {
        return Err(format!(
            "dependency `{name}`: {} contains the project directory",
            resolved.display()
        ));
    }
    Ok(())
}

/// One dependency's resolved source root, with its origin kind.
///
/// The `registry` flag lets callers apply different confinement to the two
/// kinds: a path root is project-relative configuration, a registry root is
/// operator-configured (the registry directory) and may legitimately live
/// outside the project — or, for the MCP server, outside its working
/// directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDependencyRoot {
    /// The dependency name.
    pub name: String,
    /// The resolved root directory.
    pub root: PathBuf,
    /// Whether this root came from the registry (vs a manifest `path`).
    pub registry: bool,
}

/// Validates a registry package root: it must canonicalise inside the
/// canonical registry root. (The ancestor-of-project rule for path roots
/// does not apply: the registry root is chosen by the operator, and a
/// package under it cannot contain the project unless the project itself
/// lives inside that package directory.)
fn validate_registry_dependency_root(
    name: &str,
    resolved: &Path,
    canonical_root: &Path,
    canonical_registry_root: Option<&Path>,
) -> Result<(), String> {
    if let Some(registry_root) = canonical_registry_root {
        if !canonical_root.starts_with(registry_root) {
            return Err(format!(
                "dependency `{name}`: {} is outside the registry",
                resolved.display()
            ));
        }
    }
    Ok(())
}

/// Resolves the source roots of a manifest's dependencies, with kinds.
///
/// The manifest is resolved by [`heddle_pkg::registry::resolve`] over the
/// optional local registry at `registry` (a directory path; `None` is fine
/// for path-only projects and an error when a registry dependency needs
/// it). Each path dependency resolves against `manifest_dir` (the directory
/// containing `heddle.json`); an absolute dependency path is used as written.
/// Roots come back deduplicated (by canonical identity, keeping the first
/// lexically normalised spelling encountered in dependency-name order) and
/// sorted by root path, so collection order is deterministic.
///
/// # Errors
///
/// Returns the resolver's message (missing registry, version conflict, …),
/// `dependency `<name>`: <path> does not exist` when a dependency directory
/// is missing, `... is not a directory` when it names a file,
/// `... is a filesystem root` for a root path, `... contains the project
/// directory` when a path root contains or equals `manifest_dir`, and
/// `... is outside the registry` when a registry root escapes the registry.
pub fn dependency_roots_detailed(
    manifest: &heddle_pkg::Manifest,
    manifest_dir: &Path,
    registry: Option<&Path>,
) -> Result<Vec<ResolvedDependencyRoot>, String> {
    let local_registry =
        registry.map(|root| heddle_pkg::registry::LocalRegistry::new(root.to_path_buf()));
    let resolution = heddle_pkg::registry::resolve(manifest, manifest_dir, local_registry.as_ref())
        .map_err(|error| error.to_string())?;
    let canonical_registry_root = registry.and_then(|root| fs::canonicalize(root).ok());
    let canonical_manifest_dir =
        fs::canonicalize(manifest_dir).unwrap_or_else(|_| manifest_dir.to_path_buf());
    let mut seen: BTreeMap<PathBuf, ResolvedDependencyRoot> = BTreeMap::new();
    for (name, package) in &resolution.packages {
        let is_registry = matches!(
            package.kind,
            heddle_pkg::registry::ResolvedKind::Registry { .. }
        );
        let resolved = if is_registry {
            package.root.clone()
        } else {
            normalize_lexically(&package.root)
        };
        if !resolved.exists() {
            return Err(format!(
                "dependency `{name}`: {} does not exist",
                resolved.display()
            ));
        }
        if !resolved.is_dir() {
            return Err(format!(
                "dependency `{name}`: {} is not a directory",
                resolved.display()
            ));
        }
        // Canonical identity only deduplicates spellings (`../vec` vs
        // `./../vec` vs a symlink); the returned root keeps the normalised
        // spelling the user wrote, so emitted paths stay portable.
        let key = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
        if is_registry {
            validate_registry_dependency_root(
                name,
                &resolved,
                &key,
                canonical_registry_root.as_deref(),
            )?;
        } else {
            validate_dependency_root(name, &resolved, &key, &canonical_manifest_dir)?;
        }
        seen.entry(key).or_insert(ResolvedDependencyRoot {
            name: name.clone(),
            root: resolved,
            registry: is_registry,
        });
    }
    let mut roots: Vec<ResolvedDependencyRoot> = seen.into_values().collect();
    roots.sort_by(|left, right| {
        left.root
            .cmp(&right.root)
            .then_with(|| left.name.cmp(&right.name))
    });
    roots.dedup_by(|left, right| left.root == right.root);
    Ok(roots)
}

/// Resolves the source roots of a manifest's dependencies.
///
/// See [`dependency_roots_detailed`]; this is the same roots without their
/// kind flags.
pub fn dependency_source_roots(
    manifest: &heddle_pkg::Manifest,
    manifest_dir: &Path,
    registry: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    Ok(dependency_roots_detailed(manifest, manifest_dir, registry)?
        .into_iter()
        .map(|root| root.root)
        .collect())
}

/// Collects `.hd` files under `root` plus every dependency root of
/// `manifest` (path and registry, resolved over the optional registry at
/// `registry`), sorted and deduplicated.
///
/// # Errors
///
/// Returns the first dependency-resolution error from
/// [`dependency_source_roots`] or the first I/O error encountered while
/// walking, as a message string.
pub fn collect_with_dependencies(
    root: &Path,
    manifest: &heddle_pkg::Manifest,
    manifest_dir: &Path,
    registry: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    let mut files =
        collect_sources(root).map_err(|error| format!("{}: {error}", root.display()))?;
    for dep_root in dependency_source_roots(manifest, manifest_dir, registry)? {
        let dep_files = collect_sources(&dep_root)
            .map_err(|error| format!("{}: {error}", dep_root.display()))?;
        files.extend(dep_files);
    }
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::{Diagnostic, LineIndex};
    use heddle_syntax::Span;
    use std::path::PathBuf;

    #[test]
    fn renders_a_span_as_a_file_location() {
        let text = "fn f() {\n  let = 1\n}\n";
        let offset = u32::try_from(text.find("let").expect("needle")).expect("fits");
        let diagnostic = Diagnostic {
            path: PathBuf::from("a.hd"),
            span: Span::new(offset, offset + 3),
            message: "expected an identifier".to_owned(),
        };
        assert_eq!(
            diagnostic.render(text),
            "a.hd:2:3: error: expected an identifier"
        );
    }

    #[test]
    fn index_and_render_agree() {
        let text = "a\nbc\nd";
        let index = LineIndex::new(text);
        assert_eq!(index.line_col(text, 2), (2, 1));
    }

    #[test]
    fn check_text_reports_parse_errors_without_touching_disk() {
        let diagnostics = super::check_text("unsaved.hd", "module demo\nfn f() {\n  let = 1\n}\n");
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].path, PathBuf::from("unsaved.hd"));
        assert!(super::check_text("ok.hd", "module ok\nfn f() -> f64 { 1 }\n").is_empty());
    }

    #[test]
    fn analyze_files_reports_cross_file_type_errors() {
        let files = vec![
            super::SourceFile {
                path: PathBuf::from("a.hd"),
                text: "module a\nuse b.{f}\nfn g() -> f64 {\n f(1)\n}\n".to_owned(),
            },
            super::SourceFile {
                path: PathBuf::from("b.hd"),
                text: "module b\nfn f() {}\n".to_owned(),
            },
        ];
        let analysis = super::analyze_files(&files);
        let diagnostics = super::diagnostics_from_analysis(&files, &analysis);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.path == std::path::Path::new("a.hd")
                    && diagnostic.message.contains("takes 0 argument(s), found 1")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn check_workspace_reports_duplicate_modules() {
        let dir = std::env::temp_dir().join(format!("heddle-driver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("a.hd"), "module dup\nfn f() {}\n").expect("write");
        std::fs::write(dir.join("b.hd"), "module dup\nfn g() {}\n").expect("write");
        let diagnostics = super::check_workspace(&dir).expect("check");
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("already declared")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn parse_cache_reparses_only_changed_files() {
        use super::{ParseCache, SourceFile};

        let mut files = vec![
            SourceFile {
                path: PathBuf::from("a.hd"),
                text: "module a\nuse b.{helper}\nfn caller() -> f64 {\n    helper()\n}\n"
                    .to_owned(),
            },
            SourceFile {
                path: PathBuf::from("b.hd"),
                text: "module b\nfn helper() -> f64 {\n    1\n}\n".to_owned(),
            },
        ];
        let mut cache = ParseCache::new();
        let analysis = cache.analyze(&files);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        assert_eq!(cache.parse_count(), 2);

        let analysis = cache.analyze(&files);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        assert_eq!(cache.parse_count(), 2, "unchanged files are not re-parsed");

        files[0].text =
            "module a\nuse b.{helper}\nfn caller() -> f64 {\n    helper(1)\n}\n".to_owned();
        let analysis = cache.analyze(&files);
        assert_eq!(cache.parse_count(), 3, "only the edited file is re-parsed");
        assert!(
            analysis
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("takes 0 argument(s), found 1")),
            "{:?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn check_workspace_with_uses_unsaved_override_text() {
        use std::collections::BTreeMap;

        let dir =
            std::env::temp_dir().join(format!("heddle-driver-override-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("a.hd");
        std::fs::write(&path, "module a\nfn f() {\n let = 1\n}\n").expect("write");
        assert!(!super::check_workspace(&dir).expect("check").is_empty());

        let mut overrides = BTreeMap::new();
        overrides.insert(path, "module a\nfn f() {}\n".to_owned());
        let diagnostics = super::check_workspace_with(&dir, &overrides).expect("check");
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    fn hello_source() -> super::SourceFile {
        super::SourceFile {
            path: PathBuf::from("main.hd"),
            text: "sprite Cat {\n    costume \"costume1\"\n\n    fn drift(steps: f64) {\n        change_x(steps)\n    }\n\n    when flag {\n        say(\"hello from heddle\")\n        drift(2.0)\n    }\n}\n"
                .to_owned(),
        }
    }

    fn default_options() -> super::BuildOptions {
        super::BuildOptions {
            optimize: true,
            test_mode: false,
            test_filter: None,
            passes: heddle_opt::Passes::default(),
        }
    }

    #[test]
    fn build_sources_compiles_a_tiny_project() {
        let built = super::build_sources(&[hello_source()], &default_options())
            .expect("tiny project builds");
        assert!(built.blocks > 0, "blocks: {}", built.blocks);
        assert!(!built.sb3.project.targets.is_empty());
        assert!(built.sb3.to_bytes().expect("encode").starts_with(b"PK"));
        assert!(!built.map_json.is_empty());
    }

    #[test]
    fn build_sources_reports_diagnostics_with_the_source_path() {
        let broken = super::SourceFile {
            path: PathBuf::from("broken.hd"),
            text: "module demo\nfn f() -> f64 { \"?\" }\n".to_owned(),
        };
        match super::build_sources(&[broken], &default_options()) {
            Err(super::BuildError::Diagnostics(diagnostics)) => {
                assert!(!diagnostics.is_empty());
                assert!(
                    diagnostics
                        .iter()
                        .any(|d| d.path == std::path::Path::new("broken.hd")),
                    "{diagnostics:?}"
                );
            }
            other => panic!("expected diagnostics, got {other:?}"),
        }
    }

    #[test]
    fn build_sources_rejects_unknown_manifest_marks() {
        let mut private_variables = heddle_opt::PrivateVariables::new();
        private_variables.insert("Cat", "typo");
        let options = super::BuildOptions {
            passes: heddle_opt::Passes {
                private_variables,
                ..heddle_opt::Passes::default()
            },
            ..default_options()
        };
        match super::build_sources(&[hello_source()], &options) {
            Err(super::BuildError::Messages(messages)) => {
                assert!(
                    messages.iter().any(|m| m.contains("unknown")),
                    "{messages:?}"
                );
            }
            other => panic!("expected messages, got {other:?}"),
        }
    }

    fn temp_tree(tag: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("heddle-driver-deps-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("app/src")).expect("app dir");
        std::fs::create_dir_all(base.join("dep")).expect("dep dir");
        std::fs::write(
            base.join("app/src/main.hd"),
            "module app\nuse dep/lib.{answer}\nfn main_answer() -> f64 {\n    answer()\n}\n",
        )
        .expect("write main.hd");
        std::fs::write(
            base.join("dep/lib.hd"),
            "module dep/lib\nfn answer() -> f64 {\n    42.0\n}\n",
        )
        .expect("write lib.hd");
        base
    }

    #[test]
    fn dependency_source_roots_resolve_against_the_manifest_dir_and_dedupe() {
        let base = temp_tree("roots");
        let app = base.join("app");
        let mut manifest = heddle_pkg::Manifest::default();
        manifest.set_dependency("dep", "../dep");
        manifest.set_dependency("alias", "./../dep");
        let roots = super::dependency_source_roots(&manifest, &app, None).expect("dep roots");
        assert_eq!(roots.len(), 1, "{roots:?}");
        assert!(roots[0].ends_with("dep"), "{roots:?}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dependency_roots_detailed_marks_registry_roots_and_collects_their_files() {
        let base = temp_tree("registryroots");
        let app = base.join("app");
        let registry_root = base.join("registry");
        for version in ["0.2.0", "0.2.1"] {
            let dir = registry_root.join("math").join(version);
            std::fs::create_dir_all(&dir).expect("registry package dir");
            std::fs::write(
                dir.join("lib.hd"),
                "module math/lib\nfn answer() -> f64 {\n    42.0\n}\n",
            )
            .expect("registry package source");
        }
        let manifest =
            heddle_pkg::Manifest::parse(r#"{"dependencies":{"math":{"version":"^0.2"}}}"#)
                .expect("manifest");
        let detailed = super::dependency_roots_detailed(&manifest, &app, Some(&registry_root))
            .expect("detailed roots");
        assert_eq!(detailed.len(), 1, "{detailed:?}");
        assert_eq!(detailed[0].name, "math");
        assert!(detailed[0].registry, "{detailed:?}");
        assert!(
            detailed[0].root.ends_with("0.2.1"),
            "highest ^0.2 match: {:?}",
            detailed[0].root
        );
        let files = super::collect_with_dependencies(&app, &manifest, &app, Some(&registry_root))
            .expect("collect with registry dep");
        assert!(
            files.iter().any(|path| path.ends_with("lib.hd")),
            "{files:?}"
        );
        // Without a registry the same manifest fails by name.
        let error = super::dependency_source_roots(&manifest, &app, None)
            .expect_err("registry dep without a registry must fail");
        assert!(error.contains("registry directory not found"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dependency_source_roots_report_missing_and_file_paths() {
        let base = temp_tree("missing");
        let app = base.join("app");
        let mut manifest = heddle_pkg::Manifest::default();
        manifest.set_dependency("gone", "../gone");
        let error = super::dependency_source_roots(&manifest, &app, None)
            .expect_err("missing dep must fail");
        assert!(error.contains("dependency `gone`"), "{error}");
        assert!(error.contains("does not exist"), "{error}");

        let mut manifest = heddle_pkg::Manifest::default();
        manifest.set_dependency("file", "../dep/lib.hd");
        let error =
            super::dependency_source_roots(&manifest, &app, None).expect_err("file dep must fail");
        assert!(error.contains("dependency `file`"), "{error}");
        assert!(error.contains("is not a directory"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn collect_with_dependencies_picks_up_dependency_files() {
        let base = temp_tree("collect");
        let app = base.join("app");
        let mut manifest = heddle_pkg::Manifest::default();
        manifest.set_dependency("dep", "../dep");
        let files = super::collect_with_dependencies(&app, &manifest, &app, None)
            .expect("collect with deps");
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(
            files.iter().any(|path| path.ends_with("main.hd")),
            "{files:?}"
        );
        assert!(
            files.iter().any(|path| path.ends_with("lib.hd")),
            "{files:?}"
        );
        // And analysis over that set resolves the imported module.
        let sources: Vec<super::SourceFile> = files
            .iter()
            .map(|path| super::SourceFile::read(path).expect("read"))
            .collect();
        let analysis = super::analyze_files(&sources);
        let diagnostics = super::diagnostics_from_analysis(&sources, &analysis);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    fn temp_walk_tree(tag: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("heddle-driver-walk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("walk tree dir");
        base
    }

    fn write_file(path: &std::path::Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        std::fs::write(path, text).expect("write file");
    }

    #[test]
    fn collect_sources_finds_nested_files_and_skips_non_source_dirs() {
        let base = temp_walk_tree("nested");
        write_file(&base.join("src/main.hd"), "module app\n");
        write_file(&base.join("src/nested/lib.hd"), "module app/nested/lib\n");
        write_file(&base.join("target/skip.hd"), "module skip\n");
        write_file(&base.join("notes.txt"), "not source");
        let files = super::collect_sources(&base).expect("collect");
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(
            files.iter().any(|path| path.ends_with("main.hd")),
            "{files:?}"
        );
        assert!(
            files.iter().any(|path| path.ends_with("lib.hd")),
            "{files:?}"
        );
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn collect_sources_rejects_nesting_beyond_the_depth_limit() {
        let base = temp_walk_tree("depth");
        write_file(&base.join("top.hd"), "module top\n");
        write_file(&base.join("a/b/c/deep.hd"), "module deep\n");
        let limits = super::CollectLimits {
            max_depth: 1,
            ..Default::default()
        };
        let error =
            super::collect_sources_with_limits(&base, limits).expect_err("too-deep tree must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("too deep"), "{error}");
        let limits = super::CollectLimits {
            max_depth: 3,
            ..Default::default()
        };
        let files = super::collect_sources_with_limits(&base, limits).expect("within depth");
        assert_eq!(files.len(), 2, "{files:?}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn collect_sources_rejects_more_entries_than_the_entry_limit() {
        let base = temp_walk_tree("entries");
        write_file(&base.join("a.hd"), "module a\n");
        write_file(&base.join("b.hd"), "module b\n");
        write_file(&base.join("c.hd"), "module c\n");
        let limits = super::CollectLimits {
            max_entries: 2,
            ..Default::default()
        };
        let error = super::collect_sources_with_limits(&base, limits)
            .expect_err("too many entries must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("too many entries"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn collect_sources_rejects_more_files_than_the_file_limit() {
        let base = temp_walk_tree("files");
        write_file(&base.join("a.hd"), "module a\n");
        write_file(&base.join("b.hd"), "module b\n");
        write_file(&base.join("c.hd"), "module c\n");
        write_file(&base.join("notes.txt"), "not counted as a source file");
        let limits = super::CollectLimits {
            max_files: 2,
            ..Default::default()
        };
        let error = super::collect_sources_with_limits(&base, limits)
            .expect_err("too many files must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("too many files"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn collect_sources_rejects_a_file_over_the_size_limit() {
        let base = temp_walk_tree("bigfile");
        write_file(&base.join("big.hd"), "module big\n");
        let limits = super::CollectLimits {
            max_file_bytes: 4,
            ..Default::default()
        };
        let error = super::collect_sources_with_limits(&base, limits)
            .expect_err("oversized file must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("too large"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn collect_sources_rejects_a_total_size_over_the_limit() {
        let base = temp_walk_tree("bigtotal");
        write_file(&base.join("a.hd"), "module a\n");
        write_file(&base.join("b.hd"), "module b\n");
        let limits = super::CollectLimits {
            max_total_bytes: 10,
            ..Default::default()
        };
        let error = super::collect_sources_with_limits(&base, limits)
            .expect_err("oversized total must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("total"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    fn filesystem_root() -> PathBuf {
        PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" })
    }

    #[test]
    fn validate_dependency_root_rejects_a_filesystem_root() {
        let root = filesystem_root();
        let manifest_dir = root.join("project");
        let error = super::validate_dependency_root("dep", &root, &root, &manifest_dir)
            .expect_err("filesystem root must fail");
        assert!(error.contains("dependency `dep`"), "{error}");
        assert!(error.contains("is a filesystem root"), "{error}");
    }

    #[test]
    fn validate_dependency_root_rejects_ancestors_and_self_but_allows_siblings() {
        let base = filesystem_root().join("work");
        let project = base.join("app");
        for dep_root in [&base, &project] {
            let error = super::validate_dependency_root("dep", dep_root, dep_root, &project)
                .expect_err("ancestor/self dep must fail");
            assert!(error.contains("dependency `dep`"), "{error}");
            assert!(error.contains("contains the project directory"), "{error}");
        }
        // A sibling and a subdirectory of the project are both fine.
        let sibling = base.join("dep");
        super::validate_dependency_root("dep", &sibling, &sibling, &project).expect("sibling dep");
        let nested = project.join("dep");
        super::validate_dependency_root("dep", &nested, &nested, &project).expect("nested dep");
    }

    #[test]
    fn dependency_source_roots_reject_ancestors_self_and_filesystem_roots() {
        let base = temp_tree("rejectroot");
        let app = base.join("app");
        for (dep_path, expected) in [
            ("..", "contains the project directory"),
            (".", "contains the project directory"),
        ] {
            let mut manifest = heddle_pkg::Manifest::default();
            manifest.set_dependency("dep", dep_path);
            let error = super::dependency_source_roots(&manifest, &app, None)
                .expect_err("ancestor/self dep must fail");
            assert!(error.contains("dependency `dep`"), "{error}");
            assert!(error.contains(expected), "{error}");
        }
        let mut manifest = heddle_pkg::Manifest::default();
        manifest.set_dependency("dep", filesystem_root().to_string_lossy().into_owned());
        let error =
            super::dependency_source_roots(&manifest, &app, None).expect_err("root dep must fail");
        assert!(error.contains("dependency `dep`"), "{error}");
        assert!(error.contains("is a filesystem root"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn bench_sources_compares_optimised_and_raw_without_the_vm() {
        let manifest = heddle_pkg::Manifest::default();
        let report = super::bench_sources(&[hello_source()], &manifest, true, false, 0)
            .expect("tiny project benches");
        assert!(report.raw_blocks > 0, "raw blocks: {}", report.raw_blocks);
        assert!(
            report.blocks <= report.raw_blocks,
            "optimised {} exceeds raw {}",
            report.blocks,
            report.raw_blocks
        );
        assert!(report.optimised_vm.is_none());
        assert!(report.raw_vm.is_none());
    }
}
