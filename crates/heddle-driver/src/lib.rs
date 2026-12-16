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

/// Recursively collects `.hd` files under `root`.
///
/// Directories that never hold source (`target`, `.git`, `node_modules`, `dist`) are
/// skipped, so running a command at a repository root stays fast.
///
/// # Errors
///
/// Returns the first I/O error encountered while walking.
pub fn collect_sources(root: impl AsRef<Path>) -> io::Result<Vec<PathBuf>> {
    fn skip(name: &str) -> bool {
        matches!(
            name,
            "target" | ".git" | "node_modules" | "dist" | ".heddle"
        )
    }

    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|entry| entry.path());

        for entry in entries {
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                if !skip(&entry.file_name().to_string_lossy()) {
                    walk(&path, out)?;
                }
            } else if path.extension().is_some_and(|ext| ext == "hd") {
                out.push(path);
            }
        }
        Ok(())
    }

    let root = root.as_ref();
    if root.is_file() {
        return Ok(vec![root.to_path_buf()]);
    }
    let mut out = Vec::new();
    walk(root, &mut out)?;
    Ok(out)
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
}
