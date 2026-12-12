# Standard library

Written in Heddle, not in Rust. These files are the first real corpus for the parser and
type checker, and they are intentionally written in the language we intend to ship rather
than the subset that works today.

> Syntax here is provisional until M2 settles the grammar. When the parser and these files
> disagree, the disagreement is a bug in one of them — resolve it, do not special-case it.

| Module | Status | Purpose |
| --- | --- | --- |
| `vec2.hd` | design | 2D vector; the canonical struct-lowering fixture |
| `math.hd` | design | scalar helpers over intrinsics |
| `physics.hd` | design | integration helpers; first SoA layout candidate |

`vec2.hd` matters beyond utility: `Vec2` is the type the layout planner must scalarize, and
`list<Vec2>` is the type it must pack into struct-of-arrays.
