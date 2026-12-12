//! Canonical source formatter.
//!
//! Formatting is structural, not textual: layout decisions come from each token's place
//! in the syntax tree, so the same tree always produces the same bytes. That makes
//! idempotence a consequence of the design rather than a property to defend with
//! special cases, and it means the formatter cannot change program meaning — it only
//! chooses whitespace between tokens it already has.

use std::collections::HashMap;

use rowan::TextSize;

use crate::kind::{SyntaxKind, SyntaxNode, SyntaxToken};
use crate::parser::parse;

const INDENT: &str = "    ";

/// Formats `src` into canonical Heddle source.
///
/// Invalid input still formats: tokens the parser could not place keep their order, so a
/// user can format a half-written file without losing anything.
#[must_use]
pub fn format(src: &str) -> String {
    let parsed = parse(src);
    let root = parsed.syntax();

    let mut line_starts: HashMap<TextSize, bool> = HashMap::new();
    for node in root.descendants() {
        if starts_line(node.kind()) {
            let Some(first) = first_significant(&node) else {
                continue;
            };
            let at_file_level = node
                .parent()
                .is_some_and(|parent| parent.kind() == SyntaxKind::File);
            line_starts
                .entry(first.text_range().start())
                .or_insert(at_file_level);
        }
    }

    let mut out = String::with_capacity(src.len() + src.len() / 8);
    let mut indent = 0_usize;
    let mut at_line_start = true;
    let mut first_token = true;
    let mut prev: Option<(SyntaxKind, SyntaxKind)> = None;

    for element in root.descendants_with_tokens() {
        let Some(token) = element.into_token() else {
            continue;
        };
        let kind = token.kind();
        if kind.is_trivia() || kind == SyntaxKind::Eof {
            continue;
        }

        let parent = token.parent().map_or(SyntaxKind::File, |node| node.kind());
        let closes_block = kind == SyntaxKind::RBrace && is_block_container(parent);
        let opens_block = kind == SyntaxKind::LBrace && is_block_container(parent);

        if closes_block {
            indent = indent.saturating_sub(1);
        }

        let start = token.text_range().start();
        let (starts_line, at_file_level) = line_starts
            .get(&start)
            .copied()
            .map_or((false, false), |file_level| (true, file_level));

        let needs_newline = starts_line
            || (closes_block && prev.map(|(kind, _)| kind) != Some(SyntaxKind::LBrace))
            || prev.map(|(kind, _)| kind) == Some(SyntaxKind::Semi);

        if needs_newline && !at_line_start {
            out.push('\n');
            at_line_start = true;
        }

        if needs_newline && at_file_level && !first_token && at_line_start && !out.ends_with("\n\n")
        {
            out.push('\n');
        }

        if at_line_start {
            for _ in 0..indent {
                out.push_str(INDENT);
            }
            at_line_start = false;
        } else if let Some((prev_kind, prev_parent)) = prev {
            if needs_space(prev_kind, prev_parent, kind, parent) {
                out.push(' ');
            }
        }

        out.push_str(token.text());
        first_token = false;

        if opens_block {
            indent += 1;
        }
        prev = Some((kind, parent));
    }

    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    out
}

fn first_significant(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())
}

fn starts_line(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::ModuleDecl
            | SyntaxKind::UseDecl
            | SyntaxKind::StructDef
            | SyntaxKind::EnumDef
            | SyntaxKind::FnDef
            | SyntaxKind::SpriteDef
            | SyntaxKind::StageDef
            | SyntaxKind::GlobalDecl
            | SyntaxKind::VarDecl
            | SyntaxKind::CostumeDecl
            | SyntaxKind::HandlerDef
            | SyntaxKind::LetStmt
            | SyntaxKind::ReturnStmt
            | SyntaxKind::ExprStmt
            | SyntaxKind::AssignStmt
            | SyntaxKind::StructField
            | SyntaxKind::EnumVariant
    )
}

fn is_block_container(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::Block
            | SyntaxKind::StructFieldList
            | SyntaxKind::EnumVariantList
            | SyntaxKind::SpriteDef
            | SyntaxKind::StageDef
    )
}

