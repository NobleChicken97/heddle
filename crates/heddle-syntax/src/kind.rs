//! Syntax kinds: every token and every node in the lossless tree.
//!
//! `rowan` stores kinds as `u16`, so this enum is `#[repr(u16)]` with contiguous
//! discriminants and a bounds-checked `from_u16`. That keeps `unsafe_code = "deny"`
//! honest: no transmutes, one table lookup, and an `Error` fallback.

use crate::token::TokenKind;

macro_rules! define_kinds {
    ($($kind:ident),* $(,)?) => {
        /// A token or node kind in the Heddle syntax tree.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(u16)]
        pub enum SyntaxKind {
            $($kind,)*
        }

        impl SyntaxKind {
            const ALL: &'static [Self] = &[$(Self::$kind,)*];

            /// Maps a raw `rowan` kind back to a typed kind.
            ///
            /// Unknown values become [`SyntaxKind::Error`] rather than panicking: a tree
            /// from a newer version of the crate must not crash the current one.
            #[must_use]
            pub fn from_u16(raw: u16) -> Self {
                Self::ALL.get(raw as usize).copied().unwrap_or(Self::Error)
            }

            /// Whether this kind is insignificant to the grammar.
            #[must_use]
            pub const fn is_trivia(self) -> bool {
                matches!(self, Self::Whitespace | Self::LineComment | Self::BlockComment)
            }
        }
    };
}

define_kinds! {
    // Trivia.
    Whitespace, LineComment, BlockComment,

    // Literals and names.
    Ident, Int, Float, Str,

    // Keywords.
    Module, Use, Sprite, Stage, Struct, Enum, Fn, Warp, Let, Var, Global,
    When, If, Else, While, Forever, Repeat, For, In, Return, True, False,
    Mut, Pub, As, Costume,

    // Delimiters and punctuation.
    LBrace, RBrace, LParen, RParen, LBracket, RBracket,
    Comma, Semi, Colon, ColonColon, Dot, DotDot, Arrow, FatArrow, At,

    // Operators.
    Eq, EqEq, NotEq, Lt, Le, Gt, Ge,
    Plus, Minus, Star, Slash, Percent,
    Bang, AmpAmp, PipePipe,
    PlusEq, MinusEq, StarEq, SlashEq,

    // Terminal.
    Eof,
    Error,

    // Items.
    File, Item, ModuleDecl, UseDecl, StructDef, StructFieldList, StructField,
    EnumDef, EnumVariantList, EnumVariant, FnDef, ParamList, Param, TypeRef,
    Path, VarDecl, GlobalDecl, CostumeDecl, HandlerDef, SpriteDef, StageDef, TestDef,

    // Statements.
    Block, LetStmt, ReturnStmt, ExprStmt, AssignStmt,

    // Expressions.
    LiteralExpr, PathExpr, PrefixExpr, BinaryExpr, CallExpr, FieldExpr,
    IndexExpr, StructLitExpr, ArrayExpr, ParenExpr, IfExpr, BlockExpr,
    WhileExpr, ForeverExpr, RepeatExpr, ForExpr,

    // Expression details.
    ArgList, FieldInitList, FieldInit,
}

