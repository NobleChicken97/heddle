# Changelog

All notable changes to Heddle are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
While Heddle is below `1.0.0`, features and breaking changes bump the minor version
and backward-compatible fixes bump the patch version.

## [Unreleased]

### Added

- **MCP server `heddle-mcp` (slice 1).** A stdio server speaking newline-delimited
  JSON answers `initialize`, `ping`, `tools/list` and `tools/call` with two
  read-only tools backed by the `heddle-driver` analysis the CLI and language
  server share: `heddle_check` (single in-memory `text` or a whole-workspace
  `path`) and `heddle_format`. Build/run tools are deferred.
- **MCP server `heddle-mcp` (slice 2).** A new `heddle_build` tool compiles a
  `.hd` file or directory inside the working directory to a `.sb3` plus a
  `.map.json` source map and returns the same `wrote ...` summary as
  `heddle build` (`path` required; `out` defaults to `dist/heddle.sb3`,
  `optimize` to true, `hoist` to false; diagnostics return as errors).
  The CLI's build pipeline now lives in `heddle-driver`
  (`build_sources`), shared by the CLI and the MCP server, so both produce
  byte-identical output.
- **MCP server `heddle-mcp` (slice 3).** A new `heddle_run` tool executes a
  directory, an `.hd` file or an `.sb3` project inside the working directory in
  the headless Scratch VM and returns the trace JSON (`targets` with
  x/y/direction/variables/lists). Source is compiled in memory through the
  shared driver pipeline (nothing is written) and an `.sb3` runs as-is;
  `steps` defaults to 60 and is capped at 1000000, `optimize` to true and
  `hoist` to false.
- **MCP server `heddle-mcp` (slice 4).** `heddle_diff` structurally compares
  two `.sb3` projects inside the working directory (targets, variables, lists,
  costumes and block opcodes; differences return as text with `isError: false`,
  identical projects read `no structural differences`), and `heddle_bench`
  returns the optimised-vs-unoptimised comparison as JSON (`blocks`/
  `raw_blocks`, optimiser statistics, and with `vm: true` headless-VM
  measurements for both builds; bench always hoists, `steps` defaults to 60
  and is capped at 1000000). The comparison lives in the shared
  `heddle-driver::bench_sources`; the CLI `bench` command is unchanged. With
  diff/bench the M10 gate (agent compiles, runs, diffs, benchmarks) is met.
- **Language server `textDocument/typeDefinition` on struct names.** A cursor on a
  struct name in a `TypeRef` annotation now resolves to the struct declaration's
  location, the same as following a struct-annotated local or parameter.
- **Project scaffolding `heddle new <dir>` (first M9 slice).** Creates
  `<dir>/heddle.json` (`{}`) and `<dir>/src/main.hd` — a sprite that says hello,
  drifts, and carries one passing `test` block — so `heddle check`, `build`, `run`
  and `test` all pass on a freshly scaffolded project. An existing non-empty target
  is refused rather than overwritten, and missing/extra arguments or unknown `--`
  options are usage errors. `heddle add` and dependency resolution land in the
  next bullet.

- **Path dependencies: manifest `dependencies` and `heddle add` (M9 slice 2).**
  `heddle.json` may carry
  `"dependencies": { "<name>": { "path": "<dir>" } }` (only `path` is allowed
  inside a dependency object); paths resolve relative to the directory
  containing `heddle.json`, and absolute paths are used as written.
  `heddle add <name> --path <dir>` records one in `./heddle.json` (stored
  relative when the directory is under the project, absolute otherwise;
  re-adding replaces), and `check`, `build`, `run`, `test`, `bench` and the
  MCP `heddle_check`/`heddle_build`/`heddle_run`/`heddle_bench` tools include
  dependency `.hd` files in the source set, so `use dep/lib.{answer}` resolves
  a path dependency. Registry dependencies are still unavailable (`add`
  without `--path` is an error), and resolution (pubgrub) does not exist yet.

- **Lockfile `heddle.lock` and `heddle lock` (M9 slice 3).** `heddle lock`
  resolves the manifest's path dependencies into `heddle.lock` next to
  `heddle.json` (format version 1) and `--check` fails, naming the added,
  removed and changed packages, when the file is missing or differs from a
  fresh resolution (`--manifest PATH` selects another manifest). Each package
  records its manifest path (forward slashes), its `.hd` files relative to
  the package root (sorted), and a deterministic 16-hex-digit FNV-1a 64
  source digest over those files, so repeated resolutions are byte-identical
  on any machine. Resolution rejects a dependency that is a filesystem root
  or contains the project directory and caps its walk (depth, entries, files,
  size); Windows drive paths keep a single forward slash in the lockfile.
  The lockfile is an integrity record only: builds do not
  require it yet and read path dependencies live, and registry sources and
  pubgrub resolution are still absent.

- **Locked builds (M9 slice 4).** The lockfile is now enforceable on
  demand: `heddle build --locked` and the MCP `heddle_build` tool's
  `locked: true` resolve a fresh lockfile and refuse to build — before
  compiling or writing any output — when `heddle.lock` next to the manifest
  is missing (`heddle.lock is missing; run \`heddle lock\``) or stale
  (`heddle.lock is out of date`, naming the added/removed/changed packages
  exactly as `heddle lock --check` does). All three share the one
  comparison in `heddle_pkg::lock::differences`, so `lock --check` output
  is unchanged. Ordinary builds stay unlocked and read path dependencies
  live; `heddle run`/`test` and the MCP `heddle_run`/`heddle_bench`/
  `heddle_diff` tools take no locked mode. A fresh lockfile builds exactly
  as before.

