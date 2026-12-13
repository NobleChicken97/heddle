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

## Amendment: `Effects` is not an inlining input (2026-12-13)

The follow-up "the inliner should consume `Effects`" was investigated and rejected as a
no-op. Two facts, both checked rather than assumed:

- **`return` is not a caller-visible effect.** It lowers to `stop this script`, which ends
  the callee's own script, so it cannot escape a call. `Effects` models what a *call* does
  to the world (`yields / mutates / volatile / spawns`) and therefore has no field for it.
  Adding `returns` to the set would also be wrong to propagate through the call-graph
  fixpoint, since a callee's return cannot reach its caller, so it would have to be
  excluded from `merge` — a field that silently ignores the operation named after it. The
  syntax scan stays until MIR makes `return` an explicit edge, at which point the predicate
  becomes a graph query rather than a tree walk.
- **`yields` is not needed either.** scratch-vm gives every new stack frame its parent's
  `warpMode` (`src/engine/thread.js:247`) and `Sequencer.stepToProcedure` only ever sets
  that flag to `true` (`src/engine/sequencer.js:340`). A non-warp callee called from a warp
  caller therefore already runs warped, so copying its body into that caller preserves the
  schedule. The one direction that would change meaning — a `warp` callee inlined into a
  non-warp caller — is the check already in place above.

Consuming `Effects` in the inliner stays deferred until either MIR exists or an
optimisation needs a fact the current scan cannot express.
