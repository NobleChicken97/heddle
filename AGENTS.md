# AGENTS.md — Heddle

Repository-scoped rules. The global `~/.config/opencode/AGENTS.md` also applies; where the
two differ, the stricter rule wins. Nothing here overrides a direct instruction from the
user.

This file is a contract, not documentation. If a rule cannot be evidenced, it was not
followed.

---

## 1. What this repository is

Heddle compiles typed source into Scratch `.sb3`:

```
source (.hd) -> lossless CST -> HIR (resolve, type check) -> block graph
             -> project.json -> .sb3  (+ .map.json source map)
```

The long-term backend is a block-graph IR with an effect system, a data-layout planner, a
cost model calibrated against the real VM, a decompiler, a package manager, and an MCP
surface. `docs/PLAN.md` owns the phase gates; `docs/RFC-0001-architecture.md` owns the
design. When code and docs disagree, that is a bug in one of them — fix both in the same
commit.

## 2. Where code goes

| Crate | Owns | Must not |
|---|---|---|
| `crates/heddle-syntax` | tokens, lossless CST, parser, formatter | resolve names or know about Scratch |
| `crates/heddle-hir` | modules, symbols, types, effects, diagnostics | emit blocks or touch the filesystem |
| `crates/heddle-ir` | block-graph IR (M5) | parse source |
| `crates/heddle-opt` | passes, layout planner, cost model | read files |
| `crates/heddle-codegen` | CST -> block graph -> `project.json` | do file I/O |
| `crates/heddle-sb3` | sb3 read/write, assets, input encodings | know Heddle semantics |
| `crates/heddle-driver` | file loading, discovery, diagnostics, incremental db | contain language rules |
| `crates/heddle-cli` | argument parsing and user-facing output | contain compiler logic |
| `crates/heddle-lsp` | editor protocol | duplicate analysis |
| `crates/heddle-pkg` | manifest, resolution, registry | compile |
| `crates/heddle-vmt` | headless VM harness | emit projects |
| `crates/heddle-mcp` | agent-facing tools | reimplement the CLI |

New capability -> the crate that owns the concept, not the CLI.

## 3. Hard invariants

Break one of these and the output is wrong even if every test passes.

1. **Determinism.** Block ids are `hash("heddle:{counter}")`; variable ids are
   `hash("{target}:{name}")`; list ids are `hash("{scope}:{name}")`; broadcasts are
   `hash(name)`; all maps are `BTreeMap`; zip timestamps are fixed. Never let `HashMap`
   iteration, wall-clock time, or an environment variable reach emitted output. CI proves
   this with a byte comparison of two builds.
2. **sb3 list encoding.** `data_itemoflist`, `data_addtolist`, `data_replaceitemoflist`,
   `data_deleteoflist`, `data_deletealloflist`, `data_lengthoflist` and
   `data_listcontainsitem` take the list as a **field** (`fields.LIST = [name, id]`). The
   `[13, name, id]` primitive is only for the standalone list-contents reporter. Encoding
   a list as an input makes the VM create an unnamed list.
3. **Zero-based indexing is the language boundary.** Heddle indices are 0-based. The `+1`
   conversion lives only in `list_index_input`, at the sb3 boundary. Never add a second
   conversion.
4. **Packed struct lists start empty.** `list<Struct>` lowers to one Scratch list per field
   (`bullets.x`, `bullets.y`). `add_to` appends exactly one element per column in
   declaration order, so rows stay aligned. An initialised packed list is a diagnostic, not
   a silent reinterpretation.
5. **Return values are slots.** A value-returning function writes `{fn}$ret` and stops the
   script; a call site copies the slot into a per-call-site `call$N` temporary. Expression
   hoisting must preserve left-to-right evaluation (`push()` flushes `pending` first).
6. **Diagnostics, not panics.** Every unsupported construct produces a
   `CodegenDiagnostic`/`HirDiagnostic` with a real span. Library code must not `unwrap()`
   on user input, index a slice unchecked, or panic on malformed source.
7. **`unsafe_code = "deny"`** and workspace lints are load-bearing. Do not add `#[allow]`
   to silence a lint; fix the code or change the lint policy in one place with a reason.
8. **No secrets, tokens, machine-specific absolute paths, or generated artefacts** in the
   repository. `target/`, `dist/`, `node_modules/` stay out.

## 4. The local gate

