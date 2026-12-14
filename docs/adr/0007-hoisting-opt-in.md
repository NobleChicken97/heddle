# 0007. Loop-invariant hoisting is opt-in

## Context

`heddle-ir` now round-trips a project exactly, so a pass can rewrite the block graph and
hand it back. The first pass is loop-invariant hoisting: evaluate an expression once in
front of a loop and read a temporary inside it.

## Decision

- Rule: an `operator_add/subtract/multiply/divide/mod` whose two operands are literals or
  reads of variables the loop body never assigns. The loop body must contain no procedure
  call, `wait`, `wait_until`, broadcast, clone, or stop. Nested loops are fine because the
  assigned-variable scan covers the whole reachable body.
- The expression is moved, not copied: it becomes the `VALUE` of a new
  `data_setvariableto` inserted immediately before the loop, and every other use becomes a
  fresh `data_variable` read. Block sharing is avoided by minting one read per use.
- The pass is **off by default**, behind `heddle build --hoist`.

## Why opt-in

Scratch's block graph charges one block per read. Moving an expression out of a loop keeps
the expression, adds a store, and adds one read per use, so the project gets **larger** even
when it executes fewer operators. Whether that is a win depends on how many iterations run
and on the relative cost of an operator versus a variable read — and the cost model is not
calibrated yet. Turning it on by default would trade an unmeasured runtime claim for a
measured size regression.

`tools/vm-probe/diff.js` proves the rewrite preserves behaviour (`examples/hoist.hd`,
`--hoist` versus `--no-opt`, 30 steps). The size and speed trade is deferred to the cost
model slice; until then, `--hoist` is an experiment with a correctness proof.

## Consequences

- `heddle build --hoist` reports `N hoisted`.
- `heddle-opt` now depends on `heddle-ir` only; it has no knowledge of Scratch JSON.
- The example exposed a separate bug: sprite variable initialisers were never written into
  `project.json`, so every sprite variable started at 0. Literal initialisers are now
  stored; non-literal ones still wait for constant evaluation.
