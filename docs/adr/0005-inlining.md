# 0005. Inline and prune procedures

## Context

Scratch procedures cost two things: a `procedures_call` at every site, and a
`procedures_definition` script holding the body and its prototype. A one-line helper called
once is therefore more expensive than its body.

## Decision

Inline a **statement** call when all of these hold:

- the callee returns no value (`procedures_call` has no return slot),
- it is not `warp` (inlining would drop the warp scheduling guarantee),
- it is not already on the inlining stack (no recursion),
- its body contains no `return` (a `stop this script` would stop the caller).

Arguments are lowered **once** into fresh variables before the body is copied, so a
parameter read twice cannot duplicate a side effect. Expression-position calls are out of
scope: they go through the return-slot protocol.

After all bodies are emitted, any `procedures_definition` whose proccode no longer appears
in a `procedures_call` is removed together with its prototype and body, and its source-map
entries are dropped.

## Consequences

- `examples/hello.hd`: `drift` is inlined and its definition pruned. The example corpus
  drops from 119 to 108 blocks (9.2%).
- Warp and value-returning functions keep their procedure form. Both are correctness
  boundaries, not missed optimisations.
- Pruning must run after emission because calls inside other procedures are discovered
  while emitting those procedures.
- `--no-opt` disables inlining and pruning, so the A/B comparison stays honest.
