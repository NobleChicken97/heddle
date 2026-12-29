//! Recursive-descent parser producing a lossless `rowan` tree.
//!
//! The parser is error-tolerant: it reports a [`SyntaxError`] with a span and keeps
//! going, resynchronising at statement and item boundaries. It always consumes the
//! whole token stream, so `parse(src).syntax().text() == src` holds for any input,
//! valid or not. That is the property the formatter and the language server rely on.

use rowan::{GreenNode, GreenNodeBuilder};

use crate::kind::{SyntaxKind, SyntaxNode};
use crate::lexer::{LexErrorKind, lex};
use crate::span::Span;
use crate::token::TokenKind;

/// A syntax error with a source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// Human-readable description, without a file name or line prefix.
    pub message: String,
    /// Where the error occurred.
    pub span: Span,
}

/// The result of parsing one source file.
#[derive(Debug)]
pub struct Parse {
    green: GreenNode,
    errors: Vec<SyntaxError>,
}

impl Parse {
    /// The root of the syntax tree.
    #[must_use]
    pub fn syntax(&self) -> SyntaxNode {
        SyntaxNode::new_root(self.green.clone())
    }

    /// Errors in source order.
    #[must_use]
    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    /// Whether the file parsed without errors.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Parses `src` into a lossless syntax tree.
#[must_use]
pub fn parse(src: &str) -> Parse {
    let lexed = lex(src);
    let mut parser = Parser::new(src, &lexed.tokens);
    parser.file();

    let mut errors: Vec<SyntaxError> = lexed
        .errors
        .iter()
        .map(|error| SyntaxError {
            message: lex_message(error.kind).to_owned(),
            span: error.span,
        })
        .collect();
    errors.append(&mut parser.errors);
    errors.sort_by_key(|error| error.span.start());

    Parse {
        green: parser.builder.finish(),
        errors,
    }
}

fn lex_message(kind: LexErrorKind) -> &'static str {
    match kind {
        LexErrorKind::UnexpectedChar => "unexpected character",
        LexErrorKind::UnterminatedString => "unterminated string literal",
        LexErrorKind::UnterminatedBlockComment => "unterminated block comment",
        LexErrorKind::InvalidEscape => "unknown escape sequence",
    }
}

const UNARY_BP: u8 = 17;

/// Maximum nesting depth for expressions, `if` chains, and type references.
///
/// Recursive descent recurses once per nesting level (parentheses, prefix
/// operators, blocks, call arguments, ...), so an adversarial file with
/// ~10^4 nested constructs would overflow the stack instead of producing a
/// diagnostic. Past this depth the parser reports `nested too deeply` and
/// stops descending, then resynchronises at the next statement boundary.
const MAX_DEPTH: u32 = 256;

struct Parser<'src> {
    src: &'src str,
    tokens: &'src [crate::token::Token],
    pos: usize,
    builder: GreenNodeBuilder<'static>,
    errors: Vec<SyntaxError>,
    depth: u32,
}

impl<'src> Parser<'src> {
    fn new(src: &'src str, tokens: &'src [crate::token::Token]) -> Self {
        Self {
            src,
            tokens,
            pos: 0,
            builder: GreenNodeBuilder::new(),
            errors: Vec::new(),
            depth: 0,
        }
    }

    // ---- token access ---------------------------------------------------------

    fn nth(&self, n: usize) -> TokenKind {
        self.tokens
            .iter()
            .skip(self.pos)
            .filter(|token| !token.kind.is_trivia())
            .nth(n)
            .map_or(TokenKind::Eof, |token| token.kind)
    }

    fn current(&self) -> TokenKind {
        self.nth(0)
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.current() == kind
    }

