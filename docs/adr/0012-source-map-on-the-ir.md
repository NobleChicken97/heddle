# 0012. The source map is an IR side table

## Context

`heddle build` writes `<out>.map.json`: one entry per emitted block, keyed by block id.
The map was owned by `heddle-codegen` — `SourceRef { file, span }` in a
`BTreeMap<Id, SourceRef>` the emitter filled as it pushed each block — and the CLI
serialised it *before* the IR pipeline ran. Two problems followed from that:

- The map was not part of the representation a pass operates on. Hoisting creates a store
  and a read, inlining deletes a definition's blocks, and neither could say anything about
  where a block came from: the emitter had already recorded its own table, and the pass
  only ever saw the graph.
- The map described the emitter's graph, while the file that was written described the
  post-pass graph. The two agreed only because codegen prunes its own table when it prunes
  a definition, and the one pass that runs adds blocks rather than removing them.

The end state (HANDOFF "Next slice") is for the emitter to build a graph and for the IR to
own the source map. This ADR records the first step of that: the side table moves onto
`ProjectIr` and travels through the passes.

## Decision

- `heddle-ir` owns the types: `SourceSpan { file: usize, start: u32, end: u32 }` and
  `SourceMap { blocks: BTreeMap<Id, SourceSpan> }`, with `to_json` (the same
  `{"version":1,"files":[...],"blocks":{id:[file,start,end]}}` shape, byte-identical
  output) and `insert` / `get` / `len`.
- A span is a file index and a byte range, not a `heddle_syntax::Span`, so `heddle-ir` does
  not depend on the parser to own the type.
- `ProjectIr` carries `source_map`. `from_project` leaves it empty and `to_project` ignores
  it, because `project.json` has nowhere to store a span: the table is a side table, not a
  field of the wire format. `ProjectIr` derives `PartialEq`, so a round trip that also
  carries spans compares only when the spans match.
- `heddle-codegen` re-exports the two types and fills the table as it emits, so
  `Output::map` is the IR's map. There is one source-map type in the workspace, not two
  that could drift.
- `ProjectIr::retain_sources()` drops entries whose block the graph no longer has. The CLI
  runs it after the passes, so the file that is written never names a block the project
  does not contain.
- A block a pass creates has no entry: it did not come from source, so inventing a span for
  it would be a lie. CI proves the map only names real blocks with
  `tools/vm-probe/check-map.js`, which reads the loaded project in the real VM as the oracle.

## Consequences

- The map survives a pass, so a pass can attach a span to a block it creates without the
  emitter's cooperation. Nothing uses that yet; the plumbing exists because the alternative
  is a second rewrite of the same call sites.
- The written map and the written project are now pruned together, which makes "one entry
  per emitted block" an invariant rather than a coincidence.
- Cost: `ProjectIr` gained a field, and codegen's public `SourceRef` is gone (replaced by
  `SourceSpan`). Nothing outside the workspace consumed it.
- Still open: codegen builds `heddle_sb3` blocks and only then converts, so a build still
  pays one conversion. Steps two and three of the handoff item (the emitter reads the
  graph; codegen builds one) are what remove it.
- Completed by [ADR-0013](0013-emission-builds-the-ir.md): codegen now builds `ProjectIr`
  blocks directly, so the conversion on the way in is gone.
