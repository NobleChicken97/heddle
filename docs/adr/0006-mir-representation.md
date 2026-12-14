# ADR-0006 — The MIR is `project.json` with typed values

Status: accepted. Date: 2026-12-14.

## Context

ADR-0003 fixed the shape of MIR: a graph of blocks with `next` and input edges, values as
trees over reporter inputs, no SSA. `heddle-ir` was still a doc-comment stub, and the
optimizer and the deferred loop-invariant hoisting need a representation they can rewrite.

Two representations were on the table:

- **A normalized tree.** Scripts own their bodies, a substack is a field of the block that
  owns it, values are expression trees, and block ids are generated on the way out. Passes
  read better. But writing regenerates every id, so the source map stops pointing at
  anything, and a rebuild of unchanged source is no longer byte-identical. It also has to
  know which inputs are substacks. In `project.json` a substack and a boolean reporter are
  the same shape — `[2, id]` — so that decision needs an opcode table, and a table with a
  gap in it silently restructures a program instead of failing.
- **A mirror of the wire format.** Blocks keep the ids and the edges Scratch stored, and
  only the *encoding* of a value is made explicit.

## Decision

`ProjectIr` is one `project.json` with typed values:

- `Block` keeps its id, `next`, `parent`, opcode, `inputs`, `fields`, `shadow` and
  `mutation`.
- `next` plus the input slots are the graph. Substacks, reporters and menus are addressed
  by id, exactly as Scratch stores them, so nothing has to classify an input.
- A `Script` is a root id and a canvas position. The stack is the `next` chain from that
  root, because a tree would need the opcode table rejected above.
- `ValueRef` is what an input slot holds: `Literal`, `Menu`, `Block`, or `Shadowed` (a
  reporter over the shadow it obscures). `Literal` keeps the primitive code, so a positive
  number stays positive and an angle stays an angle.
- `Field` keeps the three shapes in the wild: `["abs"]`, `["abs", null]`, and
  `["x", "v…"]`.
- Mutations, monitors, sounds, comments and variable contents are the IR's own `Value`, so
  no signature outside `heddle-ir::convert` names a `serde_json` type.
- `from_project` is fallible: an encoding the IR cannot model is a diagnostic that names
  the target, block and slot. `to_project` is total and writes ids, order and bytes back
  unchanged.

## Rationale

- **Round trips are exact, and proven.** Every example — optimised and `--no-opt` — plus
  the aggregate of all of them converts to the IR and back to an equal project. That is the
  property a substrate must have before anything is allowed to rewrite it, and it is what
  `crates/heddle-codegen/tests/ir_round_trip.rs` asserts.
- **Ids are the source map.** Keeping them means a pass can be added later without
  invalidating `heddle build`'s `.map.json`, the block-level diff, or the decompiler's
  correspondence.
- **No guessing.** The IR never decides whether `[2, id]` is a substack or a condition. The
  pass that needs to know owns the table, and a missing entry is then a diagnostic in that
  pass rather than a silent rewrite here.
- **`parent` is carried, not derived.** Heddle's emitter and scratch-blocks disagree:
  statement chains and substack entries have a `parent`, while an input reporter or a menu
  shadow does not (51 of the aggregate's 108 blocks carry one). Deriving the edge would
  rewrite a project that was read and written unchanged, buy nothing the VM reads, and make
  "round trip" mean "round trip apart from this field". `validate` instead checks the other
  direction — a `parent` that exists must name its block — so a pass that moves a block and
  forgets the back-edge is a diagnostic, not a latent editing bug.

## Consequences

- A pass that rewrites `next` or an input must also set the moved block's `parent`;
  `ProjectIr::validate` reports a back-edge whose owner does not name the block.
- Numeric literal *text* is normalised through `f64` (`"1.50"` becomes `"1.5"`). Scratch
  has no such distinction and the emitter already writes `format!("{value}")`, so this
  changes bytes only for files Heddle did not write.
- The IR owns no assets. `Sb3` keeps them keyed by `md5ext`, and a pass that renames a
  costume must rename the asset itself.
- Reading a foreign project can fail on an unknown primitive code. That is the intended
  trade: a project that is half-converted compiles to something the source never said.

## Alternatives rejected

- **Normalized tree with generated ids** — breaks the source map and byte-identical
  rebuilds, and needs an opcode table to tell a substack from a condition.
- **Keep `serde_json::Value` in the IR** — passes would depend on input-array shapes. The
  two-phase identity problem that deferred hoisting came precisely from analysing one
  representation and emitting another.
- **Derive `parent` instead of carrying it** — rewrites about half of every project's
  blocks for a field the VM does not read.
