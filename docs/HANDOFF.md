# Session handoff

Last updated: 2026-12-12 (evening, Europe/London).

This file is the resume point. It records what is true right now, what was verified how,
and what to do next. Keep it short enough to read first and specific enough to act on.

## Where we are

- Repository: `https://github.com/NobleChicken97/heddle` (private), branch `main`.
- Local checkout: `C:\Users\arpan\Desktop\projects\ide`.
- Milestones: M0 (workspace), M1 (syntax), M2 (resolve + types), M3 (codegen) are in
  progress. M3 covers handlers, procedures, `let` locals, struct scalarisation,
  struct-of-arrays lists, zero-based list indexing, string joins/letter access,
  value-returning functions, `for` ranges, sensing/motion reporters, and source maps.
- Every generated project has been executed in a real `scratch-vm` via
  `tools/vm-probe/probe.js`, not just inspected.

## What works today

```sh
heddle check std examples     # resolves modules/imports/types, reports spans
heddle fmt [--check] std      # canonical formatting, idempotent
heddle build examples --out dist/hello.sb3
node tools/vm-probe/probe.js dist/hello.sb3 --expect-x-increase --sprite Cat
```

- 94 tests: 36 syntax, 20 hir, 24 codegen, 7 sb3, 7 driver.
- `cargo clippy --workspace --all-targets --all-features` is clean under `-D warnings`.
- Builds are byte-for-byte reproducible: two builds two seconds apart hash identically.
- The zip now carries the DOS epoch (1980-01-01), not the wall clock.

## CI

- Pipeline: `.github/workflows/ci.yml` (rustfmt, clippy, test matrix linux/macos/windows
  plus MSRV 1.85, e2e build + determinism + real VM, rustdoc, weekly schedule).
- Release: `.github/workflows/release.yml` on `v*` tags.
- First run [49005316721](https://github.com/NobleChicken97/heddle/actions/runs/49005316721)
  was 7/8 green: every job passed except `test (ubuntu-latest, 1.85)`.
- Root cause: `deflate64 0.1.12` (pulled in by `zip`'s default features) uses the unstable
  `unbounded_shifts` API, so it does not build on 1.85. Fix in the same session:
  `zip = { default-features = false, features = ["deflate"] }`. We only emit Deflated
  entries. This also drops bzip2, lzma, zstd and aes from the build.
- Re-run [49005886348](https://github.com/NobleChicken97/heddle/actions/runs/49005886348)
  for head `99a49a1` is green: all 8 jobs passed, including MSRV 1.85, macOS, Windows and
  the real-VM e2e job.
- Only remaining noise: actions warn that `actions/checkout@v4` targets Node 20. Bump the
  action majors to v5 when convenient; the warning is not a failure.

## Next slice (planned)

1. **Optimizer, step 1** (`heddle-opt` + `heddle build --no-opt`): constant folding of
   arithmetic/comparison/boolean trees over literal inputs, algebraic identities
   (`x+0`, `x*1`, `x*0`, `x/1`), constant-condition `if` elimination, and `join` of two
   text literals. Emit-time first; the block-graph rewrite pass follows. Report block
   counts and a measured wall-clock delta with `heddle bench`.
2. **Decompiler** (`heddle-sb3`): block graph -> structured statements -> `.hd`, with
   control-flow recovery for `if/else`, `repeat`, `forever`, `repeat_until`. Gate:
   decompile -> recompile -> equivalent on the example corpus.
3. **`heddle run`** (new `heddle-vmt`): drive `scratch-vm` from Rust over stdio JSON,
   replacing the one-off probe for tests. Gate: `heddle run examples/hello.hd` prints
   variable snapshots.
4. Effects (`pure | volatile | mutate | yield`) in HIR, then inlining on top of them.

## Known gaps

- No optimizer, no effect inference, no MIR rewrite pass yet.
- Structs: chained field access (`a.b.c`), struct params/returns, and sprite-level
  `var v: Vec2` bindings are diagnosed rather than lowered.
- Packed lists: `delete_at` and `contains` are diagnosed; nested struct fields fall back
  to numbers.
- Module-level functions are copied into every sprite.
- No decompiler, no `heddle test`/`run`, no LSP, no package manager, no MCP.
- `axis()` and a few `BUILTINS` names still have no lowering.
- Custom-block name collisions across modules are not handled.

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
