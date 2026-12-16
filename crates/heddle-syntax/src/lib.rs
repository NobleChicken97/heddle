//! Heddle source text: tokens, lossless CST, parser, and formatter.
//!
//! The CST is lossless so that the formatter, the language server, and the
//! compiler all read the same tree. Nothing here performs name resolution.

pub mod formatter;
pub mod kind;
pub mod lexer;
pub mod parser;
pub mod span;
pub mod token;

pub use formatter::format;
pub use kind::{HeddleLanguage, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken};
pub use lexer::{LexError, LexErrorKind, Lexed, lex};
pub use parser::{Parse, SyntaxError, parse};
pub use span::Span;
pub use token::{KEYWORDS, Token, TokenKind};