    /// Text of the current non-trivia token, or `""` at end of input.
    fn current_text(&self) -> &'src str {
        self.nth_text(0)
    }

    /// Text of the `n`th non-trivia token, or `""` at end of input.
    fn nth_text(&self, n: usize) -> &'src str {
        self.tokens
            .iter()
            .skip(self.pos)
            .filter(|token| !token.kind.is_trivia())
            .nth(n)
            .map_or("", |token| token.text(self.src))
    }

    /// Whether the cursor is on a `test "name" { ... }` item.
    ///
    /// `test` is a contextual keyword: it stays an [`Ident`](TokenKind::Ident) so existing
    /// code that uses `test` as a name keeps parsing. The shape is only a test block when a
    /// string literal and either an opening brace or a `steps` budget follow it.
    fn looks_like_test(&self) -> bool {
        self.at(TokenKind::Ident)
            && self.current_text() == "test"
            && self.nth(1) == TokenKind::Str
            && (self.nth(2) == TokenKind::LBrace
                || (self.nth(2) == TokenKind::Ident && self.nth_text(2) == "steps"))
    }

    fn eat_trivia(&mut self) {
        while let Some(token) = self.tokens.get(self.pos) {
            if !token.kind.is_trivia() {
                break;
            }
            let text = token.text(self.src);
            self.builder.token(SyntaxKind::from(token.kind).raw(), text);
            self.pos += 1;
        }
    }

    fn bump(&mut self) {
        self.eat_trivia();
        let Some(token) = self.tokens.get(self.pos).copied() else {
            return;
        };
        let text = token.text(self.src);
        self.builder.token(SyntaxKind::from(token.kind).raw(), text);
        self.pos += 1;
    }

    fn eat(&mut self, kind: TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokenKind) -> bool {
        if self.eat(kind) {
            true
        } else {
            self.error_expected(kind);
            false
        }
    }

    // ---- nodes and errors -----------------------------------------------------

    fn start(&mut self, kind: SyntaxKind) {
        self.builder.start_node(kind.raw());
    }

    fn finish(&mut self) {
        self.builder.finish_node();
    }

    fn wrap_from(&mut self, checkpoint: rowan::Checkpoint, kind: SyntaxKind) {
        self.builder.start_node_at(checkpoint, kind.raw());
    }

    fn current_span(&self) -> Span {
        self.tokens
            .iter()
            .skip(self.pos)
            .find(|token| !token.kind.is_trivia())
            .map_or_else(
                || Span::empty(u32::try_from(self.src.len()).unwrap_or(u32::MAX)),
                |token| token.span,
            )
    }

    fn error_at_current(&mut self, message: impl Into<String>) {
        let span = self.current_span();
        self.errors.push(SyntaxError {
            message: message.into(),
            span,
        });
    }

    fn error_expected(&mut self, kind: TokenKind) {
        self.error_at_current(format!("expected {}", describe(kind)));
    }

    fn error_bump(&mut self) {
        self.error_at_current("unexpected token");
        if self.at(TokenKind::Eof) {
            return;
        }
        self.start(SyntaxKind::Error);
        self.bump();
        self.finish();
    }

    // ---- items ----------------------------------------------------------------

    fn file(&mut self) {
        self.start(SyntaxKind::File);
        while !self.at(TokenKind::Eof) {
            let before = self.pos;
            self.item();
            if self.pos == before {
                self.error_bump();
            }
        }
        self.bump();
        self.finish();
    }

    fn item(&mut self) {
        let checkpoint = self.builder.checkpoint();
        let has_visibility = self.eat(TokenKind::Pub);

        match self.current() {
            TokenKind::Module => self.module_decl(),
            TokenKind::Use => self.use_decl(),
            TokenKind::Struct => self.struct_def(),
            TokenKind::Enum => self.enum_def(),
            TokenKind::Fn | TokenKind::Warp => self.fn_def(),
            TokenKind::Sprite => self.sprite_def(),
            TokenKind::Stage => self.stage_def(),
            TokenKind::Global => self.global_decl(),
            TokenKind::Var => self.var_decl(),
            TokenKind::Costume => self.costume_decl(),
            TokenKind::When => self.handler_def(),
            _ => {
                if self.looks_like_test() {
                    self.test_def();
                } else {
                    self.error_bump();
                    return;
                }
            }
        }

        if has_visibility {
            self.wrap_from(checkpoint, SyntaxKind::Item);
            self.finish();
        }
    }

    fn module_decl(&mut self) {
        self.start(SyntaxKind::ModuleDecl);
        self.expect(TokenKind::Module);
        self.module_path();
        self.eat(TokenKind::Semi);
        self.finish();
    }

    fn module_path(&mut self) {
        self.start(SyntaxKind::Path);
        if !self.expect(TokenKind::Ident) {
            self.finish();
            return;
        }
        while self.at(TokenKind::Slash) && self.nth(1) == TokenKind::Ident {
            self.bump();
            self.bump();
        }
        self.finish();
    }

    fn use_decl(&mut self) {
        self.start(SyntaxKind::UseDecl);
        self.expect(TokenKind::Use);
        self.module_path();

        if self.at(TokenKind::Dot) && self.nth(1) == TokenKind::LBrace {
            self.bump();
            self.bump();
            while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                let before = self.pos;
                let had_name = self.eat(TokenKind::Ident);
                let had_comma = self.eat(TokenKind::Comma);
                if !had_name || (!had_comma && !self.at(TokenKind::RBrace)) {
                    if self.pos == before {
                        self.error_bump();
                        continue;
                    }
                    break;
                }
            }
            self.expect(TokenKind::RBrace);
        } else if self.at(TokenKind::Dot) && self.nth(1) == TokenKind::Ident {
            self.bump();
            self.bump();
        }

        self.eat(TokenKind::Semi);
        self.finish();
    }

    fn struct_def(&mut self) {
        self.start(SyntaxKind::StructDef);
        self.expect(TokenKind::Struct);
        self.expect(TokenKind::Ident);

        if self.at(TokenKind::LBrace) {
            self.start(SyntaxKind::StructFieldList);
            self.bump();
            while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                let before = self.pos;
                self.struct_field();
                if self.pos == before {
                    self.error_bump();
                }
            }
            self.expect(TokenKind::RBrace);
            self.finish();
        } else {
            self.error_expected(TokenKind::LBrace);
        }

        self.finish();
    }

    fn struct_field(&mut self) {
        self.start(SyntaxKind::StructField);
        if !self.expect(TokenKind::Ident) {
            self.finish();
            return;
        }
        if self.expect(TokenKind::Colon) {
            self.type_ref();
        }
        self.eat(TokenKind::Comma);
        self.finish();
    }

    fn enum_def(&mut self) {
        self.start(SyntaxKind::EnumDef);
        self.expect(TokenKind::Enum);
        self.expect(TokenKind::Ident);

        if self.at(TokenKind::LBrace) {
            self.start(SyntaxKind::EnumVariantList);
            self.bump();
            while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                let before = self.pos;
                self.start(SyntaxKind::EnumVariant);
                if self.expect(TokenKind::Ident) {
                    self.eat(TokenKind::Comma);
                }
                self.finish();
                if self.pos == before {
                    self.error_bump();
                }
            }
            self.expect(TokenKind::RBrace);
            self.finish();
        } else {
            self.error_expected(TokenKind::LBrace);
        }

        self.finish();
    }

    fn fn_def(&mut self) {
        self.start(SyntaxKind::FnDef);
        self.eat(TokenKind::Warp);
        self.expect(TokenKind::Fn);
        self.expect(TokenKind::Ident);

        if self.at(TokenKind::LParen) {
            self.param_list();
        } else {
            self.error_expected(TokenKind::LParen);
        }

        if self.eat(TokenKind::Arrow) {
            self.type_ref();
        }

        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }

        self.finish();
    }

    fn param_list(&mut self) {
        self.start(SyntaxKind::ParamList);
        self.bump();
        while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
            let before = self.pos;
            self.start(SyntaxKind::Param);
            if self.expect(TokenKind::Ident) && self.expect(TokenKind::Colon) {
                self.type_ref();
            }
            self.eat(TokenKind::Comma);
            self.finish();
            if self.pos == before {
                self.error_bump();
            }
        }
        self.expect(TokenKind::RParen);
        self.finish();
    }

    fn type_ref(&mut self) {
        if self.depth >= MAX_DEPTH {
            self.error_at_current("type nested too deeply");
            return;
        }
        self.depth += 1;
        self.start(SyntaxKind::TypeRef);
        self.eat(TokenKind::Mut);

        if !self.at(TokenKind::Ident) {
            self.error_expected(TokenKind::Ident);
            self.finish();
            self.depth -= 1;
            return;
        }

        self.bump();

        if self.at(TokenKind::Lt) {
            self.bump();
            self.type_ref();
            if self.eat(TokenKind::Comma) {
                self.type_ref();
            }
            self.expect(TokenKind::Gt);
        } else {
            while self.at(TokenKind::ColonColon) {
                self.bump();
                self.expect(TokenKind::Ident);
            }
        }

        self.finish();
        self.depth -= 1;
    }

    fn sprite_def(&mut self) {
        self.start(SyntaxKind::SpriteDef);
        self.expect(TokenKind::Sprite);
        self.expect(TokenKind::Ident);
        self.body_block(|parser| parser.sprite_item());
        self.finish();
    }

    fn stage_def(&mut self) {
        self.start(SyntaxKind::StageDef);
        self.expect(TokenKind::Stage);
        self.body_block(|parser| parser.sprite_item());
        self.finish();
    }

    fn body_block(&mut self, mut item: impl FnMut(&mut Self)) {
        if !self.expect(TokenKind::LBrace) {
            return;
        }
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let before = self.pos;
            if self.eat(TokenKind::Semi) {
                continue;
            }
            item(self);
            if self.pos == before {
                self.error_bump();
            }
        }
        self.expect(TokenKind::RBrace);
    }

    fn sprite_item(&mut self) {
        let checkpoint = self.builder.checkpoint();
        let has_visibility = self.eat(TokenKind::Pub);

        match self.current() {
            TokenKind::Var => self.var_decl(),
            TokenKind::Global => self.global_decl(),
            TokenKind::Costume => self.costume_decl(),
            TokenKind::When => self.handler_def(),
            TokenKind::Fn | TokenKind::Warp => self.fn_def(),
            TokenKind::Struct => self.struct_def(),
            TokenKind::Enum => self.enum_def(),
            _ => {
                if self.looks_like_test() {
                    self.test_def();
                } else {
                    self.error_bump();
                    return;
                }
            }
        }

        if has_visibility {
            self.wrap_from(checkpoint, SyntaxKind::Item);
            self.finish();
        }
    }

    fn handler_def(&mut self) {
        self.start(SyntaxKind::HandlerDef);
        self.expect(TokenKind::When);

        if self.at(TokenKind::Ident) {
            self.bump();
            if self.at(TokenKind::LParen) {
                self.arg_list();
            }
        } else {
            self.error_expected(TokenKind::Ident);
        }

        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }

        self.finish();
    }

    fn test_def(&mut self) {
        self.start(SyntaxKind::TestDef);
        // Consume the contextual `test` keyword and its name.
        self.bump();
        self.expect(TokenKind::Str);
        // An optional step budget, so a slow test can ask for more than the default:
        // `test "name" steps 120 { ... }`. The value is checked where the name is read.
        if self.at(TokenKind::Ident) && self.current_text() == "steps" {
            self.bump();
            self.expect(TokenKind::Int);
        }
        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }
        self.finish();
    }

    fn var_decl(&mut self) {
        self.start(SyntaxKind::VarDecl);
        self.expect(TokenKind::Var);
        self.expect(TokenKind::Ident);
        if self.eat(TokenKind::Colon) {
            self.type_ref();
        }
        if self.eat(TokenKind::Eq) {
            self.expr_bp(0);
        }
        self.eat(TokenKind::Semi);
        self.finish();
    }

    fn global_decl(&mut self) {
        self.start(SyntaxKind::GlobalDecl);
        self.expect(TokenKind::Global);
        self.expect(TokenKind::Ident);
        if self.eat(TokenKind::Colon) {
            self.type_ref();
        }
        if self.eat(TokenKind::Eq) {
            self.expr_bp(0);
        }
        self.eat(TokenKind::Semi);
        self.finish();
    }

    fn costume_decl(&mut self) {
        self.start(SyntaxKind::CostumeDecl);
        self.expect(TokenKind::Costume);
        while self.at(TokenKind::Str) {
            self.bump();
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.eat(TokenKind::Semi);
        self.finish();
    }

    // ---- statements -----------------------------------------------------------

    fn block(&mut self) {
        self.start(SyntaxKind::Block);
        if !self.expect(TokenKind::LBrace) {
            self.finish();
            return;
        }

        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let before = self.pos;
            if self.eat(TokenKind::Semi) {
                continue;
            }
            self.stmt();
            if self.pos == before {
                self.error_bump();
            }
        }

        self.expect(TokenKind::RBrace);
        self.finish();
    }

    fn stmt(&mut self) {
        match self.current() {
            TokenKind::Let => self.let_stmt(),
            TokenKind::Var => self.var_decl(),
            TokenKind::Return => self.return_stmt(),
            _ => self.expr_or_assign_stmt(),
        }
    }

    fn let_stmt(&mut self) {
        self.start(SyntaxKind::LetStmt);
        self.expect(TokenKind::Let);
        self.expect(TokenKind::Ident);
        if self.eat(TokenKind::Colon) {
            self.type_ref();
        }
        if self.eat(TokenKind::Eq) {
            self.expr_bp(0);
        } else {
            self.error_expected(TokenKind::Eq);
        }
        self.eat(TokenKind::Semi);
        self.finish();
    }

    fn return_stmt(&mut self) {
        self.start(SyntaxKind::ReturnStmt);
        self.expect(TokenKind::Return);
        if !self.at(TokenKind::Semi) && !self.at(TokenKind::RBrace) {
            self.expr_bp(0);
        }
        self.eat(TokenKind::Semi);
        self.finish();
    }

    fn expr_or_assign_stmt(&mut self) {
        let checkpoint = self.builder.checkpoint();
        self.expr_bp(0);

        if is_assign_op(self.current()) {
            self.wrap_from(checkpoint, SyntaxKind::AssignStmt);
            self.bump();
            self.expr_bp(0);
            self.finish();
        } else {
            self.wrap_from(checkpoint, SyntaxKind::ExprStmt);
            self.finish();
        }

        self.eat(TokenKind::Semi);
    }

    // ---- expressions ----------------------------------------------------------

    fn expr_bp(&mut self, min_bp: u8) {
        // Every recursive expression path (parentheses, prefix operators,
        // binary right-hand sides, call/index bases, block and control
        // bodies) funnels through here, so one guard caps them all. The
        // callers have already consumed their opening token, so returning
        // without consuming still unwinds to a resynchronising loop that
        // consumes the rest of the input as further statements.
        if self.depth >= MAX_DEPTH {
            self.error_at_current("expression nested too deeply");
            return;
        }
        let entry_depth = self.depth;
        self.depth += 1;
        let checkpoint = self.builder.checkpoint();
        self.prefix();

        while let Some((lbp, rbp)) = binary_op(self.current()) {
            if lbp < min_bp {
                break;
            }
            // Each wrap nests another `BinaryExpr` around all previous ones,
            // so a long operator chain builds a tree as deep as its length
            // even though this loop does not recurse. Count wraps against
            // the same budget (restored below) and stop wrapping past it;
            // the caller resynchronises on the remaining operators.
            if self.depth >= MAX_DEPTH {
                self.error_at_current("expression nested too deeply");
                break;
            }
            self.depth += 1;
            let operator = self.current();
            self.wrap_from(checkpoint, SyntaxKind::BinaryExpr);
            self.bump();
            if operator == TokenKind::As {
                // `x as f64` takes a type on the right, not an expression.
                self.type_ref();
            } else {
                self.expr_bp(rbp);
            }
            self.finish();
        }
        self.depth = entry_depth;
    }

    fn prefix(&mut self) {
        match self.current() {
            TokenKind::Minus | TokenKind::Bang | TokenKind::Plus => {
                self.start(SyntaxKind::PrefixExpr);
                self.bump();
                self.expr_bp(UNARY_BP);
                self.finish();
            }
            _ => self.atom(),
        }
    }

    fn atom(&mut self) {
        match self.current() {
            TokenKind::Int
            | TokenKind::Float
            | TokenKind::Str
            | TokenKind::True
            | TokenKind::False => {
                self.start(SyntaxKind::LiteralExpr);
                self.bump();
                self.finish();
            }
            TokenKind::Ident => self.path_expr(),
            TokenKind::LParen => {
                let checkpoint = self.builder.checkpoint();
                self.start(SyntaxKind::ParenExpr);
                self.bump();
                self.expr_bp(0);
                self.expect(TokenKind::RParen);
                self.finish();
                self.postfix(checkpoint);
            }
            TokenKind::Dot if self.nth(1) == TokenKind::LBrace => {
                let checkpoint = self.builder.checkpoint();
                self.struct_lit();
                self.postfix(checkpoint);
            }
            TokenKind::LBracket => {
                let checkpoint = self.builder.checkpoint();
                self.array_lit();
                self.postfix(checkpoint);
            }
            TokenKind::If => self.if_expr(),
            TokenKind::While => self.while_expr(),
            TokenKind::Forever => self.forever_expr(),
            TokenKind::Repeat => self.repeat_expr(),
            TokenKind::For => self.for_expr(),
            TokenKind::LBrace => {
                self.start(SyntaxKind::BlockExpr);
                self.block();
                self.finish();
            }
            _ => self.error_bump(),
        }
    }

    fn path_expr(&mut self) {
        let checkpoint = self.builder.checkpoint();
        self.start(SyntaxKind::PathExpr);
        self.bump();
        while self.at(TokenKind::ColonColon) {
            self.bump();
            if !self.expect(TokenKind::Ident) {
                break;
            }
        }
        self.finish();
        self.postfix(checkpoint);
    }

    fn postfix(&mut self, checkpoint: rowan::Checkpoint) {
        // Each wrap nests another node around all previous ones, so a long
        // call/field/index chain builds a tree as deep as its length even
        // though this loop does not recurse. Count wraps against the same
        // depth budget (restored on exit) and stop wrapping past it.
        let entry_depth = self.depth;
        loop {
            let is_postfix = matches!(self.current(), TokenKind::LParen | TokenKind::LBracket)
                || (self.at(TokenKind::Dot) && self.nth(1) == TokenKind::Ident);
            if !is_postfix {
                break;
            }
            if self.depth >= MAX_DEPTH {
                self.error_at_current("expression nested too deeply");
                break;
            }
            self.depth += 1;
            match self.current() {
                TokenKind::LParen => {
                    self.wrap_from(checkpoint, SyntaxKind::CallExpr);
                    self.arg_list();
                    self.finish();
                }
                TokenKind::Dot => {
                    self.wrap_from(checkpoint, SyntaxKind::FieldExpr);
                    self.bump();
                    self.bump();
                    self.finish();
                }
                TokenKind::LBracket => {
                    self.wrap_from(checkpoint, SyntaxKind::IndexExpr);
                    self.bump();
                    self.expr_bp(0);
                    self.expect(TokenKind::RBracket);
                    self.finish();
                }
                _ => break,
            }
        }
        self.depth = entry_depth;
    }

    fn arg_list(&mut self) {
        self.start(SyntaxKind::ArgList);
        self.expect(TokenKind::LParen);
        while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
            let before = self.pos;
            self.expr_bp(0);
            if !self.eat(TokenKind::Comma) {
                break;
            }
            if self.pos == before {
                self.error_bump();
            }
        }
        self.expect(TokenKind::RParen);
        self.finish();
    }

    fn struct_lit(&mut self) {
        self.start(SyntaxKind::StructLitExpr);
        self.expect(TokenKind::Dot);
        self.expect(TokenKind::LBrace);
        self.start(SyntaxKind::FieldInitList);

        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let before = self.pos;
            self.field_init();
            if !self.eat(TokenKind::Comma) && self.pos == before {
                self.error_bump();
            }
        }

        self.finish();
        self.expect(TokenKind::RBrace);
        self.finish();
    }

    fn field_init(&mut self) {
        self.start(SyntaxKind::FieldInit);
        if self.expect(TokenKind::Ident) && self.eat(TokenKind::Colon) {
            self.expr_bp(0);
        }
        self.finish();
    }

    fn array_lit(&mut self) {
        self.start(SyntaxKind::ArrayExpr);
        self.expect(TokenKind::LBracket);
        while !self.at(TokenKind::RBracket) && !self.at(TokenKind::Eof) {
            let before = self.pos;
            self.expr_bp(0);
            if !self.eat(TokenKind::Comma) && self.pos == before {
                self.error_bump();
            }
        }
        self.expect(TokenKind::RBracket);
        self.finish();
    }

    fn if_expr(&mut self) {
        // An `else if` chain recurses straight into `if_expr` without passing
        // through `expr_bp`, so it needs its own guard on the same counter.
        if self.depth >= MAX_DEPTH {
            self.error_at_current("expression nested too deeply");
            return;
        }
        self.depth += 1;
        self.start(SyntaxKind::IfExpr);
        self.expect(TokenKind::If);
        self.expr_bp(0);

        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }

        if self.eat(TokenKind::Else) {
            if self.at(TokenKind::If) {
                self.if_expr();
            } else if self.at(TokenKind::LBrace) {
                self.block();
            } else {
                self.error_expected(TokenKind::LBrace);
            }
        }

        self.finish();
        self.depth -= 1;
    }

    fn while_expr(&mut self) {
        self.start(SyntaxKind::WhileExpr);
        self.expect(TokenKind::While);
        self.expr_bp(0);
        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }
        self.finish();
    }

    fn forever_expr(&mut self) {
        self.start(SyntaxKind::ForeverExpr);
        self.expect(TokenKind::Forever);
        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }
        self.finish();
    }

    fn repeat_expr(&mut self) {
        self.start(SyntaxKind::RepeatExpr);
        self.expect(TokenKind::Repeat);
        self.expr_bp(0);
        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }
        self.finish();
    }

    fn for_expr(&mut self) {
        self.start(SyntaxKind::ForExpr);
        self.expect(TokenKind::For);
        self.expect(TokenKind::Ident);
        self.expect(TokenKind::In);
        self.expr_bp(0);
        if self.at(TokenKind::LBrace) {
            self.block();
        } else {
            self.error_expected(TokenKind::LBrace);
        }
        self.finish();
    }
}

