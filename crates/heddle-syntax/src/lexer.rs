//! The Heddle lexer.
//!
//! The lexer is total: it never fails, never loses a byte, and always ends with
//! [`TokenKind::Eof`]. Malformed input produces an [`TokenKind::Error`] token plus a
//! [`LexError`], which keeps the lossless-CST invariant (`sum of token texts == source`)
//! even for broken files. That invariant is what lets the formatter and the language
//! server operate on source that does not parse.

use crate::span::Span;
use crate::token::{Token, TokenKind};

/// Why a lexical error was reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexErrorKind {
    /// A character that cannot begin any token.
    UnexpectedChar,
    /// A string literal reached a newline or end of file before its closing quote.
    UnterminatedString,
    /// A block comment reached end of file before its closing `*/`.
    UnterminatedBlockComment,
    /// A backslash was followed by a character with no escape meaning.
    InvalidEscape,
}

/// A lexical error, attached to the span that caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LexError {
    /// What went wrong.
    pub kind: LexErrorKind,
    /// The offending byte range.
    pub span: Span,
}

/// The result of lexing one source file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lexed {
    /// Every token, including trivia, terminated by [`TokenKind::Eof`].
    pub tokens: Vec<Token>,
    /// Errors in source order.
    pub errors: Vec<LexError>,
}

impl Lexed {
    /// Iterates over tokens that the grammar cares about.
    pub fn significant(&self) -> impl Iterator<Item = &Token> + '_ {
        self.tokens.iter().filter(|token| !token.kind.is_trivia())
    }
}

/// Lexes `src` into tokens and errors.
#[must_use]
pub fn lex(src: &str) -> Lexed {
    let mut lexer = Lexer {
        src,
        pos: 0,
        tokens: Vec::new(),
        errors: Vec::new(),
    };
    lexer.run();
    Lexed {
        tokens: lexer.tokens,
        errors: lexer.errors,
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).expect("source file exceeds 4 GiB")
}

struct Lexer<'src> {
    src: &'src str,
    pos: usize,
    tokens: Vec<Token>,
    errors: Vec<LexError>,
}

