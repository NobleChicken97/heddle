//! Heddle source text: tokens, lossless CST, parser, and formatter.
//!
//! The CST is lossless so that the formatter, the language server, and the
//! compiler all read the same tree. Nothing here performs name resolution.

pub mod span;

pub use span::Span;
