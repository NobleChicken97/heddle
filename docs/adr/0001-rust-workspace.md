# ADR-0001 — Rust, single workspace

Status: accepted. Date: 2026-12-12.

## Context

The compiler must be fast enough that an editor round-trip is imperceptible, small enough
to ship to WebAssembly, and unsafe-free enough to trust with generated code. The three
candidate platforms were Rust, TypeScript, and Go.

## Decision

Rust, in one Cargo workspace, with one crate per pipeline stage.

- **Rust** because the front end benefits from zero-copy spans and arena allocation, the
  optimizer is pointer-chasing graph work, and `wasm32-unknown-unknown` gives the browser
  IDE the exact same compiler as the CLI. TypeScript's startup and allocation costs would
  show up precisely in the LSP path, which is a headline feature.
- **One workspace** so every stage is a library with a pure API; only `heddle-cli`,
  `heddle-lsp`, and `heddle-mcp` are binaries.
- **`unsafe_code = "deny"`** at the workspace level. If a stage needs `unsafe`, that is a
  design problem to discuss, not a local exception.

## Consequences

- A Rust toolchain and a system linker are required to build.
- Compile times are real; the workspace is kept shallow and `cargo`'s incremental build
  is part of the development loop.
- The browser IDE depends on `wasm32` compatibility for every core crate, which rules out
  native-threading crates in the compiler path.

## Alternatives rejected

- **TypeScript**: fastest to prototype, but the WASM story and the incremental LSP story
  are both weaker, and the optimizer would allocate per node.
- **Go**: good compile times, but no zero-cost generics for the visitor patterns here and
  a poor WASM footprint for the IDE.