impl Lexer<'_> {
    fn run(&mut self) {
        while let Some(c) = self.peek() {
            let start = self.pos;

            if c.is_whitespace() || c == '\u{feff}' {
                self.eat_while(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
                self.emit(TokenKind::Whitespace, start);
            } else if c == '/' && self.peek_at(1) == Some('/') {
                self.eat_line_comment();
                self.emit(TokenKind::LineComment, start);
            } else if c == '/' && self.peek_at(1) == Some('*') {
                self.eat_block_comment();
                self.emit(TokenKind::BlockComment, start);
            } else if c.is_ascii_alphabetic() || c == '_' {
                self.eat_while(|ch: char| ch.is_ascii_alphanumeric() || ch == '_');
                let text = &self.src[start..self.pos];
                let kind = TokenKind::keyword(text).unwrap_or(TokenKind::Ident);
                self.emit(kind, start);
            } else if c.is_ascii_digit() {
                self.eat_number();
                let text = &self.src[start..self.pos];
                let kind = if text.contains(['.', 'e', 'E']) {
                    TokenKind::Float
                } else {
                    TokenKind::Int
                };
                self.emit(kind, start);
            } else if c == '"' {
                self.eat_string(start);
            } else {
                self.eat_punct();
            }
        }

        let end = to_u32(self.pos);
        self.tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::empty(end),
        });
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat_while(&mut self, predicate: impl Fn(char) -> bool) {
        while let Some(c) = self.peek() {
            if !predicate(c) {
                break;
            }
            self.bump();
        }
    }

    fn emit(&mut self, kind: TokenKind, start: usize) {
        self.tokens.push(Token {
            kind,
            span: Span::new(to_u32(start), to_u32(self.pos)),
        });
    }

    fn error(&mut self, kind: LexErrorKind, start: usize) {
        self.errors.push(LexError {
            kind,
            span: Span::new(to_u32(start), to_u32(self.pos)),
        });
    }

    fn eat_line_comment(&mut self) {
        self.bump();
        self.bump();
        self.eat_while(|c| c != '\n' && c != '\r');
    }

    fn eat_block_comment(&mut self) {
        let start = self.pos;
        self.bump();
        self.bump();

        let mut depth = 1_u32;
        while depth > 0 {
            if self.pos >= self.src.len() {
                self.error(LexErrorKind::UnterminatedBlockComment, start);
                return;
            }
            if self.src[self.pos..].starts_with("/*") {
                self.pos += 2;
                depth += 1;
            } else if self.src[self.pos..].starts_with("*/") {
                self.pos += 2;
                depth -= 1;
            } else if let Some(c) = self.bump() {
                debug_assert!(c.len_utf8() > 0);
            }
        }
    }

    fn eat_number(&mut self) {
        self.eat_while(|c: char| c.is_ascii_digit());

        // A dot only joins the literal when a digit follows, so `1..2` stays a range and
        // `1.foo` stays field access.
        if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            self.eat_while(|c: char| c.is_ascii_digit());
        }

        if matches!(self.peek(), Some('e' | 'E')) {
            let save = self.pos;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.eat_while(|c: char| c.is_ascii_digit());
            } else {
                self.pos = save;
            }
        }
    }

    fn eat_string(&mut self, start: usize) {
        self.bump();

        loop {
            match self.peek() {
                None => {
                    self.error(LexErrorKind::UnterminatedString, start);
                    self.emit(TokenKind::Error, start);
                    return;
                }
                Some('"') => {
                    self.bump();
                    self.emit(TokenKind::Str, start);
                    return;
                }
                Some('\n' | '\r') => {
                    self.error(LexErrorKind::UnterminatedString, start);
                    self.emit(TokenKind::Error, start);
                    return;
                }
                Some('\\') => {
                    self.bump();
                    match self.bump() {
                        Some('\\' | '"' | 'n' | 't' | 'r' | '0') => {}
                        Some(_) => self.error(LexErrorKind::InvalidEscape, start),
                        None => {
                            self.error(LexErrorKind::UnterminatedString, start);
                            self.emit(TokenKind::Error, start);
                            return;
                        }
                    }
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
    }

    fn eat_punct(&mut self) {
        let start = self.pos;
        let c = self.bump().expect("caller peeked a character");

        let paired = |lexer: &mut Self, expected: char, both: TokenKind, single: TokenKind| {
            if lexer.peek() == Some(expected) {
                lexer.bump();
                both
            } else {
                single
            }
        };

        let kind = match c {
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ',' => TokenKind::Comma,
            ';' => TokenKind::Semi,
            ':' => paired(self, ':', TokenKind::ColonColon, TokenKind::Colon),
            '.' => paired(self, '.', TokenKind::DotDot, TokenKind::Dot),
            '@' => TokenKind::At,
            '+' => paired(self, '=', TokenKind::PlusEq, TokenKind::Plus),
            '-' => {
                if self.peek() == Some('>') {
                    self.bump();
                    TokenKind::Arrow
                } else {
                    paired(self, '=', TokenKind::MinusEq, TokenKind::Minus)
                }
            }
            '*' => paired(self, '=', TokenKind::StarEq, TokenKind::Star),
            '/' => paired(self, '=', TokenKind::SlashEq, TokenKind::Slash),
            '%' => TokenKind::Percent,
            '=' => {
                if self.peek() == Some('>') {
                    self.bump();
                    TokenKind::FatArrow
                } else {
                    paired(self, '=', TokenKind::EqEq, TokenKind::Eq)
                }
            }
            '!' => paired(self, '=', TokenKind::NotEq, TokenKind::Bang),
            '<' => paired(self, '=', TokenKind::Le, TokenKind::Lt),
            '>' => paired(self, '=', TokenKind::Ge, TokenKind::Gt),
            '&' if self.peek() == Some('&') => {
                self.bump();
                TokenKind::AmpAmp
            }
            '|' if self.peek() == Some('|') => {
                self.bump();
                TokenKind::PipePipe
            }
            _ => {
                self.error(LexErrorKind::UnexpectedChar, start);
                TokenKind::Error
            }
        };

        self.emit(kind, start);
    }
}

#[cfg(test)]
mod tests {
    use super::{LexErrorKind, lex};
    use crate::token::TokenKind;

    fn kinds(src: &str) -> Vec<TokenKind> {
        lex(src)
            .tokens
            .into_iter()
            .filter(|token| !token.kind.is_trivia())
            .map(|token| token.kind)
            .collect()
    }

    #[test]
    fn empty_input_is_just_eof() {
        assert_eq!(kinds(""), vec![TokenKind::Eof]);
        assert_eq!(kinds("   \n\t "), vec![TokenKind::Eof]);
    }

    #[test]
    fn a_byte_order_mark_is_whitespace() {
        let lexed = lex("\u{feff}fn f() {}");
        assert!(lexed.errors.is_empty(), "{:?}", lexed.errors);
        assert_eq!(lexed.tokens[0].kind, TokenKind::Whitespace);
        assert_eq!(
            lexed
                .tokens
                .iter()
                .filter(|token| !token.kind.is_trivia())
                .map(|token| token.kind)
                .collect::<Vec<_>>(),
            vec![
                TokenKind::Fn,
                TokenKind::Ident,
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::LBrace,
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn keywords_are_distinct_from_identifiers() {
        assert_eq!(
            kinds("fn fnord var variable global globally"),
            vec![
                TokenKind::Fn,
                TokenKind::Ident,
                TokenKind::Var,
                TokenKind::Ident,
                TokenKind::Global,
                TokenKind::Ident,
                TokenKind::Eof,
            ]
        );
        let mut seen = std::collections::BTreeSet::new();
        for keyword in crate::token::KEYWORDS {
            assert!(seen.insert(*keyword), "duplicate keyword {keyword}");
            let token = TokenKind::keyword(keyword).expect("listed keyword resolves");
            assert!(token.is_keyword(), "{keyword} is not marked a keyword");
            assert_eq!(kinds(keyword), vec![token, TokenKind::Eof]);
        }
        assert_eq!(seen.len(), 26);
    }

    #[test]
    fn numbers_split_correctly() {
        assert_eq!(
            kinds("0 42 3.5 1e10 2.5e-3 1..2 1.foo"),
            vec![
                TokenKind::Int,
                TokenKind::Int,
                TokenKind::Float,
                TokenKind::Float,
                TokenKind::Float,
                TokenKind::Int,
                TokenKind::DotDot,
                TokenKind::Int,
                TokenKind::Int,
                TokenKind::Dot,
                TokenKind::Ident,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn operators_use_maximal_munch() {
        assert_eq!(
            kinds("= == => -> < <= > >= ! != && || + += - -= * *="),
            vec![
                TokenKind::Eq,
                TokenKind::EqEq,
                TokenKind::FatArrow,
                TokenKind::Arrow,
                TokenKind::Lt,
                TokenKind::Le,
                TokenKind::Gt,
                TokenKind::Ge,
                TokenKind::Bang,
                TokenKind::NotEq,
                TokenKind::AmpAmp,
                TokenKind::PipePipe,
                TokenKind::Plus,
                TokenKind::PlusEq,
                TokenKind::Minus,
                TokenKind::MinusEq,
                TokenKind::Star,
                TokenKind::StarEq,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn strings_handle_escapes() {
        let lexed = lex(r#""a\"b\n""#);
        assert!(lexed.errors.is_empty());
        assert_eq!(kinds(r#""a\"b\n""#), vec![TokenKind::Str, TokenKind::Eof]);
    }

    #[test]
    fn unterminated_string_reports_once() {
        let lexed = lex("\"abc\nlet x = 1");
        assert_eq!(lexed.errors.len(), 1);
        assert_eq!(lexed.errors[0].kind, LexErrorKind::UnterminatedString);
        assert_eq!(lexed.tokens[0].kind, TokenKind::Error);
        // Recovery is real: the rest of the file still lexes.
        assert_eq!(
            kinds("\"abc\nlet x = 1"),
            vec![
                TokenKind::Error,
                TokenKind::Let,
                TokenKind::Ident,
                TokenKind::Eq,
                TokenKind::Int,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn nested_block_comments_close() {
        let lexed = lex("/* a /* b */ c */ let");
        assert!(lexed.errors.is_empty());
        assert_eq!(
            kinds("/* a /* b */ c */ let"),
            vec![TokenKind::Let, TokenKind::Eof]
        );
    }

    #[test]
    fn unterminated_block_comment_reports_once() {
        let lexed = lex("/* a /* b */");
        assert_eq!(lexed.errors.len(), 1);
        assert_eq!(lexed.errors[0].kind, LexErrorKind::UnterminatedBlockComment);
    }

    #[test]
    fn unknown_character_is_an_error_token() {
        let lexed = lex("let § = 1");
        assert_eq!(lexed.errors.len(), 1);
        assert_eq!(lexed.errors[0].kind, LexErrorKind::UnexpectedChar);
        assert_eq!(kinds("let § = 1")[1], TokenKind::Error);
    }

    #[test]
    fn tokens_reconstruct_the_source_exactly() {
        // The invariant that makes the CST lossless and the formatter safe.
        let fixtures = [
            "",
            "   \n\t",
            "module heddle/vec2\n",
            "// line\n/* block /* nested */ */\n",
            "fn f(a: f64) -> f64 { a + 1.5e-3 }",
            "\"str\\nwith\\\"escapes\" and § and \n\t",
            "/* unterminated",
            "\"unterminated",
        ];

        for src in fixtures {
            let lexed = lex(src);
            let rebuilt: String = lexed.tokens.iter().map(|token| token.text(src)).collect();
            assert_eq!(rebuilt, src, "reconstruction failed for {src:?}");
        }
    }

    #[test]
    fn every_prefix_lexes_without_panicking() {
        let src = "sprite P { var v: list<Vec2> = []; when flag { v += .{ x: 1.0 } } }";
        for end in 0..=src.len() {
            let prefix = &src[..end];
            let lexed = lex(prefix);
            assert_eq!(
                lexed.tokens.last().map(|token| token.kind),
                Some(TokenKind::Eof)
            );
        }
    }
}
