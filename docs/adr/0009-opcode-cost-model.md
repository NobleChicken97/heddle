# 0009. A calibrated opcode cost table, and hoisting that pays for itself

## Context

Hoisting shipped opt-in because "a Scratch block costs one unit" is false, and nothing had
measured the real ratios (ADR-0007). `heddle bench --vm` counts executed blocks by opcode,
but a count cannot price a rewrite: replacing a multiply with a variable read looks like a
win on a count and can be a loss in the VM.

## Decision

- `heddle-opt::cost` carries a measured weight per opcode, in multiples of one
  `operator_add`. Unmeasured opcodes weigh one unit; the table lists what a pass can trade —
  the arithmetic in the hoisting whitelist plus variable access.
- The weights come from `heddle bench --calibrate`, which builds one baseline/test pair per
  opcode as `.sb3` bytes (no front end, no optimiser), runs each pair back to back in one
  Node process, takes the median difference over rounds, and divides by the number of
  executions. Arithmetic is chained 32 deep inside one store; a variable read feeds eight
  stores; a statement is chained eight times, so the measured block is a large share of the
  run instead of a rounding error beside the store.
- Every pair is checked before it is priced: the profiler's counts must differ by exactly
  the expected number of executions of the measured opcode and nothing else.
  `heddle bench --calibrate --check` runs that proof alone, which is what CI does — it
  depends on counts, not a clock, so it cannot flake on a shared runner.
- The hoisting pass is gated by profitability. For an expression costing `E` per iteration,
  a read costing `R`, and a store costing `S`, hoisting a loop of `n` iterations pays when
  `n * (E - R) > E + S`. A literal trip count that cannot pay is left alone; a computed
  count, `repeat until` and `forever` are treated as many iterations, because refusing them
  would silently disable the pass.
- `--hoist` stays **opt-in**. The calibrated ratios say a read costs about 2.2 arithmetic
  operations and a store about 4, so `radius * 3` (one multiply over one read) only pays
  after roughly seven iterations. Most of the example corpus loops fewer times, and the M5
  gate asks for a 30% weighted cut, which one pass on one example cannot deliver. Defaulting
  it on would change output for a benefit the corpus does not show.

## Measured weights

Measured 2026-12-14, Windows 11 x86-64, Node 26, `scratch-vm` from `tools/vm-probe`,
200,000 iterations per program, median of 5 rounds. Two runs of the command agreed within
about 10% for arithmetic and 20% for variable access.

| opcode | ns/op | weight |
| --- | --- | --- |
| `operator_add` | 35.0 | 1.00 |
| `operator_subtract` | 34.4 | 0.98 |
| `operator_multiply` | 36.2 | 1.03 |
| `operator_divide` | 39.2 | 1.12 |
| `operator_mod` | 47.3 | 1.35 |
| `data_variable` | 75.2 | 2.15 |
| `data_setvariableto` | 139.3 | 3.98 |
| `data_changevariableby` | 163.1 | 4.66 |

The surprising number is the read: `scratch-vm` looks a variable up by id and converts it
through Scratch's string-cast rules, so reading costs more than twice an add. That is the
fact the old block-count view could not see, and it is why hoisting needed a gate rather
than a switch.

## Consequences

- `examples/hoist.hd` now loops 12 times (above the ~7-iteration break-even) and asserts
  `total = 72`; CI also asserts a one-iteration loop is left untouched, in `heddle-opt`'s
  unit tests.
- The table is machine-specific. It is committed because a pass cannot depend on a benchmark
  at build time, and it only needs to rank costs, not predict nanoseconds; re-running
  `--calibrate` on another machine is how it stays honest.
- Future passes should price their trade with `heddle_opt::cost` rather than block counts.
- `tools/vm-probe/calibrate.js` exists because a profiler id cache in `scratch-vm` is
  module-scoped: a second profiler instance counts nothing, so one process and one profiler
  serve the whole calibration, with per-round snapshots for the difference.
