//! Token kinds for Heddle source.

use crate::Span;

/// Every reserved word spelling, in [`TokenKind::keyword`] order.
pub const KEYWORDS: &[&str] = &[
    "module", "use", "sprite", "stage", "struct", "enum", "fn", "warp", "let", "var", "global",
    "when", "if", "else", "while", "forever", "repeat", "for", "in", "return", "true", "false",
    "mut", "costume", "pub", "as",
];

/// The lexical class of a token.
///
/// Trivia ([`TokenKind::Whitespace`], comments) is a first-class token kind: the CST is
/// lossless, so the lexer must never drop bytes. Consumers that do not care call
/// [`TokenKind::is_trivia`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TokenKind {
    // Trivia.
    Whitespace,
    LineComment,
    BlockComment,

    // Literals and names.
    Ident,
    Int,
    Float,
    Str,

    // Keywords.
    Module,
    Use,
    Sprite,
    Stage,
    Struct,
    Enum,
    Fn,
    Warp,
    Let,
    Var,
    Global,
    When,
    If,
    Else,
    While,
    Forever,
    Repeat,
    For,
    In,
    Return,
    True,
    False,
    Mut,
    Costume,
    Pub,
    As,

    // Delimiters.
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Colon,
    ColonColon,
    Dot,
    DotDot,
    Arrow,
    FatArrow,
    At,

    // Operators.
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    AmpAmp,
    PipePipe,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,

    /// End of input. Always the final token.
    Eof,

    /// A byte sequence the lexer could not classify. Always paired with a [`LexError`].
    ///
    /// [`LexError`]: crate::LexError
    Error,
}

impl TokenKind {
    /// Whether this token is insignificant to the grammar.
    #[must_use]
    pub const fn is_trivia(self) -> bool {
        matches!(
            self,
            Self::Whitespace | Self::LineComment | Self::BlockComment
        )
    }

    /// Whether this token is a reserved word.
    #[must_use]
    pub const fn is_keyword(self) -> bool {
        matches!(
            self,
            Self::Module
                | Self::Use
                | Self::Sprite
                | Self::Stage
                | Self::Struct
                | Self::Enum
                | Self::Fn
                | Self::Warp
                | Self::Let
                | Self::Var
                | Self::Global
                | Self::When
                | Self::If
                | Self::Else
                | Self::While
                | Self::Forever
                | Self::Repeat
                | Self::For
                | Self::In
                | Self::Return
                | Self::True
                | Self::False
                | Self::Mut
                | Self::Costume
                | Self::Pub
                | Self::As
        )
    }

    /// The canonical spelling of a keyword or punctuation token, if it has one.
    #[must_use]
    pub const fn text(self) -> Option<&'static str> {
        Some(match self {
            Self::Module => "module",
            Self::Use => "use",
            Self::Sprite => "sprite",
            Self::Stage => "stage",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Fn => "fn",
            Self::Warp => "warp",
            Self::Let => "let",
            Self::Var => "var",
            Self::Global => "global",
            Self::When => "when",
            Self::If => "if",
            Self::Else => "else",
            Self::While => "while",
            Self::Forever => "forever",
            Self::Repeat => "repeat",
            Self::For => "for",
            Self::In => "in",
            Self::Return => "return",
            Self::True => "true",
            Self::False => "false",
            Self::Mut => "mut",
            Self::Costume => "costume",
            Self::Pub => "pub",
            Self::As => "as",
            Self::LBrace => "{",
            Self::RBrace => "}",
            Self::LParen => "(",
            Self::RParen => ")",
            Self::LBracket => "[",
            Self::RBracket => "]",
            Self::Comma => ",",
            Self::Semi => ";",
            Self::Colon => ":",
            Self::ColonColon => "::",
            Self::Dot => ".",
            Self::DotDot => "..",
            Self::Arrow => "->",
            Self::FatArrow => "=>",
            Self::At => "@",
            Self::Eq => "=",
            Self::EqEq => "==",
            Self::NotEq => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Plus => "+",
            Self::Minus => "-",
            Self::Star => "*",
            Self::Slash => "/",
            Self::Percent => "%",
            Self::Bang => "!",
            Self::AmpAmp => "&&",
            Self::PipePipe => "||",
            Self::PlusEq => "+=",
            Self::MinusEq => "-=",
            Self::StarEq => "*=",
            Self::SlashEq => "/=",
            _ => return None,
        })
    }

    /// Resolves a keyword spelling, or `None` if `text` is an ordinary identifier.
    #[must_use]
    pub fn keyword(text: &str) -> Option<Self> {
        Some(match text {
            "module" => Self::Module,
            "use" => Self::Use,
            "sprite" => Self::Sprite,
            "stage" => Self::Stage,
            "struct" => Self::Struct,
            "enum" => Self::Enum,
            "fn" => Self::Fn,
            "warp" => Self::Warp,
            "let" => Self::Let,
            "var" => Self::Var,
            "global" => Self::Global,
            "when" => Self::When,
            "if" => Self::If,
            "else" => Self::Else,
            "while" => Self::While,
            "forever" => Self::Forever,
            "repeat" => Self::Repeat,
            "for" => Self::For,
            "in" => Self::In,
            "return" => Self::Return,
            "true" => Self::True,
            "false" => Self::False,
            "mut" => Self::Mut,
            "costume" => Self::Costume,
            "pub" => Self::Pub,
            "as" => Self::As,
            _ => return None,
        })
    }
}

/// A token: a kind plus the byte range it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    /// Lexical class.
    pub kind: TokenKind,
    /// Byte range in the source file.
    pub span: Span,
}

impl Token {
    /// The source text this token covers.
    ///
    /// # Panics
    ///
    /// Panics if `src` is not the string this token was lexed from, or if it is too short
    /// for the token's span. Spans are only meaningful against their own file.
    #[must_use]
    pub fn text(self, src: &str) -> &str {
        &src[self.span.start() as usize..self.span.end() as usize]
    }
}
