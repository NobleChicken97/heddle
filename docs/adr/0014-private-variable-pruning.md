# 0014. Dead variables and lists are pruned only when a manifest marks them private

## Context

Dead variable elimination was attempted and reverted once: "unreferenced by a block" is not
the same as "dead". A `heddle test` runner, a probe or an external tool reads variables and
lists from the VM trace, and a declared-but-unused declaration can be intentional state.
Removing every unreferenced declaration changes observable output for every build.

The project manifest (`heddle-pkg`) is where a project can state facts the compiler cannot
infer from source. The build path already converts through `ProjectIr` and runs its passes
there, so a pruning pass has a place to run once the manifest tells it which variables and
lists are safe to remove.

## Decision

- The manifest is `heddle.json` at the project root (the first build root's directory), or
  an explicit `--manifest PATH`. Its shape is
  `{"private_variables": {"<target>": ["<variable>", ...]}, "private_lists":
  {"<target>": ["<list>", ...]}}`. Target, variable and list names are the emitted Scratch
  names (`Stage` for the global scope; a scalarised struct leaf uses its flattened name).
  Unknown keys and wrong shapes are errors, never ignored.
- A missing manifest is an empty manifest: every variable and list is public and stays,
  even when no block references it. Default behaviour is unchanged from before this pass.
- `heddle-opt::PrivateVariables` and `PrivateLists` (both `PrivateMarks` aliases) carry the
  marks into `Passes`. `prune_private_variables` and `prune_private_lists` remove a target
  declaration only when the manifest marks it private **and** no block or reporter literal
  in the whole project references its id (across targets, so a global read by a sprite
  survives — including the standalone `[13, name, id]` list-contents primitive) **and** no
  monitor names it. Unmarked declarations are always kept.
- The passes run last in `heddle_opt::run`, after hoisting, so they see the final graph.
  `PassStats::pruned_variables` and `PassStats::pruned_lists` report the counts; `heddle
  build` prints their sum as `pruned`, `heddle bench` reports the same total, and
  `heddle-opt` tests cover both the conservative default and the private removal.
- `heddle-pkg` owns the manifest text and parsing; `heddle-cli` converts a manifest into
  pass options for `build`, `run` and `test` (which all share `build_project`) and for
  `bench`, so measuring a manifest project measures the same build `heddle build` emits.
- After codegen and before the passes, every mark is checked against the emitted target and
  declaration names. A mark naming an unknown target, variable or list is an error and the
  build exits non-zero: a typo must not silently leave a declaration public. A mark naming a
  declaration that exists and is still referenced is valid and simply protects a live one.

## Consequences

- A build with no manifest is byte-identical to the previous build.
- A project that wants smaller state can mark internal scratch variables and lists private
  and have the unreferenced ones removed; a marked declaration that is still referenced
  survives.
- Tests and probes that read an unmarked variable or list keep working; a declaration that
  must stay visible to a runner simply must not be marked private.
- `crates/heddle-pkg` gains `serde_json` (already in the workspace dependency graph) for
  parsing `heddle.json`; it remains dependency-light and contains no compiler logic.
- CI proves end to end that `tests/fixtures/manifest/private.hd` loses its unreferenced
  private variable and list while the referenced private ones and the unmarked public ones
  survive, that an empty manifest keeps every declaration, and that typo'd list marks fail
  the build.
