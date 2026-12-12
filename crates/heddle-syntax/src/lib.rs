//! Heddle source text: tokens, lossless CST, parser, and formatter.
//!
//! The CST is lossless so that the formatter, the language server, and the
//! compiler all read the same tree. Nothing here performs name resolution.

pub mod lexer;
pub mod span;
pub mod token;

pub use lexer::{LexError, LexErrorKind, Lexed, lex};
pub use span::Span;
pub use token::{Token, TokenKind};
