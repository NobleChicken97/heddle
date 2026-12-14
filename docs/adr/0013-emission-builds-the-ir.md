# 0013. Emission builds the IR

## Context

ADR-0010 put the IR on the build path, but by converting a finished `Sb3` into a
`ProjectIr` and back. ADR-0012 moved the source map onto the IR and left two steps open:
the emitter should build the graph a pass rewrites, and the write boundary should be the
only thing that still sees `heddle_sb3` values.

Those two steps cannot be taken separately. A graph is built incrementally, so an emitter
that "reads" the IR without building it would have to construct `Sb3` blocks first and
convert them — which is the round trip the steps exist to remove. A partial adoption would
also leave two block representations inside one crate.

## Decision

- `heddle-codegen` constructs `heddle_ir` types directly: `Block`, `ValueRef`, `Field`,
  `Literal`, `Variable`, `ListDef` and the mutations' `Value`. Its private input helpers
  produce a `ValueRef` (`num_input`, `over_num`, `as_block`, `as_menu`,
  `broadcast_input`, …) rather than a JSON input array, and fields are `Field::Value` or
  `Field::Bound`. No codegen signature names `serde_json`; the one remaining use is
  formatting the argument-id list stored as text inside a procedure mutation.
- `heddle_sb3` stays a wire-format crate. `Output` carries a `ProjectIr` plus the asset
  bytes, `built.sb3` in the CLI is assembled with `ProjectIr::to_project()` only after the
  passes, and `Sb3` is what the zip writer consumes.
- A script is registered where it is created: the IR has no per-block `topLevel` flag, so
  `push_script` records a `Script { root, x, y }` instead of setting flags that `to_project`
  would derive.
- `TargetIr::stage()` and `TargetIr::sprite()` reproduce `heddle_sb3`'s constructors field
  for field, and a unit test compares the two so a default that drifts is caught.
- The deterministic-output gate proves the move: the example build's `.sb3` and
  `.map.json` SHA-256 are identical to the build at `8710eaf`, the first IR step.
- The representability fallback in the CLI is deleted. Codegen cannot emit an encoding the
  IR does not model, so the "passes skipped" warning no longer has a trigger.

## Consequences

- A build pays no conversion on the way in; the pass pipeline operates on the graph the
  emitter made. One conversion remains at the write boundary, where `project.json` has to
  be produced anyway.
- The IR's types caught two latently wrong encodings that JSON inputs had hidden:
  `data_addtolist` in a list initialiser and `data_itemoflist` in `xs[i] += v` both named
  the list through `inputs.LIST`; Scratch reads `fields.LIST`, so the VM crashed on
  `xs[0] += 5`. Both are fixed, with a codegen shape test and a VM test in
  `tests/fixtures/pass/kit.hd`.
- Cost: `Output` changed shape (`project` + `assets`, no `sb3` field), and the emitter's
  helpers now carry IR types. Test helpers that want the wire shape call `Output::sb3()`.
- ADR-0010's fallback clause and ADR-0012's "still open" note describe the previous
  intermediate state; this decision completes them.
