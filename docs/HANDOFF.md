# Session handoff

> **Wrap-up 2027-01-01 — read this first.**
> - **Safe state:** code state `4484650` plus the uncommitted M9 slice 5
>   working-tree change (registry dependencies, see What just landed); last
>   committed CI run 53024310105 green. Slice 5 itself is not committed or
>   pushed yet.
>   520 tests. Quick check: `cargo test --workspace`; the full gate is `AGENTS.md` §4.
> - **Shipped in this slice:** release `v0.1.0` — release policy in `AGENTS.md` §6,
>   `CHANGELOG.md`, release version/prerelease gate wired into CI and the release
>   workflow, annotated tag `v0.1.0` on `eb6fdcd`, and the GitHub Release published as
>   latest with the CLI tarball, examples `.sb3` and checksum file (checksums verified).
>   `f2909b8` adds `heddle-mcp` slice 1 (stdio NDJSON server, read-only
>   `heddle_check` + `heddle_format`); the robustness commits after it cap parser
>   nesting (256), bound `.sb3` decompression and decompiler chain walks, cap
>   LSP/MCP message sizes, confine MCP `path` checks to the working directory,
>   and make CLI unknown options / valueless `--out` hard errors. Found by a
>   `ponytail-audit` pass and a diff-mode `security-audit` of `f2909b8` (2 low
>   findings, both fixed). Slice 2 adds `heddle_build` (and extracts the CLI build
>   pipeline into `heddle-driver::build_sources`, shared by CLI and MCP). Slice 3
>   adds `heddle_run` (a directory, `.hd` file or `.sb3` in the working directory
>   runs in the headless Scratch VM and returns the trace JSON; source is compiled
>   in memory through the shared pipeline, nothing written, `steps` capped at
>   1000000). Slice 4 adds `heddle_diff` (two in-cwd `.sb3` projects compared
>   structurally, differences as text at `isError: false`) and `heddle_bench`
>   (optimised-vs-unoptimised JSON via the shared `heddle-driver::bench_sources`,
>   always hoisting, optional VM measurements for both builds), completing all
>   six tools; the M10 gate (compiles, runs, diffs, benchmarks) is met. The CLI
>   `bench` command keeps its inline pipeline and output: its manifest-load and
>   diagnostic ordering differs from the driver's, so folding it in would not
>   have been byte-identical. Deferred from that audit: LSP file-list caching,
>   LineIndex reuse in hot paths, shared JSON-RPC envelope, dead-API deletion,
>   VM harness timeout. M9's first slice adds `heddle new <dir>` scaffolding
>   `heddle.json` + `src/main.hd` (see What just landed). M9 slice 2 adds
>   manifest path `dependencies`, `heddle add <name> --path <dir>`, and
>   dependency source roots in CLI `check`/`build`/`run`/`test`/`bench` and the
>   MCP tools. M9 slice 3 adds the deterministic `heddle.lock` lockfile
>   (format version 1) and `heddle lock [--check] [--manifest PATH]`: each
>   path dependency records its manifest path (forward slashes), its sorted
>   relative `.hd` files, and a 16-hex-digit FNV-1a 64 source digest, and
>   `--check` fails naming added/removed/changed packages when the lockfile
>   is missing or stale; ordinary builds still do not require it, but slice 4
>   makes it enforceable: `heddle build --locked` and MCP `heddle_build` with
>   `locked: true` refuse a missing or stale lockfile before compiling or
>   writing output, sharing `heddle_pkg::lock::differences` with
>   `lock --check` (whose output is unchanged); registry sources and pubgrub
>   resolution remain gaps. M9 slice 5 (HEAD `4484650` plus this uncommitted
>   working-tree change) adds registry dependencies: strict SemVer +
>   constraints, a local directory registry with a deterministic
>   backtracking resolver, lockfile v2 (v1 still parses), `heddle add
>   --version` and `--registry-dir`; a network registry protocol and
>   pubgrub remain gaps, so M9 itself is not done.
> - **Automation:** none. The `heddle-continuous` automation was deleted on 2026-12-17
>   and does not run. Development resumes only on user request; do not recreate an
>   automation without asking first.
> - **CI shape (2026-12-15):** `gate` (ubuntu: fmt, clippy, test, rustdoc) and `build,
>   determinism, real VM` run on every push to main and every PR; `portability` (Windows +
>   MSRV 1.85) and `macos` run weekly on the Monday schedule; docs-only pushes/PRs are
>   skipped; Dependabot groups cargo weekly and npm/actions monthly. About 3 billable
>   minutes per push instead of 20.
> - **Resume by hand:** `git pull --ff-only`, `cargo test --workspace`, then pick from
>   "Next slice".
> - **Watch before trusting any diff:** `tools/vm-probe/diff.js` must call `vm.start()`.
>   Without it the threads never run and comparisons pass vacuously (AGENTS.md §11).

Last updated: 2026-12-31 (Asia/Kolkata).

This file is the resume point. It records what is true right now, what was verified how,
and what to do next. Keep it short enough to read first and specific enough to act on.

## Where we are

- Repository: `https://github.com/NobleChicken97/heddle` (public), branch `main`.
- Local checkout: `C:\Users\arpan\Desktop\projects\ide`.
- Milestones: M0 (workspace), M1 (syntax), M2 (resolve + types), M3 (codegen) are in
  progress. M3 covers handlers, procedures, `let` locals, recursive struct scalarisation
  (sprite variables, nested fields, parameters and returns),
  struct-of-arrays lists, zero-based list indexing, string joins/letter access,
  value-returning functions, value-position `if` expressions, `for` ranges and list
  iteration, sensing/motion reporters, and source maps.
- MIR is the build path: `heddle-ir` reads and writes a whole `project.json` as an
  id-addressed block graph with typed inputs, fields and script roots (ADR-0006). The
  emitter constructs those blocks directly, so a build runs `ProjectIr -> passes -> Sb3`
  with no conversion on the way in and `Sb3` only at the write boundary (ADR-0013); it owns
  the id formulas and the allocator a pass uses to create blocks (ADR-0011). The source map
  rides on it as a side table that survives the passes (ADR-0012). The example build's
  `.sb3` and map are byte-identical to `8710eaf`.
- Every generated project has been executed in a real `scratch-vm` via
  `tools/vm-probe/probe.js`, not just inspected.
- The aggregate project round-trips too: `decompile dist/hello.sb3` → `build` → VM diff,
  which is a CI step as of this slice.

## What works today

```sh
heddle new my-project         # scaffold heddle.json + src/main.hd
heddle lock [--check]         # resolve path + registry dependencies into heddle.lock (v2)
heddle check std examples     # resolves modules/imports/types, reports spans
heddle fmt [--check] std      # canonical formatting, idempotent
heddle build examples --out dist/hello.sb3
heddle run dist/hello.sb3 --steps 30      # headless trace: variables, lists, position
heddle test tests/fixtures/pass           # compile + run `test` blocks in the real VM
                                          # (declared order, declared step budgets)
heddle test tests/fixtures/pass --filter hundred --json
                                          # one machine-readable report, matching tests only
heddle bench examples/hoist.hd --vm --steps 30
                                          # optimised vs raw: static blocks, executed
                                          # operations by opcode, wall clock
heddle bench --calibrate                  # measure per-opcode cost in the real VM and
                                          # print the table `heddle-opt::cost` carries
heddle bench --calibrate --check          # prove each calibration pair differs only by
                                          # the measured opcode (no clock, CI-safe)
heddle decompile dist/hello.sb3 --out dist/hello.hd
node tools/vm-probe/probe.js dist/hello.sb3 --expect-x-increase --sprite Cat
heddle-lsp                                # stdio JSON-RPC: lifecycle + diagnostics
heddle-mcp                                # stdio NDJSON MCP: heddle_check + heddle_format + heddle_build + heddle_run + heddle_diff + heddle_bench
cargo run --release -p heddle-driver --example diagnostics_latency
                                          # 5,020-line workspace analysis latency
```

- 520 tests: 49 syntax, 35 hir, 108 codegen (106 unit plus the 2 IR round-trip), 27 ir,
  23 opt (22 unit plus the cost-table doctest), 42 cli, 41 sb3, 11 vmt, 29 driver, 50 pkg,
  65 lsp (63 unit plus the 2 stdio processes), 40 mcp (39 unit plus the 1 stdio process).
- `cargo clippy --workspace --all-targets --all-features` is clean under `-D warnings`.
- Builds are byte-for-byte reproducible: two builds two seconds apart hash identically.
- The zip now carries the DOS epoch (1980-01-01), not the wall clock.
- `ProjectIr::from_project` / `to_project` convert a whole project in both directions; every
  example (optimised and `--no-opt`) and the aggregate return from `to_project` equal to the
  project they came from (`crates/heddle-codegen/tests/ir_round_trip.rs`).

## CI

- Pipeline: `.github/workflows/ci.yml` (rustfmt, clippy, test matrix linux/macos/windows
  plus MSRV 1.85, e2e build + determinism + IR round-trip + real VM + `heddle test` (pass
  fixture green, fail fixture non-zero, `--json` parsed and `--filter` proven to cut the
  run), the IR build path (`heddle diff` and a VM differential between a plain and a
  pass-enabled build), the hoisting size/speed trade measured by `heddle bench --vm`,
  the source map checked against the project the VM loaded (`tools/vm-probe/check-map.js`),
  decompile round-trip for every example, the aggregate, nested packed and packed
  `contains` fixtures, the LSP stdio process test (`cargo test -p heddle-lsp --test stdio`),
  the MCP stdio server test (`cargo test -p heddle-mcp`), rustdoc, weekly schedule).
- Release: `.github/workflows/release.yml` on `v*` tags; `tools/release-version.sh`
  requires the tag to match `workspace.package.version`, marks hyphen tags as
  prerelease and never latest, and verifies the binary's `--version` and checksums
  before publishing. Release policy is in `AGENTS.md` §6 and `CHANGELOG.md`.
