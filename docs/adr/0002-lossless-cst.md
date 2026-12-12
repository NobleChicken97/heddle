# ADR-0002 — Lossless CST via rowan

Status: accepted. Date: 2026-12-12.

## Context

Three consumers need the same source tree: the compiler, the formatter, and the language
server. A conventional AST discards whitespace and parenthesisation, which makes formatting
lossy and makes incremental re-parsing harder. A second, CST-specific parser per consumer
would duplicate error handling three times.

## Decision

One lossless concrete syntax tree built on `rowan`, produced by a hand-written
recursive-descent parser.

- Every token, including whitespace and comments, is a node in the tree.
- Typed AST views are thin wrappers over `SyntaxNode` cursors; they cost nothing and can be
  created anywhere without a second parse.
- The formatter rewrites trivia rather than re-printing from a lossy model, so comments and
  blank lines survive by construction.
- The LSP can reparse only the changed subtree later, which is where the 100 ms budget goes.

## Consequences

- `rowan` is a dependency we do not control; its green-tree model is stable and widely used
  by rust-analyzer, so the risk is acceptable.
- Parser code is slightly more verbose than a direct AST parser: it emits events that are
  later materialised into a tree.
- Error recovery must be designed alongside the grammar rather than bolted on.

## Alternatives rejected

- **Plain AST**: simplest to write, but forces a second parser for formatting and loses
  comment placement.
- **Tree-sitter grammar**: excellent incremental parsing, but generated parsers are hard to
  extend with domain-specific recovery and the grammar would live outside Rust.
