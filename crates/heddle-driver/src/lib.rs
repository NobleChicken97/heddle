//! Incremental compilation driver and query database.
//!
//! For now this crate owns the pieces that touch the outside world: reading files,
//! collecting them, and turning spans into rendered diagnostics. The incremental query
//! database (salsa) lands in M8; keeping I/O here means the compiler crates stay pure.

pub mod line_index;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use heddle_syntax::{SyntaxError, format, parse};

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
}