- **Registry dependencies, the local registry and lockfile v2 (M9 slice 5).**
  A manifest dependency may now be a version constraint,
  `{"version": "^0.2.1"}` (with an optional `"registry": "local"` — any
  other registry name is a parse error), alongside the existing path form;
  `heddle add <name> --version <req>` (mutually exclusive with `--path`)
  records one. `heddle_pkg::version` adds strict SemVer versions (no
  leading zeroes, no `+build`) and constraints (`= ^ ~ > >= < <=`,
  comma/whitespace AND, bare means caret, partial versions pad zeroes,
  `*`/`||`/hyphen ranges rejected, prereleases gated to same-triple
  comparators). Constraints resolve against a local directory registry
  (`<root>/<name>/<version>/`, each version directory a package root with
  optional `heddle.json` transitive registry dependencies; a path
  dependency inside a registry package is an error) with a deterministic
  chronological-backtracking resolver: one version per name, name order,
  highest match first, cycles accepted when constraints hold. The registry
  directory comes from `--registry-dir` on `build`/`lock`/`check`/`run`/
  `test`/`bench`, else `HEDDLE_REGISTRY_DIR`, else `~/.heddle/registry`;
  the MCP tools use the environment/home default (path roots stay confined
  to the working directory, registry roots to the registry). `heddle.lock`
  is now format version 2 (packages carry `kind`; registry packages record
  `registry` and the pinned `version`; version 1 still parses), and
  `heddle lock`/`build --locked` resolve registry dependencies through it.
  A network registry protocol and pubgrub resolution are still absent, so
  M9 remains in progress.

### Fixed

- **Untrusted input no longer crashes the tools.** Deeply nested `.hd` expressions
  get a `nested too deeply` diagnostic instead of a stack overflow; `.sb3`
  decompression is size-capped and cyclic block chains in the decompiler warn
  instead of hanging; oversized LSP/MCP messages are rejected before allocation;
  `heddle_check` paths must stay inside the working directory; and CLI
  `check`/`fmt` reject unknown options while `build`/`decompile` reject a
  valueless `--out`, instead of silently ignoring them.

### Security

- **MCP confinement now covers manifest dependencies.** A dependency path in
  `heddle.json` inside the working directory can no longer point the MCP
  `heddle_check`/`heddle_build`/`heddle_run`/`heddle_bench` tools at source
  trees outside the working directory: dependency roots and every collected
  file are canonicalised and must stay inside it. Dependency roots that are a
  filesystem root or contain the project directory are rejected in the driver,
  and every source walk is capped (depth 32, 20,000 entries, 2,000 files,
  32 MiB per file, 256 MiB total) so a hostile manifest cannot hang or exhaust
  memory.

## [0.1.0] - 2026-12-24

First release: the compiler, command-line toolchain and language server as they
stand today.

### Added

- **Compiler pipeline.** Typed Heddle source (`.hd`) parses to a lossless CST,
  resolves modules, imports, types and inferred effects in HIR, lowers to a
  block-graph MIR, and emits a Scratch `.sb3` project plus a `.map.json` source
  map.
- **Language and code generation.** Procedures and value-returning functions,
  structs (sprite, stage-global and local, nested fields, parameters and returns)
  lowered to scalarised Scratch variables, packed lists (`list<Struct>`,
  `list<Vec2>`) laid out one Scratch list per field, zero-based list indexing,
  `for` loops over ranges and lists, value-position `if`/`else if` expressions,
  string joins and letter access, math intrinsics, module imports, motion/sensing/
  looks reporters, sound playback, waiting on conditions, and diagnostic spans for
  unsupported constructs.
- **Optimizer and cost model.** Constant folding, algebraic simplification,
  constant-branch elimination, small-procedure inlining and dead-definition
  pruning; opt-in loop-invariant hoisting with a per-opcode cost model calibrated
  against the real Scratch VM (`heddle bench --calibrate`). A project manifest
  (`heddle.json`) can mark variables and lists private so unreferenced
  declarations can be dropped.
- **Reproducible builds.** Deterministic block, variable, list and broadcast ids
  and fixed zip timestamps make repeated builds byte-for-byte identical.
- **CLI.** `heddle check` (including `--effects`), `fmt`, `build`, `run`, `test`
  (including `--filter` and `--json` reports), `bench` (`--vm`, `--calibrate`,
  `--check`), `decompile`, `diff`, and `--version`.
- **Decompiler and project diffs.** `.sb3` projects decompile back to Heddle
  source for procedures, structs, packed lists, control flow, intrinsics and
  sound, and `heddle diff` compares two projects structurally.
- **Language server.** The stdio JSON-RPC `heddle-lsp` provides workspace
  diagnostics, document and workspace symbols, hover, completion, formatting,
  definition/declaration/typeDefinition, references, rename and prepareRename,
  document highlight, folding and selection ranges, linked editing, semantic
  tokens (full, delta and range), inlay hints, call hierarchy, pull diagnostics,
  monikers and document links, reusing cached analysis for unchanged inputs.
- **Standard library, examples and tests.** `std/` (`math`, `vec2`), example
  projects and source-level test fixtures run by `heddle test`.

[Unreleased]: https://github.com/NobleChicken97/heddle/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/NobleChicken97/heddle/releases/tag/v0.1.0