- First run [49005316721](https://github.com/NobleChicken97/heddle/actions/runs/49005316721)
  was 7/8 green: every job passed except `test (ubuntu-latest, 1.85)`.
- Root cause: `deflate64 0.1.12` (pulled in by `zip`'s default features) uses the unstable
  `unbounded_shifts` API, so it does not build on 1.85. Fix in the same session:
  `zip = { default-features = false, features = ["deflate"] }`. We only emit Deflated
  entries. This also drops bzip2, lzma, zstd and aes from the build.
- Re-run [49005886348](https://github.com/NobleChicken97/heddle/actions/runs/49005886348)
  for head `99a49a1` is green: all 8 jobs passed, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Latest green run: [49590327592](https://github.com/NobleChicken97/heddle/actions/runs/49590327592)
  on `40c7eb3` (CI structural diff for every round-trip fixture): `gate` and `build,
  determinism, real VM` passed; weekly portability/macOS skipped as scheduled. The docs-only
  commits `c22135f`, `7e4d34e`, `15552b5`, `1ea7e9c`, `d7cb9ee`, `5a37143`, `1d112b2`,
  `19544de` and `bdca00f` had no CI run because docs-only pushes are skipped.
- Earlier green run: [49589683474](https://github.com/NobleChicken97/heddle/actions/runs/49589683474)
  on `a58563f` (CI grep for the local struct `let`): `gate` and `build, determinism, real VM`
  passed; weekly portability/macOS skipped as scheduled. The feature commit `d530e4b`'s run
  [49581191425](https://github.com/NobleChicken97/heddle/actions/runs/49581191425) failed the
  real-VM e2e job at the `struct_vars` grep because the decompiler now emits
  `let local: Local = .{ x: 6, y: 7 }`; `a58563f` updated the grep and the rest of the step
  re-ran locally green.
- Earlier green run: [49579952997](https://github.com/NobleChicken97/heddle/actions/runs/49579952997)
  on `61392af` (local list literal fusion and shadowed list loop name): `gate` and `build,
  determinism, real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49577224893](https://github.com/NobleChicken97/heddle/actions/runs/49577224893)
  on `fe6143d` (shadowed nested range loop variable name): `gate` and `build, determinism,
  real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49575893941](https://github.com/NobleChicken97/heddle/actions/runs/49575893941)
  on `802bbae` (scalar call temp inline past struct call and tail return stop): `gate` and
  `build, determinism, real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49570621859](https://github.com/NobleChicken97/heddle/actions/runs/49570621859)
  on `d154190` (decompile `operator_mod` as `intrinsic::modulo`): `gate` and `build,
  determinism, real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49569833682](https://github.com/NobleChicken97/heddle/actions/runs/49569833682)
  on `89eb1b0` (default scalar variable initialiser omission): `gate` and `build,
  determinism, real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49568372504](https://github.com/NobleChicken97/heddle/actions/runs/49568372504)
  on `64941fa` (all-default struct variable initialiser omission): `gate` and `build,
  determinism, real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49566333908](https://github.com/NobleChicken97/heddle/actions/runs/49566333908)
  on `b91a158` (negated raw comparison decompile): `gate` and `build, determinism, real VM`
  passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49565058898](https://github.com/NobleChicken97/heddle/actions/runs/49565058898)
  on `c34230b` (raw Scratch comparison reporter decompile): `gate` and `build, determinism,
  real VM` passed; weekly portability/macOS skipped as scheduled.
- Earlier green run: [49559798742](https://github.com/NobleChicken97/heddle/actions/runs/49559798742)
  on `40fa3e1` (composed comparison decompile, fixture renamed to `comparisons.hd`): 8/8,
  including MSRV 1.85, macOS, Windows and the real-VM e2e job. The feature commit `2578927`'s
  run [49558524995](https://github.com/NobleChicken97/heddle/actions/runs/49558524995)
  failed `check std examples tests/fixtures` because `tests/fixtures/roundtrip/compare.hd`
  collided with `examples/compare.hd` (`module compare is already declared`); `1def2ca`
  renamed it but its run
  [49559459978](https://github.com/NobleChicken97/heddle/actions/runs/49559459978) still
  failed because the CI/docs path updates were not staged, fixed in `40fa3e1`.
- Earlier green run: [49557000735](https://github.com/NobleChicken97/heddle/actions/runs/49557000735)
  on `958d4c6` (scalar call temporaries inline decompile): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49553867330](https://github.com/NobleChicken97/heddle/actions/runs/49553867330)
  on `44c1041` (block tails separated from statements decompile): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49550768378](https://github.com/NobleChicken97/heddle/actions/runs/49550768378)
  on `cc3c2de` (reordered packed struct appends decompile): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49548817476](https://github.com/NobleChicken97/heddle/actions/runs/49548817476)
  on `18fdc08` (value-position if branches with statements decompile): 8/8, including
  MSRV 1.85, macOS, Windows and the real-VM e2e job.
- Earlier green run: [49542104504](https://github.com/NobleChicken97/heddle/actions/runs/49542104504)
  on `96b8d97` (struct-valued if assigned to struct variable decompile): 8/8, including
  MSRV 1.85, macOS, Windows and the real-VM e2e job.
- Earlier green run: [49540707496](https://github.com/NobleChicken97/heddle/actions/runs/49540707496)
  on `5d62698` (value-position if decompile): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job. The feature commit `a530bb7`'s run
  [49540335331](https://github.com/NobleChicken97/heddle/actions/runs/49540335331) failed one
  step because `tests/fixtures/roundtrip/if_expr.hd` declared `module app` (already declared
  by another fixture); the follow-up removed the declaration.
- Earlier green run: [49533907836](https://github.com/NobleChicken97/heddle/actions/runs/49533907836)
  on `3403532` (loop struct cleanup): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49532918061](https://github.com/NobleChicken97/heddle/actions/runs/49532918061)
  on `7c021b8` (packed loop reuse decompile): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49531408596](https://github.com/NobleChicken97/heddle/actions/runs/49531408596)
  on `7c9809b` (packed loop decompile): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49527854182](https://github.com/NobleChicken97/heddle/actions/runs/49527854182)
  on `540f90d` (list loop decompile): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49526776422](https://github.com/NobleChicken97/heddle/actions/runs/49526776422)
  on `c011558` (range loop decompile): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49523971070](https://github.com/NobleChicken97/heddle/actions/runs/49523971070)
  on `15a0b83` (loop-local range variables): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49520905952](https://github.com/NobleChicken97/heddle/actions/runs/49520905952)
  on `816e8b1` (module function collisions): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49519217703](https://github.com/NobleChicken97/heddle/actions/runs/49519217703)
  on `e045b22` (`for` over a list): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49517578454](https://github.com/NobleChicken97/heddle/actions/runs/49517578454)
  on `40fb94e` (value-position `if`): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49514662883](https://github.com/NobleChicken97/heddle/actions/runs/49514662883)
  on `49b2126` (math intrinsics decompile): 8/8, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Earlier green run: [49513804054](https://github.com/NobleChicken97/heddle/actions/runs/49513804054)
  on `c910d97` (`intrinsic::` math calls and imports): 8/8, including MSRV 1.85, macOS,
  Windows and the real-VM e2e job.
- Earlier green run: [49511191923](https://github.com/NobleChicken97/heddle/actions/runs/49511191923)
  on `5617d40` (`wait_until` -> `control_wait_until`): 8/8, including MSRV 1.85, macOS,
  Windows and the real-VM e2e job.
- Earlier green run: [49509639153](https://github.com/NobleChicken97/heddle/actions/runs/49509639153)
  on `3113093` (unknown builtin names rejected by `check`): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49504517107](https://github.com/NobleChicken97/heddle/actions/runs/49504517107)
  on `72e0fd5` (Node 24 VM harness): 8/8, including MSRV 1.85, macOS, Windows and the
  real-VM e2e job.
- Earlier green run: [49503698211](https://github.com/NobleChicken97/heddle/actions/runs/49503698211)
  on `474ce72` (`play_sound_and_wait` -> `sound_playuntildone`): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49502205744](https://github.com/NobleChicken97/heddle/actions/runs/49502205744)
  on `689d523` (`play_sound` decompile round trip): 8/8, including MSRV 1.85, macOS, Windows
  and the real-VM e2e job.
- Earlier green run: [49501646189](https://github.com/NobleChicken97/heddle/actions/runs/49501646189)
  on `526966b` (`play_sound` -> `sound_play` and menu-input decompilation): 8/8, including
  MSRV 1.85, macOS, Windows and the real-VM e2e job.
- Earlier green run: [49500379513](https://github.com/NobleChicken97/heddle/actions/runs/49500379513)
  on `b2f01a4` (`mouse()` decompile round trip): 8/8, including MSRV 1.85, macOS, Windows
  and the real-VM e2e job.
- Earlier green run: [49499395245](https://github.com/NobleChicken97/heddle/actions/runs/49499395245)
  on `a1d3e34` (`mouse()` -> `sensing_mousedown` and decompiler): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49498478398](https://github.com/NobleChicken97/heddle/actions/runs/49498478398)
  on `b8993c8` (Node-24 action majors): 8/8, including MSRV 1.85, macOS, Windows and the
  real-VM e2e job.
- Earlier green run: [49497117050](https://github.com/NobleChicken97/heddle/actions/runs/49497117050)
  on `028e532` (`size()` decompile round-trip fixture and CI step): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job.
- Earlier green run: [49496691134](https://github.com/NobleChicken97/heddle/actions/runs/49496691134)
  on `7b9555f` (decompiler `looks_size` -> `size()`): 8/8, including MSRV 1.85, macOS,
  Windows and the real-VM e2e job.
- Earlier green run: [49495618425](https://github.com/NobleChicken97/heddle/actions/runs/49495618425)
  on `bf3da3f` (`size()` -> `looks_size` reporter): 8/8, including MSRV 1.85, macOS, Windows
  and the real-VM e2e job.
- Earlier green run: [49493610599](https://github.com/NobleChicken97/heddle/actions/runs/49493610599)
  on `0a5db09` (private list pruning, plus formatted fixture): 8/8, including MSRV 1.85,
  macOS, Windows and the real-VM e2e job. Feature commit `c441836`'s run
  [49493166910](https://github.com/NobleChicken97/heddle/actions/runs/49493166910) failed one
  step because `tests/fixtures/manifest/private.hd` needed canonical formatter spacing; the
  follow-up fixed the root cause (`heddle fmt` on the fixture).
- Actions run on Node 24: `actions/checkout@v7`, `actions/setup-node@v7`,
  `actions/upload-artifact@v7`, `softprops/action-gh-release@v3` in both workflows (the
  Node-20 warnings are gone).

## What just landed

- **M9 slice 5: registry dependencies, local registry, lockfile v2 (uncommitted).**
  `heddle_pkg::version` adds strict SemVer versions (no leading zeroes,
  `+build` rejected, SemVer precedence incl. prereleases) and constraints
  (`= ^ ~ > >= < <=`, comma/whitespace AND, bare = caret, partials pad
  zeroes, `*`/`||`/hyphen ranges rejected, prereleases gated to same-triple
  prerelease comparators). The manifest `Dependency` is now an enum: path
  (`{"path": ...}`) or registry (`{"version": "^0.2.1"}`, optional
  `"registry": "local"` — anything else is `unknown registry \`x\``), stored
  as the raw validated constraint string. `heddle_pkg::registry` reads a
  local directory registry (`<root>/<name>/<version>/` package roots,
  optional `heddle.json` transitive registry deps; a path dep inside a
  registry package and an invalid version directory are errors) and
  resolves by deterministic chronological backtracking (name order,
  highest match first, one version per name, cycles accepted when
  constraints hold, conflicts naming package/constraints/available).
  `heddle.lock` is format version 2 (`kind` per package; registry packages
  record `registry` + pinned `version`; v1 still parses), `heddle add
  --version` (XOR `--path`) records registry deps, and `--registry-dir`
  (else `HEDDLE_REGISTRY_DIR`, else `~/.heddle/registry`) threads through
  CLI `build`/`lock`/`check`/`run`/`test`/`bench` and the MCP tools (env/
  home only; path roots confined to the working directory, registry roots
  to the registry). 520 workspace tests (50 pkg, 42 cli, 29 driver), plus a
  manual `%TEMP%` round-trip: `new` + `add math --version "^0.2"` + `lock`
  pins `math 0.2.1` (not 0.2.0), `build --locked` and `test` pass against
  it, and editing the registry package flips `lock --check` to
  `changed: math`. A network registry protocol and pubgrub are still
  absent, so M9 remains in progress.
- **M9 slice 4: locked builds (`heddle build --locked`, MCP `locked: true`).**
  `heddle_pkg::lock::differences(current, fresh)` is the one comparison
  (`  added: name` / `  removed: name` / `  changed: name`, name order within
  each group) now shared by `heddle lock --check` (output byte-identical: it
  still byte-compares first and keeps its `  existing heddle.lock: ...` line
  for an unparseable file), `heddle build --locked`, and the MCP
  `heddle_build` tool's new `locked` argument (default false, parsed with
  `bool_argument`). The CLI gate runs after manifest load and before
  compilation/output: missing -> `heddle: heddle.lock is missing; run
  \`heddle lock\``, resolve/parse errors -> `heddle: {error}`, stale ->
  `heddle: heddle.lock is out of date` plus the difference lines, all exit 1
  with nothing written. MCP mirrors it without the `heddle:` prefix
  (`heddle.lock is missing (run \`heddle lock\`)` / `heddle.lock is out of
  date` + lines) and confines dependency roots inside the working directory
  before resolving, like its source collection. `heddle run`/`test` and MCP
  `heddle_run`/`heddle_bench`/`heddle_diff` deliberately take no locked mode,
  and unlocked builds are unaffected. 4 new tests (2 `heddle-pkg` differences,
  1 CLI build-locked, 1 MCP build-locked; 487 workspace-wide), and a manual
  `%TEMP%` `new`/`add`/`lock`/`build --locked` round-trip: missing and stale
  (`changed: dep`) locked builds exit 1 with no output written, a fresh one
  succeeds, and `lock --check` messages are unchanged.
- **Security: MCP dependency confinement, walk caps, root/ancestor rejection.**
  A diff-mode security review of `77dee05` found that a manifest dependency
  path could point MCP `heddle_check`/`heddle_build`/`heddle_run`/`heddle_bench`
  outside the working directory (high) and that dependency walks were unbounded
  (medium). All four MCP path tools now canonicalise every dependency root and
  every collected file and require them inside the canonical working directory.
  `heddle-driver::dependency_source_roots` rejects roots that are a filesystem
  root or contain the project directory, and `collect_sources` caps walks
  (depth 32, 20,000 entries, 2,000 files, 32 MiB per file, 256 MiB total);
  `heddle-pkg::lock` applies the same caps and rejections. The review's low
  finding (CLI following manifest paths for a project the user chose to run)
  is documented as trusted build configuration. 10 new driver/MCP tests plus 2
  lock tests.
- **M9 slice 3: deterministic lockfile `heddle.lock` and `heddle lock`.**
  `heddle-pkg::lock` owns the format (version 1): `resolve(manifest, dir)`
  walks each path dependency in name order, collects `.hd` files recursively,
  and records the manifest path normalised to forward slashes, the sorted
  forward-slash relative file list, and `source`, a 16-hex-digit FNV-1a 64
  digest over each file's relative path + NUL + bytes + NUL in sorted order
  (names and absolute paths excluded, so the digest is machine-independent;
  a local FNV-1a because `heddle-pkg` must not depend on compiler crates).
  A missing/non-directory dependency or one with no `.hd` files is a
  `LockError` naming the dependency. `Lockfile::to_json` is pretty 2-space
  JSON (`version` first, LF, trailing newline; the empty lockfile is exactly
  `"{\n  \"version\": 1,\n  \"packages\": []\n}\n"`) and `parse` is strict
  (version must be 1, unknown keys and missing fields rejected).
  `heddle lock [--check] [--manifest PATH]` writes `heddle.lock` next to the
  manifest, or with `--check` prints `heddle.lock is up to date` (exit 0) or
  fails (exit 1) naming added/removed/changed packages; a missing manifest
  mirrors `heddle add`'s error. Builds do not require the lockfile yet and
  read path dependencies live; `heddle add` does not auto-lock and
  `heddle new` creates no lockfile. Unit tests cover resolution, digest
  sensitivity, determinism, strict parsing and the CLI seam (483 tests
  workspace-wide in the final run), and
  a manual `new`/`add`/`lock` round-trip rewrote byte-identical lockfiles
  (matching SHA-256) with `--check` flipping to exit 1 after a dep edit.
- **M9 slice 2: path dependencies and `heddle add`.** The manifest accepts
  `"dependencies": { "<name>": { "path": "<dir>" } }` in `heddle.json` (only
  `path` inside a dependency object, a non-empty string; anything else is a
  `ManifestError::Parse`) and now serialises deterministically with
  `Manifest::to_json` (pretty 2-space JSON, sorted keys, empty sections
  omitted, trailing newline, so the empty manifest is `"{}\n"` and
  `parse(to_json(m)) == m`). `heddle add <name> --path <dir>` records a
  dependency in `./heddle.json`: the stored path is relative when the
  directory canonicalises under the project directory and the plain absolute
  path otherwise, re-adding a name replaces it, and a missing `heddle.json`,
  an invalid name (`[A-Za-z0-9_-]+`), a valueless `--path`, an unknown
  option, a nonexistent/non-directory `--path`, or omitting `--path`
  (registry dependencies are not available yet) are errors. Resolution is
  deliberately simple: `heddle-driver::dependency_source_roots` resolves each
  path against the manifest directory (lexically normalised, deduplicated by
  canonical identity, missing/non-directory paths are errors naming the
  dependency) and `collect_with_dependencies` adds those roots' `.hd` files
  to the project's, so `use dep/lib.{answer}` resolves exactly like a local
  module. `check` (per-root discovery), `build`, `run` and `test` (appended
  roots), `bench` (dependency files join its inline compile) and the MCP
  `heddle_check`/`heddle_build`/`heddle_run`/`heddle_bench` tools (shared
  `collect_sources_and_manifest`, plus a dependency-aware `heddle_check`
  path branch) all include them; `fmt` is unchanged and never rewrites
  dependency files. Unit tests cover the manifest shape/round-trip/errors,
  driver resolution/collection, CLI `add` plus a check+build against a
  sibling dependency, and an MCP build/check/bench against one.
- **M9 first slice: `heddle new <dir>`.** `heddle new <dir>` scaffolds
  `<dir>/heddle.json` (`{}` — the empty manifest `heddle-pkg` already parses) and
  `<dir>/src/main.hd` (the `examples/hello.hd` shape: `Cat` says hello and drifts
  under `forever`, plus a `double` fn and one passing `test` block), so
  `check`/`build`/`run`/`test` pass on the fresh project (verified in the VM: Cat
  reaches x=24). No project README is scaffolded — it is the user's project, not
  Heddle's. An existing non-empty target is refused (`already exists and is not
  empty`) without clobbering it; missing/extra arguments print
  `usage: heddle new <dir>` and unknown `--` options are rejected like the other
  commands. (`heddle add` and the manifest `dependencies` key landed in the
  slice above.) Four CLI unit tests cover
  create/non-empty/empty-dir/missing-extra-option (450 tests).
- **M10 slice 4: `heddle-mcp` gains `heddle_diff` and `heddle_bench`; the M10 gate
  is met.** `heddle_diff` takes two required in-cwd `.sb3` paths (`a`/`b`, both
  resolved through the existing cwd confinement), parses them with
  `Sb3::project_from_bytes` and diffs structurally (`diff_projects`); differences
  are the payload as rendered lines with `isError: false` (the CLI exits failure
  instead), identical projects read `no structural differences`, and unreadable
  or unparseable inputs are tool errors. `heddle_bench` takes a required in-cwd
  `path` (directory or `.hd` file from its parent; an `.sb3` is rejected because
  bench compares compiles of source) plus optional `manifest`, `vm` (default
  false) and `steps` (shared validation with `heddle_run`: default 60, capped at
  1000000), and returns JSON (`input`, `blocks`, `raw_blocks`, `folded`,
  `simplified`, `hoisted`, `pruned`, and `optimised`/`raw` VM measurements when
  `vm` is set). The comparison itself is the new shared
  `heddle-driver::bench_sources` (`BenchReport`): analysis, optimised and raw
  compiles (raw diagnostics ignored, mirroring `heddle bench`), unknown-mark
  check, IR passes, and both builds encoded and measured when asked. The CLI
  `bench` command was deliberately not folded into it: it loads the manifest
  after compiling and renders analysis vs codegen failures differently from the
  driver's single `BuildError`, so delegation would have changed combined-
  failure output; its output is unchanged (`heddle bench std examples --json`
  still prints the same rows). `tools/list` now advertises exactly six tools.
  Tests cover identical/different/unparseable/out-of-cwd/missing-arg diffs,
  bench counts (`blocks <= raw_blocks`), steps validation shared with run,
  `.sb3` rejection, a VM bench gated on the harness like the run tests, and a
  driver unit test for `bench_sources` without the VM (446 tests).
- **M10 slice 3: `heddle-mcp` gains `heddle_run`.** The build half of `heddle_build`
  is extracted into a shared `build_from_root` helper (collect and read sources,
  explicit-or-discovered manifest, `build_sources`), which `heddle_build` and the
  new `heddle_run` both call, so the CLI, `heddle_build` and `heddle_run` compile
  through one pipeline. `heddle_run` takes a required in-cwd `path` (a directory,
  an `.hd` file built from its parent, or an `.sb3` run as-is — mirroring
  `heddle run`) plus optional `manifest`, `optimize` (default true), `hoist`
  (default false) and `steps` (default 60, capped at 1000000 because the VM
  harness has no timeout); source is compiled in memory and nothing is written,
  and the result payload is the headless VM's trace JSON (`targets` with
  x/y/direction/variables/lists). Tests run a temp project from source and from a
  built `.sb3` and assert Cat's traced x, cover `steps` type/range validation,
  and reject missing, out-of-cwd and wrong-extension paths. Diff/bench tools are
  still deferred, so the M10 gate is not met (434 tests).
- **Robustness: untrusted-input guards everywhere a file or message enters.** The
  parser caps expression/type/if nesting at 256 (shared counter, iterative wraps
  count too) and reports `nested too deeply` instead of overflowing the stack on
  10⁴-deep input; `Sb3::from_bytes` caps decompression (64 MiB project.json,
  64 MiB per asset, 256 MiB total, 10,000 entries) and the decompiler gained
  visited-set cycle guards on statement/run chains plus a reporter-depth cap, so a
  crafted `.sb3` warns instead of hanging; decompile reads via the new
  project-only `Sb3::project_from_bytes`. The LSP transport rejects bodies over
  32 MiB before allocating and the MCP loop caps lines at 16 MiB; MCP `path`
  checks must canonicalize inside the working directory. CLI `check`/`fmt` reject
  unknown `--*` options and `build`/`decompile` reject a valueless `--out` instead
  of ignoring them. Each fix landed RED-first with a regression test (419 tests).
- **M10 slice 1: `heddle-mcp` stdio MCP server.** The stub crate is now a real binary
  speaking newline-delimited JSON-RPC over stdio: `initialize` (echoes a supported
  `protocolVersion` — 2024-11-05/2025-03-26/2025-06-18 — else falls back to
  2025-06-18, advertises `tools.listChanged: false`, `serverInfo.name: heddle-mcp`),
  `ping`, `tools/list` and `tools/call` with two read-only tools backed by
  `heddle-driver` (no CLI reimplementation): `heddle_check` takes `text` (single
  in-memory file named `<mcp>.hd`; imports cannot resolve in single-file mode) or
  `path` (file/directory checked as a whole workspace; `text` wins when both are
  given) and returns rendered diagnostics as text with `isError: false`, and
  `heddle_format` returns `heddle-driver::formatted(text)` and never writes files.
  Unknown tools are tool-level `isError` results, unknown methods are `-32601`,
  notifications get no reply, and malformed lines are `-32700` with the loop
  continuing. 10 unit tests plus `crates/heddle-mcp/tests/stdio.rs` driving the real
  process; a matching CI step runs `cargo test -p heddle-mcp` beside the LSP stdio
  step. Build/run/diff/bench tools are deferred, so the M10 gate is not met
  (400 tests).
- **M10 slice 2: the CLI build pipeline moves into `heddle-driver`, and `heddle-mcp`
  gains `heddle_build`.** `heddle_driver::build_sources` now owns the exact pipeline
  `heddle build`/`run`/`test` used inline (whole-project analysis, test-filter check,
  codegen, unknown-manifest-marks, IR passes, source map) plus `passes_from_manifest`,
  `unknown_manifest_marks`, `optimize_ir` and single-root `discover_manifest`; the CLI
  `build_project` is a thin adapter that only collects/reads files and prints errors
  (every CLI output string unchanged; `heddle build examples` still prints the same
  117-block summary). `heddle_build` takes a required in-cwd `path` plus optional
  `out` (default `dist/heddle.sb3`), `manifest`, `optimize` (default true) and `hoist`
  (default false), writes the `.sb3` and `.map.json` inside the working directory, and
  returns the CLI's `wrote ...` summary; build diagnostics are `isError: true`. A parity
  test proves the MCP output is byte-identical to a direct driver build, and a smoke
  build of `examples` through the real binary matched the CLI build sha256 exactly.
  Run/diff/bench tools are still deferred, so the M10 gate is not met (428 tests).
- **M8: LSP `textDocument/typeDefinition` on struct names.** When the identifier at the
  cursor does not resolve to a local annotation but resolves through the file module to a
  workspace struct declaration (`Def::Struct`), `textDocument/typeDefinition` returns that
  struct declaration's `Location` (same as `textDocument/definition`) instead of `null`;
  the local-annotation path keeps precedence, and unannotated/non-struct locals, unresolved
  names and unknown URIs stay `null`. A server unit test requests typeDefinition on a
  parameter's and a `let`'s `TypeRef` annotation struct names and asserts the declaration
  location, with unresolved-name (`Nope`), unannotated-use and unknown-URI `null` cases
  (389 tests).
- **Release `v0.1.0` preparation.** Added the project release policy to `AGENTS.md`
  §6 (pre-1.0 features and breaking changes bump minor, fixes bump patch; `1.0.0`
  is the explicit stable-API commitment), `CHANGELOG.md` (Keep a Changelog 1.1.0
  with the initial 0.1.0 entries), and `tools/release-version.sh` with regression
  tests in `ci.yml` and the release workflow. `release.yml` now checks out the
  release tag for manual dispatches, rejects tags that are not SemVer or do not
  match `workspace.package.version`, marks pre-release tags `prerelease` and
  `make_latest: false`, and verifies the built binary's `--version` and checksum
  file before publishing.
- **M8: LSP `textDocument/typeDefinition` for struct annotations.** The server advertises
  `typeDefinitionProvider: true` and answers `textDocument/typeDefinition` on a `let`/`var`
  local or parameter (declaration or reference) whose `TypeRef` names a workspace struct
  with the struct declaration's `Location`; unannotated locals, scalar types, unresolved
  names and unknown URIs return `null`. A server unit test resolves a struct-annotated
  parameter, keeps a scalar-annotated local `null` and an unknown URI `null` (388 tests).
- **M8: LSP locals include `for` loop bindings.** The binding identifier of a `ForExpr`
  visible before the cursor in the enclosing function or handler is treated as a local
  across hover, completion, documentHighlight, definition, references,
  linkedEditingRange and prepareRename, using the binding token's identifier range; its
  type detail is `f64` for range iterables (`..`) and `unknown` otherwise, with hover
  signature `let name: f64`. A server unit test hovers and resolves a range binding
  reference and asserts the signature and declaration range (387 tests).
- **M8: LSP `textDocument/declaration`.** The server advertises
  `declarationProvider: true` and answers `textDocument/declaration` with the same
  `Location` `textDocument/definition` returns for a workspace, imported, local or
  parameter declaration, and `null` for unresolved names, keywords and unknown URIs. A
  server unit test requests declaration on a local reference and a workspace function
  reference and asserts both locations plus an unknown-URI `null` (386 tests).
- **M8: LSP prepareRename resolves locals and parameters.** When the identifier at the
  cursor matches a `let`/`var` local or parameter visible before it in the enclosing
  function or handler, `textDocument/prepareRename` returns the declaration's identifier
  range and the name as `placeholder`; workspace declaration prepareRename and the
  keyword/unresolved/unknown-URI `null` are unchanged. A server unit test prepares a
  rename from a local reference and a parameter reference and asserts both ranges and
  placeholders (385 tests).
- **M8: LSP definition resolves locals and parameters.** When the identifier at the
  cursor matches a `let`/`var` local or parameter visible before it in the enclosing
  function or handler, `textDocument/definition` returns the declaration's identifier
  range as a location in the open document; workspace declaration and imported
  definitions and the unresolved/keyword/unknown-URI `null` are unchanged. A server unit
  test jumps from a local reference and a parameter reference to their declarations and
  keeps a local declaration itself unresolved (384 tests).
- **M8: LSP references resolves locals and parameters.** When the identifier at the
  cursor matches a `let`/`var` local or parameter visible before it in the enclosing
  function or handler, `textDocument/references` returns every same-name identifier in
  that scope as a location in the open document, omitting the declaration when
  `context.includeDeclaration` is false; workspace and imported references and the
  unknown-URI `[]` are unchanged. A server unit test references a local with
  `includeDeclaration` on and off and a parameter, asserting exact ranges (384 tests).
- **M8: LSP linkedEditingRange resolves locals and parameters.** When the identifier at
  the cursor matches a `let`/`var` local or parameter visible before it in the enclosing
  function or handler, `textDocument/linkedEditingRange` returns one range per same-name
  identifier token in that scope plus the identifier `wordPattern`; workspace declaration
  linked ranges and keyword/unresolved/unknown-URI `null` are unchanged. A server unit test
  places the cursor on a local reference and a parameter reference and asserts the
  declaration and reference ranges plus `wordPattern` (382 tests).
- **M8: LSP documentHighlight resolves locals and parameters.** When the cursor is on a
  `let`/`var` local or parameter visible in the enclosing function or handler,
  `textDocument/documentHighlight` returns every same-name identifier token in that
  scope (declaration and references) as text-kind ranges; workspace declaration
  highlights, builtins/unresolved and unknown-URI `[]` are unchanged. A server unit test
  highlights a parameter with three occurrences and a local with two (381 tests).
- **M8: LSP completion skips unknown namespaces.** When the identifier prefix is preceded
  by a `::` that is not `intrinsic::`, `textDocument/completion` returns `[]` instead of
  workspace declarations, builtins and keywords. A server unit test completes after
  `demo::sq` and asserts empty while plain `sq` still returns workspace and builtin items
  (380 tests).
- **M8: LSP hover on local declarations.** `textDocument/hover` resolves a cursor on an
  enclosing function/handler parameter or `let`/`var` local declared before it to a
  markdown signature (`alpha: f64`, `let value: f64`, `var x: T`) before falling back to
  workspace declarations. A server unit test hovers on a parameter declaration and on a
  local reference and asserts both signatures (379 tests).
- **M8: LSP completion includes local declarations.** Normal completions walk the syntax
  tree to the enclosing `FnDef`/`HandlerDef` and offer `Param`, `LetStmt` and `VarDecl`
  names declared before the cursor matching the identifier prefix, as variable-kind
  (`kind: 6`) items with their declared or initialiser-literal type as `detail`,
  deduplicated against workspace declarations. A server unit test completes `val` and
  `al` inside a function and asserts the local `value` and parameter `alpha` respectively
  (378 tests).
- **M8: LSP completion skips comments and strings.** `textDocument/completion` lexes the
  open document and returns `[]` when the cursor's byte offset lies inside a line comment,
  block comment or string token; unknown URIs still return `[]`. A server unit test
  completes inside `// sq` and inside `"sq"` and asserts both empty while a nearby
  identifier position still lists items (377 tests).
- **M8: LSP completion includes language keywords.** Normal identifier-prefix completions
  append matching `heddle_syntax::KEYWORDS` spellings (exposed as a public list in
  `heddle-syntax`) as function-kind items with `detail: "keyword"`, skipping names already
  emitted as workspace declarations or builtins. A syntax test pins the list to
  `TokenKind::keyword` (distinct, all lex as keywords); a server unit test asserts
  `fo` returns workspace `format` beside keywords and `st` keeps one `stage` builtin
  while adding `struct`; existing prefix tests expect matching keywords (376 tests).
- **M8: LSP completion includes intrinsics after `intrinsic::`.** When the identifier
  prefix follows `intrinsic::`, `textDocument/completion` offers matching
  `heddle_hir::INTRINSICS` names as function-kind items with `detail: "intrinsic"`
  instead of workspace declarations and builtins; unknown URIs still return `[]`. A
  server unit test opens a document with `intrinsic::sq` and asserts the intrinsic
  `sqrt` alone (not the workspace `square`/`sqrt`), then a plain `fn sq` position still
  returns the workspace declarations (375 tests).
- **M8: LSP completion includes builtins.** `textDocument/completion` appends matching
  `heddle_hir::BUILTINS` names (case-insensitive prefix) after workspace declarations as
  function-kind items with `detail: "builtin"`, skipping a name already supplied by a
  workspace declaration. A server unit test opens a document with a `sq` prefix and
  asserts the workspace `square` beside the builtin `sqrt`, then changes the buffer to
  declare `sqrt` and asserts only the declaration remains; the existing prefix tests now
  expect matching builtins (374 tests).
- **M8: LSP pull-diagnostic result caching.** `textDocument/diagnostic` reports now carry
  a deterministic content-derived `resultId` (hashing the document text and each
  diagnostic's message and span): a request whose `previousResultId` matches returns
  `{ kind: "unchanged", resultId }`, an edit changes the id so a stale id gets a fresh
  `{ kind: "full", resultId, items }`, and unknown URIs return a full empty report with
  their resultId. A server unit test drives the server directly: full report and
  non-empty items, matching id yields unchanged, buffer edit with stale id yields a full
  report with an empty item list and a different id, and the unknown-URI report carries
  a resultId (373 tests).
- **M8: LSP `workspace/didChangeWorkspaceFolders`.** The server handles the notification
  (no response) by updating the tracked workspace root: a removed folder matching the
  root falls back to the first added folder (or `None`), and an added folder when no root
  is tracked becomes the root; any change clears the cached analysis and republishes
  diagnostics for every open document through the existing plan. A server unit test
  initializes with an empty temp root A and an open document inside temp root B, switches
  from A to B and asserts the republished diagnostics change from the unresolved import
  to the imported module's arity error (exact range and message), and repeats with no
  root then adding B to assert the same transition (372 tests).
- **M8: LSP `workspace/diagnostic` pull diagnostics.** `heddle-lsp` advertises
  `diagnosticProvider: { interFileDependencies: true, workspaceDiagnostics: true }` and
  answers `workspace/diagnostic` with one `{ uri, kind: "full", items }` report per
  analysed workspace file sorted by URI, drawn from the whole-workspace analysis with
  open-buffer overlays winning and using the open document's URI when open; an empty
  workspace returns `{ items: [] }`. A server unit test opens a temp workspace root with
  two files where one imports the other and asserts both sorted reports (the caller's
  arity error message and exact range, the other file empty) plus the empty-workspace
  result (371 tests).
- **M8: LSP pull diagnostics (`textDocument/diagnostic`).** `heddle-lsp` advertises
  `diagnosticProvider: { interFileDependencies: true, workspaceDiagnostics: false }` and
  answers `textDocument/diagnostic` for an open document from the same inputs as the push
  path: when the document is in the workspace sources the whole-workspace analysis
  supplies this file's diagnostics (open-buffer overlays win), otherwise `check_text`
  analyses it alone, and the reply is `{ kind: "full", items: [...] }` in LSP diagnostic
  shape; unknown URIs yield an empty item list. Push diagnostics are unchanged. A server
  unit test opens two files with a cross-file arity error and asserts the item's message
  and exact range on the caller, an empty item list for the clean imported file and an
  unknown URI (370 tests).
- **M8: LSP call hierarchy.** `heddle-lsp` advertises `callHierarchyProvider: true` and
  answers `textDocument/prepareCallHierarchy` by resolving the identifier at a position
  through the file module to a workspace function, returning one `CallHierarchyItem`
  with a whole-declaration `range`, the name `selectionRange` and `data` naming the
  declaring module path key plus function name. `callHierarchy/incomingCalls` scans every
  workspace file's call expressions whose callee resolves to the item's function and
  returns one entry per calling workspace function with call-site name ranges grouped in
  `fromRanges` (calls outside a workspace function are ignored), and
  `callHierarchy/outgoingCalls` scans the item's function body for called workspace
  functions with grouped ranges. Unresolved names, builtins, non-function positions and
  unknown URIs yield `[]`. A server unit test opens two files and asserts the prepared
  item (declaration and call-reference positions), the incoming caller with two grouped
  ranges (the top-level handler call excluded), outgoing callees with grouped ranges, an
  empty outgoing list, an imported callee's incoming call and the empty builtin,
  unresolved and unknown-URI results (369 tests).
- **M8: LSP `textDocument/inlayHint` for call parameter names.** `heddle-lsp` advertises
  `inlayHintProvider: true` and answers `textDocument/inlayHint` by parsing the open
  document and, for each `CallExpr` whose callee resolves through the file module to a
  workspace function, returning one hint labelled `name:` (`kind: 2`,
  `paddingRight: true`) at the zero-based UTF-16 start of each argument expression that
  maps to a declared parameter. Calls with no arguments, unresolved or builtin callees,
  extra arguments beyond the parameters and unknown URIs yield no hint for those
  positions. A server unit test opens a document with two-parameter and one-parameter
  functions and asserts the exact hint positions and labels across nested and top-level
  calls, no hint for the extra argument, unresolved/builtin/zero-argument calls and an
  unknown URI (368 tests).
- **M8: LSP `textDocument/semanticTokens/full/delta`.** `heddle-lsp` advertises
  `semanticTokensProvider.full: { delta: true }` and caches each open document's full
  token array with a deterministic content-derived `resultId`; `textDocument/semanticTokens/full`
  now returns `{ resultId, data }`. `textDocument/semanticTokens/full/delta` returns a
  single whole-token splice edit (`{ resultId, edits }`, empty when unchanged) against a
  matching `previousResultId`, and falls back to the full `{ resultId, data }` when the id
  is missing or stale; the per-document token cache clears on `didOpen` and `didClose`.
  A server unit test requests full, edits the buffer, applies the returned delta and
  checks it equals the new full data, checks a stale id returns full data and an unchanged
  delta returns no edits (367 tests).
- **M8: LSP `textDocument/documentLink` for module imports.** `heddle-lsp` advertises
  `documentLinkProvider: { resolveProvider: false }` and answers
  `textDocument/documentLink` by parsing the open document and, for each `use` module
  path that resolves through the workspace analysis to a module, returning a link with
  the path token's zero-based UTF-16 range and the resolved module file's URI; unresolved
  modules are omitted and an unknown URI returns `[]`. A server unit test opens a temp
  workspace importing a top-level and a nested module plus an unresolved one and asserts
  both links' exact ranges and targets and the unknown-URI empty result (366 tests).
- **M8: LSP `workspace/didChangeWatchedFiles`.** The server handles the
  `workspace/didChangeWatchedFiles` notification (no response) by dropping the cached
  workspace `Analysis` and republishing diagnostics through the existing plan for every
  open document, so a workspace file rewritten on disk updates an open importing buffer
  while open-buffer overlays still win. A server unit test opens a clean `a.hd` importing
  `f` from `b.hd`, removes `f` from `b.hd` on disk, sends the notification and asserts a
  published diagnostic reports the missing import and that the analysis was rebuilt once
  after the watched change (365 tests).
- **M8: LSP comment-run folding in `textDocument/foldingRange`.** `textDocument/foldingRange`
  now adds a `FoldingRange` with `kind: "comment"` for each maximal run of at least two
  consecutive `LineComment` tokens that are the first non-whitespace token on adjacent
  lines (no blank line between them); single comments, blank-line-separated comments and
  comments trailing code produce no comment range, and the existing brace-block ranges and
  `startLine` sort are unchanged. Server unit tests cover a three-line run, a single
  comment, blank-line-separated comments and an inline-trailing comment alongside the
  existing brace folding test (364 tests).
- **M8: LSP `textDocument/moniker`.** `heddle-lsp` advertises `monikerProvider: true` and
  answers `textDocument/moniker` by resolving the identifier at the zero-based UTF-16
  position through its file module to a struct, function or sprite declaration, returning
  `[{"scheme": "heddle", "identifier": "heddle/<declaring module path>/<kind>/<name>",
  "unique": "document"}]` (kind is `struct`, `function` or `sprite`), or `[]` for unknown
  URIs, non-identifier positions, keywords, unresolved names and other definitions. Server
  unit tests cover a same-file declaration, an imported reference, a keyword, an
  unresolved name and an unknown URI (363 tests).
- **M8: LSP `textDocument/semanticTokens/range`.** `heddle-lsp` advertises
  `semanticTokensProvider` with `range: true` and answers
  `textDocument/semanticTokens/range` by reusing the full-request lexer and classifier
  while keeping only tokens whose byte span lies inside the requested zero-based UTF-16
  range, returning the same five-integer delta encoding; an unknown URI, an empty range
  or a request without `range` yields `{"data": []}`. Server unit tests cover a range
  with a comment and keyword inside and outside tokens excluded, an empty range, a
  missing range and an unknown URI (362 tests).
- **M8: LSP `textDocument/linkedEditingRange`.** `heddle-lsp` advertises
  `linkedEditingRangeProvider: true` and answers `textDocument/linkedEditingRange` by
  resolving the identifier at the zero-based UTF-16 position through its file module to a
  struct, function or sprite declaration, then returning `{"ranges": [...],
  "wordPattern": "[A-Za-z_][A-Za-z0-9_]*"}` for every identifier token in the open
  document whose module lookup resolves to the same declaration (declaration included);
  unknown URIs, non-identifier positions, keywords, unresolved names and other definitions
  return `null`. Server unit tests cover declaration and reference positions, a keyword,
  an unresolved name and an unknown URI (361 tests).
- **M8: LSP `textDocument/selectionRange`.** `heddle-lsp` advertises
  `selectionRangeProvider: true` and answers `textDocument/selectionRange` for the
  request's `positions` array by lexing the open document and matching brace tokens into
  spans: each zero-based UTF-16 position gets a `SelectionRange` chain whose innermost
  range is the identifier token covering it, otherwise the smallest enclosing brace block,
  otherwise the whole-document range, with each `parent` the next strictly enclosing brace
  block up to the whole-document range; an unknown URI returns `[]`. Server unit tests
  cover an identifier in a nested block, a brace position, a top-level position and an
  unknown URI (360 tests).
- **M8: LSP `textDocument/semanticTokens/full`.** `heddle-lsp` advertises
  `semanticTokensProvider` with the legend `comment`, `keyword`, `string`, `number`,
  `function`, `type`, `class`, `variable` and empty modifiers, with `full: true`, and
  answers `textDocument/semanticTokens/full` by lexing the open document and encoding
  each classified token as five integers (delta line, delta start character in UTF-16,
  UTF-16 length, legend index, 0 modifiers): comments/block comments, keywords, strings,
  numbers, and identifiers resolved through the file module to function/struct/sprite
  (`function`/`type`/`class`) or `variable` otherwise; whitespace, EOF, errors and
  punctuation are skipped, and an unknown URI returns `{"data": []}`. Server unit tests
  cover a keyword, a comment, a function name, a type, a variable, a string, a number and
  an unknown URI, plus the advertised legend (359 tests).
- **M8: LSP `textDocument/prepareRename`.** `heddle-lsp` advertises `renameProvider:
  {prepareProvider: true}` and answers `textDocument/prepareRename` by resolving the
  identifier at the zero-based UTF-16 position through its file module's lookup: a struct,
  function or sprite declaration returns `{"range": <zero-based UTF-16 identifier range>,
  "placeholder": <name>}`, while unknown URIs, non-identifier positions, keywords,
  unresolved names and other definitions return `null`. Server unit tests cover a
  declaration, a resolved imported reference, a keyword, an unresolved name and an
  unknown URI (358 tests).
- **M8: LSP `textDocument/foldingRange`.** `heddle-lsp` advertises
  `foldingRangeProvider: true` and answers `textDocument/foldingRange` by lexing the open
  document with `heddle-syntax`, matching `LBrace`/`RBrace` tokens into a stack and emitting
  one `FoldingRange` (`startLine` at the opening brace's zero-based line, `endLine` at its
  closing brace's line) for every block spanning more than one line, sorted by
  `startLine`; one-line blocks and unclosed braces produce no range and an unknown URI
  returns `[]`. Server unit tests cover a sprite with nested `when`/`if` blocks, a
  one-line function, an unmatched brace and an unknown URI (357 tests).
- **M8: LSP `textDocument/documentHighlight`.** `heddle-lsp` advertises
  `documentHighlightProvider: true` and answers `textDocument/documentHighlight` by
  resolving the identifier at the zero-based UTF-16 position through its file module's
  lookup to a struct, function or sprite declaration, then returning one
  `DocumentHighlight` (`range` in zero-based UTF-16, `kind` 1 for text) for every
  identifier token in the open document whose module lookup resolves to the same
  declaration, including the declaration itself; non-identifier positions, unresolved
  names, builtins, other definitions and unknown URIs return `[]`. Server unit tests cover
  a same-file declaration and reference, an imported name across files, an unresolved
  name and an unknown URI (356 tests).
- **M8: LSP `textDocument/signatureHelp`.** `heddle-lsp` advertises
  `signatureHelpProvider: {}` and answers `textDocument/signatureHelp` by scanning the open
  document backwards from the zero-based UTF-16 position for the enclosing unmatched `(`
  (skipping nested parens, rejecting `fn` declaration heads and bracket index contexts),
  taking the identifier before it, resolving it through the file module's lookup to a
  `FnDef`, and returning one signature with the `fn_signature` label, one
  `ParameterInformation` per declared parameter (`name: type`) and `activeParameter` from
  the top-level commas before the cursor clamped to the parameter count; non-call
  positions, declarations, unresolved names, non-functions and unknown URIs return `null`.
  Server unit tests cover a nested same-file call, an imported call with a second active
  parameter, a non-call position, a declaration parameter list and an unknown URI (355
  tests).
- **M8: reuse unchanged file parses across edits.** `heddle-hir::analyze_parsed` takes
  `ParsedSource` roots (path, syntax root, parse errors) and runs resolution, types and
  effects over them, while `analyze` remains the parse-and-analyse wrapper; a new
  `heddle-driver::ParseCache` stores each file's `SyntaxNode` and errors keyed by path
  and text, parses only new or changed files, drops removed files and analyses all cached
  roots. The LSP server keeps one `ParseCache` across edits, so editing one file of a
  two-file workspace re-parses only that file while diagnostics, symbols, hover,
  completion, definition, references and rename read the rebuilt `Analysis`. A test-only
  parse counter proves the two-file edit parses three times total (two initial files plus
  the edited one) and the next `documentSymbol`/hover request sees the new text; hir and
  driver unit tests cover `analyze_parsed` and cache reuse (354 tests).
- **M8: LSP `textDocument/rename`.** `heddle-lsp` advertises `renameProvider: true` and
  answers `textDocument/rename` with a `WorkspaceEdit` (`changes` keyed by file URI)
  whose `TextEdit`s replace every module-resolved identifier token for the target
  struct, function or sprite declaration, including the declaration, with `newName`.
  `references` and `rename` now share a `reference_locations` helper; an identifier not
  matching `[A-Za-z_][A-Za-z0-9_]*`, a keyword, an unresolved name or an unknown URI
  returns `null`. The unknown-method test now uses `textDocument/codeAction`. Server
  unit tests cover a local rename, an imported rename across files, an invalid
  identifier, a keyword and an unresolved name (351 tests).
- **M8: LSP `textDocument/references`.** `heddle-lsp` advertises
  `referencesProvider: true` and answers `textDocument/references` by resolving the
  identifier at a zero-based UTF-16 position through its file module's lookup, then
  lexing every workspace file with `heddle-syntax` and keeping `Ident` tokens whose
  module lookup resolves to the same struct, function or sprite declaration as
  `Location`s (open-buffer URI when the file is open, zero-based UTF-16 token range).
  The declaration itself is included only when `context.includeDeclaration` is true;
  unresolved names, builtins, whitespace and unknown URIs return `[]`. Server unit tests
  cover local and imported references, `includeDeclaration` on/off, an unresolved name
  and an unknown URI (350 tests).
- **M8: LSP workspace analysis cache.** `heddle-lsp` stores the last workspace inputs
  (workspace root plus each analysed file's path and text) and their `Analysis` on the
  server, reusing it when the inputs are identical and the root matches; `didOpen`,
  `didChange`, `didClose` and `initialize` clear it. Diagnostics, document/workspace
  symbols, hover, completion, formatting and definition all go through the cached path,
  with diagnostics deriving per-file lists through `diagnostics_from_analysis` (without a
  root the analysis now covers the open documents). A test-only `analysis_builds` field
  in a server unit test proves two read requests without edits reuse one build, an edit
  rebuilds it, and the next request reflects the new text (349 tests).
- **M8: LSP `textDocument/hover` on references.** Hover now resolves the
  `[A-Za-z0-9_]` identifier at the position through the file's module (`Module::lookup`,
  local declarations and resolved imports) instead of matching declaration name spans, so
  a function call or imported name shows the same markdown signature as the declaration;
  `range` covers the hovered identifier token and unresolved names/builtins stay `null`.
  Signature rendering is shared through `struct_signature`/`fn_signature`/
  `sprite_signature`/`definition_signature` helpers. Server unit tests cover an imported
  function reference, a local reference and an unresolved keyword (348 tests).
- **M8: LSP `textDocument/definition`.** `heddle-lsp` advertises `definitionProvider:
  true` and answers `textDocument/definition` by taking the `[A-Za-z0-9_]` identifier at
  the zero-based UTF-16 position, resolving it with the file module's `lookup` (local
  declarations and resolved imports), and returning a `Location` with the declaring
  file's URI (open-buffer URI when the file is open) and the zero-based UTF-16 name range
  for struct, function and sprite definitions; no identifier, an unresolved name or an
  unknown URI returns `null`. The unknown-method test now uses `textDocument/rename`.
  Server unit tests cover imported references, same-file references, a declaration, a
  sprite, an unresolved keyword, whitespace and an unknown URI (347 tests).
- **M8: LSP `textDocument/formatting`.** `heddle-lsp` advertises
  `documentFormattingProvider: true` and answers `textDocument/formatting` for an open
  document with one whole-document `TextEdit` (`start` 0:0 to the document's zero-based
  UTF-16 end, `newText` from `heddle_driver::formatted`), or `[]` when the formatted text
  equals the buffer or the URI is unknown. Server unit tests cover a dirty document, an
  already formatted document and an unknown URI (346 tests).
- **M8: LSP `textDocument/completion`.** `heddle-lsp` advertises `completionProvider: {}`
  and answers `textDocument/completion` by reading the `[A-Za-z0-9_]` identifier prefix
  ending at the zero-based UTF-16 position and returning workspace structs, functions and
  sprites whose names start with it case-insensitively (an empty prefix returns all) as
  `CompletionItem`s with `label`, completion `kind` (struct 22, function 3, sprite 7) and
  the hover `detail` signature; unknown URIs and out-of-range positions return `[]`. The
  previously unknown-method test now uses `textDocument/definition`. Server unit tests
  cover struct, function and sprite prefixes, empty and non-matching prefixes, a position
  after non-identifier text and an unknown URI (345 tests).
- **M8: LSP `textDocument/hover`.** `heddle-lsp` advertises `hoverProvider: true` and
  answers `textDocument/hover` for an open document by converting the zero-based UTF-16
  position to a byte offset and matching it against a top-level declaration's name span
  from the same workspace analysis (`module_symbols` now also renders each signature):
  structs show their fields and types, functions their parameters and return type (unit
  return omitted), sprites/stages their keyword, as a markdown fenced `heddle` block with
  the name range in `range`; off-symbol positions and unknown URIs return `null`. Server
  unit tests cover hover on a struct, function and sprite, an off-symbol position and an
  unknown URI (344 tests).
- **M8: LSP `workspace/symbol`.** `heddle-lsp` advertises `workspaceSymbolProvider: true`
  and answers `workspace/symbol` with the workspace's top-level structs, functions and
  sprites whose names contain the request's `query` as a case-insensitive substring (an
  empty or missing query returns all), each as `SymbolInformation` carrying `name`, `kind`
  (struct 23, function 12, sprite/stage 5) and a `location` with the declaring file URI
  and the zero-based UTF-16 name range. The workspace analysis overlays unsaved buffers as
  diagnostics do and falls back to the open documents without a root; symbol extraction is
  shared with `documentSymbol`. Server unit tests cover a two-file workspace with a
  filtered query, an empty query and an open-documents-only workspace (343 tests).
- **M8: LSP `textDocument/documentSymbol`.** `heddle-lsp` advertises
  `documentSymbolProvider: true` and answers `textDocument/documentSymbol` for an open
  document from the workspace analysis (`heddle-driver::analyze_files` over the workspace
  root with unsaved-buffer overrides, or the single document without a root): top-level
  structs, functions and sprites declared in that file, as `DocumentSymbol` with name,
  kind (struct 23, function 12, sprite/stage 5) and the declaration's name span converted
  to zero-based UTF-16 `range`/`selectionRange`, sorted by source position. An unknown URI
  or a document with no symbols returns `[]`. Server unit tests cover a document with a
  struct, a function and a sprite, an unknown URI, a symbolless document, and a workspace
  root with an unsaved overlay; the stdio process test stays green (341 tests).
- **M8: diagnostics latency measured under the 100 ms gate.** Added
  `crates/heddle-driver/examples/diagnostics_latency.rs` (10 modules, 100 functions each,
  5,020 lines, unsaved-buffer overlay, median of 3 runs on a release build) and profiled
  the first run: 186-240 ms total, with 135-152 ms in `infer_effects` because it called
  `find_fn` (a whole-file descendant scan) for every function declaration. `infer_effects`
  now indexes `FnDef` bodies once per file in a `BTreeMap`, bringing the release median to
  ~56 ms (samples 45-66 ms across runs on Windows 11), under the 100 ms M8 gate; full
  workspace tests remain green (338 tests).
- **M8: LSP publishes workspace-wide diagnostic changes and clears on `didClose`.**
  `heddle-driver::check_workspace_files_with` groups diagnostics with each file's text, and
  `heddle-lsp` remembers the last list per URI, publishing only URIs whose diagnostics
  changed (including empty lists to clear a fixed cross-file error in another file) plus
  the edited document; `didClose` drops the document and publishes an empty list.
  Unit tests cover editing one file clearing another file's arity diagnostic and
  `didClose` clearing a published error.
- **M8: workspace analysis from `heddle-driver` in LSP diagnostics.** `heddle-driver`
  now owns the multi-file check: `analyze_files`, `diagnostics_from_analysis`,
  `check_workspace` and `check_workspace_with` (path-keyed unsaved-buffer overrides), and
  `heddle-cli check` uses the same driver path for diagnostics. `heddle-lsp` captures the
  workspace root from `initialize`'s `rootUri`/`workspaceFolders`/`rootPath`, overlays open
  documents and publishes diagnostics for the opened file from whole-project analysis, so
  duplicate modules, unresolved imports and type errors are reported; without a root it
  falls back to `check_text`. Driver tests cover a cross-file arity error, duplicate
  modules and overrides; an LSP unit test proves a duplicate-module error is published.
- **M8: minimal `heddle-lsp` stdio diagnostics server.** `heddle-driver` exposes
  `check_text(path, text)` over its parse diagnostics so unsaved buffers never touch disk.
  `heddle-lsp` has a Content-Length framed transport (case-insensitive headers, split and
  batched messages, errors on a missing `Content-Length`), a serve loop handling
  `initialize`/`initialized`/`shutdown`/`exit` plus `didOpen`/`didChange` publishing
  `publishDiagnostics` with zero-based UTF-16 positions, and a `heddle-lsp` binary. Framing
  and server unit tests cover partial/multiple messages, lifecycle exit codes, diagnostics,
  unknown methods and UTF-16 positions; `crates/heddle-lsp/tests/stdio.rs` drives the real
  binary over pipes, and the e2e CI job runs it. No completions, hover, symbols or salsa yet.
- **CI: every round-trip fixture enforces structural equality.** The decompile step now runs
  `heddle diff` before the VM diff for the remaining fixture steps (`nested_packed`,
  `packed_contains`, `struct_vars`, `size`, `mouse`, `sound`, `menus`, `wait`, `for_packed`,
  `for_packed_reuse`, `if_expr`, `comparisons`), joining the examples, aggregate and fixtures
  that already had it. All 17 fixtures report no structural differences, so the M7 corpus
  gate is enforced by CI, not just checked locally (319 tests).
- **Decompiler: `struct_functions` rebuilds structurally identical.** Local struct leaves that
  share a flattened parameter base (`a.x$17`, `a.y$18`) now group into one reconstructed
  struct variable instead of being skipped because the argument names share the base, and a
  complete first assignment run to every leaf fuses into one local
  `let name: T = .{ ... }` when the script is the sole reader and no earlier block reads the
  leaves, hiding the sprite declaration without changing the struct type definitions.
  `decompiled_suffixed_struct_locals_rebuild_identically` covers the fixture and structural
  equality, the existing local struct decompile tests expect the rebuilt `let`, and
  `tests/fixtures/roundtrip/struct_functions.hd` rebuilds with no structural differences in
  CI while its VM diff still matches; all roundtrip fixtures are now structurally identical.
  The struct_vars step's stale `var local: Local` grep was updated to
  `let local: Local = .{ x: 6, y: 7 }` in `a58563f` after `d530e4b`'s e2e job failed it
  (319 tests).
- **Decompiler: `for_list` rebuilds structurally identical.** A scalar list's `clear_list`
  plus `add_to` initialisation run fuses into `let xs: list<f64> = [ ... ]` when only the
  current script references the list and nothing earlier in it reads the list, hiding the
  sprite declaration and restoring codegen's local allocation order; a list used by two
  scripts stays a sprite declaration. List loops also reuse a shadowed base name like range
  loops, so the second `for x in xs` keeps `x$8`. `decompiled_list_loop_reconstructs_for_head`
  asserts the literal, both loop heads and structural equality, and
  `tests/fixtures/roundtrip/for_list.hd` rebuilds with no structural differences in CI while
  its VM diff still matches (318 tests).
- **Decompiler: nested range loops keep their shadowed name.** When a range loop's Scratch
  variable carries a codegen `$N` suffix and the base name belongs to another hidden loop
  variable, decompile now maps the variable back to the base name, so a nested `for i`
  renders as `for i` again and the rebuilt project allocates the same `i$2`; a visible
  variable with the base name keeps its sanitised name. `decompiled_range_loop_reconstructs_for_head`
  asserts no `i_2` and structural equality, and `tests/fixtures/roundtrip/for_range.hd`
  rebuilds with no structural differences in CI while its VM diff still matches (317 tests).
- **Decompiler: `struct_fn` rebuilds structurally identical.** A scalar call temporary is
  now inlined even when a struct-returning call shares the expression: the scalar copy is
  hidden and its call expression substituted while the struct call stays on the normal
  fusion path, preserving evaluation order and removing the extra `let call_N` variable and
  stores. An explicit `return` in tail position keeps its `return` keyword when codegen
  emitted a `control_stop`, rather than collapsing to a bare tail expression and losing the
  stop. `decompiled_struct_functions_round_trip` asserts no `let call_` and structural
  equality by `heddle diff`'s comparison, and `tests/fixtures/roundtrip/struct_fn.hd`
  rebuilds with no structural differences in CI while its VM diff still matches (317 tests).
- **Decompiler: `operator_mod` reconstructs as `intrinsic::modulo`.** The mod operator now
  renders as `intrinsic::modulo(a, b)` instead of `(a % b)`, so rebuilding keeps
  `operator_mod` rather than constant-folding `7 % 4` away; a decompile unit test covers the
  call and `tests/fixtures/roundtrip/math.hd` now reports no structural differences in CI
  (`heddle diff`) while its VM diff still matches (317 tests).
- **Decompiler: default scalar variables omit their initialiser.** A scalar Scratch variable
  whose stored value is the integer zero (a default or hoisted-local variable) is declared
  without `= 0`, `= ""` or `= false`, so rebuilding keeps the default integer zero instead of
  folding `0.0`/`""`; a decompile unit test covers `f64`/`str`/`bool` defaults and the
  affected decompile/codegen assertions expect the bare declaration. CI now runs
  `heddle diff` for every example round trip and the aggregate before the VM diff; all eight
  examples and the aggregate report no structural differences (316 tests).
- **Decompiler: all-default struct variables omit their initialiser.** A reconstructed struct
  variable whose leaves are all the stored integer zero is declared as `var step: Step`
  without `= .{ x: 0, y: 0 }`, so rebuilding keeps the default integer zero that the original
  project stored instead of folding a float `0.0`; `bounce` now rebuilds with no structural
  differences and its VM diff is unchanged. Decompile and codegen tests cover the shape, the
  CI grep for `struct_vars.hd` updated to `var local: Local` (315 tests).
- **Decompiler: negated raw comparisons fold to the negated operator.** `operator_not` now
  maps a raw `operator_not_equal` operand to `==`, `operator_le` to `>` and `operator_ge` to
  `<`, in the same `(left op right)` form; the decompile unit test extends to all six raw and
  negated raw cases and still checks the source parses (313 tests).
- **Decompiler: raw Scratch comparison reporters reconstruct as operators.** `block_expression`
  maps `operator_not_equal` -> `!=`, `operator_le` -> `<=` and `operator_ge` -> `>=` in the
  same `(left op right)` form as equals/lt/gt, and `block_is_boolean` counts them as boolean
  reporters; Heddle's composed `operator_not` path is unchanged. A decompile unit test builds
  all three and asserts the decompiled source parses (313 tests).
- **Decompiler: composed comparisons reconstruct as operators.** `operator_not` now inspects
  its operand reporter and maps codegen's exact composition back to the missing Scratch
  operators: `not(equals(a, b))` -> `a != b`, `not(gt(a, b))` -> `a <= b`, and
  `not(lt(a, b))` -> `a >= b`; an `operator_not` around any other reporter keeps the
  existing `!(...)` form. A codegen test covers the three comparisons plus a negated bool
  read, and `tests/fixtures/roundtrip/comparisons.hd` round-trips through a VM diff with CI
  greps (312 tests).
- **Decompiler: scalar call temporaries inline into the expression that reads them.**
  `body_until` collects a contiguous run of `procedures_call` + `call$N` copy blocks and,
  when every temporary in the run is read exactly once inside the later calls' argument
  expressions or the following consumer expression (and nowhere else, with no statement
  substacks), hides the `let` lines and renders each call at its read in run order; the
  existing `let call_N: T = f(...)` fallback stays for multi-use, substack-only or
  reordered temporaries. Codegen tests cover two calls in one expression, a call statement
  and multi-use fallback, and `tests/fixtures/roundtrip/if_expr.hd` adds a two-call
  expression with CI greps and a VM diff; the `function` example now rebuilds structurally
  identical. 311 tests.
- **Decompiler: a tail expression cannot continue the statement before it.** `body_until`
  now tracks where a block body starts and emits function tails (scalar return values and
  struct return literals) through `tail_line`, which calls `terminate_before_tail` when the
  body emitted a statement; the same helper replaces `terminate_branch_statements` for
  value-if branch blocks. It inserts `;` when the tail's first token is a postfix or binary
  operator continuation (`(`, `[`, `..`, `&&`, `||`, comparisons, `+ - * / %`, `as`) and the
  previous line ends in an expression (identifier, number, string, `)`, `]`, `}`), skips a
  lone block-closing `}` before a postfix, and leaves output unchanged when nothing could
  continue. A codegen test covers a parenthesised function tail after an assignment, and
  `tests/fixtures/roundtrip/if_expr.hd` adds `adjusted` through a VM diff in CI (309 tests).
- **Decompiler: packed struct appends in any column order reconstruct.** `add_order` now
  accepts a complete append run whose columns arrive in a different order from the first
  run (each record still needs every column exactly once, so partial or duplicated runs
  stay flat), and `fused_add` maps each block's `fields.LIST` to its column and renders the
  values in declaration order for both plain literals and the packed value-if consumer.
  Codegen tests cover the reordered and partial-run cases, and
  `tests/fixtures/roundtrip/nested_packed.hd` adds a reordered-field record through a VM
  diff in CI (308 tests).
- **Decompiler: value-position `if` branches with statements reconstruct as blocks.**
  Codegen's `emit_if_value_block` emits ordinary statements into a branch chain before the
  shared temporary stores. `match_value_if_branch` now walks the whole chain, takes the
  trailing run of stores into the shared temporaries as the branch tail (a branch with no
  tail keeps the whole construct in statement form), and marks every block in the branch as
  part of the construct. Rendering emits an indented multi-line block
  (`if c { stmt; tail } else { tail }`) for scalar, struct-variable-assignment, packed
  `add_to` and struct-call consumers; statements render through the existing statement
  path so nested value-ifs and loops reconstruct inside them, and a `;` is inserted when a
  parenthesised tail would otherwise continue the last statement as a call. Codegen tests
  cover the reconstructed and no-tail shapes, and `tests/fixtures/roundtrip/if_expr.hd`
  adds statement branches (scalar, `else if`, struct) through a VM diff in CI (306 tests).
- **Decompiler: struct-valued `if` assigned to a struct variable reconstructs inline.**
  After a matched struct-valued value-if, `assign_struct_expr` emits one copy temporary per
  leaf (`__heddle_tmp_M = leaf_temp`) and one destination leaf store per field
  (`var.field = __heddle_tmp_M`). Decompile now matches that exact copy-then-store sequence,
  maps every leaf temporary through the copy to its destination struct variable's leaf path,
  renders one `var = if c { .{ ... } } else { .{ ... } }` assignment, and hides both the
  branch temporaries and the copy temporaries; `tests/fixtures/roundtrip/if_expr.hd` and the
  codegen round-trip test now include a struct-variable assignment and still VM-diff in CI
  (305 tests).
- **Decompiler: value-position `if` expressions reconstruct inline.** A matched
  `control_if_else` chain whose branches store one shared `__heddle_tmp_N` and whose next
  statement reads it once becomes an inline `if c { a } else { b }` expression (`else if`
  chains included, a missing `else` renders its type default), with the temporary hidden;
  struct-valued ifs whose leaf temporaries are consumed directly by a packed `add_to` or a
  struct procedure call rebuild as one struct-valued inline `if` with per-branch `.{ ... }`
  literals, while extra branch statements or struct-variable assignment copies stay flat.
  Two codegen tests pin both reconstructed and flat shapes, and
  `tests/fixtures/roundtrip/if_expr.hd` round-trips through a VM diff in CI (305 tests).
- **Decompiler: dead struct definitions for hidden loop variables are dropped.** Struct
  definitions are now collected after scripts render, skipping struct variables whose
  declaration the emitter hid (fused packed loop variables) and the nested helper types
  only they referenced, so the dead `struct P`/`T`/`TPt` definitions with un-inferred
  field types are gone. Codegen tests assert their absence and CI greps both packed loop
  fixtures (303 tests).
- **Decompiler: packed struct list loops reconstruct with reused variable names.**
  `detect_struct_vars` now splits codegen's `$N`-suffixed duplicate leaves into one struct
  variable per occurrence in suffix order when every field path appears the same number of
  times (leaving mismatched sets flat), and a fused packed loop takes its display name
  from the leaves' original base and maps each leaf back to that dotted name. Two
  `for p in pts` loops now both decompile back to `for p in pts` instead of staying flat as
  `p_x`/`p_x_5` temporaries. A codegen test pins it, and
  `tests/fixtures/roundtrip/for_packed_reuse.hd` round-trips through a VM diff in CI
  (303 tests).
- **Decompiler: packed struct list loops reconstruct as `for` heads.** `for p in pts` over
  `list<Struct>` lowers to a temporary index set to 0, `repeat length(first column)`, one
  row copy per column (`leaf = column[temp + 1]`) in field order, and `temp += 1`;
  decompile now traces those copies through the reconstructed packed group to one loop
  struct variable's leaves (flat and nested paths), emits `for p in pts { ... }` and hides
  the temporary and loop variable declaration when none of the leaves is used outside the
  construct. A codegen test pins flat and nested loops, and
  `tests/fixtures/roundtrip/for_packed.hd` round-trips through a VM diff in CI (302 tests).
- **Decompiler: list loops reconstruct as `for` heads.** `for x in xs` lowers to a
  temporary index set to 0, `repeat length(xs)` starting with `x = xs[temp]` and ending in
  `temp += 1`; decompile now recognizes that exact scalar-list shape (not a packed struct
  column, and neither the loop variable nor the temporary used outside the construct),
  emits `for x in xs { ... }` and hides both declarations. A codegen test pins it, and
  `tests/fixtures/roundtrip/for_list.hd` round-trips through a VM diff in CI (301 tests).
- **Decompiler: range loops reconstruct as `for` heads.** `for i in a..b` lowers to
  `set i to a`, `repeat (b - i)` ending in `change i by 1`; decompile now recognizes that
  exact shape (only when the loop variable appears nowhere outside the construct and
  neither bound names it) and emits `for i in a..b { ... }` with the step hidden and the
  loop-variable declaration dropped. Nested and shadowed loops keep distinct names; a
  codegen test pins both, and `tests/fixtures/roundtrip/for_range.hd` round-trips through a
  VM diff in CI (300 tests).
- **Codegen: `for` range loop variables are loop-local.** The range path of `emit_for` now
  allocates a fresh variable and binds it in a pushed loop scope around the body and the
  step, instead of reusing an outer variable of the same name and mutating the enclosing
  scope; the old `loop_variable` helper is gone. A codegen test covers a shadowed outer `i`,
  `tests/fixtures/pass/kit.hd` VM-verifies the outer value survives and the sum is right,
  and CI now expects 25 passing fixture tests (298 tests).
- **Codegen: module functions are keyed by HIR id.** `fns`, `fn_defs` and the inliner now
  key by `FnId`, calls resolve through the calling file's module scope, and
  `imported_functions` visits each function once by id instead of skipping same-named ones.
  Two modules that each declare `helper` get distinct module-qualified proccodes and return
  slots (only when names collide, so existing output is unchanged), and
  `tests/fixtures/modules` VM-verifies `total=121` in CI (297 tests).
- **Codegen: `for` over a list.** `for x in xs` now lowers with a zero-based temporary
  index, a list-length repeat count and fresh `item of list` reads each iteration; a packed
  struct list binds the loop variable as a loop-local struct and copies every leaf column
  each row. Each list read creates its own `index + 1` reporter (sharing one reporter block
  across two inputs left the VM with a stale column), and a non-list iterable reports a
  span. Codegen tests cover scalar, packed and rejected iterables, and `use_std.hd` now
  VM-checks both loops in CI (296 tests).
- **Codegen: `if` expressions in value position.** A value-position `if` now lowers to
  `control_if_else` blocks whose branches store into a shared temporary, and the expression
  reads that temporary through `pending` so it chains before its consumer. An `else if` chain
  reuses the same temporary, a missing `else` writes the type's default, and a struct-valued
  `if` allocates one temporary per leaf. That makes `std/math.hd`'s `abs`/`min`/`max`/`sign`
  and `std/vec2.hd`'s `normalized` build; `tests/fixtures/std/use_std.hd` now verifies
  `abs`/`min`/`max` and `normalized` in the real VM in CI, and codegen tests cover scalar,
  else-if and struct-valued cases. 293 tests.
- **Decompiler: math intrinsics reconstruct as calls.** `operator_mathop` maps its field
  back to the Heddle name (`ceiling` -> `ceil`, `abs`/`floor`/`sqrt`/trig/`ln`/`log`) and
  `operator_round` maps to `round(...)`; unknown math operators (`e ^`, `10 ^`) still warn.
  A decompiler test pins both forms, and `tests/fixtures/roundtrip/math.hd` builds,
  decompiles, rebuilds and VM-diffs in CI. 289 tests.
- **Builtins: `intrinsic::` math calls and imported module functions.** `intrinsic::<name>`
  now lowers the Scratch math intrinsics (`operator_mathop`, with `ceil` -> `ceiling`,
  `round` -> `operator_round`, `intrinsic::modulo` -> `operator_mod`) and rejects unknown
  names (`atan2`, `nope`) with a span in both `check` and codegen; `std/math.hd`'s `atan2`
  is now Heddle over `intrinsic::atan`. Codegen registers imported module functions (and
  their transitive callees) per sprite, so `tests/fixtures/std/use_std.hd` builds against
  `std/math.hd` + `std/vec2.hd` and runs in the real VM (`result=12`, `angle=90`,
  `product=11`), a CI step. Fixed two codegen bugs the slice uncovered: `else if` branches
  were dropped, and an assignment to a local shadowing a sprite variable wrote the sprite
  variable. 288 tests.
- **Builtins: `wait_until(condition)` lowers to `control_wait_until`.** The statement is in
  `BUILTINS`, emits the condition in `CONDITION` (with a span diagnostic when missing),
  yields and mutates in HIR, and decompiles back to `wait_until(...)`; a boolean variable
  read only in a `wait_until` condition is now decompiled as `bool`. Codegen, decompiler
  and HIR effects tests pin it, and `tests/fixtures/roundtrip/wait.hd` round-trips and
  proves in the real VM that Cat waits until Driver sets `ready` on the next frame. 282
  tests.
- **Builtins: `check` rejects names with no codegen lowering.** Removed `self`, `pos`,
  `costume`, `keys` and `axis` from `heddle_hir::BUILTINS` (none has a Scratch block:
  `x`/`y` and `costume_number`/`costume_name` already cover the real mappings, `costume` is
  a declaration keyword, and `self`/`keys`/`axis` have no reporter), added the lowered math
  intrinsics to `BUILTINS`, and made `call_ty` report `cannot find \`name\` in this scope`
  for unknown bare calls instead of returning `_`. HIR tests pin the rejection and that
  `sqrt`/`floor`/`abs` still pass. 280 tests.
- **CI: the VM harness runs on Node 24.** The e2e job's `actions/setup-node` version moved
  from the end-of-life Node 20 to Node 24; the local harness already runs on Node 26, so the
  probe, diff and map checks are unchanged. 278 tests.
- **CI: blocking sound decompile round trip.** `tests/fixtures/roundtrip/sound.hd` now calls
  both `play_sound("pop")` and `play_sound_and_wait("pop")`; CI greps for both and for the
  costume name, rebuilds and VM-diffs the fixture. 278 tests.
- **Sound: `play_sound_and_wait()` is distinct from `play_sound()`.** The new builtin
  lowers to blocking `sound_playuntildone` (with the same `sound_sounds_menu` shadow) and is
  `yield + mutate` in HIR, so the decompiler no longer rewrites a waiting sound as a
  non-blocking one. Codegen and decompiler tests pin both block shapes, the HIR effects test
  pins the yield, and a local build -> decompile -> rebuild VM diff of the blocking form
  matched. 278 tests.
- **CI: menu-input decompile round trip.** `tests/fixtures/roundtrip/menus.hd` uses
  `key_pressed("space")` and `touching("edge")`; the decompile round-trip CI step builds,
  decompiles, greps for `key_pressed("space")` and `touching("_edge_")`, rebuilds and
  VM-diffs it. A decompiler unit test pins both menu renders so the `[1, menu]` resolution
  cannot regress for sensors. 276 tests.
- **CI: `play_sound()` decompile round trip.** `tests/fixtures/roundtrip/sound.hd` calls
  `play_sound("pop")` and `switch_costume("costume1")`; the decompile round-trip CI step
  builds it, decompiles it, greps for both calls, rebuilds it and VM-diffs against the
  original. This also guards the `[1, menu]` input resolution fixed in the previous slice.
  275 tests.
- **Codegen: `play_sound()` lowers to `sound_play`.** The unlowered builtin now emits
  `sound_play` with a `sound_sounds_menu` shadow on `SOUND_MENU`, defaulting to `pop` when no
  argument is given. The decompiler now resolves `[1, menu]` inputs through their menu block
  (which also fixes `switch_costume`, `key_pressed` and `touching` reconstruction) and renders
  `sound_play` / `sound_playuntildone` as `play_sound("...")`. A codegen test pins the block
  and menu, a decompiler test pins the reverse mapping, and a local build -> decompile ->
  rebuild VM diff of a sound-and-costume sprite matched. 275 tests.
- **CI: `mouse()` decompile round trip.** `tests/fixtures/roundtrip/mouse.hd` uses `mouse()`
  in an assignment and a condition; the decompile round-trip CI step builds it, decompiles
  it, greps for `mouse()`, rebuilds it and runs `diff.js --steps 40 --normalise` against the
  original in the real VM. The HIR effects test now also pins `mouse()` as volatile. 273
  tests.
- **Codegen: `mouse()` lowers to `sensing_mousedown`.** The unlowered builtin is now a
  Boolean reporter with no inputs, marked volatile in HIR like `key_pressed` and `touching`;
  `heddle-sb3` decompiles `sensing_mousedown` back to `mouse()`. A codegen unit test pins
  the block and its condition link, a decompiler unit test checks the expression with no
  warnings, and `tests/fixtures/pass/kit.hd` proves `!mouse()` at start in the real VM
  (24 pass-fixture tests; CI count updated). 273 tests.
- **CI: Node 24 action majors.** `.github/workflows/ci.yml` and `release.yml` moved from
  the Node-20 actions to their current majors: `actions/checkout@v7`,
  `actions/setup-node@v7`, `actions/upload-artifact@v7` and
  `softprops/action-gh-release@v3` (each verified `using: node24` upstream);
  `Swatinem/rust-cache@v2` and `dtolnay/rust-toolchain` were already current. 271 tests.
- **CI: `size()` decompile round trip.** `tests/fixtures/roundtrip/size.hd` builds a sprite
  that uses `size()` in an assignment and condition; the decompile round-trip CI step builds
  it, decompiles it, greps for `size()`, rebuilds it and runs `diff.js --steps 40 --normalise`
  against the original in the real VM. 271 tests.
- **Decompiler: `looks_size` reconstructs as `size()`.** The reporter match in
  `heddle-sb3` now maps `looks_size` to `size()`, covered by a decompiler unit test that
  checks the expression with no warnings. 271 tests.
- **Codegen: `size()` lowers to the `looks_size` reporter.** `heddle-codegen` maps the
  `size` builtin to `looks_size` with a numeric shadow like `x`/`y`/`direction`, and
  `heddle-hir` includes it among the volatile builtins. A codegen unit test pins the block
  and its numeric-shadowed `OPERAND1`, and `tests/fixtures/pass/kit.hd` asserts `size()`
  starts at `100.0` in the real VM (23 pass-fixture tests; CI count updated). 270 tests.
- **Manifest: private lists are pruned too.** `heddle-pkg` parses `private_lists` in the
  same shape as `private_variables`, `heddle-opt` carries the marks in `PrivateLists` (both
  `PrivateLists` and `PrivateVariables` are aliases of `PrivateMarks`) and
  `prune_private_lists` removes a target list only when marked private, unreferenced by any
  block field or primitive literal (including `[13, name, id]` list-contents reporters
  across targets), and absent from every monitor's metadata. Unmarked or referenced lists
  survive, and a build without a manifest is unchanged. `PassStats::pruned_lists` feeds the
  CLI's total `pruned` count in `build` and `bench`; `unknown_manifest_marks` now checks
  both mark sets and rejects a typo as `manifest marks unknown list `Target.name``
  (deduplicating an unknown-target message shared with a variable mark). Covered by a
  `heddle-pkg` parse test, two `heddle-opt` pruning tests (private/unmarked/referenced and
  monitor), updated CLI option/mark tests, and the extended
  `tests/fixtures/manifest/private.hd` + `heddle.json` + `unknown.json` with CI checking
  decompiled declarations, empty-manifest retention, unknown-list failure and bench
  `pruned: 2`. ADR-0014. 269 tests.
- **Bench: `heddle bench` honours the project manifest.** `cmd_bench` now loads the
  manifest per root (root-directory discovery or `--manifest PATH`), validates marks against
  the compiled project, and passes the private marks to the optimised build's `Passes`, so
  benchmarking a manifest project measures the same build `heddle build` emits. Each bench
  row and its JSON now carry `pruned`, and the manifest CI step checks
  `tests/fixtures/manifest/private.hd` reports `pruned: 1`. 266 tests.
- **Manifest: unknown target/variable marks are rejected.** After codegen and before the
  passes, every `private_variables` mark is checked against the emitted target and variable
  names; a mark naming a missing target (`manifest marks unknown target `Ghost``) or a
  variable the target does not declare (`manifest marks unknown variable `Cat.typo``) makes
  `build`/`run`/`test` exit non-zero instead of silently leaving a typo'd variable public.
  A mark for an existing but referenced variable stays valid. Covered by a CLI unit test and
  the manifest CI step (builds `private.hd` with `tests/fixtures/manifest/unknown.json` and
  requires failure with both messages). 266 tests.
- **Optimizer: prune dead variables only when a manifest marks them private.**
  `heddle-pkg` now parses a project manifest (`heddle.json`,
  `{"private_variables":{"Target":["name", ...]}}`; `heddle build --manifest PATH` overrides
  discovery in the first source root). The manifest's marks become
  `heddle-opt::PrivateVariables` in `Passes`, and `prune_private_variables` removes a target
  variable only when it is marked private and no block in any target references its id and
  no monitor names it (referenced across targets, so a global read by a sprite survives).
  Unmarked unused variables always survive, and a missing manifest is an empty manifest
  (`--manifest` on a build with no manifest changes nothing), so the default stays
  conservative. `heddle build` prints the pruned count. Covered by four `heddle-pkg` manifest
  tests, three `heddle-opt` pruning tests (public survives / private removed, referenced
  private survives, monitored private survives), a CLI manifest-to-passes test, and
  `tests/fixtures/manifest/private.hd`: CI builds it with its manifest, decompiles and
  checks `unused_private` is gone while `used_private` and `unused_public` remain, then
  rebuilds with `empty.json` and checks all three remain. ADR-0014. 265 tests.
- **Decompiler: hide consumed `__heddle_tmp_` temporaries.** Declarations are now rendered
  after the target's scripts, so when a fused struct call assignment consumes its
  `__heddle_tmp_N` copies they are added to the hidden-temp set and never declared; a
  genuinely unreconstructed loop keeps its temporaries declared (the row-scan test still
  asserts two declared temporaries and `if __heddle_tmp_1`). The struct-function round-trip
  test and CI grep now reject any `__heddle_tmp_` text in `struct_fn.hd`/
  `struct_functions.hd` output; both still round-trip and VM-diff clean (40 normalised
  steps).
- **Decompiler: infer scalar procedure parameter and return types.** Every defined
  procedure's signature now reconstructs scalar parameter and return types as
  `f64` / `str` / `bool` instead of hardcoding non-bool scalars to `f64`: proccode `%b`
  remains authoritative for bool parameters, text evidence comes from text operators
  (`join`, `letter_at`, `length`), argument reporters used in those operators, return-slot
  assignments, stored text variables and string inputs at call sites, and string struct
  fields on parameters and returns follow the same evidence through parameter copies.
  `let` types on scalar returning calls use the inferred type too. Covered by
  `decompiled_scalar_function_types_round_trip` and an extended
  `tests/fixtures/roundtrip/struct_fn.hd` (`fn label(n) -> str`, `fn greet(name: str, ...)
  -> str`, `struct Tagged { tag: str ... }`, `fn tag_of(t) -> str`) still VM-diffed in CI;
  257 tests.
- **Decompiler: reconstruct struct procedure parameters and returns.** Procedures with
  struct parameters or struct returns now rebuild typed signatures from the prototype's
  flattened argument names and `{fn}$ret.<path>` return slots. Struct parameter copies
  (including codegen's `$N`-renamed duplicates) and return slots are hidden from
  declarations; parameter-copy prologue blocks are dropped; return-slot writes fuse into
  one nested `.{ ... }` literal; a struct-returning call and its `call$N` copies fuse
  into either one assignment (`f = make(...)`, including nested destinations like
  `f.pos = shift(...)`) or dotted field access on the call expression
  (`make(...).pos.y`). Struct types are canonicalised and reused by structural shape so
  the return type matches destination variables, scalar bool call arguments unquote,
  and bool inference follows copies through temporaries (depth 8). A local struct variable
  whose base collides with a flattened struct parameter stays flat (keeps codegen's
  renamed variables matching), and a struct return type prefers its destination variable's
  type so whole-struct assignments type-check. Covered by the codegen round-trip test
  `decompiled_struct_functions_round_trip` and
  `tests/fixtures/roundtrip/struct_fn.hd` plus `struct_functions.hd` (build -> decompile
  -> grep -> rebuild -> VM diff, 40 steps normalised).
- **Decompiler: reconstruct scalarised struct variables.** A sprite-level `var`, a
  `global` or a hoisted local `let` struct variable's leaf variables (`query.x`,
  `body.pos.x`, ...) now reconstruct as a `struct` definition plus a declaration with a
  nested `.{ ... }` initialiser, and every read/write becomes dotted field access; stage
  variables and lists are emitted as module-level `global` declarations so sprites can
  see them. Leaf types come from the same boolean/text inference as scalars, fields are
  ordered deterministically by path, and anything ambiguous — a scalar variable with the
  base name, colliding sanitised paths, a leaf/struct path conflict, or flattened struct
  parameter arguments (procedure `argumentnames`) — stays separate variables. Covered by
  four `heddle-sb3` decompiler unit tests (`reconstructs_scalarised_struct_variables`,
  `reconstructs_a_stage_struct_variable_as_global`, `ambiguous_struct_variables_stay_flat`,
  `a_struct_parameter_copy_stays_flat`), a codegen round-trip test
  (`decompiled_struct_variables_reconstruct_types`), and
  `tests/fixtures/roundtrip/struct_vars.hd`, which CI builds, decompiles, checks the moved
  fixture declarations/field access and absence of flattened names, rebuilds, and VM-diffs
  (40 steps, normalised).
- **Constant variable initialisers fold when baked.** `apply_variable_initialisers` and
  `apply_global_initialisers` now evaluate constant expressions (numbers, strings, bools,
  unary `-`/`!`, arithmetic, `%`, arithmetic comparisons, `==`/`!=` on numbers/bools,
  `&&`/`||`, string `+`, parentheses) into `project.json` for sprite vars, globals and
  struct fields; division/modulo by zero, `as` casts, string comparisons and anything that
  reads a variable are left non-constant and stay at zero until assignment. Covered by
  `constant_variable_initialisers_are_folded` and `tests/fixtures/pass/initialisers.hd`
  (2 new tests, 22 fixture tests total; CI report count updated to 22); the existing
  decompiler unassigned-bool round-trip now uses a non-constant comparison so it still
  exercises boolean-context inference.
- **Decompiler reconstructs a packed `contains` row scan.** A lowered scan (init
  `__heddle_tmp_N = false`, init index temp = 1, repeat over the first column's length,
  left-deep `and` of per-column equality comparisons at the index temp, set found temp,
  increment index temp) is now matched exactly against codegen's shape and emitted as one
  `contains(base, .{ ... })` call; its result reads render that expression and its two
  scan temporaries are hidden from the declarations. Any loop that does not match every
  piece stays the loop with its temporaries intact. Covered by a codegen round-trip test
  (`decompiled_packed_contains_reconstructs_the_row_scan`), a malformed-shape test
  (`a_row_scan_with_a_different_shape_stays_a_loop`), and
  `tests/fixtures/roundtrip/packed_contains.hd`, which CI builds, decompiles, checks the
  restored `contains` calls and absence of `__heddle_tmp_`, rebuilds, and VM-diffs (40
  steps, normalised).
- **Decompiler boolean variables without assignments.** A variable with no
  `data_setvariableto` now falls back to a stored `true`/`false` initialiser or a read in
  a boolean context (`if`/`while` condition, `!x`, `x && y`, `x || y`), so a declared-only
  bool variable decompiles as `bool`; a text assignment still wins and keeps a genuine
  `"true"`/`"false"` string variable `str`. Covered by a decompiler unit test and a
  round-trip test.
- **Nested leaf columns reconstruct nested struct declarations.** A packed
  `list<Struct>` whose struct has a struct field (`bodies.pos.x`, `bodies.pos.y`,
  `bodies.pos.ok`, `bodies.mass`) now decompiles into `struct BodiesPosRow` plus
  `struct BodiesRow { pos: BodiesPosRow ... }`, with nested `add_to` literals and
  `bodies[i].pos.x` paths; partial appends or a path that is both leaf and struct still
  leave the columns flat. `tests/fixtures/roundtrip/nested_packed.hd` proves decompile ->
  build -> VM diff in CI; decompiler unit tests cover the nested and partial cases.
- **Boolean variables are declared and assigned as `bool` in the decompiler.** A target
  variable that `variable_is_boolean` infers from its assignments (boolean reporters or
  literals, and no numeric `change`) now declares `var x: bool = false`/`true` instead of
  `str`/`f64`, keeps its stored `"true"`/`"false"` literal unquoted, and emits bool
  literal assignments unquoted, so a decompiled program using a bool variable in `if`,
  `while` or a boolean expression parses, type-checks and rebuilds. Covered by a
  decompiler unit test and a `decompiled_bool_variables_typecheck` round-trip test.
- **Literal `global` initialisers are baked.** Scalar and struct `global` values now land
  in the Stage's stored variables before any sprite runs, exactly as sprite-level `var`
  initialisers do; a global read before assignment returns the declared literal, including
  nested struct leaves. `tests/fixtures/pass/packed.hd` asserts a global struct and a
  scalar before assignment in the real VM (20 passing fixture tests); the CI report count
  is updated to 20.
- **Struct-typed `global` variables scalarise; an inferred struct variable can be
  assigned.** `global g: Vec2` now allocates `g.x`/`g.y` on the Stage and enters every
  sprite's scope as a struct binding, so field reads/writes and whole-struct assignment
  work from any sprite. `assign` no longer reports a mismatch when the target is
  `Ty::Unknown` (a `let` inferred from a struct literal has no named type), which codegen
  already inferred from the literal. `tests/fixtures/pass/packed.hd` covers a global
  struct and the inferred assignment in the real VM (19 passing fixture tests); the CI
  report count is updated to 19.
- **The decompiler reconstructs one-field packed groups and `bool` columns.** A single
  `base.field` list now becomes a struct and `list<Struct>` when its appends, clears and
  deletes are complete, and a column's type is inferred from the values written to it:
  `"true"`/`"false"` literals, boolean reporters and boolean variables make it `bool`
  (with bool literals decompiled unquoted), other text makes it `str`, and the rest
  `f64`. `tests/fixtures/pass/packed.hd` also runs the bool-field and one-field shapes in
  the real VM (18 passing fixture tests); the CI report count is updated to 18.
- **Packed struct lists handle whole rows: `delete_at`, row-equality `contains`, nested
  fields.** `list<Struct>` now packs every scalar leaf as `base.field.subfield` (a nested
  struct field no longer becomes a number column), so reads, writes and appends work
  through any depth. `delete_at(xs, i)` emits one `delete of list` per column at the same
  index, with a computed index evaluated once into a temporary. `contains(xs, v)` lowers
  to a counted row scan in temporary variables because a row matches only when every field
  equals the value (checking each column separately could match fields from different
  rows). The decompiler fuses complete packed delete runs back into `delete_at(base, i)`
  and requires complete, same-index delete runs before detecting a group; nested leaf
  columns stay flat rather than being guessed into a struct.
  `tests/fixtures/pass/packed.hd` runs all four shapes in the real VM (16 passing fixture
  tests); the CI report count is updated to 16.
- **Struct lowering is recursive: nested access, sprite vars, parameters and returns.**
  `Binding::Struct` is now a tree of bindings and every struct leaf is one Scratch variable
  (or argument/report slot) named by its dotted path. A sprite-level `var v: Vec2 = .{...}`
  allocates `v.x`/`v.y` (and nested leaves) on its target and bakes literal initial values
  into `project.json`; `a.b.c` reads and writes through any depth, including whole-field
  `a.pos = make()` and whole-struct assignment (evaluated into temporaries so a swap cannot
  overwrite a value it still needs). Function parameters of struct type flatten to one
  Scratch argument per leaf and are copied into local variables at procedure entry (so
  `mut`-style field writes work and inlining can bind them too); a struct return allocates
  one `fn$ret.<path>` slot per leaf, a call copies them into per-call-site temporaries, and
  field access on a call works in one evaluation. `tests/fixtures/pass/structs.hd` adds four
  real-VM tests (sprite var, chained access, params/returns, nested fields and swap); codegen
  unit tests cover the variable/argument/slot shapes; CI's expected passing-test count is 12.

- **The IR owns the id space.** `heddle-codegen` hashed ids inline and the hoisting pass
  invented two schemes of its own (`h{n}` blocks, `hoist{n}` variables), so a pass-created
  block could not be told from an emitted one and a pass could not derive a variable id the
  way the emitter does. `heddle_ir::ids` now owns every formula — `hash` (FNV-1a, pinned by
  a golden test), `block_id(counter)` = `hash("heddle:{counter}")`, `variable_id`,
  `list_id`, `broadcast_id` — and codegen depends on `heddle-ir` and calls them, with its
  local hash and unused `seed` deleted. The corpus build is byte-identical before and after
  (SHA-256 `ad7644…88f9` both times), so the refactor changed no output.
  `ids::IdAllocator` is seeded from the project, so `heddle-opt::hoist` gets the next
  `heddle:{n}` id that is actually free and names its temporary
  `variable_id(target, "__heddle_hoist_{n}")`. Both are now indistinguishable from emitted
  ids, which is what the emission slice needs. ADR-0011.

- **Emission builds the IR.** `heddle-codegen` now constructs `heddle_ir` blocks, `ValueRef`s
  and `Field`s directly — the input helpers produce typed values, not JSON arrays — and
  `Output` carries a `ProjectIr` plus the assets. The CLI hands that graph to
  `heddle_opt::run` and assembles `Sb3` only at the write boundary, so a build no longer
  converts `Sb3 -> IR` on the way in and the "not representable" fallback is gone. The
  example build's `.sb3` and map are byte-identical to `8710eaf`, which is the proof the
  move changed no output. Typed fields exposed two wrong encodings: list initialisers and
  `xs[i] += v` named the list in `inputs.LIST` (Scratch reads `fields.LIST`), which crashes
  the VM; both are fixed, with a codegen shape test and a real-VM test in
  `tests/fixtures/pass/kit.hd`. ADR-0013.

- **The IR is the build path.** `heddle build` used to hand codegen's `Sb3` straight to the
  writer, and the hoisting pass converted to `ProjectIr` and back only when it changed
  something — so the IR was a detour, and a second pass would have bolted on its own round
  trip. Now every compile converts `Sb3 -> ProjectIr`, runs the enabled passes, and converts
  back: `build`, the builds behind `run` and `test`, and `bench`'s optimised side all share
  one seam. Pass selection lives in `heddle_opt::Passes` and the fixed order in
  `heddle_opt::run`, so adding a pass is a field and a call, not another conversion. An
  empty pipeline is an identity, and a unit test asserts that on a real compiled project
  (`the_empty_pipeline_changes_nothing`), with three pipeline tests in `heddle-opt` for
  identity, gating and "nothing to do". A project the IR cannot represent is emitted exactly
  as codegen made it with a warning, not a failed build; nothing in the corpus reaches that
  branch. CI diffs a plain build of `examples/hello.hd` against a pass-enabled one
  (`heddle diff` plus a VM differential): no structural differences, same trace. ADR-0010;
  the emitter's conversion was removed by ADR-0013.

- **The operator cost table is measured, and hoisting is gated by it.** `heddle-opt::cost`
  prices an opcode in units of one `operator_add`, and `heddle bench --calibrate` is how the
  numbers are made: one baseline/test pair per opcode built as `.sb3` bytes, arithmetic
  nested 32 deep inside a single store, a variable read feeding eight stores, a statement
  chained eight times, both halves of a pair run back to back in one Node process, median of
  the rounds. Every pair is checked by the profiler's counts before it is priced, and
  `--check` is that proof alone — what CI runs, because it uses no clock and cannot flake.
  The measured ratios are the point: a read costs ~2.15 arithmetic operations and a store
  ~3.98 (they go through Scratch's string casts), so a hoist saves a cheap operator and pays
  an expensive read. `hoist` now skips a loop whose literal trip count cannot repay
  `n*(E-R) > E+S`; `repeat until`, `forever` and computed counts are treated as many.
  `examples/hoist.hd` loops 12 times (above the ~7-iteration break-even) and asserts
  `total = 72`. `--hoist` stays opt-in: most of the corpus loops too few times, and the M5
  gate wants a 30% weighted cut. ADR-0009. The harness geometry took three attempts
  (per-process timing, then per-process medians, then pairs with a nested chain) because a
  35 ns block is not visible against a 400 ms process; `tools/vm-probe/calibrate.js` also
  had to use one VM and one profiler, since `scratch-vm` caches profiler frame ids in module
  scope and a second profiler counts nothing.

- **`heddle bench --vm` measures executed operations in the real VM.** `tools/vm-probe/bench.js`
  drives a project in `scratch-vm` and prints `executed_blocks`, a per-opcode execution
  count, and wall-clock milliseconds; `heddle-vmt::bench` wraps it as `BenchTrace`, and
  `heddle bench --vm [--steps N] [--json]` reports both the optimised and the raw build.
  The harness counts with a small counter-only profiler stub because scratch-vm's own
  profiler needs `window.performance`, and faking `window` breaks scratch-svg-renderer.
  Counts are exact for a terminating program (`steps 0` runs to completion); for an endless
  loop they profile the requested steps. On `examples/hoist.hd` hoisting grows static
  blocks 9 -> 11 but executes 27 -> 26 operations and runs `operator_multiply` once instead
  of 4 times; CI asserts the trade. See ADR-0008.

- **The differential harness was comparing nothing.** Removing `vm.start()` to make the
  clock deterministic also stopped the green-flag threads from advancing, so every diff
  compared initial state and passed unless two builds had different initial values. The
  first sprite-initialiser change exposed it (`label: 0 != ""`). The harness now starts the
  VM and rewrites `control_wait` durations to zero, so step counts are deterministic and
  the programs actually run. This is why the previous green differentials could not be
  trusted; they are re-run and green now.

- **Loop-invariant hoisting on the IR (opt-in).** `heddle-opt::hoist` moves a pure
  arithmetic expression whose operands cannot change out of `repeat`/`forever`/
  `repeat_until`: it becomes the `VALUE` of a new store before the loop, and every use
  becomes a `data_variable` read (one fresh read per use, never a shared reporter). Loops
  containing calls, waits, broadcasts, clones or stops are skipped, and a variable assigned
  anywhere in the body disqualifies every expression that reads it. Enabled with
  `heddle build --hoist`; `examples/hoist.hd` asserts `total = 24` in the VM and diffs
  identically against `--no-opt` for 30 steps. ADR-0007 explains why it is not default: one
  block per read means the project grows, and the cost model is not calibrated.
- **Sprite variable initialisers are stored.** `var radius: f64 = 2.0` used to compile to a
  variable whose `project.json` value was always `0`, because initialisers were treated as
  if a script would set them. Literal initialisers are now written into the variable map;
  the hoisting example caught it (`total` stayed 0 at runtime).

- **`heddle-ir` is a real MIR.** The crate was a doc-comment stub; it now owns `ProjectIr`,
  `TargetIr`, `Block`, `Script`, `ValueRef`, `Literal`, `Field` and `Value`, and the two
  conversions `from_project` / `to_project` against `heddle_sb3::Project`. Blocks keep the
  ids Scratch gave them and the graph is `next` plus the input slots, so a pass can rewrite
  it without renumbering anything — which is what keeps `.sb3.map.json`, the block diff and
  the decompiler's correspondence valid. Inputs stop being JSON arrays: a literal keeps its
  primitive code (a positive number stays positive, an angle stays an angle), a menu is
  `ValueRef::Menu`, and a reporter over a shadow is `Shadowed`. Fields keep all three shapes
  in the wild (`["abs"]`, `["abs", null]`, `["x", "v…"]`), because a two-element rewrite
  would break the byte-exact round trip. Reading is fallible and names the target, block and
  slot of an encoding the IR cannot model; writing is total. `parent` is carried verbatim
  rather than derived: the emitter leaves input reporters and menu shadows parentless (51 of
  the aggregate's 108 blocks carry one), so deriving it would rewrite a project read and
  written unchanged; `validate()` instead checks the other direction, that a `parent` names
  its block. Evidence: 17 unit tests plus
  `crates/heddle-codegen/tests/ir_round_trip.rs`, which converts every example (optimised
  and `--no-opt`) and the aggregate and requires an equal project back. Dropping `parent`
  and writing `["abs", null]` for a one-element field were both tried and both fail that
  test. See ADR-0006.

- **`heddle diff` pairs targets by position.** Two sprites may share a name — the aggregate
  build does — and a name-keyed diff compared only one of each. Positional pairing reports
  every target and labels duplicates `Cat#2`, so the aggregate diff is complete. A
  regression test diffs two projects with duplicate `Cat`s and requires the change to be
  attributed to `Cat#2`.

- **`heddle test --json` and `--filter`.** The runner can now hand its results to CI instead
  of a human. `--json` prints one object —
  `{total, passed, failed, missed, steps, tests:[{name, ok, message}], unattributed}` — with
  tests in declared order, the failure message attached to the test it names, and a missed
  test reported as `ok: false, message: "did not run"` so a consumer that only checks `ok`
  cannot read it as green. `--filter TEXT` keeps only the tests whose name contains TEXT. It
  is applied in codegen (`Options::test_filter`) **before** emission, not to the report: the
  compile-time list must stay intact because the broadcast chain is numbered by position, so
  `test_order` holds the selected indices and the emitted chain is contiguous
  (`heddle_test_0`, `heddle_test_1`, ...) with skipped tests absent. The step budget and the
  expected names come from the same predicate (`test_matches_filter`), so project and report
  cannot disagree. A filter that matches no declared test is an error, not a green run with
  zero tests. `a_filter_emits_only_matching_tests_and_renumbers_the_chain` (codegen),
  `a_filter_keeps_only_matching_tests_in_declared_order`,
  `the_json_report_is_well_formed_and_counts_every_declared_test` and the JSON escaper test
  (CLI) fail without the change; CI parses a passing report, a filtered report (`total 1`,
  `steps 240`), a failing report (`ok: false` with a message), and asserts the unmatched
  filter exits non-zero.

- **Decompiler: a literal index folds back to a literal.** `zero_based` wrote `(N) - 1` for
  every list and letter index, so rebuilding a decompiled project re-emitted the boundary
  `operator_add` the optimiser had already folded into the literal (`xs[(1) - 1]` instead of
  `xs[0]`). A whole-number Scratch index of at least one now decompiles to its literal
  zero-based value; a computed or fractional index still keeps the subtraction, which
  remains the only place it exists. `heddle diff` now reports no structural differences on
  six of the eight examples (previously several `operator_add`s each); `bounce` differs only
  because `step.x` is sanitised to `step_x`, and `function` only because call temporaries
  come back as variables. `literal_indices_fold_to_zero_based_literals` (sb3) and
  `a_literal_list_index_round_trips_without_the_boundary_add` (codegen) fail without the
  change, and the VM diff for every example and the aggregate is still clean.

- **Literal list indices decompile as literals.** `zero_based` used to write `(N) - 1` for
  every index, so a round trip re-introduced the boundary `operator_add` that the optimiser
  had folded into a literal. A whole-number Scratch index of at least one now decompiles to
  the zero-based literal (`xs[0]`, `letter_at("abc", 0)`), while computed indices keep the
  subtraction (`delete_at(xs, (n) - 1)`). `inventory.hd` round-trips to 9 blocks on both
  sides, and a codegen test asserts the rebuild contains no `operator_add` at all.

- **A decompiled aggregate compiles again.** The aggregate build (`heddle build examples
  --out dist/hello.sb3`) puts every example into one project, so it carries several
  targets with the same name. Decompiling it produced `sprite Cat` five times, and that
  source did not compile: `heddle-hir` rejected the repeats (`Cat` is defined more than
  once) and, worse, the duplicate silently stole the first sprite's scope, so every handler
  in it reported its own variables as missing — 20+ phantom errors from one cause. Sprites
  now pair with their declarations **by position** in both HIR passes (a new
  `Module::sprites` list holds declaration order), duplicate sprite names are legal because
  Scratch permits them and `heddle-codegen` has paired targets positionally since the
  same-name bug fix, and a second `stage` is still an error. `dist/hello.sb3` now decompiles
  to source that `heddle check` accepts, rebuilds to 9 targets, and matches the original
  in the VM after 40 steps. `duplicate_sprite_names_are_distinct_targets` (HIR) and
  `a_decompiled_aggregate_recompiles` (codegen) fail without the fix; CI now round-trips
  the aggregate as well as the per-example projects.

- **Decompiler round 2: struct-of-arrays comes back as a struct.** A packed
  `list<Struct>` used to decompile to flattened columns (`var bullets_x: list<f64>`,
  `add_to(bullets_x, 1)`, `bullets_x[i]`). The decompiler now detects a group of empty
  `base.field` columns whose appends form complete records (each record appends every
  field once, in a consistent order) and whose clears cover the whole group, then emits a
  `struct`, a `list<Struct>` declaration, `add_to(base, .{ ... })`, `base[i].field` reads
  and writes, and `length(base)`. Consecutive `data_addtolist` blocks are chunked back into
  separate records, so two back-to-back `add_to` calls stay two statements; a partial or
  reordered append leaves the columns flat, exactly as before. Struct names are derived
  deterministically from the base list (`bullets` -> `BulletsRow`) and deduplicated.
  `examples/particles.hd` now round-trips with its structure intact and still diffs
  identically in the VM; unit tests cover both the reconstructed and the
  conservative-fallback paths, and a codegen test asserts `build -> decompile -> build`
  keeps `bullets.x` / `bullets.y` packed.

- **`heddle test`: declared order and per-test step budgets.** Every test used to be its own
  green-flag script, so they all started in the same step. Now the stage emits one flag hat
  that broadcasts `heddle_test_0`, each test is `when broadcast(heddle_test_N)`, and each
  one broadcasts the next when its body is done, so the order the VM starts them in is the
  order they were declared in. A test that never finishes stops the chain, and the tests
  behind it stay *missed* rather than passing. `test "name" steps 120 { ... }` declares a
  budget: the runner sums the budgets (`--steps N` gives every test N) into the VM's single
  step count. `tests/fixtures/pass/order.hd` proves the order — its first test yields inside
  a loop and its second asserts what the first finished writing, so it fails under the old
  concurrent start and passes now. `tests/fixtures/pass/budget.hd` declares `steps 240`, and
  CI asserts the run's step count exceeds one default allowance (60) and that `--steps`
  scales with the test count. `heddle test` prints `running N tests in S steps, one after
  another` before the results.

- **`heddle test`: assertions inside helpers.** `assert`, `assert_eq` and `assert_ne` are
  now valid anywhere in test mode, including in a function a test calls. The message is
  assembled at run time from a new stage variable, `heddle_test_current`, which each test
  sets to its own name before it runs, so a callee emitted once can still name the test that
  reached it. `heddle test` also refuses to report a run green when a recorded failure names
  no declared test: `TestReport::unattributed` makes the exit non-zero instead of the entry
  being dropped by the `"name: "` prefix match. `tests/fixtures/pass` now asserts from a
  value-returning helper (which the inliner deliberately does not copy, so the call path is
  what carries the name), `tests/fixtures/fail/helper.hd` fails from inside one, and CI
  asserts both the non-zero exit and the attribution.

- **`heddle test`**: a `test "name" { ... }` block (contextual keyword, so `test` stays a
  usable name) inside a `sprite` or `stage`, with `assert(cond)`, `assert_eq(a, b)` and
  `assert_ne(a, b)`. `Options { test_mode }` compiles only the tests: each becomes a
  green-flag script that appends its name to the global `heddle_tests_run` list and its
  failures to `heddle_tests_failed` (stage globals, deliberately outside the `__heddle_`
  temporary prefix so the headless trace reports them). `heddle test` builds that project,
  runs it through `heddle-vmt`, and reports `ok / FAIL / MISS` per test; a declared test
  that never started is a *miss*, not a pass, so a crashed or looping test cannot pass
  silently. `tests/fixtures/pass` is green and `tests/fixtures/fail` exits non-zero in CI.
  Limits for v1: tests must be inside a sprite/stage (a top-level `test` is diagnosed),
  assertions had to sit directly in the test body, and the run was a single fixed step
  count (`--steps`, default 60). The second and third limits are superseded by the two
  entries above; tests should still be synchronous.
- Optimizer step 1 in `heddle-codegen` (the `heddle-opt` crate is still empty):
  constant folding over arithmetic, comparisons, logical operators and text joins;
  algebraic identities (`x+0`, `x*1`, `x/1`, `x-0`); constant-branch elimination.
  `str + str` now lowers to `operator_join` — the old numeric add was a correctness bug.
  `heddle build --no-opt` disables all of it; `heddle bench` reports the reduction.
- Corpus result: 94 raw blocks -> 85 optimised, 9.6% saved, 6 folds and 3 simplifications.
- New `examples/optimize.hd` is asserted in the VM by CI (`total=14`, `label=heddle`,
  `scaled=14`, x increased), so a wrong fold cannot pass.
- Bug found by the differential test: sprites were matched to targets **by name**, so every
  file declaring `sprite Cat` emitted its scripts onto the first Cat (and collected its
  variables there). Pairing is now positional; two sprites with the same name keep their
  own scripts and their own variables. Regression test included.
- New `tools/vm-probe/diff.js` runs two projects for the same number of VM steps and
  requires identical variables, lists and sprite state. CI builds optimised and
  unoptimised and diffs them, so "the optimiser preserves semantics" is checked by the VM.
- **Decompiler** (`heddle decompile`): block graph to Heddle source, covering handlers,
  control flow, procedures, return slots (a `{fn}$ret` write becomes `return`, or a tail
  expression), call temporaries (`call$N` pairs become `let`), lists, motion/looks/sound,
  and the reporter set. Unknown opcodes become comments plus warnings, never guesses.
  All eight examples round-trip: build -> decompile -> build -> VM diff (`--normalise`
  for sanitised names).
- Two more bugs found on the way: an explicit `stage { ... }` with no costume produced an
  invalid sb3 (stages now always start with a backdrop costume), and hoisted string locals
  were typed as `f64` because their initial value is `0` (the decompiler now infers text
  from assignments).
- Comparison and cast gaps closed: `!=`, `<=`, `>=` compose `equals`/`not` (Scratch has no
  such reporters), and `as` lowers through Scratch coercions (join-with-empty, add-zero,
  not-equal-to-zero). `examples/compare.hd` asserts `result = 3` in the VM.
- `heddle diff <a.sb3> <b.sb3>`: structural diff of targets, variables, lists, costumes and
  opcode multisets, with a diff-like exit code. CI proves identical builds match and
  optimised/raw builds differ.
- **Optimizer step 2**: statement calls to unit, non-warp, non-recursive functions with no
  `return` are inlined (arguments bound once into fresh variables), then any procedure
  definition with no remaining call is pruned with its prototype and body. Corpus: 119 to
  108 blocks (9.2%). Warp and returning functions are deliberately excluded. ADR-0005.
- **`heddle run`** via `heddle-vmt`: a Node bridge that writes the project to a temp file,
  spawns `tools/vm-probe/run.js`, and parses one JSON trace. Prints per-target variables,
  lists and position; `--json` emits the trace. `HEDDLE_VM_DIR` overrides the harness
  location; a broken override is an error, never a silent fallback. CI asserts the trace.
- **Effect inference** in HIR: `pure / yield / mutate / volatile / spawn` are derived from
  the body (assignments, waits, loops, builtins) and propagated over the call graph to a
  fixpoint, so mutual recursion converges. `heddle check --effects` prints the result
  (`hello::drift  yield mutate`, `function::double  pure`). This is the legality input for
  hoisting and reordering.
- Two latent typing bugs the round-trip exposed: `!x` was marked numeric, so `!a && b`
  reported a non-boolean operand; and sprite variables were not in a typed handler scope,
  so `var b: bool` read as a number. `emit_body` now builds a scope of globals and sprite
  variables with their declared types, and negation is boolean.
- **The source map is an IR side table.** `SourceSpan` and `SourceMap` live in
  `heddle-ir`; `ProjectIr` carries `source_map` (empty on read, ignored on write, so it is
  a side table rather than a wire field) and codegen fills that type instead of its own.
  The emitter sets the map on the graph it builds, and the CLI calls `retain_sources()` after
  the passes, so the written map never names a pruned block; a block a pass creates has no
  entry, because it did not come from source. New CI step `tools/vm-probe/check-map.js` loads
  the built project in the real VM and fails if any map id is not a block the VM loaded
  (verified both ways: green on the corpus, red with one fabricated id). ADR-0012.

- **Emission builds the IR.** `heddle-codegen` constructs `heddle_ir` blocks, `ValueRef`s and
  `Field`s directly — its input helpers produce typed values instead of JSON arrays — and
  `Output` carries a `ProjectIr` plus the assets. The CLI hands that graph to
  `heddle_opt::run`, and assembles `Sb3` only at the write boundary, so a build no longer
  converts `Sb3 -> IR` on the way in and the "not representable" fallback is gone. The
  example build's `.sb3` and map are byte-identical to `8710eaf` (SHA-256
  `AD765441…` / `3C73465C…`), which is the proof the move changed no output. The IR's typed
  fields exposed two wrong encodings: list initialisers and `xs[i] += v` named the list in
  `inputs.LIST` instead of `fields.LIST`, which crashes the VM; both are fixed and covered by
  a codegen shape test and a real-VM test in `tests/fixtures/pass/kit.hd`. ADR-0013.

## Next slice

Network registry protocol and pubgrub (next M9 slice): path and local
registry dependencies, SemVer constraints, the deterministic backtracking
resolver, lockfile v2 and locked builds now exist (see What just landed),
so the next M9 question is the network registry source shape (index/fetch
protocol, authentication, caching) and whether pubgrub replaces or extends
the backtracking resolver — the M9 gate (resolution tests; byte-identical
lockfile) is evidenced locally, but pubgrub/registry delivery is what keeps
M9 in progress.
Otherwise pick from Known gaps or user direction.

Known deferral: the name in `heddle_test_current` is exact for a synchronous test (the
documented requirement) and can mislabel a failure if a test yields before asserting.
Making that impossible needs a per-call name argument rather than a global; only worth
it if asynchronous tests become supported.


## Known gaps

- The cost table is one machine's wall clock (Windows 11, Node 26, median of 5 rounds). It
  ranks opcodes; it does not predict nanoseconds elsewhere. Re-run `heddle bench
  --calibrate` on the machine that matters, and treat a change in the arithmetic/read ratio
  as a reason to re-check the hoisting break-even.
- A decompiled aggregate is behaviourally equal and structurally identical, and every
  example and round-trip fixture rebuilds with no structural differences; CI asserts
  `heddle diff` before the VM diff for every example, the aggregate and all round-trip
  fixture steps.
- Decompiler: a group whose appends are partial or reordered (or whose field path
  conflicts) stays flat.
- Hoisting: dead-declaration elimination (variables and lists) exists only behind a
  manifest opt-in. "Unreferenced by a block" is still not "dead" by default, because a test
  runner or external tool reads state from the trace; `heddle.json` must mark a target
  variable or list private before the pruning pass may drop it when unreferenced. Unknown
  target, variable and list marks are diagnosed and fail the build.
- `heddle test`: tests live inside a sprite/stage and run one after another in declared
  order. A budget is a share of the run, not a hard per-test cap: the VM exposes one step
  counter for the whole project, so a test that overruns its share can use the steps the
  later tests declared, and a test that never finishes stops the chain (the rest are
  reported as missed). Tests should be synchronous; a test that yields before asserting can
  mislabel its own failure, and the run is never green on an unattributed failure. A filter
  is a plain substring of the declared name, and the JSON report counts only the selected
  tests.
- Structs: local, sprite-level and `global` variables, nested access (`a.b.c`), struct
  parameters and struct returns are scalarised, and constant initialisers for sprite,
  global and struct variables are folded and baked into `project.json`; non-constant
  initialisers remain at zero until assignment.
- Packed lists: the collection starts empty. The decompiler reconstructs flat and nested
  groups (nested struct fields become nested struct declarations) when the append, clear
  and delete runs are complete, and fuses a codegen-shaped `contains` row scan back into
  one `contains` call.
- Module-level functions are copied into every sprite.
- The LSP is minimal: stdio framing, lifecycle, workspace-analysis diagnostics with
  per-file updates and `didClose` clears (open-document analysis without an initialize
  root), `textDocument/documentSymbol` (top-level structs, functions and sprites with
  their name span as the range), `workspace/symbol` (case-insensitive substring filter
  over workspace declarations as `SymbolInformation`), `textDocument/hover` (markdown
  signature on declarations and references, including local `let`/`var`, parameter and
  `for` loop binding signatures), `textDocument/completion` (identifier-prefix
  filtered declarations with signature detail, then matching builtins as `detail:
  "builtin"` deduplicated against workspace declarations, then matching keywords as
  `detail: "keyword"`, plus enclosing locals/parameters/loop bindings as `kind: 6` with type detail;
  after `intrinsic::` only matching intrinsics as `detail: "intrinsic"`; nothing after
  an unknown `::` namespace or inside comments or strings), `textDocument/formatting` (whole-document
  canonical format edit), `textDocument/definition` / `textDocument/declaration` (local,
  enclosing local/parameter and imported declarations), `textDocument/typeDefinition`
  (local/parameter struct annotations and struct-name references to the struct
  declaration),
  `textDocument/references` (module-resolved identifier locations honoring
  `includeDeclaration`, including locals and parameters in the enclosing function),
  `textDocument/rename` (a `WorkspaceEdit` for those resolved
  occurrences with a validated identifier), `textDocument/signatureHelp` (the called
  function's signature, parameters and active parameter index when the cursor is inside a
  call's argument list), `textDocument/documentHighlight` (same-file resolved
  occurrences of the symbol at the cursor, including locals and parameters in the
  enclosing function), `textDocument/foldingRange` (multi-line
  brace block and comment-run fold ranges), `textDocument/prepareRename` (the identifier range and
  placeholder for a resolved declaration or enclosing local/parameter),
  `textDocument/semanticTokens/full` (the
  delta-encoded UTF-16 token array against the advertised legend),
  `textDocument/selectionRange` (identifier/brace-block chains up to the document),
  `textDocument/linkedEditingRange` (same-file resolved identifier ranges plus word
  pattern, including locals and parameters in the enclosing function),
  `textDocument/semanticTokens/range` (range-filtered token array) and
  `textDocument/moniker` (module-path declaration monikers) and
  `textDocument/documentLink` (resolved `use` module paths to workspace module files);
  `textDocument/semanticTokens/full` and `semanticTokens/full/delta` share the
  per-document token array and cached resultId, `textDocument/inlayHint` labels
  workspace-function call arguments with their declared parameter names, and call
  hierarchy (`textDocument/prepareCallHierarchy`, `callHierarchy/incomingCalls` /
  `outgoingCalls`) lists workspace-function callers and callees with grouped call-site
  name ranges, `textDocument/diagnostic` returns `{ kind: "full", resultId, items }` or
  `{ kind: "unchanged", resultId }` for a matching `previousResultId` (deterministic
  content-derived id), and `workspace/diagnostic`
  returns one `{ uri, kind: "full", items }` report per workspace file sorted by URI,
  handling `workspace/didChangeWorkspaceFolders` by updating the tracked root (falling
  back from a removed root to the first added folder) and republishing open-document
  diagnostics:
  it has no salsa database yet: requests with identical workspace inputs reuse one cached
  `Analysis` (invalidated on open/change/close, on `workspace/didChangeWatchedFiles` and
  rebuilt for a different root), and an
  edit re-parses only changed or new files from the path+text parse cache, but resolution
  and type checks still rerun over every cached root. Diagnostics latency meets the gate on
  the generated 5,020-line workspace (~21 ms release median on Windows 11 this run).
- No network registry or pubgrub yet (M9 slice 5 adds the local half).
  `heddle new <dir>` scaffolds `heddle.json` +
  `src/main.hd` (first M9 slice), `heddle add <name> --path <dir>` records
  path dependencies in the manifest `dependencies` key, which
  `check`/`build`/`run`/`test`/`bench` and the MCP tools resolve by adding
  dependency source roots, `heddle add <name> --version <req>` records a
  registry dependency resolved offline from a local directory registry
  (`<root>/<name>/<version>/`, `--registry-dir`/`HEDDLE_REGISTRY_DIR`/
  `~/.heddle/registry`) by the deterministic backtracking resolver, and
  `heddle lock [--check]` records everything deterministically in
  `heddle.lock` (format version 2, FNV-1a source digests; version 1 still
  parses); builds do not require it by default, but `heddle build --locked`
  and MCP `heddle_build` with `locked: true` enforce a fresh lockfile
  (slice 4), and pubgrub resolution and a registry do not exist. MCP is
  slice 4: `heddle-mcp` answers
  `initialize`/`ping`/`tools/list`/`tools/call` over NDJSON stdio with `heddle_check`,
  `heddle_format`, `heddle_build`, `heddle_run` (headless-VM trace JSON; source
  compiled in memory, nothing written, `steps` capped at 1000000), `heddle_diff`
  (structural `.sb3` diff, differences as text at `isError: false`) and
  `heddle_bench` (optimised-vs-raw JSON via shared `heddle-driver::bench_sources`,
  optional VM measurements for both builds); the M10 gate ("agent compiles, runs,
  diffs, benchmarks") is met.

## Environment traps (also in AGENTS.md)

- Windows GNU toolchain; no `rust-toolchain.toml`. Prepend
  `C:\Users\arpan\.local\mingw64\bin` to `PATH` in every shell (`dlltool` lives there).
- Write commit messages with
  `[System.IO.File]::WriteAllText(path, text, (New-Object System.Text.UTF8Encoding($false)))`
  because PowerShell here-strings add a BOM.
- `scratch-vm` without a rendering module warns about costumes; that is expected.

## Resume checklist

```sh
cd C:\Users\arpan\Desktop\projects\ide
git pull --ff-only
gh run list --limit 5
cargo test --workspace
```

Then read `AGENTS.md` (contract), `docs/PLAN.md` (gates), and pick up at "Next slice".
