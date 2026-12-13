//! Canonical source formatter.
//!
//! Formatting is structural, not textual: layout decisions come from each token's place
//! in the syntax tree, so the same tree always produces the same bytes. That makes
//! idempotence a consequence of the design rather than a property to defend with
//! special cases, and it means the formatter cannot change program meaning — it only
//! chooses whitespace between tokens it already has.
//!
//! Comments are kept. Blank lines are preserved, at most one at a time, so a reader's
//! grouping survives formatting while vertical drift does not accumulate.

use std::collections::HashSet;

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

    let mut line_starts: HashSet<TextSize> = HashSet::new();
    for node in root.descendants() {
        if starts_line(node.kind()) {
            if let Some(first) = first_significant(&node) {
                line_starts.insert(first.text_range().start());
            }
        }
    }

    let mut out = String::with_capacity(src.len() + src.len() / 8);
    let mut indent = 0_usize;
    let mut at_line_start = true;
    let mut emitted_any = false;
    let mut prev: Option<(SyntaxKind, SyntaxKind)> = None;
    let mut last_end = TextSize::from(0);

    for element in root.descendants_with_tokens() {
        let Some(token) = element.into_token() else {
            continue;
        };
        let kind = token.kind();
        if kind == SyntaxKind::Whitespace || kind == SyntaxKind::Eof {
            continue;
        }

        let parent = token.parent().map_or(SyntaxKind::File, |node| node.kind());
        let start = token.text_range().start();
        let gap = src
            .get(usize::from(last_end)..usize::from(start))
            .unwrap_or_default();
        let newlines = gap.matches('\n').count();
        let blank_before = newlines >= 2;

        if kind == SyntaxKind::LineComment || kind == SyntaxKind::BlockComment {
            if !at_line_start && newlines > 0 {
                out.push('\n');
                at_line_start = true;
            } else if !at_line_start {
                out.push(' ');
            }

            if at_line_start && blank_before && emitted_any && !out.ends_with("\n\n") {
                out.push('\n');
            }
            if at_line_start {
                push_indent(&mut out, indent);
                at_line_start = false;
            }

            out.push_str(token.text());
            if kind == SyntaxKind::LineComment {
                out.push('\n');
                at_line_start = true;
            }

            emitted_any = true;
            prev = Some((kind, parent));
            last_end = token.text_range().end();
            continue;
        }

        let closes_block = kind == SyntaxKind::RBrace && is_block_container(parent);
        let opens_block = kind == SyntaxKind::LBrace && is_block_container(parent);
        if closes_block {
            indent = indent.saturating_sub(1);
        }

        let starts = line_starts.contains(&start);
        let after_semi = prev.is_some_and(|(kind, _)| kind == SyntaxKind::Semi);
        let after_nonempty_block =
            closes_block && prev.is_some_and(|(kind, _)| kind != SyntaxKind::LBrace);
        let needs_newline = starts || after_semi || after_nonempty_block;

        if needs_newline && !at_line_start {
            out.push('\n');
            at_line_start = true;
        }
        if at_line_start && blank_before && emitted_any && !out.ends_with("\n\n") {
            out.push('\n');
        }

        if at_line_start {
            push_indent(&mut out, indent);
            at_line_start = false;
        } else if let Some((prev_kind, prev_parent)) = prev {
            if needs_space(prev_kind, prev_parent, kind, parent) {
                out.push(' ');
            }
        }

        out.push_str(token.text());
        emitted_any = true;

        if opens_block {
            indent += 1;
        }
        prev = Some((kind, parent));
        last_end = token.text_range().end();
    }

    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    out
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str(INDENT);
    }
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
            | SyntaxKind::TestDef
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
            | SyntaxKind::DotDot
            | SyntaxKind::ColonColon
            | SyntaxKind::Colon
    ) {
        return false;
    }

    // A field access hugs its dot; a struct literal is a value and keeps its spacing.
    if current == SyntaxKind::Dot {
        return current_parent == SyntaxKind::StructLitExpr;
    }

    // A call hugs its argument list; a parenthesised expression does not.
    if current == SyntaxKind::LParen {
        return !matches!(current_parent, SyntaxKind::ArgList | SyntaxKind::ParamList);
    }
    // Indexing hugs its subject; an array literal takes the spacing its context earned.
    if current == SyntaxKind::LBracket {
        return current_parent != SyntaxKind::IndexExpr;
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
            "fn f(){let x=[1,2,3]}",
            "sprite Cat{test \"works\"{assert(1+1==2)}}",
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
    fn formats_a_test_block_on_its_own_lines() {
        let out = format("sprite Cat{test \"works\"{assert(1+1==2)}}");
        assert_eq!(
            out,
            "sprite Cat {\n    test \"works\" {\n        assert(1 + 1 == 2)\n    }\n}\n"
        );
    }

    #[test]
    fn keeps_a_test_step_budget_on_the_header_line() {
        let out = format("sprite Cat{test \"slow\"steps 120{assert(true)}}");
        assert_eq!(
            out,
            "sprite Cat {\n    test \"slow\" steps 120 {\n        assert(true)\n    }\n}\n"
        );
        assert_eq!(out, format(&out), "not idempotent with a budget");
    }

    #[test]
    fn keeps_struct_literals_inline() {
        let out = format("fn f(){let v=.{x:1.0,y:2.0}}");
        assert!(out.contains("= .{ x: 1.0, y: 2.0 }"), "{out:?}");
    }

    #[test]
    fn keeps_a_space_before_a_struct_literal() {
        let out = format("fn f(){let v:Vec2=.{x:1.0}}");
        assert!(out.contains("= .{"), "{out:?}");
        assert!(!out.contains("=."), "{out:?}");
    }

    #[test]
    fn keeps_parentheses_spaced_from_operators() {
        let out = format("fn lerp(a:f64,b:f64,t:f64)->f64{a+(b-a)*t}");
        assert!(out.contains("a + (b - a) * t"), "{out:?}");
        assert!(!out.contains("a +("), "{out:?}");
    }

    #[test]
    fn preserves_a_single_blank_line_between_items() {
        let out = format("module a/b\n\nstruct S{x:f64}\n");
        assert_eq!(out, "module a/b\n\nstruct S {\n    x: f64\n}\n");
    }

    #[test]
    fn collapses_runs_of_blank_lines() {
        let out = format("module a/b\n\n\n\nstruct S{x:f64}\n");
        assert_eq!(out, "module a/b\n\nstruct S {\n    x: f64\n}\n");
    }

    #[test]
    fn keeps_doc_comments_and_line_comments() {
        let src = "//! top doc\n\n// note\nfn f(){1} // trailing\n";
        let out = format(src);
        assert!(out.starts_with("//! top doc\n\n"), "{out:?}");
        assert!(out.contains("// note\n"), "{out:?}");
        assert!(
            out.contains("1\n") || out.contains("1 // trailing"),
            "{out:?}"
        );
        assert!(out.contains("// trailing"), "{out:?}");
        assert_eq!(out, format(&out), "not idempotent with comments");
    }

    #[test]
    fn puts_else_on_the_closing_brace_line() {
        let out = format("fn f(){if a{1}else{2}}");
        assert!(out.contains("} else {"), "{out:?}");
    }
}
