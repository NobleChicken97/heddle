# 0008. The benchmark measures executed operations in the real VM

## Context

Loop-invariant hoisting (ADR-0007) is opt-in because it makes a project larger — one
block per read — while it may make it run fewer operations. The M5 gate is a weighted cost
cut, and principle 1 says any number we print comes from a benchmark, not an assumption.
`heddle bench` could only compare static block counts; it had no way to say what a build
actually executes.

## Decision

- `tools/vm-probe/bench.js` loads a project in the real `scratch-vm`, drives runtime steps,
  and prints one JSON object: `steps`, `elapsed_ms`, `executed_blocks`, and `operators`
  (executions per opcode). `crates/heddle-vmt::bench` wraps it as `BenchTrace`.
- The harness counts with a **counter-only profiler stub**, not scratch-vm's `Profiler`.
  The built-in profiler reads `window.performance`, so it cannot run in Node; defining a
  fake `window` makes `scratch-svg-renderer` fail its DOMPurify detection. The VM only
  calls `idByName`, `frame`, `increment`, `start`, `stop` and `reportFrames`, so a small
  stub implements exactly those and accumulates counts for the whole run. `currentStepTime`
  is set directly, because `runtime.start()` is what normally initialises it and we drive
  `_step` ourselves without its interval.
- `heddle bench --vm` reports, per input, the optimised and raw block counts, executed
  blocks, and wall-clock milliseconds. `--json` also carries the per-opcode profile.
- `BenchTrace` counts are **exact only for a program whose loops terminate**: every
  iteration runs once regardless of how the scheduler splits iterations across steps. For
  an endless program, the counts are a profile of the steps requested and vary with CPU
  speed, because `stepThreads` runs as much as fits in one frame. `steps = 0` asks the
  harness to run to completion, which is the deterministic mode.
- CI asserts the hoisting trade on `examples/hoist.hd` (a `repeat 4`): static blocks grow
  9 -> 11, executed blocks fall 27 -> 26, and `operator_multiply` drops 4 -> 1.

## Why not time each opcode

scratch-vm's per-block profiler records counts, not durations, so a table of nanoseconds
per opcode cannot be read straight from a run. Calibrating weights needs either a
synthetic microbenchmark that isolates one operator per program or a regression over a
corpus; that is the cost-model slice, and this ADR stops short of claiming it.

## Consequences

- `heddle bench` stays fast and Node-free without `--vm`; `--vm` runs both builds through
  the VM and errors clearly when Node is missing.
- The size/speed trade is now observable, so the decision to enable hoisting by default is
  a measurement away rather than an opinion. Until the weights are calibrated it stays
  opt-in.
