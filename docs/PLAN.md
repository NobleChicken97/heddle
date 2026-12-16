# Heddle — Plan of Action

Status: accepted 2026-12-12. Phase: M3 and M8 in progress.

## Progress

| Phase | State | Evidence |
|---|---|---|
| M0 scaffold | done | 12 crates, CI, ADRs; `cargo test` green |
| M1 syntax | done | lossless CST, error recovery, idempotent formatter; 36 tests |
| M2 resolution | done | module graph, imports, types, names, arity; 20 tests |
| M2 type checking | done | bidirectional expression typing; 9 dedicated tests, including assignment to a variable inferred from a struct literal |
| M2 effects | done | `pure / yield / mutate / volatile / spawn` inferred from bodies and propagated over the call graph with a fixpoint; `heddle check --effects` prints them |
| M3 codegen | in progress | handlers, procedures, locals, struct scalarisation, struct-of-arrays lists (row delete, row-equality contains, nested leaf columns), string ops, returning functions, motion/sensing/looks reporters including `size()` -> `looks_size` and `mouse()` -> `sensing_mousedown`, sound playback (`play_sound` -> `sound_play`, blocking `play_sound_and_wait` -> `sound_playuntildone`), `wait_until(condition)` -> `control_wait_until`, source maps, `!=`/`<=`/`>=` and `as` casts; VM-verified |
| M3 builtin names | done | `heddle_hir::BUILTINS` is the set of callable builtins codegen lowers; `heddle check` rejects calls to unknown names (including the removed `self`, `pos`, `costume`, `keys`, `axis`, none of which has a Scratch block) with a span, while the lowered math intrinsics (`sqrt`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `ln`, `log`, `floor`, `ceil`, `abs`, `round`) stay accepted |
| M3 intrinsics and imports | done | `intrinsic::<name>` lowers the math intrinsics (`operator_mathop`, with `ceil` -> `ceiling`, `round` -> `operator_round`, `intrinsic::modulo` -> `operator_mod`) and unknown names such as `atan2` are rejected with a span in `check` and codegen; `std/math.hd` implements `atan2` in Heddle over `intrinsic::atan`, imported module functions and their transitive callees compile into each sprite, else-if chains keep both branches, a local shadowing a sprite variable stores to the local, and `tests/fixtures/std/use_std.hd` builds against `std/math.hd` + `std/vec2.hd` and is VM-verified in CI |
| M3 value if | done | `if` expressions in value position lower to `control_if_else` whose branches store a shared temporary (an `else if` chain reuses it, a missing `else` writes the type's default) and the expression reads the temporary; struct-valued branches allocate one temporary per leaf, so `std/math.hd`'s `abs`/`min`/`max`/`sign` and `std/vec2.hd`'s `normalized` lower; codegen tests cover scalar, else-if and struct cases, and `tests/fixtures/std/use_std.hd` checks `abs`/`min`/`max` and `normalized` in the real VM in CI |
| M3 list for | done | `for x in xs` iterates a scalar list with a zero-based temporary index and `item of list` reads, and a packed struct list copies every leaf column into a fresh loop-local struct variable each row; each list read gets its own index reporter (sharing one across inputs is invalid sb3 and the VM kept a stale column value), and `tests/fixtures/std/use_std.hd` VM-checks both scalar and packed loops in CI |
| M7 list loop decompile | done | codegen's scalar-list loop (`temp = 0`, `repeat length(xs)`, `x = xs[temp]` first, `temp += 1` last) decompiles back to `for x in xs`, hiding the index temporary and loop variable when unused outside the construct and leaving packed struct columns to their existing reconstruction; a codegen test covers it and `tests/fixtures/roundtrip/for_list.hd` round-trips through a VM diff in CI |
| M7 packed loop decompile | done | codegen's packed struct list loop (`temp = 0`, `repeat length(first column)`, one `leaf = column[temp + 1]` copy per column in field order, `temp += 1`) decompiles back to `for p in pts` when the copies trace every reconstructed packed-group column to one reconstructed loop struct variable's leaves and neither the temporary nor any leaf is referenced outside the construct, hiding the temporary and the loop struct variable's declaration; a codegen test covers flat and nested loops and `tests/fixtures/roundtrip/for_packed.hd` round-trips through a VM diff in CI |
| M7 packed loop reuse decompile | done | `$N`-suffixed duplicate struct leaves split into one reconstructed struct variable per occurrence in suffix order when every field path has the same occurrence count, and a fused packed loop names its variable from the leaves' original base and maps them back to that dotted name so two `for p in pts` loops decompile to the same scoped `for p in pts` heads; a codegen test covers it and `tests/fixtures/roundtrip/for_packed_reuse.hd` round-trips through a VM diff in CI |
| M7 loop struct cleanup | done | struct definitions are collected after scripts render from packed groups, procedures and struct variables whose declaration was not hidden, so a fused packed loop no longer emits dead `struct P`/`T` definitions (and nested helper types) with un-inferred field types; codegen tests assert they are absent and CI greps both packed loop fixtures |
| M7 value-if decompile | done | codegen's value-position `if` (`control_if_else` branches storing one shared `__heddle_tmp_N`, including `else if` chains and a missing-else default) decompiles inline as `if c { a } else { b }` when exactly one following statement reads the temporary, hiding its declaration; struct-valued ifs whose leaf temporaries are consumed directly by a packed `add_to`, a struct procedure call, or a reconstructed struct variable's copy-then-field-store sequence rebuild as one struct-valued inline `if` with per-branch `.{ ... }` literals, hiding branch and copy temporaries; codegen tests pin the shapes and `tests/fixtures/roundtrip/if_expr.hd` round-trips through a VM diff in CI |
| M7 value-if statement branches decompile | done | codegen's `emit_if_value_block` emits ordinary statements into the branch chain before the shared temporary stores; the matcher accepts a branch chain of leading statements ending in the shared store(s) (a branch with no tail still rejects the whole construct so it stays in statement form), renders `if c { stmt; tail } else { tail }` as an indented block, adds a `;` when a parenthesised tail would otherwise continue the last statement, and reconstructs scalar, struct-assignment, packed `add_to` and struct-call consumers, including nested value-ifs inside the statements; codegen tests cover the reconstructed and no-tail cases and `tests/fixtures/roundtrip/if_expr.hd` covers scalar, else-if and struct statement branches through a VM diff in CI |
| M7 composed comparison decompile | done | codegen's composed `operator_not(operator_equals/gt/lt(...))` comparisons decompile back to `!=`, `<=` and `>=` operators when the operand is a comparison reporter, leaving an `operator_not` around any other reporter in its existing `!` form; a codegen test covers all three plus a negated boolean read, and `tests/fixtures/roundtrip/comparisons.hd` round-trips through a VM diff with CI greps |
| M7 raw comparison reporter decompile | done | raw Scratch `operator_not_equal`, `operator_le` and `operator_ge` reporters decompile to `!=`, `<=` and `>=` in the `(left op right)` form and count as boolean reporters; a decompile unit test builds all three and asserts the decompiled source parses; Heddle's composed path is unchanged |
| M7 negated raw comparison decompile | done | `operator_not` around a raw `operator_not_equal`, `operator_le` or `operator_ge` reporter decompiles to the negated operator (`==`, `>`, `<`) in the same `(left op right)` form; the unit test covers all three negated cases plus the parse check; Heddle's composed path is unchanged |
| M7 default struct initialiser decompile | done | a reconstructed struct variable whose leaves are all the stored integer zero is declared without an initialiser, so rebuilding keeps default `0` instead of folding `0.0` (the `bounce` example now rebuilds with no structural differences); decompile and codegen tests cover the shape and the CI grep expects `var local: Local` |
| M7 default scalar initialiser decompile | done | a scalar variable whose stored value is the integer zero (a default or hoisted-local variable) is declared without an initialiser, so `hello`, `compare` and `optimize` keep their default integer zero instead of rebuilding `0.0`/`""`; a decompile unit test covers `f64`, `str` and `bool` defaults, affected tests expect the bare declaration, and CI proves `heddle diff` is identical for all eight examples and the aggregate before the VM diff |
| M7 call temporary inline decompile | done | a contiguous run of scalar call temporaries followed by a consumer block inlines into the later call arguments and consumer expression when every temporary is read exactly once in those expressions (call/indexed variables inside statement substacks are not inlined), hiding the `let` lines and preserving call order; multi-use, substack-only or otherwise reordered temporaries keep the existing `let call_N = f(...)` form; codegen and sb3 tests cover inline and multi-use cases and `tests/fixtures/roundtrip/if_expr.hd` adds a two-call expression through a VM diff in CI |
| M7 tail separator decompile | done | a tail expression rendered as the last line of a function or value-if branch block inserts `;` after the previous statement when its first token would otherwise continue that statement (call/index postfix `(`/`[` or a binary operator), leaving output unchanged when the previous line cannot be continued or the first token is not a continuation; a codegen test covers a parenthesised function tail after an assignment and `tests/fixtures/roundtrip/if_expr.hd` adds an `adjusted` function through a VM diff in CI |
| M7 packed reordered appends decompile | done | `add_order` accepts append runs whose columns arrive in any order as long as every record covers each column once, still rejecting partial or duplicated runs; `fused_add` maps each block's `fields.LIST` to its column and renders values in declaration order (including the packed value-if consumer path), so a record appended out of order rebuilds as one `add_to(base, .{ ... })` literal without touching the `contains` scan; codegen tests cover the reordered and partial-run cases and `tests/fixtures/roundtrip/nested_packed.hd` adds a reordered-field record through a VM diff in CI |
| M7 range loop decompile | done | codegen's lowered `set`/`repeat`/`change` range loop decompiles back to `for i in a..b` when only that construct uses the loop variable and neither bound names it, hiding the loop variable declaration and keeping nested/shadowed names distinct; two codegen tests cover nested and shadowed loops and `tests/fixtures/roundtrip/for_range.hd` round-trips through a VM diff in CI |
| M3 range for | done | `for` over a range allocates a fresh loop variable in a pushed loop scope, so an outer variable of the same name survives the loop and the loop name is not visible after it (matching HIR's loop scope); a codegen test covers a shadowed outer `i`, and `tests/fixtures/pass/kit.hd` VM-verifies the outer value and the sum in CI |
| M3 module functions | done | functions are keyed by HIR `FnId` instead of bare name, calls resolve through the calling file's module scope, imported traversal visits each function once by id, and colliding bare names get module-qualified procedure codes and return slots (non-colliding names are unchanged); a codegen test covers two modules each declaring `helper`, and `tests/fixtures/modules` builds and VM-verifies `total=121` in CI |
| M3 struct lowering | done | structs scalarise recursively to one Scratch variable per leaf: sprite-level `var v: Vec2` and `global g: Vec2` declarations allocate `v.x`/`v.y` (and `g.x`/`g.y` on the Stage) with constant initialiser expressions folded and baked into `project.json` while non-constant initialisers stay at zero until assignment (including struct field initialisers), `a.b.c` reads and writes through any depth, struct parameters flatten to one Scratch argument per leaf, struct returns get one slot per leaf, and a variable inferred from a struct literal may be assigned; `tests/fixtures/pass/structs.hd`, `packed.hd` and `initialisers.hd` exercise every shape in the real VM, and a codegen test asserts the baked values |
| M5 optimizer, step 1 | done | constant folding, algebraic identities, constant-branch elimination; `heddle bench` reports 9.2% fewer blocks on the example corpus; optimised and unoptimised builds are differentially tested in the VM |
| M5 optimizer, step 2 | done | inlines unit, non-warp, non-recursive procedures with no `return`, then prunes uncalled definitions and their prototypes; see ADR-0005 |
| M5 IR substrate | done | `heddle-ir` models one `project.json` as an id-addressed block graph with typed inputs, fields, literals and script roots, and no pass signature names a `serde_json` type; every example (optimised and `--no-opt`) plus the aggregate converts to the IR and back to an equal project; reads are fallible with a diagnostic per unmodelled encoding, writes are total; see ADR-0006 |
| M5 IR on the build path | done | every build runs `ProjectIr -> passes -> Sb3`, so the IR is the representation `build`, `run`, `test` and `bench` optimise rather than a detour taken by one pass; `heddle_opt::Passes` selects the passes and `heddle_opt::run` fixes their order, and an empty pipeline is an identity on a compiled project (a unit test asserts it); CI diffs a plain build against a pass-enabled build of a program no pass acts on; see ADR-0010, ADR-0013 |
| M5 emission into the IR | done | `heddle-codegen` constructs `heddle_ir::Block`, `ValueRef` and `Field` directly instead of `heddle_sb3` values: `Output` carries a `ProjectIr`, the CLI hands it straight to the passes, and `Sb3` is assembled only at the write boundary, so the round trip on the way in is gone. The example build's `sb3` and map SHA-256 are unchanged from `8710eaf`; the change also fixed list initialisers and `xs[i] += v` to name the list in `fields.LIST` (an input there made the VM crash), proven by a VM test in `tests/fixtures/pass/kit.hd`; see ADR-0013 |
| M5 id space | done | `heddle_ir::ids` owns every id formula (`hash`, `block_id`, `variable_id`, `list_id`, `broadcast_id`), `heddle-codegen` calls it instead of hashing inline with no byte of output changed, and `IdAllocator` hands a pass block ids from the emitter's own `heddle:{n}` space, skipping ids the project already uses; hoisting's temporary is a normal `variable_id(target, name)`; see ADR-0011 |
| M5 source map on the IR | done | `SourceSpan` and `SourceMap` live in `heddle-ir`, `ProjectIr` carries the map as a side table (`from_project` leaves it empty, `to_project` ignores it), codegen fills the IR's map instead of its own type, the CLI attaches it to the IR before the passes and prunes it to the surviving graph afterwards, and `tools/vm-probe/check-map.js` proves in CI that every id the written map names is a block the real VM loaded; see ADR-0012 |
| M4 run bridge | done | `heddle run` executes a project headlessly through `heddle-vmt` (Node bridge) and prints variables, lists and position; `--json` emits the trace; CLI equivalent of the probe |
| M5 hoisting | done, opt-in | `heddle-opt::hoist` on the IR; `--hoist` enables it, and a loop whose literal count cannot pay for the store and the read is left alone. Why not default: the calibrated model says a read costs ~2.2 arithmetic operations and a store ~4, so `radius * 3` pays only after ~7 iterations, and the M5 gate wants a 30% cut. ADR-0007, ADR-0009 |
| M5 cost model | done | `heddle-opt::cost` prices each opcode against one `operator_add`, measured in the real VM by `heddle bench --calibrate`: one baseline/test pair per opcode, arithmetic nested 32 deep, a variable read feeding 8 stores, a statement chained 8 times, median over rounds, with the profiler's counts proving each pair differs only by the measured opcode. `--check` is that proof alone (what CI runs); unmeasured opcodes weigh one unit. ADR-0009 |
| M5 measured benchmark | done | `heddle bench --vm` runs the optimised and raw builds in the real VM and reports block operations by opcode plus wall-clock time; `bench.js` counts with a counter profiler because scratch-vm's own needs `window.performance`. For a terminating program the counts are exact, so the hoisting example shows 27 -> 26 executed blocks and 4 -> 1 multiplies while static blocks grow 9 -> 11; CI asserts the trade. ADR-0008 |
| M5 private declaration pruning | done | `heddle-pkg` reads `heddle.json` (`{"private_variables":{"Target":["name"]},"private_lists":{"Target":["name"]}}`; an explicit `--manifest PATH` overrides discovery in the first source root) and `heddle-opt::prune_private_variables` / `prune_private_lists` remove only target variables and lists the manifest marks private that no block, reporter literal (including `[13, name, id]` list contents) or monitor references; unmarked unused declarations survive and a missing manifest changes nothing; a mark naming an unknown target, variable or list fails the build with a diagnostic instead of silently leaving it public; `heddle bench` loads the same manifest and reports `pruned` (variables plus lists) in its row/JSON. Covered by manifest/pass/CLI unit tests and `tests/fixtures/manifest/private.hd` (CI decompiles the build with and without an empty manifest, checks unknown marks fail and checks the bench pruned count); ADR-0014 |
| M4 source tests | done | `test "name" { assert(...) }` blocks compile to scripts the runner starts in declared order; `heddle test` builds only the tests and reads `heddle_tests_run` / `heddle_tests_failed` back from the VM trace; a passing fixture is green and a failing one exits non-zero in CI |
| M4 test helpers | done | `assert*` is valid inside a function a test calls: the failure names the running test through the `heddle_test_current` stage variable, and `heddle test` refuses to go green when a recorded failure names no test (fixtures and a CI step cover both) |
| M4 ordered tests | done | one stage green-flag script starts a broadcast chain, so tests run one after another in declared order instead of all starting in the same step; a test may declare `steps N`, which the runner sums into the run length; `tests/fixtures/pass/order.hd` passes only when the order holds, and CI asserts the run is longer than one default allowance and that `--steps` scales with the test count |
| M4 test report | done | `heddle test --filter TEXT` selects tests before compilation (`Options::test_filter`), so only matching tests are emitted and the broadcast chain stays contiguous; `--json` prints `{total, passed, failed, missed, steps, tests:[{name, ok, message}], unattributed}`, a missed test is `ok: false`, and a filter that matches no declared test is an error rather than a silent green; CI parses both a passing and a failing report |
| M7 decompiler | partial | `heddle decompile` reconstructs handlers, control flow, procedures, return slots, lists, motion/looks/sound and reporters (including `size()` -> `looks_size`, `mouse()` -> `sensing_mousedown` and sound menus), scalarised struct variables (sprite `var`, `global` on the stage, and hoisted local `let` leaves reconstruct as typed `struct` definitions with dotted field access, stage variables emit as module-level `global` declarations, nested struct fields get their own struct definitions, and ambiguous leaf sets — scalar base name, colliding paths, or flattened struct-parameter arguments — stay separate variables), procedures with struct parameters or struct returns rebuild typed signatures from flattened argument names and `{fn}$ret.<path>` slots (parameter copies and return slots stay hidden, return writes fuse into one struct literal, and a struct-returning call fuses into one assignment or dotted field access), scalar procedure parameters and returns infer `f64` / `str` / `bool` from `%b`, return-slot assignments, text uses, stored text variables and call-site literals (proccode `%b` stays authoritative), `__heddle_tmp_N` copies consumed by fused struct assignments are hidden from declarations while unreconstructed loops keep their temporaries, and turns a packed `list<Struct>` (including a one-field list, `bool` fields and nested struct fields, which become nested struct declarations) back into a struct plus a list of structs instead of flattened columns; a packed `contains` row scan that matches codegen's init/repeat/condition shape with its `__heddle_tmp_N` temporaries becomes one `contains(base, .{ ... })` call with those temporaries hidden, while any other loop stays a loop; a variable whose assignments are all boolean is declared `bool` with `true`/`false` literals unquoted, and a declared-only variable falls back to a stored `true`/`false` initialiser or a boolean-context read while a text assignment still wins, so a bool variable in a condition or expression type-checks after the round trip; a literal Scratch list or letter index is written back as a literal zero-based index (`xs[0]`, not `xs[(1) - 1]`), so rebuilding no longer reintroduces the boundary `operator_add`; every example round-trips through `decompile -> build` with `heddle diff` proving no structural differences and a `VM diff`, nested and `contains` packed fixtures are VM-diffed in CI, and the aggregate project - several targets that share a name - decompiles into source that compiles again with no structural differences |
| M7 diff | done | `heddle diff` compares targets, variables, lists, costumes and opcode multisets; CI proves identical builds match and optimised/raw differ |
| M7 math decompile | done | `operator_mathop` (`sqrt`, `floor`, `sin`, ... with `ceiling` -> `ceil`), `operator_round` and `operator_mod` (`intrinsic::modulo(a, b)`) decompile back to Heddle calls; `e ^` and `10 ^` stay a diagnosed gap; `tests/fixtures/roundtrip/math.hd` rebuilds structurally identical (CI `heddle diff`) and VM-diffs in CI |
| M7 struct-fn round-trip decompile | done | a scalar call temporary read once in an expression still inlines when a struct-returning call shares that expression (the scalar call is hidden and the struct call is left for the normal fusion path, preserving evaluation order) instead of leaving a `let call_N`, and an explicit `return` in tail position keeps its keyword and `control_stop` rather than turning into a bare tail expression; `decompiled_struct_functions_round_trip` asserts no `let call_` and structural equality via `diff_projects`, and `tests/fixtures/roundtrip/struct_fn.hd` rebuilds with no structural differences in CI (`heddle diff`) while its VM diff still matches |
| M7 nested range loop decompile | done | a nested range loop whose Scratch variable has a codegen `$N` suffix reuses the base name when that name belongs to another hidden loop variable, so the rebuilt loop shadows the outer one the way the source did and codegen allocates the same `i$2` again instead of `i_2`; a visible variable with the base name keeps the sanitised name, `decompiled_range_loop_reconstructs_for_head` asserts no `i_2` and structural equality, and `tests/fixtures/roundtrip/for_range.hd` rebuilds with no structural differences in CI (`heddle diff`) while its VM diff still matches |
| M7 list literal loop decompile | done | a scalar list's `clear_list` plus `add_to` initialisation run in a script fuses into `let xs: list<T> = [ ... ]` when only that script references the list and nothing earlier there reads it, hiding the sprite-level declaration and restoring codegen's local allocation order so the second `for x in xs` loop gets `x$8` again; list loops reuse a shadowed base name the same way range loops do, a list used by two scripts stays a sprite declaration, `decompiled_list_loop_reconstructs_for_head` asserts the literal, two `for x` heads and structural equality, and `tests/fixtures/roundtrip/for_list.hd` rebuilds with no structural differences in CI (`heddle diff`) while its VM diff still matches |
| M7 suffixed local struct literal decompile | done | a complete first run of assignments to every leaf of a reconstructed struct variable fuses into one local `let name: T = .{ ... }` when the script is the sole reader and no earlier block reads the leaves, so rebuilding redeclares the local at the same point; suffixed local struct leaves sharing a flattened parameter base (`a.x$17`, `a.y$18`) now group into one struct variable instead of being skipped because the argument names share the base; `decompiled_suffixed_struct_locals_rebuild_identically` covers the `struct_functions` fixture and structural equality, two existing decompile tests expect the rebuilt local `let`, and `tests/fixtures/roundtrip/struct_functions.hd` rebuilds with no structural differences in CI (`heddle diff`) while its VM diff still matches |
| M7 corpus structural gate | done | every round-trip fixture step in CI now runs `heddle diff` before its VM diff, so all 17 fixtures under `tests/fixtures/roundtrip`, the examples and the aggregate enforce structural equality on top of behaviour; all 17 fixtures report no structural differences (local corpus check and CI) |
| M8 lsp diagnostics server | in progress | `heddle-lsp` binary speaks Content-Length framed JSON-RPC over stdio with `initialize`/`initialized`/`shutdown`/`exit` and publishes `textDocument/publishDiagnostics` on `didOpen`/`didChange`/`didClose`; `heddle-driver` workspace analysis (`collect_sources` plus `analyze_files`, the path `check_workspace_files_with` wraps) analyses every `.hd` file under the workspace root from `initialize` (`rootUri`/`workspaceFolders`) with unsaved buffer overrides, so module/import/type errors are reported, changed diagnostics are pushed for every affected workspace file and `didClose` clears them, and `heddle-cli check` shares the same driver path; framing unit tests cover split and batched messages, server unit tests cover lifecycle, cross-file diagnostics/clears, didClose and UTF-16 positions, `textDocument/documentSymbol` answers from the workspace analysis with top-level structs, functions and sprites (name span as zero-based UTF-16 range, with tests for a struct/function/sprite document, an unknown URI, a symbolless document and an unsaved-buffer overlay under a workspace root), `workspace/symbol` filters workspace structs, functions and sprites case-insensitively as `SymbolInformation` with per-file URIs and ranges (tests cover two workspace files with filtered and missing queries and open-document scanning without a root), `textDocument/hover` returns a markdown signature for a cursor on a struct, function or sprite declaration or reference (local or imported, resolved through the module lookup) and `null` elsewhere (tests cover the three declaration kinds, local and imported references, an off-symbol position and an unknown URI), `textDocument/completion` filters workspace declarations by the identifier prefix before the cursor as `CompletionItem`s with label/kind/detail (tests cover struct, function and sprite prefixes, empty and non-matching prefixes, a position after non-identifier text and an unknown URI), `textDocument/formatting` returns one whole-document edit of `heddle-driver::formatted` text or an empty array when unchanged (tests cover a dirty document, a clean document and an unknown URI), `textDocument/definition` resolves the identifier at the position through the module (local and imported declarations) to a `Location` with the declaring file URI and zero-based UTF-16 name range for structs, functions and sprites (tests cover imported and same-file declarations, an unresolved identifier, whitespace and an unknown URI), and `crates/heddle-lsp/tests/stdio.rs` drives the real process in CI; diagnostics latency on the generated 5,020-line/10-file workspace is under the 100 ms gate (release median ~56 ms, range 45-66 ms on Windows 11, measured by `cargo run --release -p heddle-driver --example diagnostics_latency` after indexing effect-scan function bodies once per file instead of rescanning each file per declaration); `textDocument/references` lexes every workspace file with `heddle-syntax` and returns a `Location` (open-buffer URI when open, zero-based UTF-16 range) for each `Ident` token whose module lookup resolves to the same struct, function or sprite declaration, honoring `context.includeDeclaration` (tests cover local and imported references, `includeDeclaration` on/off, an unresolved name and an unknown URI); `textDocument/rename` returns a `WorkspaceEdit` (`changes` keyed by URI) replacing every resolved reference and the declaration with a validated `newName` (tests cover a local rename, an imported rename across files, an invalid identifier, a keyword and an unresolved name; the unknown-method test now uses `textDocument/codeAction`); the server caches the last workspace inputs (root plus each analysed file's path and text) and their `Analysis`, reusing it across diagnostics, document/workspace symbols, hover, completion, formatting and definition when the inputs are identical, invalidating on `didOpen`/`didChange`/`didClose` and never reusing across a different workspace root (a test-only build counter proves two read requests share one build, an edit rebuilds, and the next request sees the new text); `heddle-hir::analyze_parsed` takes pre-parsed syntax roots while `analyze` stays the parse-and-analyse wrapper, and `heddle-driver::ParseCache` keys each file's tree by path and text so an edit re-parses only changed or new files while resolution and type checks still run over every cached root (a test-only parse counter proves editing one file of a two-file workspace parses only that file and the next documentSymbol/hover read sees the new text); `textDocument/signatureHelp` scans backwards for the enclosing call, resolves the called name through the file module to a function declaration and returns its signature label, per-parameter labels and comma-counted active parameter (clamped), returning `null` outside calls, on declarations, unresolved or non-function names and unknown URIs (tests cover a nested same-file call, an imported call with a second active parameter, a non-call position, a declaration parameter list and an unknown URI); `textDocument/documentHighlight` resolves the identifier at the cursor through its file module to a struct, function or sprite declaration and returns every identifier token in the open document resolving to the same declaration as a text-kind highlight, returning `[]` for unresolved names, builtins, non-identifier positions and unknown URIs (tests cover a same-file declaration and reference, an imported name, an unresolved name and an unknown URI); `textDocument/foldingRange` lexes the open document, matches `{`/`}` tokens with a stack and returns one range per multi-line block sorted by `startLine`, omitting one-line blocks and unclosed braces (tests cover nested blocks, a one-line function, an unmatched brace and an unknown URI); `renameProvider` advertises `prepareProvider: true` and `textDocument/prepareRename` returns the identifier's zero-based UTF-16 range and placeholder when the cursor resolves through its file module to a struct, function or sprite declaration, and `null` for keywords, unresolved names, non-identifier positions and unknown URIs (tests cover a declaration, a resolved reference, a keyword, an unresolved name and an unknown URI); `semanticTokensProvider` advertises a legend (`comment`, `keyword`, `string`, `number`, `function`, `type`, `class`, `variable`, no modifiers) with `full: true`, and `textDocument/semanticTokens/full` lexes the open document, skips whitespace, EOF, errors and punctuation, classifies comments, keywords, strings, numbers and identifiers through module lookup (function/type/class or variable), and returns the delta-encoded five-integer token array with `{"data": []}` for unknown URIs (tests cover a keyword, a comment, a function name, a string and a number plus an unknown URI); `semanticTokensProvider` also sets `range: true` and `textDocument/semanticTokens/range` returns the same encoding filtered to tokens whose span lies inside the requested zero-based UTF-16 range (tests cover a comment and keyword inside a range with outside tokens excluded, an empty range, a missing range and an unknown URI); `selectionRangeProvider` advertises `true` and `textDocument/selectionRange` returns, per requested position, a `SelectionRange` chain from the identifier covering it, otherwise the innermost brace block, otherwise the whole-document range, climbing strictly enclosing brace blocks to the whole-document range (tests cover an identifier in a nested block, a brace position, a top-level position and an unknown URI); `linkedEditingRangeProvider` advertises `true` and `textDocument/linkedEditingRange` resolves the identifier at the position through its file module to a struct, function or sprite declaration and returns the range of every same-file identifier token resolving to that declaration plus the identifier `wordPattern` (or `null` for keywords, unresolved names and unknown URIs; tests cover declaration and reference positions, a keyword, an unresolved name and an unknown URI); `monikerProvider` advertises `true` and `textDocument/moniker` returns a one-element `heddle/<declaring module path>/<kind>/<name>` moniker with scheme `heddle` and uniqueness `document` for a resolved struct, function or sprite, or `[]` otherwise (tests cover a same-file declaration, an imported reference, a keyword, an unresolved name and an unknown URI); still no salsa database |

### M3 struct-of-arrays

`list<Struct>` is lowered to one Scratch list per scalar leaf field (`bullets.x`,
`bullets.y`; a nested struct field becomes `bullets.inner.x`) instead of a list of lists.
A field read, `bullets[i].x`, becomes one `item of list` on the leaf column; without
packing it would be an item-of-list followed by a second lookup. `add_to` appends one item
to every leaf column in field order, which is what keeps rows aligned. `delete_at` removes
the same row from every column (a computed index is evaluated once into a temporary).
`length` reads the first column. `contains(xs, v)` checks row equality: a row matches only
when every field equals the value, so it lowers to a counted scan over the first column
instead of one column membership check per field (which could match fields from different
rows).

Limits, stated rather than hidden: the collection starts empty (its initialiser must be
`[]`). The decompiler reverses the packing when the evidence is unambiguous: a group of
one or more empty `base.field` lists whose appends form complete records (each record
appends every field once, in the same order), whose clears cover the whole group and whose
deletes remove the same index from every column becomes a `struct` and a `list<Struct>`
again; a complete delete run fuses back into `delete_at(base, i)`, and a lowered
`contains` row scan that matches codegen's exact loop shape fuses back into
`contains(base, .{ ... })` with the scan temporaries hidden; any other loop stays a loop.
Column types are
inferred from the values stored: a column whose values are all booleans (`"true"`/`"false"`
literals, boolean reporters or boolean variables) becomes `bool` with unquoted literals,
other text becomes `str`, and the rest `f64`. Nested leaf columns (`base.field.subfield`)
reconstruct nested struct declarations when the appends, clears and deletes cover every
leaf, with nested `add_to` literals and field paths; a partial or reordered append, or a
field path that is both a leaf and a struct, leaves the columns flat.

### M3 target identity

Scratch does not require target names to be unique, and Heddle does not add a requirement
of its own: two `sprite Cat` blocks are two sprites that happen to share a name. Targets
are paired with sprite declarations **by position**, never by name — that is what keeps
each same-named sprite's scripts and variables its own, and it is why an aggregate build
(one project holding every example) decompiles into source that compiles again. The
name-keyed `Module::items` map keeps the first declaration of a name only; anything that
needs a particular sprite walks the declaration order (`Module::sprites`). A second `stage`
is still an error, because a project has exactly one.

### M3 list semantics

Heddle indexes lists from zero; Scratch indexes from one. The emitter adds one at the
boundary, folding the addition into the literal when the index is a constant. A runtime
index costs one `operator_add`. Recorded here because it is a language decision, not an
emitter detail: `xs[0]` is the first element everywhere in Heddle source.

### M3 builtin names

Only names with a codegen lowering stay in `heddle_hir::BUILTINS`. `self`, `pos`, `costume`,
`keys` and `axis` were reserved names with no Scratch block: position and costume already
have `x()`/`y()` and `costume_number()`/`costume_name()`, `keys` has no any-key reporter
(`key_pressed` takes one key), `axis` has no block, `self` has no sprite-reference block, and
`costume` is literally a declaration keyword. They were removed, and `heddle check` now
reports an unknown call name instead of letting a build fail later.

### M3 scope note

The M3 emitter walked the typed syntax tree straight into the block graph and skipped a
standalone MIR. The block graph *is* the IR while nothing rewrites it. `heddle-ir` became
the optimizer's representation in M5, when passes need to rewrite scripts rather than emit
them once, and ADR-0013 moved emission itself onto those types. Recording this here so the
deviation from RFC-0001 is a decision, not drift.

## Vision

A real compiler and toolchain for Scratch, where the target VM is modelled explicitly:
its cost, its scheduler, its data limits. You write typed source, Heddle emits smaller and
faster `.sb3` than hand-building blocks, and you can prove it — because every optimization
is measured against the actual VM and every build is reproducible.

**For:** people shipping non-trivial Scratch/TurboWarp projects, and agents that need to
generate and verify them.

**Not:** a block editor replacement, a runtime, or a TurboWarp compiler fork. Heddle emits
standard `.sb3`; TurboWarp compiles it.

## Principles

1. Measure, never guess. Any number we print comes from a benchmark or the VM.
2. Every optimization has a legality proof. Effects and volatility decide what is legal.
3. Deterministic by construction. Same source, byte-identical output.
4. Text first. Every feature is a CLI verb before it is a UI.
5. Fail loud in debug, fast in release.
6. The VM is the oracle. Differential testing beats our own assumptions.
7. Gates, not milestones. A phase is done when its objective test passes.

## Phases and gates

| Phase | Deliverable | Gate |
| --- | --- | --- |
| M0 2–3 d | Workspace, CI, RFC, ADRs | fmt + clippy `-D warnings` + test green; `heddle --version` |
| M1 1.5 w | Lexer, parser, CST, recovery, formatter | parses whole stdlib; formatter idempotent (property test) |
| M2 2 w | Resolve, inference, coercions, effects, const-eval | diagnostic snapshots; inference stable under re-check |
| M3 2 w | MIR + codegen -> `.sb3` | output loads and runs in headless scratch-vm |
| M4 1 w | `heddle test`, golden JSON, trace assertions | 30 programs green, zero flakes in 20 CI runs |
| M5 2 w | Cost model + passes + `heddle bench` | >= 30% weighted cost cut, zero semantic diffs |
| M6 2 w | Structs/enums/lists + layout planner | differential vs naive lowering; perf benchmark |
| M7 1.5 w | Decompiler + bidirectional maps + block diff | decompile -> recompile equivalent on corpus |
| M8 2 w | salsa + LSP | < 100 ms diagnostics on 5k lines |
| M9 2 w | Packages, pubgrub, registry, stdlib | resolution tests; byte-identical lockfile |
| M10 1 w | MCP server | agent compiles, runs, diffs, benchmarks |
| M11 3 w | WASM + browser IDE | same core in-browser |

M0–M7 is roughly 13–14 weeks to a complete text-to-blocks toolchain with an optimizer and
a decompiler. M8–M11 is phase two.

## First ten days

1. Install rustup stable; scaffold workspace + CI; `git init`; commit this plan.
2. `heddle-syntax`: tokens, spans, lexer.
3. Parser: expressions, statements, sprite/struct/module items.
4. Error recovery with resynchronisation + parse corpus.
5. Formatter + idempotence property test. **M1 gate.**
6–7. `heddle-hir`: module graph, scopes, symbol resolution.
8–9. Inference: unification, numeric/string coercions, effect inference.
10. Diagnostics + snapshot harness; `heddle check` on 20 sample programs.

## Risks

| Risk | Mitigation |
| --- | --- |
| Headless VM fidelity (timing, rendering) | M4 pins a fixed timestep and disables the renderer; measure before trusting |
| `broadcast-and-wait` edge cases | Verify against `scratch-vm` source first; encode as tests |
| Cost model wrong | Calibrated in M5 by benchmark, never assumed |
| Scope creep | Gates. No phase starts before the previous gate passes |
| Solo burnout | Each phase ships something demo-able |

### Verify-first list

Read `scratch-vm` source and confirm before encoding as fact:

- input/shadow encoding variants (types 1, 2, 3; primitives 4–13)
- `procedures_prototype` / `procedures_call` mutation fields
- broadcast-and-wait thread counting, including inside clones
- clone cap behaviour and timing
- whether TurboWarp options live in `project.json` or elsewhere
- exact yield points of each loop and `wait` block

## Decision records

- [ADR-0001](adr/0001-rust-workspace.md) — Rust, single workspace
- [ADR-0002](adr/0002-lossless-cst.md) — lossless CST via `rowan`
- [ADR-0003](adr/0003-block-graph-ir.md) — MIR is a block graph, not SSA
- [ADR-0004](adr/0004-windows-toolchain.md) - Windows toolchain: GNU target, portable mingw-w64
- [ADR-0005](adr/0005-inlining.md) - inline and prune procedures
- [ADR-0006](adr/0006-mir-representation.md) - the MIR is a block graph
- [ADR-0007](adr/0007-hoisting-opt-in.md) - loop-invariant hoisting is opt-in
- [ADR-0008](adr/0008-measured-execution-benchmark.md) - the benchmark counts executed operations in the real VM
- [ADR-0009](adr/0009-opcode-cost-model.md) - a measured opcode cost table, and hoisting that pays for itself
- [ADR-0014](adr/0014-private-variable-pruning.md) - dead variables are pruned only when a manifest marks them private
