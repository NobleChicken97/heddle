# Heddle

[![ci](https://github.com/NobleChicken97/heddle/actions/workflows/ci.yml/badge.svg)](https://github.com/NobleChicken97/heddle/actions/workflows/ci.yml)
[![release](https://github.com/NobleChicken97/heddle/actions/workflows/release.yml/badge.svg)](https://github.com/NobleChicken97/heddle/actions/workflows/release.yml)

A compiler and toolchain for Scratch, built around an explicit model of the target VM:
its cost, its cooperative scheduler, and its data limits.

You write typed Heddle source. Heddle emits smaller, faster `.sb3` than hand-building
blocks, and it can prove it — every optimization is measured against a real Scratch VM,
and every build is byte-for-byte reproducible.

> **Status: M3 — code generation, plus a headless runner and source-level tests.**
> Lexer, parser, and canonical formatter (M1), module
> import plus type resolution (M2), and a working `.sb3` pipeline (M3) are in. `heddle
> check` resolves modules, imports, declared types, and names across files and rejects calls
> to names that are neither declared functions nor lowered builtins; `heddle fmt`
> rewrites source canonically; `heddle build` emits a Scratch project that runs in the
> real VM, with procedures, `let` locals, structs scalarised to one Scratch variable per
> leaf (nested `a.b.c` access, sprite-level and `global` struct variables like `var v:
> Vec2` and `global g: Vec2`, constant initialisers folded and baked into `project.json`
> while non-constant ones stay at zero until assignment, and struct parameters, returns
> and arguments), struct-of-arrays lists (`list<Vec2>` becomes one
> Scratch list per leaf field — nested struct fields pack as `base.field.subfield`
> columns, `delete_at` removes the same row from every column, and `contains` checks
> row equality across every field), lists
> with zero-based indexing, string joins and letter access, value-returning functions,
> value-position `if` expressions (including `else if` chains and struct-valued branches,
> so `std/math.hd` and `std/vec2.hd` helpers build), `for` iteration over a range
> (`for i in 0..n`, with a loop-local variable) or a list
> (`for x in xs`, binding packed struct rows column by column),
> motion/sensing/looks reporters including `size()` (lowered to `looks_size`) and
> `mouse()` (lowered to `sensing_mousedown`), sound playback through `play_sound`
> and blocking `play_sound_and_wait` (lowered to `sound_play` /
> `sound_playuntildone` with a sound menu), waiting on a condition through `wait_until()`
> (lowered to `control_wait_until`), math intrinsics through `intrinsic::<name>` (`sqrt`,
> `floor`, `round`, ... and `intrinsic::modulo`) with imported module functions compiled into
> each sprite (same-named functions from different modules get distinct module-qualified
> procedure codes and return slots),
> and a source map beside every build. The emitter also folds constants, applies algebraic
> identities, removes constant branches, inlines small procedures and drops definitions
> nothing calls; `heddle bench` reports the block reduction, and `heddle bench --vm` runs
> both builds in the real VM and reports executed operations by opcode plus wall-clock
> time, so a size-versus-speed trade is measured, not assumed. `heddle check --effects` prints
> each function's inferred effects (`pure / yield / mutate / volatile / spawn`). `heddle
> decompile` turns an `.sb3` back into Heddle source, including procedures, return values,
> value-position `if` expressions rendered inline (scalar temporaries hidden, `else if`
> chains and missing-else defaults preserved, struct-valued `if`s consumed by a packed
> `add_to`, a struct procedure call, or a struct variable assignment rebuilt as one inline
> expression, branches that run statements before their tail rendered as indented
> blocks, with a branch that has no tail left in statement form, and a tail expression
> that would otherwise continue the statement before it separated with `;`), `for` loops over
> ranges, scalar lists and packed struct lists (including a loop variable
> name reused by a second loop, a nested range loop keeping the shadowed outer loop's
> name, and a single-script local list initialiser rebuilt as `let xs: list<T> = [...]`
> instead of a sprite declaration plus clear and add statements; lowered heads fuse back
> with the loop variable or its leaf
> variables and the index temporary hidden, and struct definitions used only by hidden
> loop variables are dropped),
> sound statements and their menus, math intrinsics (`sqrt`, `floor`, `round`,
> `intrinsic::modulo`, ...),
> composed `!=`, `<=` and `>=` comparisons plus raw Scratch `operator_not_equal`,
> `operator_le` and `operator_ge` reporters back to their operators (with `operator_not`
> around either form folded to the negated operator),
> scalarised struct variables (sprite, global and local, with stage variables emitted as
> `global` declarations, a local struct literal rebuilt as `let name: T = .{ ... }` even
> when its leaves share a flattened parameter base and carry a codegen `$N` suffix, and a
> struct variable whose leaves are all the stored integer zero
> declared without an initialiser so rebuilding keeps the original default), struct
> procedure parameters and returns as typed struct
> signatures with call results rendered as one assignment or dotted field access, scalar
> call temporaries inlined into the expression that reads them once (including past a
> struct-returning call in the same expression) while multi-use temporaries keep their
> `let`, an explicit tail `return` kept as a statement so its stop survives rather than
> becoming a bare tail expression, scalar procedure parameters and returns typed `f64` /
> `str` / `bool` from `%b`, defaulted scalar variables declared without an initialiser so
> rebuilding keeps their stored integer zero, return-slot
> writes, text uses and call-site literals, compiler temporaries consumed by fused
> statements hidden from declarations, and
> struct-of-arrays collections
> (a flat packed `list<Struct>` comes back as a struct, not flattened columns, including
> one-field struct lists and `bool` fields, a complete record whose column appends arrive
> in another order still rebuilds as one `add_to` literal while partial or duplicated runs
> stay flat, nested struct fields become nested struct
> declarations, a packed `contains` row scan comes back as one `contains(base, .{ ... })`
> call with its scan temporaries hidden when the loop matches codegen's shape — anything
> else stays the loop — and boolean variables are declared `bool` with `true`/`false`
> literals unquoted, including declared-only ones inferred from an initialiser or boolean
> use; partial evidence stays flat rather than being guessed), and every example, the
> aggregate project with all of them in one file, and every fixture under
> `tests/fixtures/roundtrip` round-trips through build → decompile → build with a structural
> `heddle diff` check and a differential VM check. Sprites pair with targets by position, so two `sprite Cat` blocks are two
> distinct sprites that share a name, and a decompiled aggregate still compiles. A literal list or letter index comes back as a literal (`xs[0]`), not `xs[(1) - 1]`, so rebuilding does not re-add the boundary `operator_add` the optimiser had folded away. `heddle diff` compares two projects structurally. `heddle run`
> executes a project headlessly through the real VM, and `heddle test` compiles `test`
> blocks and runs their assertions there, attributing a failure raised inside a helper to
> the test that called it. Tests run in declared order: one green-flag script hands each
> test to the next, so a test that yields cannot interleave with the one after it, and a
> test may declare how many runtime steps it needs (`test "name" steps 120 { ... }`), which
> the runner sums into the length of the run. `--filter TEXT` compiles and runs only the tests
> whose name contains TEXT, so a focused run pays only for those tests; `--json` prints one
> machine-readable report (`total`, `passed`, `failed`, `missed`, `steps`, per-test
> `{name, ok, message}`, and any `unattributed` failures) instead of human text. The MIR
> substrate is in place: `heddle-ir` models a whole `project.json` — blocks, typed inputs,
> fields and script roots, with no `serde_json` in its signatures — and every example, plus
> the aggregate, converts to it and back to an equal project, so a pass can rewrite the
> graph without renumbering a block or invalidating a source map. The emitter now builds
> those IR blocks directly: `build`, `run`, `test` and `bench` hand a `ProjectIr` to the
> passes, and only the zip writer converts it back, so there is no round trip on the way in
> and a plain build is byte-identical to what the `Sb3` emitter produced. It also owns the
> id formulas — blocks, variables,
> lists and broadcasts — so a pass that creates a block or a variable gets the same id the
> emitter would have made, and one golden test pins the hash. The source map is a side
> table on the IR rather than a table the emitter keeps, so it travels with the project
> through the passes and is pruned to the blocks that survive; CI loads the built project in
> the real VM and checks that every id the map names is a block the project has. The first block-graph pass
> is loop-invariant hoisting, and it now prices its own trade: `heddle-opt::cost` carries a
> per-opcode weight measured in the real VM (`heddle bench --calibrate`, whose pairs the
> profiler proves differ only by the measured block), and that says a variable read costs
> about 2.2 arithmetic operations while a store costs about 4. A loop whose literal count
> cannot repay the store is left alone, which is why `--hoist` stays opt-in. A project
> manifest (`heddle.json`, or `heddle build --manifest PATH`) can mark target variables
> and lists private, and the optimizer then drops only the private declarations that no
> block, standalone reporter or monitor references; an unmarked unused declaration always
> survives, so a build without a manifest is unchanged, a mark naming an unknown target,
> variable or list fails the build, and `heddle bench` measures the same manifest-aware
> build. The `heddle-lsp` binary is a minimal stdio language server: Content-Length framed
> JSON-RPC with `initialize`/`initialized`/`shutdown`/`exit` and
> `textDocument/publishDiagnostics` on open, change, close and
> `workspace/didChangeWatchedFiles`; diagnostics run the
> whole-project `heddle-driver` analysis over the workspace root from `initialize`
> (`rootUri`/`workspaceFolders`), overlaying unsaved buffers, so module, import and type
> errors are reported and every affected file's list is updated or cleared (open-document
> analysis without a root). `textDocument/documentSymbol` returns the top-level
> structs, functions and sprites of an open document from the same workspace analysis, with
> zero-based UTF-16 ranges, sorted by source position, and `workspace/symbol` filters the
> workspace's structs, functions and sprites case-insensitively with per-file URIs and
> ranges, `textDocument/hover` shows the declaration signature when the cursor is on a
> struct, function, sprite, function parameter, local `let`/`var` name or `for` loop
> binding, `textDocument/completion` filters workspace
> declarations and matching language builtins by the identifier prefix at the cursor
> (builtins deduplicated against declarations), includes enclosing function locals,
> parameters and `for` loop bindings, appends matching language keywords, offers
> math intrinsics after `intrinsic::`, returns nothing after an unknown `::` namespace
> and inside comments or strings,
> `textDocument/formatting` returns
> one whole-document edit of canonical formatting when it changes the text, and
> `textDocument/documentHighlight` highlights same-file occurrences of a workspace
> declaration or an enclosing local/parameter, `textDocument/definition` jumps from an
> identifier to its struct, function or sprite
> declaration (or to the visible enclosing local/parameter declaration), including
> imported names, `textDocument/declaration` returns the same location,
> `textDocument/typeDefinition` follows a local or parameter struct annotation to the
> struct declaration (including from the struct name in the annotation itself), and
> hover resolves both declarations and
> references through the same module lookup. `textDocument/references` lists every
> workspace identifier token that resolves to the same struct, function or sprite
> declaration (or every same-name identifier in the enclosing function or handler for a
> visible local or parameter), honoring `context.includeDeclaration`, and `textDocument/rename` returns
> a `WorkspaceEdit` replacing resolved references and the declaration with a valid
> identifier, `textDocument/prepareRename` reports the identifier range and placeholder
> for a resolved declaration or an enclosing local/parameter declaration at the cursor,
> `textDocument/signatureHelp` returns a called function's signature,
> its parameters and the active parameter index when the cursor is inside its argument
> list, `textDocument/documentHighlight` marks every identifier in the open document
> that resolves to the same struct, function or sprite declaration, and
> `textDocument/foldingRange` returns fold ranges for multi-line brace blocks and
> consecutive line-comment runs, and
> `textDocument/semanticTokens/full`, `textDocument/semanticTokens/full/delta` and
> `textDocument/semanticTokens/range` return the
> delta-encoded token array classified against the advertised legend (comments, keywords,
> strings, numbers, and identifiers resolved to functions, types, classes or variables),
> with the range request keeping only tokens inside the given range and the delta request
> returning a single splice edit against a matching cached `resultId` (or the full data when
> missing or stale), and
> `textDocument/inlayHint` labels each call argument that maps to a workspace function's
> declared parameter with a `name:` hint (`kind: 2`, `paddingRight: true`) at the
> argument expression's zero-based UTF-16 start, returning hints only where the callee
> resolves to a workspace function, `textDocument/prepareCallHierarchy` returns a
> workspace function's `CallHierarchyItem` (declaration range, name selection range) and
> `callHierarchy/incomingCalls` / `callHierarchy/outgoingCalls` list calling and called
> workspace functions with grouped call-site name ranges, `textDocument/diagnostic`
> returns `{ kind: "full", resultId, items }` or `{ kind: "unchanged", resultId }` for a
> matching `previousResultId`, and `workspace/diagnostic` returns one report per analysed
> workspace file sorted by URI, `workspace/didChangeWorkspaceFolders`
> updates the tracked workspace root and republishes open-document diagnostics, and
> `textDocument/selectionRange`
> climbs from the identifier or brace block at a position through enclosing blocks to the
> whole document, and `textDocument/linkedEditingRange` returns every same-file range that
> resolves to the declaration under the cursor, or every same-name identifier in the
> enclosing function or handler for a visible local or parameter, with an identifier word
> pattern, and
> `textDocument/moniker` returns a `heddle` moniker naming the resolved declaration's
> module path, kind and name, and `textDocument/documentLink` links each `use` module path
> that resolves in the workspace to that module's file URI. The server
> caches the last workspace inputs
> (root plus each analysed file's path and text) and their `Analysis`, reusing it when the
> inputs are identical and invalidating on open, change, close and a watched-file change,
> which republishes diagnostics for the open documents while open-buffer overlays still
> win; each file's parsed
> syntax tree is also cached by path and text, so after an edit only changed or new files
> are re-parsed before resolution and type checking run over the cached roots. The
> `heddle-mcp` binary is a minimal stdio MCP server (newline-delimited JSON) with
> read-only `heddle_check` and `heddle_format` tools backed by the same
> `heddle-driver` analysis and formatting; build/run tools are deferred.
> See [`docs/PLAN.md`](docs/PLAN.md) for the phase gates.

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

## Building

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
- **LinkedIn:** https://www.linkedin.com/in/arpangoyal97/
- **GitHub:** https://github.com/NobleChicken97
- **Email:** arpangoyal2005@Gmail.com
