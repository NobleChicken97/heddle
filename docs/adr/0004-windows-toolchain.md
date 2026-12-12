# ADR-0004 — Windows toolchain: GNU target with portable mingw-w64

Status: accepted. Date: 2026-12-12.

## Context

Rust's default Windows host target is `x86_64-pc-windows-msvc`, which requires
`link.exe` from Visual Studio Build Tools. The development machine has no Visual Studio,
no Windows SDK, and the shell runs without elevation, so the MSVC toolchain cannot be
installed by the agent and `cargo build` fails at link time.

Rust's other tier-1 Windows target, `x86_64-pc-windows-gnu`, only needs a mingw-w64
toolchain, and WinLibs publishes a portable archive that requires no installer and no
administrator rights.

## Decision

Use `stable-x86_64-pc-windows-gnu` as the default toolchain on this machine, with WinLibs
mingw-w64 extracted to `~/.local/mingw64`. The linker path lives in the user-global
`~/.cargo/config.toml`, not in the repository, because it is machine-specific.

`rust-toolchain.toml` is removed. A pinned `channel = "stable"` resolves to the rustup
host triple (MSVC here), which would silently override the GNU default. The minimum
supported Rust version stays enforced by `rust-version` in `Cargo.toml`, and CI installs
its own stable toolchain.

## Consequences

- No elevation, no Visual Studio, roughly 1.5 GB of disk for the toolchain.
- Any dependency that compiles C code must build under mingw-w64. Nothing in the current
  plan does; if that changes, revisit this decision.
- Proc macros build for the GNU host, so they link with the same toolchain and need no
  extra setup.
- A contributor on Windows with MSVC can still build normally; the repository contains no
  Windows-specific configuration.

## Amendment — `dlltool` and PATH

Crates that generate import libraries (for example `getrandom`, through `windows-sys`)
make rustc invoke bare `dlltool`, which it looks up on `PATH`. The self-contained rustup
toolchain does not ship one, so the first dependency of that kind failed with
`error calling dlltool 'dlltool.exe': program not found`.

`~/.local/mingw64/bin` is therefore on the user `PATH`. Copying `dlltool.exe` into
`~/.cargo/bin` is not enough: the executable needs its own DLLs (`libintl`, `libiconv`,
`zlib`) from the same directory, and resolving them from `~/.cargo/bin` fails later, at
the import-library step.

Consequence: a fresh machine needs both the linker path in `~/.cargo/config.toml` and the
mingw `bin` directory on `PATH`. Both are machine-local and neither is committed.

## Alternatives rejected

- **MSVC Build Tools**: the conventional choice, but requires an elevated install and a
  larger footprint than the task needs.
- **Zig as linker**: smaller download, but adds an exotic dependency to the build for no
  benefit over a real mingw-w64.
- **WASI or Linux cross-compile**: produces binaries that cannot be run or tested here.