fn is_assign_op(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Eq
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
    )
}

/// Binding powers, loosest first. `(left, right)`; right-left difference encodes
/// associativity.
fn binary_op(kind: TokenKind) -> Option<(u8, u8)> {
    Some(match kind {
        TokenKind::DotDot => (1, 2),
        TokenKind::PipePipe => (3, 4),
        TokenKind::AmpAmp => (5, 6),
        TokenKind::EqEq | TokenKind::NotEq => (7, 8),
        TokenKind::Lt | TokenKind::Le | TokenKind::Gt | TokenKind::Ge => (9, 10),
        TokenKind::Plus | TokenKind::Minus => (11, 12),
        TokenKind::Star | TokenKind::Slash | TokenKind::Percent => (13, 14),
        TokenKind::As => (15, 16),
        _ => return None,
    })
}

fn describe(kind: TokenKind) -> String {
    match kind {
        TokenKind::Ident => "an identifier".to_owned(),
        TokenKind::Int | TokenKind::Float => "a number".to_owned(),
        TokenKind::Str => "a string".to_owned(),
        TokenKind::Eof => "end of file".to_owned(),
        other => other
            .text()
            .map_or_else(|| "a token".to_owned(), |text| format!("`{text}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    use crate::kind::{SyntaxKind, SyntaxNode};

    fn text_of(src: &str) -> String {
        parse(src).syntax().text().to_string()
    }

    fn has_direct_token(node: &SyntaxNode, kind: SyntaxKind) -> bool {
        node.children_with_tokens()
            .filter_map(|element| element.into_token())
            .any(|token| token.kind() == kind)
    }

    fn binary_with(node: &SyntaxNode, kind: SyntaxKind) -> Vec<SyntaxNode> {
        node.descendants()
            .filter(|child| child.kind() == SyntaxKind::BinaryExpr && has_direct_token(child, kind))
            .collect()
    }

    #[test]
    fn stdlib_parses_without_errors() {
        for (name, src) in [
            ("vec2", include_str!("../../../std/vec2.hd")),
            ("math", include_str!("../../../std/math.hd")),
            ("physics", include_str!("../../../std/physics.hd")),
        ] {
            let parsed = parse(src);
            assert!(parsed.ok(), "{name}.hd reported {:?}", parsed.errors());
            assert_eq!(
                parsed.syntax().text().to_string(),
                src,
                "{name}.hd not lossless"
            );
        }
    }

    #[test]
    fn parse_is_lossless() {
        let fixtures = [
            "",
            "   \n\t",
            "module a/b\n",
            "fn f() { 1 + 2 * 3 }",
            "sprite P { costume \"a\", \"b\"  var v: f64 = 0 }",
            "when flag { forever { pos.x += 1.5 } }",
            "struct S { x: f64 y: list<S> }",
            "fn f( { }",
            "}}}",
            "let = = =",
        ];
        for src in fixtures {
            assert_eq!(text_of(src), src, "not lossless for {src:?}");
        }
    }

    #[test]
    fn multiplication_binds_tighter_than_addition() {
        let file = parse("fn f() { 1 + 2 * 3 }").syntax();
        let plus = binary_with(&file, SyntaxKind::Plus);
        assert_eq!(plus.len(), 1, "expected one plus node");

        let nested = plus[0]
            .children()
            .find(|child| child.kind() == SyntaxKind::BinaryExpr)
            .expect("right operand should be a binary expression");
        assert!(has_direct_token(&nested, SyntaxKind::Star));
    }

    #[test]
    fn subtraction_is_left_associative() {
        let file = parse("fn f() { 1 - 2 - 3 }").syntax();
        let minus = binary_with(&file, SyntaxKind::Minus);
        assert_eq!(minus.len(), 2);

        let outer = &minus[0];
        let first_child = outer.children().next().expect("outer has children");
        assert_eq!(first_child.kind(), SyntaxKind::BinaryExpr);
    }

    #[test]
    fn field_access_chains_left_to_right() {
        let file = parse("fn f() { a.b.c }").syntax();
        let fields: Vec<_> = file
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::FieldExpr)
            .collect();
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields[0].children().next().map(|node| node.kind()),
            Some(SyntaxKind::FieldExpr)
        );
    }

    #[test]
    fn unary_binds_tighter_than_multiplication() {
        let file = parse("fn f() { -a * b }").syntax();
        let mul = binary_with(&file, SyntaxKind::Star);
        assert_eq!(mul.len(), 1);
        assert_eq!(
            mul[0].children().next().map(|node| node.kind()),
            Some(SyntaxKind::PrefixExpr)
        );
    }

    #[test]
    fn handlers_and_sprite_bodies_parse() {
        let src = r#"
sprite Player {
    costume "idle", "run"
    var vel: Vec2 = .{ x: 0.0, y: 0.0 }

    when flag { forever { vel.x = axis("left", "right") * 4.0 } }
    when key("space") { jump(12.0) }
    when clone { die() }
    when broadcast(explode) { die() }
}
"#;
        let parsed = parse(src);
        assert!(parsed.ok(), "{:?}", parsed.errors());
        assert_eq!(text_of(src), src);
        assert_eq!(
            parsed
                .syntax()
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::HandlerDef)
                .count(),
            4
        );
    }

    #[test]
    fn test_blocks_parse_inside_and_outside_a_sprite() {
        let src = r#"
test "module level" { assert(true) }

sprite Cat {
    test "inside" {
        assert_eq(1 + 1, 2)
    }
}
"#;
        let parsed = parse(src);
        assert!(parsed.ok(), "{:?}", parsed.errors());
        assert_eq!(text_of(src), src);
        let tests: Vec<_> = parsed
            .syntax()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::TestDef)
            .collect();
        assert_eq!(tests.len(), 2);
        // The name is a string literal, so an identifier named `test` stays usable.
        assert!(
            tests
                .iter()
                .all(|node| node.children_with_tokens().any(|element| element
                    .as_token()
                    .is_some_and(|token| token.kind() == SyntaxKind::Str)))
        );
    }

    #[test]
    fn a_plain_identifier_named_test_is_not_a_test_block() {
        // `test` only introduces a block when a string and a brace follow, so a call to a
        // function named `test` keeps parsing.
        let src = "fn f() { test(1) }\n";
        let parsed = parse(src);
        assert!(parsed.ok(), "{:?}", parsed.errors());
        assert!(
            !parsed
                .syntax()
                .descendants()
                .any(|node| node.kind() == SyntaxKind::TestDef)
        );
    }

    #[test]
    fn a_test_can_declare_its_own_step_budget() {
        let src = "sprite Cat {\n    test \"slow\" steps 120 { assert(true) }\n}\n";
        let parsed = parse(src);
        assert!(parsed.ok(), "{:?}", parsed.errors());
        assert_eq!(text_of(src), src);

        let test = parsed
            .syntax()
            .descendants()
            .find(|node| node.kind() == SyntaxKind::TestDef)
            .expect("the budgeted test parses");
        let header: Vec<String> = test
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| !token.kind().is_trivia())
            .map(|token| token.text().to_owned())
            .collect();
        assert_eq!(
            header[..4],
            ["test", "\"slow\"", "steps", "120"],
            "{header:?}"
        );
        // The body still parses as a block, not as part of the header.
        assert!(
            test.children()
                .any(|child| child.kind() == SyntaxKind::Block),
            "a budgeted test keeps its body"
        );
    }

    #[test]
    fn casts_take_a_type_on_the_right() {
        let file = parse("fn f() { 1 as f64 }").syntax();
        let cast = file
            .descendants()
            .find(|node| node.kind() == SyntaxKind::BinaryExpr)
            .expect("a binary expression");
        assert!(
            cast.children()
                .any(|child| child.kind() == SyntaxKind::TypeRef),
            "the right-hand side should be a TypeRef"
        );
        assert!(
            !cast
                .descendants()
                .any(|child| child.kind() == SyntaxKind::PathExpr),
            "the type must not be parsed as a value"
        );
    }

    #[test]
    fn recovers_from_a_missing_brace() {
        let src = "fn f( { }";
        let parsed = parse(src);
        assert!(!parsed.ok());
        assert_eq!(parsed.syntax().text().to_string(), src);
    }

    #[test]
    fn every_prefix_parses_without_panicking_and_stays_lossless() {
        let src = "sprite P {\n  var v: list<Vec2> = []\n  when flag { v.x += 1 }\n}\n";
        for (end, _) in src.char_indices() {
            let prefix = &src[..end];
            assert_eq!(parse(prefix).syntax().text().to_string(), prefix);
        }
        assert_eq!(parse(src).syntax().text().to_string(), src);
    }

    fn assert_nested_too_deeply(src: &str) {
        let parsed = parse(src);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| error.message.contains("deeply")),
            "expected a nesting diagnostic, got {:?}",
            parsed.errors()
        );
        assert_eq!(
            parsed.syntax().text().to_string(),
            src,
            "over-deep input must stay lossless"
        );
    }

    #[test]
    fn deeply_nested_parens_do_not_overflow() {
        let src = format!("fn f() {{ {}1{} }}", "(".repeat(10_000), ")".repeat(10_000));
        assert_nested_too_deeply(&src);
    }

    #[test]
    fn deep_prefix_chain_does_not_overflow() {
        let src = format!("fn f() {{ {}1 }}", "-".repeat(10_000));
        assert_nested_too_deeply(&src);
    }

    #[test]
    fn deeply_nested_blocks_do_not_overflow() {
        let src = format!("fn f() {{ {}1{} }}", "{".repeat(10_000), "}".repeat(10_000));
        assert_nested_too_deeply(&src);
    }

    #[test]
    fn deep_else_if_chain_does_not_overflow() {
        let src = format!(
            "fn f() {{ if true {{ 1 }} {} }}",
            "else if true { 1 } ".repeat(10_000)
        );
        assert_nested_too_deeply(&src);
    }

    #[test]
    fn long_binary_chain_does_not_overflow() {
        let src = format!("fn f() {{ 1{} }}", "+1".repeat(10_000));
        assert_nested_too_deeply(&src);
    }

    #[test]
    fn long_field_chain_does_not_overflow() {
        let src = format!("fn f() {{ a{} }}", ".b".repeat(10_000));
        assert_nested_too_deeply(&src);
    }

    #[test]
    fn deeply_nested_type_refs_do_not_overflow() {
        let src = format!(
            "fn f(x: {}f64{}) {{ 1 }}",
            "list<".repeat(10_000),
            ">".repeat(10_000)
        );
        assert_nested_too_deeply(&src);
    }
}
