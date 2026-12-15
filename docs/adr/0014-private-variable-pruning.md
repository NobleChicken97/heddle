# 0014. Dead variables are pruned only when a manifest marks them private

## Context

Dead variable elimination was attempted and reverted once: "unreferenced by a block" is not
the same as "dead". A `heddle test` runner, a probe or an external tool reads variables from
the VM trace, and a declared-but-unused variable can be intentional state. Removing every
unreferenced variable changes observable output for every build.

The project manifest (`heddle-pkg`) is where a project can state facts the compiler cannot
infer from source. The build path already converts through `ProjectIr` and runs its passes
there, so a pruning pass has a place to run once the manifest tells it which variables are
safe to remove.

## Decision

- The manifest is `heddle.json` at the project root (the first build root's directory), or
  an explicit `--manifest PATH`. Its shape is
  `{"private_variables": {"<target>": ["<variable>", ...]}}`. Target and variable names are
  the emitted Scratch names (`Stage` for the global scope; a scalarised struct leaf uses its
  flattened name). Unknown keys and wrong shapes are errors, never ignored.
- A missing manifest is an empty manifest: every variable is public and stays, even when no
  block references it. Default behaviour is unchanged from before this pass.
- `heddle-opt::PrivateVariables` carries the marks into `Passes`. `prune_private_variables`
  removes a target variable only when the manifest marks it private **and** no block in the
  whole project references its id (across targets, so a global read by a sprite survives)
  **and** no monitor names it. Unmarked variables are always kept.
- The pass runs last in `heddle_opt::run`, after hoisting, so it sees the final graph.
  `PassStats::pruned_variables` reports the count; `heddle build` prints it and
  `heddle-opt` tests cover both the conservative default and the private removal.
- `heddle-pkg` owns the manifest text and parsing; `heddle-cli` converts a manifest into
  pass options for `build`, `run` and `test` (which all share `build_project`) and for
  `bench`, so measuring a manifest project measures the same build `heddle build` emits.
- After codegen and before the passes, every mark is checked against the emitted target and
  variable names. A mark naming an unknown target or variable is an error and the build
  exits non-zero: a typo must not silently leave a variable public. A mark naming a variable
  that exists and is still referenced is valid and simply protects a live variable.

## Consequences

- A build with no manifest is byte-identical to the previous build.
- A project that wants smaller state can mark internal scratch variables private and have
  the unreferenced ones removed; a marked variable that is still referenced survives.
- Tests and probes that read an unmarked variable keep working; a variable that must stay
  visible to a runner simply must not be marked private.
- `crates/heddle-pkg` gains `serde_json` (already in the workspace dependency graph) for
  parsing `heddle.json`; it remains dependency-light and contains no compiler logic.
- CI proves end to end that `tests/fixtures/manifest/private.hd` loses its unreferenced
  private variable while the referenced private one and the unmarked public one survive, and
  that an empty manifest keeps all three.
