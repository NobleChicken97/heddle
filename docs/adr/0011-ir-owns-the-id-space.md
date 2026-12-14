# 0011. The IR owns the id space

## Context

Every id Heddle writes into `project.json` is derived from a name or a counter, so two builds
of one source are byte-identical (a hard invariant, proven in CI by comparing two builds).
The formulas lived in `heddle-codegen`, because the emitter was the only thing that created
blocks. The hoisting pass then needed ids of its own and invented two ad-hoc schemes
(`h{n}` for blocks, `hoist{n}` for its temporary variable), which worked but sat outside the
emitter's space: nothing could tell a pass-created block from an emitted one, and a
name-derived variable id was not available to a pass at all.

## Decision

- `heddle_ir::ids` is the one owner of the id formulas: `hash` (FNV-1a 64, lowercase hex),
  `block_id(counter)` = `hash("heddle:{counter}")`, `variable_id(target, name)`,
  `list_id(scope, name)` and `broadcast_id(name)`.
- `heddle-codegen` depends on `heddle-ir` and calls those functions instead of hashing
  inline; its local `hash_hex` and the unused per-builder `seed` are gone. Output did not
  change by a single byte (the corpus build before and after the change hashes identically).
- `ids::IdAllocator`, seeded from a project, hands out the next block id in the emitter's own
  space and skips every id the project already uses. `heddle-opt::hoist` takes one per run,
  so the blocks it inserts are indistinguishable from emitted ones and stay collision-free;
  its temporary variable takes `variable_id(target, "__heddle_hoist_{n}")`.
- Ids stay name-derived rather than random: a re-run, a re-ordered module list or a second
  pass must not renumber anything, or the source map and any differential comparison would
  drift.

## Consequences

- A pass can now create a block or a variable that is indistinguishable from an emitted one:
  the allocator and the formulas it needs exist.
- One implementation of the hash, so the emitter and the passes cannot drift apart; a golden
  test pins the FNV-1a values.
- Cost: `heddle-codegen` now depends on `heddle-ir`. That is the direction emission is
  moving — the graph type and its id space belong to the IR — so this is a step toward the
  end state rather than a new layering.
- Scope: ids are allocated by the IR, emission is not. Codegen still builds `heddle_sb3`
  blocks and the source map; moving that into `ProjectIr` remains the open slice.