impl From<TokenKind> for SyntaxKind {
    fn from(kind: TokenKind) -> Self {
        match kind {
            TokenKind::Whitespace => Self::Whitespace,
            TokenKind::LineComment => Self::LineComment,
            TokenKind::BlockComment => Self::BlockComment,
            TokenKind::Ident => Self::Ident,
            TokenKind::Int => Self::Int,
            TokenKind::Float => Self::Float,
            TokenKind::Str => Self::Str,
            TokenKind::Module => Self::Module,
            TokenKind::Use => Self::Use,
            TokenKind::Sprite => Self::Sprite,
            TokenKind::Stage => Self::Stage,
            TokenKind::Struct => Self::Struct,
            TokenKind::Enum => Self::Enum,
            TokenKind::Fn => Self::Fn,
            TokenKind::Warp => Self::Warp,
            TokenKind::Let => Self::Let,
            TokenKind::Var => Self::Var,
            TokenKind::Global => Self::Global,
            TokenKind::When => Self::When,
            TokenKind::If => Self::If,
            TokenKind::Else => Self::Else,
            TokenKind::While => Self::While,
            TokenKind::Forever => Self::Forever,
            TokenKind::Repeat => Self::Repeat,
            TokenKind::For => Self::For,
            TokenKind::In => Self::In,
            TokenKind::Return => Self::Return,
            TokenKind::True => Self::True,
            TokenKind::False => Self::False,
            TokenKind::Mut => Self::Mut,
            TokenKind::Pub => Self::Pub,
            TokenKind::As => Self::As,
            TokenKind::Costume => Self::Costume,
            TokenKind::LBrace => Self::LBrace,
            TokenKind::RBrace => Self::RBrace,
            TokenKind::LParen => Self::LParen,
            TokenKind::RParen => Self::RParen,
            TokenKind::LBracket => Self::LBracket,
            TokenKind::RBracket => Self::RBracket,
            TokenKind::Comma => Self::Comma,
            TokenKind::Semi => Self::Semi,
            TokenKind::Colon => Self::Colon,
            TokenKind::ColonColon => Self::ColonColon,
            TokenKind::Dot => Self::Dot,
            TokenKind::DotDot => Self::DotDot,
            TokenKind::Arrow => Self::Arrow,
            TokenKind::FatArrow => Self::FatArrow,
            TokenKind::At => Self::At,
            TokenKind::Eq => Self::Eq,
            TokenKind::EqEq => Self::EqEq,
            TokenKind::NotEq => Self::NotEq,
            TokenKind::Lt => Self::Lt,
            TokenKind::Le => Self::Le,
            TokenKind::Gt => Self::Gt,
            TokenKind::Ge => Self::Ge,
            TokenKind::Plus => Self::Plus,
            TokenKind::Minus => Self::Minus,
            TokenKind::Star => Self::Star,
            TokenKind::Slash => Self::Slash,
            TokenKind::Percent => Self::Percent,
            TokenKind::Bang => Self::Bang,
            TokenKind::AmpAmp => Self::AmpAmp,
            TokenKind::PipePipe => Self::PipePipe,
            TokenKind::PlusEq => Self::PlusEq,
            TokenKind::MinusEq => Self::MinusEq,
            TokenKind::StarEq => Self::StarEq,
            TokenKind::SlashEq => Self::SlashEq,
            TokenKind::Eof => Self::Eof,
            TokenKind::Error => Self::Error,
        }
    }
}

/// The `rowan` language marker for Heddle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HeddleLanguage {}

impl rowan::Language for HeddleLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> Self::Kind {
        SyntaxKind::from_u16(raw.0)
    }

    fn kind_to_raw(kind: Self::Kind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(kind as u16)
    }
}

/// A node in a Heddle syntax tree.
pub type SyntaxNode = rowan::SyntaxNode<HeddleLanguage>;

/// A token in a Heddle syntax tree.
pub type SyntaxToken = rowan::SyntaxToken<HeddleLanguage>;

/// Either a node or a token.
pub type SyntaxElement = rowan::SyntaxElement<HeddleLanguage>;

/// A cursor into a syntax tree.
pub type SyntaxNodeChildren = rowan::SyntaxNodeChildren<HeddleLanguage>;

/// A cursor over a node's children, tokens included.
pub type SyntaxElementChildren = rowan::SyntaxElementChildren<HeddleLanguage>;

impl SyntaxKind {
    /// The raw kind `rowan` expects.
    #[must_use]
    pub fn raw(self) -> rowan::SyntaxKind {
        <HeddleLanguage as rowan::Language>::kind_to_raw(self)
    }
}
