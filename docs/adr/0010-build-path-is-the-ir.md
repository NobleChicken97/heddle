# 0010. The build path converts through the IR

> Superseded in part by [ADR-0013](0013-emission-builds-the-ir.md): the emitter now builds
> the IR, so no conversion happens on the way in and the representability fallback is gone.

## Context

`heddle-ir` models one `project.json` as an id-addressed block graph (ADR-0006), and the
hoisting pass rewrites that graph. But the pass was reached by converting a finished `Sb3`
project, running, and converting back — and only when it actually changed something. With no
pass enabled, `build` never touched the IR at all. The IR was therefore a detour taken by one
opt-in pass, not the representation the compiler optimises; a second pass would have had to
bolt on its own round trip.

## Decision

- Every compile that produces a project — `heddle build`, and the builds behind `run`,
  `test` and `bench` — converts `Sb3 -> ProjectIr`, runs the enabled passes, and converts
  back. With no pass enabled the conversion still happens and must be an identity.
- Pass selection lives in `heddle_opt::Passes` and the fixed order in `heddle_opt::run`. The
  CLI names the pipeline, not the passes, so a new pass is one field and one call rather than
  another conversion at the call site.
- The conversion is exact, not best-effort: `ProjectIr::to_project` preserves ids, order and
  bytes, which is what keeps the source map pointing at the same blocks across a pass and
  what makes the empty pipeline a no-op.
- A project the IR cannot represent is emitted exactly as codegen made it, with a warning on
  stderr, instead of failing a build that used to succeed. Reading is fallible and writing is
  total (ADR-0006); a representability failure is an IR modelling gap, and it should degrade
  an optimisation, not break a build. No project in the corpus reaches this branch; if one
  starts to, the warning is how the gap surfaces.

## Consequences

- `build`, `run`, `test` and `bench` share one seam. A pass is a rewrite of the
  representation the build already uses.
- Every build exercises the IR read/write path, so an encoding the IR drops or reshapes
  shows up against the corpus (VM differential, decompile round trip) instead of only inside
  `heddle-ir`'s own tests.
- Cost: one in-memory conversion per build.
- Scope: the emitter still allocates block ids and the source map. This decision wires the
  IR into the path; moving emission itself into the IR is a separate slice.