fn needs_space(
    prev: SyntaxKind,
    prev_parent: SyntaxKind,
    current: SyntaxKind,
    current_parent: SyntaxKind,
) -> bool {
    // Inline struct literals read better with breathing room: `.{ x: 1 }`.
    if prev == SyntaxKind::LBrace && prev_parent == SyntaxKind::StructLitExpr {
        return true;
    }
    if current == SyntaxKind::RBrace
        && current_parent == SyntaxKind::StructLitExpr
        && prev != SyntaxKind::LBrace
    {
        return true;
    }

    // Module paths are written without spaces: `module a/b`.
    if (prev == SyntaxKind::Slash && prev_parent == SyntaxKind::Path)
        || (current == SyntaxKind::Slash && current_parent == SyntaxKind::Path)
    {
        return false;
    }

    // Nothing hugs the token before it.
    if matches!(
        prev,
        SyntaxKind::LBrace
            | SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::Dot
            | SyntaxKind::DotDot
            | SyntaxKind::ColonColon
            | SyntaxKind::At
    ) {
        return false;
    }

    // Nothing hugs the token after it.
    if matches!(
        current,
        SyntaxKind::RBrace
            | SyntaxKind::RParen
            | SyntaxKind::RBracket
            | SyntaxKind::Comma
            | SyntaxKind::Semi
            | SyntaxKind::Dot
            | SyntaxKind::DotDot
            | SyntaxKind::ColonColon
            | SyntaxKind::Colon
            | SyntaxKind::LParen
            | SyntaxKind::LBracket
    ) {
        return false;
    }

    if current == SyntaxKind::LBrace {
        return prev != SyntaxKind::Dot;
    }

    // A prefix operator binds to its operand: `-x`, `!ok`.
    if prev_parent == SyntaxKind::PrefixExpr
        && matches!(
            prev,
            SyntaxKind::Minus | SyntaxKind::Bang | SyntaxKind::Plus
        )
    {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::format;
    use crate::parser::parse;

    fn significant_texts(src: &str) -> Vec<String> {
        parse(src)
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| !token.kind().is_trivia())
            .map(|token| token.text().to_owned())
            .collect()
    }

    fn fixtures() -> Vec<&'static str> {
        vec![
            "",
            "   \n",
            include_str!("../../../std/vec2.hd"),
            include_str!("../../../std/math.hd"),
            include_str!("../../../std/physics.hd"),
            "fn f(){1+2}",
            "sprite P{var v:Vec2=.{x:0.0,y:0.0}when flag{forever{v.x+=1.0}}}",
            "if a<b{1}else if a>b{-1}else{0}",
            "fn f(){for i in 0..10{f(i)}while ok(){step()}repeat 3{tick()}}",
            "let x=[1,2,3]",
            "fn f(){let x=[1,2,3]}",
            "// only a comment\n",
            "fn broken( { }",
        ]
    }

    #[test]
    fn formatting_is_idempotent() {
        for src in fixtures() {
            let once = format(src);
            let twice = format(&once);
            assert_eq!(once, twice, "not idempotent for {src:?}");
        }
    }

    #[test]
    fn formatting_preserves_every_significant_token() {
        for src in fixtures() {
            assert_eq!(
                significant_texts(src),
                significant_texts(&format(src)),
                "token stream changed for {src:?}"
            );
        }
    }

    #[test]
    fn formatting_keeps_files_parsable() {
        for src in fixtures() {
            let formatted = format(src);
            let parsed = parse(&formatted);
            assert!(
                parsed.errors().len() <= parse(src).errors().len(),
                "formatting introduced errors for {src:?}: {:?}",
                parsed.errors()
            );
        }
    }

    #[test]
    fn expands_a_compact_function() {
        assert_eq!(format("fn f(){1+2}"), "fn f() {\n    1 + 2\n}\n");
    }

    #[test]
    fn keeps_struct_literals_inline() {
        let out = format("fn f(){let v=.{x:1.0,y:2.0}}");
        assert!(out.contains(".{ x: 1.0, y: 2.0 }"), "{out:?}");
    }

    #[test]
    fn separates_top_level_items_with_a_blank_line() {
        let out = format("module a/b\nstruct S{x:f64}\n");
        assert_eq!(out, "module a/b\n\nstruct S {\n    x: f64\n}\n");
    }

    #[test]
    fn puts_else_on_the_closing_brace_line() {
        let out = format("fn f(){if a{1}else{2}}");
        assert!(out.contains("} else {"), "{out:?}");
    }
}
