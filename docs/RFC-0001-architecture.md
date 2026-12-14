# RFC-0001 — Architecture

Status: draft. Owner: Arpan Goyal. Supersedes: nothing.

## 1. Pipeline

```
 .hd + assets
     |
 syntax      lossless CST, error recovery         -> formatter, LSP
     |
 HIR         resolve -> infer types -> infer effects -> const-eval
     |
 MIR         block graph: next/input edges, value trees, procedures
     |         ^ opt: const fold, inline, DCE, hoist, layout planner
 codegen     -> project.json -> .sb3   (+ .heddle.map)
     |
 sb3 reader  -> decompiler -> .hd      (+ block-level diff)
     |
 vmt         -> headless scratch-vm -> traces and assertions
```

Each stage is a pure function from an input value to an output value; all I/O and
caching live in `heddle-driver`, which owns the incremental query database.

## 2. Front end

`syntax` uses a hand-written recursive-descent parser over a `rowan` green tree. The CST
is lossless: every byte of source is represented, so the formatter and the LSP do not
re-parse and the compiler does not need a second representation.

Error recovery uses token-set resynchronisation: on an unexpected token, the parser
records an error, then skips until a token in the current construct's recovery set
(`}`, `;`, item keywords) and continues. Every error carries a span and a machine-
applicable fix where one is obvious.

## 3. HIR and the type system

`heddle-hir` owns modules, scopes, and symbol resolution, then performs:

- **Type inference** by unification over a small structural type language
  (`f64`, `i64`, `str`, `bool`, `list<T>`, `struct`, `enum`, `sprite`, `unit`).
- **Coercions** are explicit in the type system: `i64 -> f64` is implicit and lossless
  below 2^53; `f64 -> i64` requires a conversion function and is checked in debug builds.
- **Effect inference**, see below.
- **Const evaluation** for array sizes, layout hints, and compile-time strings.

### Effects

Every function carries an inferred effect set:

| Effect | Meaning | Consequence |
| --- | --- | --- |
| `pure` | no effects, no volatile reads | may be duplicated, hoisted, CSE'd |
| `volatile` | reads state that changes between yields | may not cross a yield point |
| `mutate` | writes sprite/global/list state | ordering matters, cannot be removed |
| `yield` | may surrender the thread | blocks inlining into a yield-free context |
| `spawn` | starts or stops threads/clones | never reordered |

A `warp fn` asserts it does not yield; the compiler proves or rejects that assertion.
This is the mechanism that makes procedure inlining sound: a call can be inlined into any
context only when its effects are a subset of the context's.

## 4. MIR

MIR is a graph of Scratch blocks:

```rust
enum Value {
    Const(Value),               // number, string, colour
    Var(VarId),
    List(ListId, Box<Value>),   // item of list
    Op(Opcode, Vec<Value>),     // a reporter
}

enum Stmt {
    Set(VarId, Value),
    Change(VarId, Value),
    If { cond: Value, then: Block, otherwise: Option<Block> },
    Loop { kind: LoopKind, body: Block },
    Call { proc: ProcId, args: Vec<Value>, warp: bool },
    Yield(YieldKind),
    Spawn(SpawnKind),
    Stop(StopKind),
}
```

`Block` is an arena-backed linked list of `Stmt`. Values are trees, matching Scratch
inputs one-to-one.

**Why not SSA.** Scratch has no registers. Any value that must be shared between two
inputs is materialised into a variable, which costs a `set` and a `get`. A classic SSA
pipeline would create temporaries eagerly and inflate output. Here, every shared value is
a *decision* the cost model makes, so `let t = expensive(); f(t, t)` is a trade, not a
default.

**What exists now.** `heddle-ir` implements the graph layer underneath the sketch above.
`ProjectIr` mirrors one `project.json` with ids preserved; `ValueRef`, `Literal` and
`Field` make the encoding of an input slot and a field explicit instead of a JSON array;
and `Script` is a root plus a canvas position, so the stack is the `next` chain. Reading is
fallible and writing is total, and every example — optimised and `--no-opt` — plus the
aggregate converts there and back to an equal project (ADR-0006). The emitter constructs
those blocks directly, so the graph a pass rewrites is the one codegen built and `Sb3` is
only assembled at the write boundary (ADR-0013). The source map is a side
table on `ProjectIr`: empty on the way in, ignored on the way out, carried through a pass,
and pruned to the graph that is actually written (ADR-0012). The `Stmt`/`Value` view
is what a pass builds by resolving ids over that graph; keeping the ids on the graph is
what lets the result be written back with its source map intact.

## 5. Data layout

Aggregate lowering is a planner, not a fixed rule:

| Layout | Condition | Representation |
| --- | --- | --- |
| `scalar` | one instance of a struct with statically known fields | one variable per field |
| `soa` | `list<Struct>` whose fields are primitive | parallel lists, shared index |
| `boxed` | dynamic or escaping values | list of lists |

Scalar lowering is recursive: nested fields become `a.b.c` variables, a sprite-level
`var v: Vec2` allocates its leaf variables on that target, a struct parameter becomes one
Scratch procedure argument per leaf (copied into local variables at procedure entry so it
is assignable), and a struct return uses one return slot per leaf.

Bounds checks are compiled in under `--debug` and omitted in `--release`, matching the
VM's behaviour of returning `""` for an out-of-range list read.

## 6. Code generation and determinism

Block IDs are derived from `(module path, source span, ordinal)`, so an unchanged source
region keeps its ID across builds. This gives reproducible `.sb3` files and makes source
maps small: the map stores block ID -> span, and the ID itself is derived, not random.

`project.json` is serialised with sorted keys and a fixed field order so diffs are stable.

## 7. Verification

- Golden tests: normalised `project.json` snapshots.
- Behavioural tests: compile, load in a headless `scratch-vm`, step a fixed timestep,
  assert on variables, lists, and sprite state.
- Instrumentation: `--instrument trace` compiles in a hidden list that records selected
  values, read back by the harness. No debug blocks in release output.
- Differential tests: a Rust semantics interpreter and the real VM run the same program;
  traces must match, which validates our model of the VM rather than our opinion of it.

## 8. Open questions

1. Does `broadcast and wait` count clones the same way it counts sprite threads?
2. Which loops yield per iteration in warp mode, and does that differ by VM version?
3. What is the actual cost ratio between a variable read and a list read?
4. Can source maps live inside `.sb3` without breaking other tools?
5. Should `i64` be a distinct runtime type or purely a static refinement of `f64`?
