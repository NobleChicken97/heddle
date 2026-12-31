# Heddle

[![ci](https://github.com/NobleChicken97/heddle/actions/workflows/ci.yml/badge.svg)](https://github.com/NobleChicken97/heddle/actions/workflows/ci.yml) [![release](https://github.com/NobleChicken97/heddle/actions/workflows/release.yml/badge.svg)](https://github.com/NobleChicken97/heddle/actions/workflows/release.yml)

A compiler and toolchain for Scratch, built around an explicit model of the target VM:
its cost, its cooperative scheduler, and its data limits.

You write typed Heddle source. Heddle emits smaller, faster `.sb3` than hand-building
blocks, and it can prove it — every optimization is measured against a real Scratch VM,
and every build is byte-for-byte reproducible.

> **Status:** M0–M2 done; M3 code generation in progress, with M4 (`run`/`test`) and
> M5 (block-graph IR, optimiser, calibrated cost model) also in tree. M7 decompiler
> is partial; M8 LSP and M10 MCP (check/format/build/run/diff/bench) are in progress.
> See [`docs/PLAN.md`](docs/PLAN.md) for gates and [`docs/HANDOFF.md`](docs/HANDOFF.md)
> for what works today.

## Why

Existing text-to-Scratch compilers are, at heart, block emitters: they translate syntax
and stop. Heddle treats Scratch the way a real compiler backend treats a CPU:

- **A block-graph IR** that can be analyzed and rewritten, not just printed.
- **An effect system** (`yield`, `volatile`, `mutate`) so inlining and hoisting are proven
  legal rather than hoped to be.
- **A data-layout planner** that turns `Vec2[300]` into struct-of-arrays lists instead of
  nested lists.
- **A cost model calibrated by benchmarking**, so "faster" is a measurement.
- **Deterministic output** and **bidirectional source maps**, so builds diff and IDs are stable.
- **Differential testing** against the actual `scratch-vm`, so our model of the VM is
  checked by the VM.

## What works today

- `new` / `add` / `lock` / `check` / `fmt` / `build` — scaffold a project, add path (`--path`) or registry (`--version`, resolved offline from a local directory registry) dependencies, and lock them deterministically into `heddle.lock` v2 (`heddle lock --check` proves it is fresh and `heddle build --locked` enforces it); modules, types, effects; `.sb3` + source map, VM-verified.
- `run` / `test` — headless execution and source-level `test` blocks (`--filter`, `--json`).
- `bench` / `diff` / `decompile` — measured (not assumed) size/speed; `.sb3` back to source.
- `heddle-lsp`, `heddle-mcp` — stdio language server; MCP (`heddle_check`, `heddle_format`, `heddle_build`, `heddle_run`, `heddle_diff`, `heddle_bench`).

Full feature matrix and phase gates: [`docs/PLAN.md`](docs/PLAN.md).

## Layout

```
crates/
  heddle-syntax    tokens, lossless CST, parser, formatter
  heddle-hir       name resolution, type inference, effect inference
  heddle-ir        MIR: the block graph
  heddle-opt       cost model, passes, layout planner
  heddle-codegen   MIR -> project.json
  heddle-sb3       .sb3 read/write, decompiler, source maps
  heddle-driver    incremental query database, orchestration
  heddle-cli       the `heddle` binary
  heddle-lsp       language server
  heddle-pkg       manifests, dependency resolution, registry
  heddle-vmt       headless scratch-vm harness
  heddle-mcp       MCP server
std/               the standard library, written in Heddle
tests/fixtures/    source-level tests run by `heddle test`, plus round-trip fixtures
docs/              plan, RFCs, decision records
```

## Documentation

- [`docs/PLAN.md`](docs/PLAN.md) — vision, phases, gates, first ten days
- [`docs/RFC-0001-architecture.md`](docs/RFC-0001-architecture.md) — the compiler design
- [`docs/adr/`](docs/adr/) — decision records
- [`CHANGELOG.md`](CHANGELOG.md) — release notes and version history
- [`docs/HANDOFF.md`](docs/HANDOFF.md) — current state, what works today, next slice

## Quickstart

```sh
cargo build --workspace
cargo test --workspace
cargo run -p heddle-cli -- --version
cargo run -p heddle-cli -- check std examples
cargo run -p heddle-cli -- build examples --out dist/hello.sb3
cargo run -p heddle-cli -- test tests/fixtures/pass
```

`heddle build` writes the project and a source map beside it
(`dist/hello.sb3.map.json`). Open the `.sb3` in Scratch or TurboWarp to run it.

Requires stable Rust 1.85 or newer, plus a linker for your platform:

- **Linux / macOS**: nothing extra.
- **Windows, MSVC**: Visual Studio Build Tools with the C++ workload.
- **Windows, GNU**: `rustup default stable-x86_64-pc-windows-gnu`, mingw-w64 on
  `PATH` (or a `[target.x86_64-pc-windows-gnu] linker` entry in `~/.cargo/config.toml`).

## Licence

Dual-licensed under MIT or Apache-2.0, at your option.

## Author

- **Author:** Arpan Goyal
- **LinkedIn:** [https://www.linkedin.com/in/arpangoyal97/](https://www.linkedin.com/in/arpangoyal97/)
- **GitHub:** [https://github.com/NobleChicken97](https://github.com/NobleChicken97)
- **Email:** [arpangoyal2005@Gmail.com](mailto:arpangoyal2005@Gmail.com)