Run this before every commit. On Windows with the GNU toolchain, prepend
`C:\Users\arpan\.local\mingw64\bin` to `PATH` first (`dlltool` lives there).

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --all-features   # RUSTFLAGS=-D warnings
cargo test --workspace
cargo run -q -p heddle-cli -- check std examples
cargo run -q -p heddle-cli -- fmt --check std examples
cargo run -q -p heddle-cli -- build examples --out dist/hello.sb3
node tools/vm-probe/probe.js dist/hello.sb3 --expect-x-increase --sprite Cat
```

The gate is the minimum, not the goal. New behaviour needs a test that fails without it,
and VM-visible behaviour needs a probe expectation.

## 5. Commits and pushes

- One logical slice per commit. Prefix: `feat|fix|docs|test|chore|refactor`, optional
  scope (`feat(codegen): ...`).
- The message explains **why**; the body lists behaviour changes and evidence.
- Never commit a broken gate "to fix later", and never force-push `main`.
- Push at the end of every completed slice. A push is not finished until the run for that
  exact SHA has a conclusion.
- Never rewrite published history. If a commit must be corrected, add a follow-up.

Commit messages on Windows: write the message with
`[System.IO.File]::WriteAllText(path, text, (New-Object System.Text.UTF8Encoding($false)))`
and `git commit -F`. PowerShell here-strings write a BOM that corrupts the first line.

## 6. CI/CD contract

`.github/workflows/ci.yml` is the required gate. It currently proves:

| Job | Proves |
|---|---|
| `gate` (ubuntu, every push to main and PR) | rustfmt, clippy, workspace tests, rustdoc |
| `build, determinism, real VM` (ubuntu, push to main, PR, weekly) | repo sources check, examples build, source map exists, two builds are identical, output runs in `scratch-vm`, the test harness, optimiser/hoisting/decompile diffs |
| `portability` (weekly) | Windows stable and MSRV 1.85 |
| `macos` (weekly) | macOS stable |
| `release` (tags) | validates tag == `workspace.package.version`, runs the gate, ships the CLI + examples with checksums, marks pre-release tags as prereleases (never latest) |

Scheduling is multiplier-aware: macOS bills 10x and Windows 2x, so they run weekly, never on
every push; docs-only changes (`**/*.md`, `docs/**`) are skipped. Dependabot: cargo weekly
grouped; npm and actions monthly, one grouped PR each.

Rules:

- **A capability without a step is not shipped.** Add or extend a CI step in the same
  commit as the feature.
- Prefer proving behaviour over printing it: assertions, `test -f`, `cmp`, probe
  expectations.
- Keep every job under 25 minutes and cache cargo (`Swatinem/rust-cache`). If a job gets
  slower than that, split it or cut redundant work.
- Do not add a required check that needs a secret; pull requests from forks must pass.
- Dependabot covers cargo, npm and actions weekly. Review each PR against the gate; merge
  only when green. A Dependabot PR that fails MSRV is a real signal — pin or bump
  deliberately, do not close it.
- Metadata-only changes still run the full gate. Cost is not a reason to skip.
- `ci.yml` runs weekly on a schedule. A red scheduled run is a P1.

When adding a workspace crate: add the member, the `[lints] workspace = true`, a one-line
doc comment, the table row in section 2, and the README layout row.

### Releases

Heddle follows the global W22 versioning rule with these project specifics:

- **Single source of truth:** `workspace.package.version` in the root `Cargo.toml`
  (crates inherit it; `Cargo.lock` carries the resolved version). The release tag
  `vX.Y.Z` must equal that version; `release.yml` rejects a mismatch.
- **Version numbers:** Semantic Versioning 2.0.0. While below `1.0.0` the project is
  in initial development: a backward-compatible feature or a breaking change bumps
  minor (`0.1.0` -> `0.2.0`), and a backward-compatible fix bumps patch (`0.1.0` ->
  `0.1.1`). `1.0.0` is tagged only deliberately, when the CLI commands and flags,
  the `.hd` language and `.sb3`/`.map.json` formats, crate APIs and LSP protocol
  are declared stable.
- **Commits:** Conventional Commits (`feat:`, `fix:`, `!` or `BREAKING CHANGE:`;
  other types do not bump by themselves). At `1.0.0+` they map to minor, patch and
  major; below `1.0.0` breaking changes bump minor rather than releasing `1.0.0`.
- **Changelog:** `CHANGELOG.md` follows Keep a Changelog 1.1.0 with user-facing
  entries: keep upcoming changes under `Unreleased`, and on release move them to
  `## [x.y.z] - YYYY-MM-DD` with a compare link (the first release links to its
  tag). Never edit a published version's section.
- **Release procedure:**
  1. `main` is green. Bump `workspace.package.version` (and `Cargo.lock`) when the
     version changes.
  2. Move the `Unreleased` changelog entries under the new version heading.
  3. Commit `chore(release): vX.Y.Z`.
  4. Tag the release commit: `git tag -s vX.Y.Z -m "Release vX.Y.Z"`; use `-a`
     instead of `-s` when no signing key is configured and say signing was skipped.
  5. Push the branch and tag explicitly: `git push origin main vX.Y.Z`, then
     confirm with `git ls-remote --tags origin`.
  6. `release.yml` gates the tag version, runs the gate, builds the CLI and
     examples, verifies the binary's `--version` and the checksums, and publishes
     the GitHub Release. Hyphen tags (`v0.2.0-rc.1`, with matching manifest
     version `0.2.0-rc.1`) are marked prerelease and never latest; stable tags are
     latest.
  7. Watch the release run for the exact pushed commit/tag to a green conclusion
     and verify the remote tag and release assets before reporting shipped.
- **Immutability:** Never move, delete, force-push or reuse a published tag; fix
  forward with a new version. Pre-releases use `-rc.N`; a hotfix branches from the
  release tag and produces a new patch release.

## 7. Monitoring contract

After every push:

```sh
git rev-parse HEAD
gh run list --commit <sha> --json databaseId,status,conclusion,workflowName
gh run watch <id> --exit-status
```

Record the run id and conclusion in the turn report. Never say "pushed", "done" or
"deployed" while the run for that commit is queued, in progress, or failing.

When a run is red:

1. `gh run view <id> --log-failed` to find the exact step and command.
2. Reproduce that command locally.
3. Fix the root cause, not the symptom (do not add `--no-verify`, `continue-on-error`, or
   `|| true`).
4. Push, then watch the new run.

Three consecutive red pushes on the same branch is a stop condition: report the failures
and what was tried instead of pushing again.

Watch for, beyond pass/fail:

- duration regression above 50% against the previous green run;
- jobs queued for more than ten minutes (runner capacity or a matrix explosion);
- a scheduled run failing while push runs pass (toolchain or dependency drift);
- drift between the README status line and what actually works.

## 8. README contract

`README.md` is the front door and must stay true.

- The status blockquote names the **highest completed milestone** and only features that
  actually work. Aspirations live in `docs/PLAN.md`.
- The CI badge and documentation links stay valid.
- The layout table matches the workspace.
- Quickstart commands are copy-paste runnable on a clean machine.
- Update the README in the same commit as the behaviour change, never "later".
- Never remove, reword, or split the **Author** block: Arpan Goyal, LinkedIn, GitHub,
  email. It stays at the end, as real Markdown links.

## 9. Documentation contract

- `docs/PLAN.md`: phase table and Progress table move with the work. A milestone is only
  "done" when its gate is evidenced.
- `docs/RFC-0001-architecture.md`: the design. Changing a lowering strategy or an
  invariant means changing this file in the same commit.
- `docs/adr/`: one file per irreversible or surprising decision. ADR-0004 owns the Windows
  toolchain and its `dlltool` amendment.
- Record the *reason*, not a restatement of the diff.

## 10. Definition of done

- [ ] the local gate is green, with the commands and output recorded
- [ ] new behaviour has a test that fails without the change
- [ ] VM-visible behaviour was probed and the expectation is encoded in CI
- [ ] unsupported input yields a diagnostic with a span, not a panic
- [ ] README status, `docs/PLAN.md`, and an ADR (if a decision) are updated
- [ ] the commit is pushed
- [ ] CI for that exact SHA is green, and the run id is in the report

## 11. Known traps

- **Windows GNU toolchain.** `rust-toolchain.toml` must not exist: `channel = "stable"`
  resolves to the msvc host and overrides the GNU default. MSRV lives in `Cargo.toml`.
- **`dlltool`.** `getrandom`/`zip` need it on `PATH` alongside its DLLs; the mingw `bin`
  directory is the reliable source, not a copied `dlltool.exe`.
- **`scratch-vm` headless.** Warnings about a missing rendering module are expected. The
  Node process must call `process.exit()` or the VM's interval keeps it alive. Do not pipe
  a long-running node process through `Select-Object -Last`; output buffers until exit.
- **Differential harness.** `diff.js` must call `vm.start()`: without it the green-flag
  threads never advance and every comparison is vacuously equal. It rewrites `control_wait`
  durations to zero so the same step count reaches the same iteration on any machine.
- **Probe lookups.** Lists live in `target.variables` with `variable.type === 'list'`;
  there is no `target.lists` collection.
- **Zip determinism.** `DateTime::default_for_write` is required; the default timestamp is
  not reproducible.
- **Formatter.** It is structural, not textual. A new node kind needs a line-start rule or
  it will format onto the previous line.

## 12. Working style

- Do not stop to ask about reversible work. Choose the recommended option, state the
  assumption, continue.
- Use the `court` skill only for decisions that are hard to reverse or that change the
  product's shape.
- Research before asserting: read the code, the VM source, or the docs. Label anything
  unverified.
- Keep the loop tight: small slice -> gate -> commit -> push -> watch -> next slice.
