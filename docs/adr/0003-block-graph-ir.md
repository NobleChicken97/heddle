# ADR-0003 — MIR is a block graph, not SSA

Status: accepted. Date: 2026-12-12.

## Context

Every mature compiler uses SSA for its middle end. The usual argument is that SSA makes
dataflow analyses and optimizations simple. Scratch, however, has no registers: the only
way to share a computed value between two inputs is to store it in a variable, which costs
a write, and to read it back, which costs a read. Nesting is free; sharing is not.

## Decision

MIR models Scratch directly: a graph of blocks with `next` and `input` edges. Values are
trees that map one-to-one onto Scratch reporter inputs. A shared value is an explicit
`Temporary` statement that the optimizer introduces only when the cost model says the
saving exceeds the variable traffic.

## Rationale

An SSA pipeline would insert temporaries for every multi-use value, because that is what
SSA means. On this target that is a pessimisation: `join(a, a)` becomes `set t a; join(t, t)`
— three blocks where one was needed. Optimizing that back out requires an entire pass whose
only job is to undo the IR's assumptions.

Keeping values as trees also makes code generation trivially structural: `Value::Op` becomes
an input array, `Value::Const` becomes a shadow. There is no register allocation, no
scheduling, and no phi resolution.

## Consequences

- Some analyses (available expressions, CSE) are less natural and must be expressed over
  trees.
- Duplication of a subtree is always legal for pure values and never legal across a yield
  boundary; that decision is driven by the effect system.
- The optimizer's job is explicit: decide what to share, what to duplicate, and what to
  delete, using measured costs.

## Alternatives rejected

- **SSA with a "don't materialize" flag**: reintroduces the same problem one layer down.
- **AST-level optimization only**: cannot reason about blocks, yields, or variable traffic.
