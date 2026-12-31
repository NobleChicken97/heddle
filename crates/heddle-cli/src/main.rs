//! The `heddle` command line tool.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use heddle_codegen::{Options, Stats, compile_with};
use heddle_driver::{LineIndex, SourceFile, collect_sources, formatted};
use heddle_hir::{Source as HirSource, analyze};
use heddle_sb3::{Sb3, decompile_bytes, diff_projects};
use heddle_syntax::parse;
use heddle_vmt::Trace;

mod calibrate;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        None | Some("--version" | "-V") => {
            println!("heddle {VERSION}");
            ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("check") => cmd_check(&args[1..]),
        Some("fmt") => cmd_fmt(&args[1..]),
        Some("bench") => cmd_bench(&args[1..]),
        Some("decompile") => cmd_decompile(&args[1..]),
        Some("diff") => cmd_diff(&args[1..]),
        Some("build") => cmd_build(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("test") => cmd_test(&args[1..]),
        Some("new") => cmd_new(&args[1..]),
        Some("add") => cmd_add(&args[1..]),
        Some("lock") => cmd_lock(&args[1..]),
        Some(other) => {
            eprintln!("heddle: unknown command `{other}`");
            eprintln!("run `heddle help` for a list of commands");
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!("heddle {VERSION}");
    println!();
    println!("usage: heddle <command> [options] [paths...]");
    println!();
    println!("commands:");
    println!("  new         scaffold a project (heddle.json, src/main.hd)");
    println!("  add         add a dependency (--path <dir> or --version <req>)");
    println!("  lock        resolve dependencies into heddle.lock");
    println!("    --check   fail if heddle.lock differs from a fresh resolution");
    println!("    --manifest  project manifest (default: heddle.json in the current directory)");
    println!(
        "    --registry-dir <dir>  local registry directory (default: $HEDDLE_REGISTRY_DIR or ~/.heddle/registry)"
    );
    println!("  check       parse and type-check files, reporting diagnostics");
    println!("    --effects list each function's inferred effects");
    println!("  fmt         rewrite files in canonical format");
    println!("    --check   report files that would change, without writing");
    println!("  build       compile to an .sb3");
    println!("    --out     output path (default dist/heddle.sb3)");
    println!("    --no-opt  disable constant folding and algebraic identities");
    println!("    --hoist   evaluate loop-invariant expressions once (experimental)");
    println!("    --locked  require heddle.lock to match a fresh resolution");
    println!("    --manifest  project manifest (default: heddle.json in the source root)");
    println!(
        "    --registry-dir <dir>  local registry directory (used by build/lock/check/run/test/bench)"
    );
    println!("  run         execute a built project in the headless Scratch VM");
    println!("    --steps   runtime steps to execute (default 60)");
    println!("    --json    print the observed state as JSON");
    println!("  test        compile only the `test` blocks and run them in the VM");
    println!("    --steps   steps each test gets, overriding its declared budget");
    println!("    --filter  run only tests whose name contains this substring");
    println!("    --json    print the results as JSON");
    println!("  bench       compare optimised and unoptimised block counts");
    println!("    --vm      also run both builds in the VM and report executed operations");
    println!("    --steps   runtime steps for --vm (default 60; 0 runs to completion)");
    println!("    --calibrate   measure per-opcode cost in the real VM, then print the table");
    println!("    --check       with --calibrate: prove each pair is isolated, measure nothing");
    println!("    --iterations  loop count per calibration program (default 200000)");
    println!("    --repeat      calibration rounds per program, median kept (default 3)");
    println!("    --manifest PATH  project manifest (default: heddle.json in each root)");
    println!("    --json    print one machine-readable object per input");
    println!("  decompile   turn an .sb3 back into Heddle source");
    println!("    --out     write to a file instead of stdout");
    println!("  diff        compare two .sb3 projects structurally");
}

/// The `src/main.hd` a new project starts with: the shape of `examples/hello.hd`
/// (a sprite that says hello and drifts) plus one `test` block copied from the
/// `double` fixture shape, so `heddle check`, `build`, `run` and `test` all pass
/// on a freshly scaffolded project.
const SCAFFOLD_MAIN: &str = r#"//! A starting Heddle project. Run `heddle check .`, `heddle build .` and
//! `heddle test .` from this directory.

sprite Cat {
    costume "costume1"

    fn double(n: f64) -> f64 {
        n * 2.0
    }

    when flag {
        say("hello from heddle")
        forever {
            change_x(2.0)
            wait(0.05)
        }
    }

    test "double doubles" {
        assert_eq(double(21.0), 42.0)
    }
}
"#;

fn cmd_new(args: &[String]) -> ExitCode {
    let mut dir: Option<&String> = None;
    for arg in args {
        if arg.starts_with("--") {
            eprintln!("heddle: unknown option `{arg}`");
            return ExitCode::FAILURE;
        }
        if dir.is_some() {
            eprintln!("usage: heddle new <dir>");
            return ExitCode::FAILURE;
        }
        dir = Some(arg);
    }
    let Some(dir) = dir else {
        eprintln!("usage: heddle new <dir>");
        return ExitCode::FAILURE;
    };
    if dir.is_empty() {
        eprintln!("usage: heddle new <dir>");
        return ExitCode::FAILURE;
    }
    let dir = Path::new(dir);

    if dir.exists() {
        if !dir.is_dir() {
            eprintln!(
                "heddle: {} already exists and is not a directory",
                dir.display()
            );
            return ExitCode::FAILURE;
        }
        match fs::read_dir(dir) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    eprintln!("heddle: {} already exists and is not empty", dir.display());
                    return ExitCode::FAILURE;
                }
            }
            Err(error) => {
                eprintln!("heddle: {}: {error}", dir.display());
                return ExitCode::FAILURE;
            }
        }
    } else if let Err(error) = fs::create_dir_all(dir) {
        eprintln!("heddle: {}: {error}", dir.display());
        return ExitCode::FAILURE;
    }

    let src = dir.join("src");
    if let Err(error) = fs::create_dir_all(&src) {
        eprintln!("heddle: {}: {error}", src.display());
        return ExitCode::FAILURE;
    }
    let files = [
        (dir.join(heddle_pkg::MANIFEST_FILE), "{}\n"),
        (src.join("main.hd"), SCAFFOLD_MAIN),
    ];
    for (path, text) in &files {
        if let Err(error) = fs::write(path, text) {
            eprintln!("heddle: {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    }

    println!("created {} (heddle.json, src/main.hd)", dir.display());
    ExitCode::SUCCESS
}

/// Command `add`: record a dependency in `./heddle.json`.
///
/// Exactly one of `--path <dir>` (a path dependency; the stored path is
/// relative to the manifest directory when the dependency lives under it,
/// and the absolute verbatim-prefix-stripped path otherwise) or
/// `--version <req>` (a registry dependency on the `local` registry; the
/// constraint is validated with [`heddle_pkg::Constraint::parse`] and
/// stored as written) is required. Adding a name that is already present
/// replaces its entry.
fn cmd_add(args: &[String]) -> ExitCode {
    cmd_add_in(args, Path::new("."))
}

fn cmd_add_in(args: &[String], manifest_dir: &Path) -> ExitCode {
    let mut name: Option<String> = None;
    let mut path_arg: Option<PathBuf> = None;
    let mut version_arg: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--path" => match args.get(index + 1) {
                Some(value) => {
                    path_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --path expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--version" => match args.get(index + 1) {
                Some(value) => {
                    version_arg = Some(value.clone());
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --version expects a version requirement");
                    return ExitCode::FAILURE;
                }
            },
            other if other.starts_with("--") => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
            other => {
                if name.is_some() {
                    eprintln!("usage: heddle add <name> [--path <dir> | --version <req>]");
                    return ExitCode::FAILURE;
                }
                name = Some(other.to_owned());
            }
        }
        index += 1;
    }
    let Some(name) = name else {
        eprintln!("usage: heddle add <name> [--path <dir> | --version <req>]");
        return ExitCode::FAILURE;
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        eprintln!("heddle: invalid dependency name `{name}`");
        return ExitCode::FAILURE;
    }

    if path_arg.is_some() && version_arg.is_some() {
        eprintln!("heddle: --path and --version are mutually exclusive");
        return ExitCode::FAILURE;
    }
    if path_arg.is_none() && version_arg.is_none() {
        eprintln!("heddle: pass --path <dir> or --version <req>");
        return ExitCode::FAILURE;
    }
    if let Some(version_req) = &version_arg {
        if let Err(error) = heddle_pkg::Constraint::parse(version_req) {
            eprintln!("heddle: invalid version requirement `{version_req}`: {error}");
            return ExitCode::FAILURE;
        }
    }

    let manifest_path = manifest_dir.join(heddle_pkg::MANIFEST_FILE);
    if !manifest_path.exists() {
        eprintln!("heddle: no heddle.json in the current directory");
        return ExitCode::FAILURE;
    }
    if let Some(dep_dir) = &path_arg {
        if !dep_dir.exists() {
            eprintln!("heddle: --path {} does not exist", dep_dir.display());
            return ExitCode::FAILURE;
        }
        if !dep_dir.is_dir() {
            eprintln!("heddle: --path {} is not a directory", dep_dir.display());
            return ExitCode::FAILURE;
        }
    }

    let mut manifest = match heddle_pkg::Manifest::load(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    };
    let summary = if let Some(version_req) = &version_arg {
        manifest.set_registry_dependency(name.clone(), version_req.clone());
        format!("{version_req} (registry)")
    } else {
        let dep_dir = path_arg.as_deref().expect("checked above");
        let stored = stored_dependency_path(manifest_dir, dep_dir);
        manifest.set_dependency(name.clone(), stored.clone());
        stored.display().to_string()
    };
    if let Err(error) = fs::write(&manifest_path, manifest.to_json()) {
        eprintln!("heddle: {}: {error}", manifest_path.display());
        return ExitCode::FAILURE;
    }
    println!("added dependency `{name}` -> {summary}");
    ExitCode::SUCCESS
}

/// Command `lock`: resolve the manifest's dependencies into
/// `heddle.lock` next to the manifest.
///
/// The lockfile is a deterministic integrity record (name-ordered packages,
/// sorted file lists, an FNV-1a source digest per package); ordinary builds
/// do not require it and read path dependencies live, while `build --locked`
/// refuses a missing or stale one. With `--check` nothing is
/// written: a missing or byte-different lockfile is a failure naming the
/// added, removed and changed packages, and an identical one prints
/// `heddle.lock is up to date`.
fn cmd_lock(args: &[String]) -> ExitCode {
    cmd_lock_in(args, Path::new("."))
}

fn cmd_lock_in(args: &[String], manifest_dir: &Path) -> ExitCode {
    let mut check = false;
    let mut manifest_arg: Option<PathBuf> = None;
    let mut registry_arg: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--check" => check = true,
            "--manifest" => match args.get(index + 1) {
                Some(value) => {
                    manifest_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --manifest expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--registry-dir" => match args.get(index + 1) {
                Some(value) => {
                    registry_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --registry-dir expects a path");
                    return ExitCode::FAILURE;
                }
            },
            other if other.starts_with("--") => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
            _ => {
                eprintln!("usage: heddle lock [--check] [--manifest PATH] [--registry-dir DIR]");
                return ExitCode::FAILURE;
            }
        }
        index += 1;
    }

    let manifest_path = manifest_arg
        .clone()
        .unwrap_or_else(|| manifest_dir.join(heddle_pkg::MANIFEST_FILE));
    if !manifest_path.exists() {
        if manifest_arg.is_some() {
            eprintln!("heddle: {} does not exist", manifest_path.display());
        } else {
            eprintln!("heddle: no heddle.json in the current directory");
        }
        return ExitCode::FAILURE;
    }
    let effective_manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let manifest = match heddle_pkg::Manifest::load(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    };
    let registry_dir = registry_dir_for(registry_arg.as_deref());
    let local_registry = heddle_pkg::registry::LocalRegistry::new(registry_dir.clone());
    let lockfile = match heddle_pkg::lock::resolve(
        &manifest,
        &effective_manifest_dir,
        Some(&local_registry),
    ) {
        Ok(lockfile) => lockfile,
        Err(error) => {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    };
    let lock_path = effective_manifest_dir.join(heddle_pkg::lock::LOCK_FILE);
    let fresh = lockfile.to_json();

    if !check {
        if let Err(error) = fs::write(&lock_path, &fresh) {
            eprintln!("heddle: {}: {error}", lock_path.display());
            return ExitCode::FAILURE;
        }
        println!(
            "wrote {} ({} package(s))",
            lock_path.display(),
            lockfile.packages().len()
        );
        return ExitCode::SUCCESS;
    }

    match fs::read_to_string(&lock_path) {
        Ok(existing) if existing == fresh => {
            println!("heddle.lock is up to date");
            ExitCode::SUCCESS
        }
        Ok(existing) => {
            eprintln!("heddle: heddle.lock is out of date");
            for line in lock_diff_lines(&existing, &lockfile) {
                eprintln!("{line}");
            }
            ExitCode::FAILURE
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("heddle: heddle.lock is missing");
            for package in lockfile.packages() {
                eprintln!("  added: {}", package.name);
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("heddle: {}: {error}", lock_path.display());
            ExitCode::FAILURE
        }
    }
}

/// Concise `added:`/`removed:`/`changed:` lines comparing an existing
/// lockfile's text with a freshly resolved one, in name order within each
/// group, via the shared [`heddle_pkg::lock::differences`] helper. An
/// unparseable existing lockfile yields one explanatory line; a
/// formatting-only difference yields no lines (the caller still reports
/// the lockfile out of date, because the bytes differ).
fn lock_diff_lines(existing_text: &str, fresh: &heddle_pkg::lock::Lockfile) -> Vec<String> {
    match heddle_pkg::lock::Lockfile::parse(existing_text) {
        Ok(existing) => heddle_pkg::lock::differences(&existing, fresh),
        Err(error) => vec![format!("  existing heddle.lock: {error}")],
    }
}

/// The path written into `heddle.json` for a dependency at `dep_dir`.
///
/// Relative to `manifest_dir` when the dependency canonicalises underneath
/// it, otherwise the absolute canonical path with any Windows verbatim
/// (`\\?\`) prefix stripped so the manifest stays a usable plain path.
fn stored_dependency_path(manifest_dir: &Path, dep_dir: &Path) -> PathBuf {
    let canonical_dir = fs::canonicalize(manifest_dir).ok();
    let canonical_dep = fs::canonicalize(dep_dir).ok();
    match (canonical_dir, canonical_dep) {
        (Some(dir), Some(dep)) => match dep.strip_prefix(&dir) {
            Ok(relative) => {
                if relative.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    relative.to_path_buf()
                }
            }
            Err(_) => strip_verbatim_prefix(&dep),
        },
        _ => dep_dir.to_path_buf(),
    }
}

/// Drops a Windows verbatim path prefix (`\\?\` or `\\?\UNC\`) if present.
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{rest}"))
    } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// The directory an explicit `--manifest` path lives in, or [`manifest_root`]
/// when no manifest was named.
fn manifest_dir_for(explicit: Option<&Path>, roots: &[String]) -> PathBuf {
    match explicit {
        Some(path) => path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        None => manifest_root(roots),
    }
}

/// The local registry directory: `--registry-dir` when given, else a
/// non-empty `HEDDLE_REGISTRY_DIR`, else `~/.heddle/registry` under
/// `USERPROFILE` (Windows) or `HOME`. With no home variable at all the
/// relative `.heddle/registry` is used, which resolution then reports as
/// not found if a registry dependency actually needs it.
fn registry_dir_for(flag: Option<&Path>) -> PathBuf {
    if let Some(flag) = flag {
        return flag.to_path_buf();
    }
    if let Ok(env_dir) = std::env::var("HEDDLE_REGISTRY_DIR") {
        if !env_dir.trim().is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    match home {
        Some(home) => home.join(".heddle").join("registry"),
        None => PathBuf::from(".heddle").join("registry"),
    }
}

/// A manifest's dependency source roots as root strings, or `ExitCode::FAILURE`
/// after printing the resolution error the way `load_manifest` prints its own.
fn dependency_roots_for(
    manifest: &heddle_pkg::Manifest,
    manifest_dir: &Path,
    registry_dir: &Path,
) -> Result<Vec<String>, ExitCode> {
    heddle_driver::dependency_source_roots(manifest, manifest_dir, Some(registry_dir))
        .map(|roots| {
            roots
                .iter()
                .map(|root| root.display().to_string())
                .collect()
        })
        .map_err(|message| {
            eprintln!("heddle: {message}");
            ExitCode::FAILURE
        })
}

/// `roots` plus the manifest's dependency roots, in that order.
fn roots_with_dependencies(
    roots: &[String],
    manifest: &heddle_pkg::Manifest,
    explicit_manifest: Option<&Path>,
    registry_dir: &Path,
) -> Result<Vec<String>, ExitCode> {
    let manifest_dir = manifest_dir_for(explicit_manifest, roots);
    let mut extended = roots.to_vec();
    extended.extend(dependency_roots_for(manifest, &manifest_dir, registry_dir)?);
    Ok(extended)
}

/// The `--locked` gate for `build`: resolves a fresh lockfile for
/// `manifest` and refuses (after printing why) when `heddle.lock` next to
/// the manifest is missing, unparseable, or differs from that fresh
/// resolution. The difference lines are the shared
/// [`heddle_pkg::lock::differences`] ones, so they match `lock --check`.
fn check_locked(
    manifest: &heddle_pkg::Manifest,
    manifest_dir: &Path,
    registry_dir: &Path,
) -> Result<(), ExitCode> {
    let local_registry = heddle_pkg::registry::LocalRegistry::new(registry_dir.to_path_buf());
    let fresh = match heddle_pkg::lock::resolve(manifest, manifest_dir, Some(&local_registry)) {
        Ok(fresh) => fresh,
        Err(error) => {
            eprintln!("heddle: {error}");
            return Err(ExitCode::FAILURE);
        }
    };
    let lock_path = manifest_dir.join(heddle_pkg::lock::LOCK_FILE);
    let existing_text = match fs::read_to_string(&lock_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("heddle: heddle.lock is missing; run `heddle lock`");
            return Err(ExitCode::FAILURE);
        }
        Err(error) => {
            eprintln!("heddle: {}: {error}", lock_path.display());
            return Err(ExitCode::FAILURE);
        }
    };
    let existing = match heddle_pkg::lock::Lockfile::parse(&existing_text) {
        Ok(existing) => existing,
        Err(error) => {
            eprintln!("heddle: {error}");
            return Err(ExitCode::FAILURE);
        }
    };
    if existing_text != fresh.to_json() {
        eprintln!("heddle: heddle.lock is out of date");
        for line in heddle_pkg::lock::differences(&existing, &fresh) {
            eprintln!("{line}");
        }
        return Err(ExitCode::FAILURE);
    }
    Ok(())
}

fn cmd_build(args: &[String]) -> ExitCode {
    let mut out = PathBuf::from("dist/heddle.sb3");
    let mut optimize = true;
    let mut hoist = false;
    let mut locked = false;
    let mut manifest_path = None;
    let mut registry_arg: Option<PathBuf> = None;
    let mut roots = Vec::new();
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--registry-dir" => match args.get(index + 1) {
                Some(value) => {
                    registry_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --registry-dir expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--out" | "-o" => match args.get(index + 1) {
                Some(value) => {
                    out = PathBuf::from(value);
                    index += 1;
                }
                None => {
                    eprintln!("heddle: {} expects a path", args[index]);
                    return ExitCode::FAILURE;
                }
            },
            "--manifest" => match args.get(index + 1) {
                Some(value) => {
                    manifest_path = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --manifest expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--no-opt" => optimize = false,
            "--hoist" => hoist = true,
            "--locked" => locked = true,
            other => roots.push(other.to_owned()),
        }
        index += 1;
    }

    let manifest = match load_manifest(manifest_path.as_deref(), &roots) {
        Ok(manifest) => manifest,
        Err(code) => return code,
    };
    let registry_dir = registry_dir_for(registry_arg.as_deref());
    // The lockfile gate runs before any compilation or output, so a failed
    // `--locked` build never writes a partial project.
    if locked {
        let manifest_dir = manifest_dir_for(manifest_path.as_deref(), &roots);
        if let Err(code) = check_locked(&manifest, &manifest_dir, &registry_dir) {
            return code;
        }
    }
    let roots =
        match roots_with_dependencies(&roots, &manifest, manifest_path.as_deref(), &registry_dir) {
            Ok(roots) => roots,
            Err(code) => return code,
        };
    let passes = passes_from_manifest(&manifest, hoist);
    let built = match build_project(&roots, optimize, false, None, passes) {
        Ok(built) => built,
        Err(code) => return code,
    };

    if let Some(parent) = out.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(error) = built.sb3.write(&out) {
        eprintln!("{}: {error}", out.display());
        return ExitCode::FAILURE;
    }

    let map_path = PathBuf::from(format!("{}.map.json", out.display()));
    if let Err(error) = fs::write(&map_path, &built.map_json) {
        eprintln!("{}: {error}", map_path.display());
        return ExitCode::FAILURE;
    }

    println!(
        "wrote {} ({} blocks, {} targets; {} folded, {} simplified, {} inlined, {} hoisted, {} pruned)",
        out.display(),
        built.blocks,
        built.sb3.project.targets.len(),
        built.stats.folded,
        built.stats.simplified,
        built.stats.inlined,
        built.hoisted,
        built.pruned
    );
    ExitCode::SUCCESS
}

/// A compiled project, before anything is written to disk.
struct Built {
    /// The project, ready to write.
    sb3: Sb3,
    /// The source map, already serialised.
    map_json: String,
    /// Number of blocks emitted.
    blocks: usize,
    /// What the optimizer did.
    stats: Stats,
    /// Expressions moved out of loops by the IR pass.
    hoisted: u64,
    /// Private variables and lists dropped by the IR pass.
    pruned: u64,
    /// The `test` blocks, in source order.
    tests: Vec<TestSpec>,
}

/// Loads the project manifest for `roots`.
///
/// An explicit `--manifest` path must exist and parse. Without one, `heddle.json` is read
/// from the source root (the first root's directory) when present; a missing file means an
/// empty manifest, which keeps every variable public.
fn load_manifest(
    explicit: Option<&Path>,
    roots: &[String],
) -> Result<heddle_pkg::Manifest, ExitCode> {
    let result = match explicit {
        Some(path) => heddle_pkg::Manifest::load(path),
        None => {
            let dir = manifest_root(roots);
            heddle_pkg::Manifest::discover(&dir)
        }
    };
    result.map_err(|error| {
        eprintln!("heddle: {error}");
        ExitCode::FAILURE
    })
}

/// The directory a build looks in for `heddle.json` when no manifest was named.
fn manifest_root(roots: &[String]) -> PathBuf {
    match roots.first().map(Path::new) {
        Some(path) if path.is_dir() => path.to_path_buf(),
        Some(path) => path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        None => PathBuf::from("."),
    }
}

/// Builds the IR pass configuration from a manifest.
fn passes_from_manifest(manifest: &heddle_pkg::Manifest, hoist: bool) -> heddle_opt::Passes {
    heddle_driver::passes_from_manifest(manifest, hoist)
}

/// Manifest marks that name no target, variable or list in the compiled project.
///
/// A typo in `private_variables` or `private_lists` must not silently leave a declaration
/// public, so every mark is checked against the emitted targets and their declared names.
fn unknown_manifest_marks(
    project: &heddle_ir::ProjectIr,
    passes: &heddle_opt::Passes,
) -> Vec<String> {
    heddle_driver::unknown_manifest_marks(project, passes)
}

/// One `test` block as the runner needs it: what to report and how long it may run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TestSpec {
    /// The name the test records in `heddle_tests_run`.
    name: String,
    /// Steps the test declared with `steps N`, or `None` for the default.
    steps: Option<u32>,
}

/// The tests this run will execute, in declared order.
///
/// Filters by the same predicate [`heddle_codegen`] uses, so the expected names and the
/// step budget always describe exactly the tests the compiled project contains.
#[cfg(test)]
fn select_tests(tests: &[heddle_hir::TestDef], filter: Option<&str>) -> Vec<TestSpec> {
    tests
        .iter()
        .filter(|test| heddle_codegen::test_matches_filter(&test.name, filter))
        .map(|test| TestSpec {
            name: test.name.clone(),
            steps: test.steps,
        })
        .collect()
}

/// Collects, analyses and compiles sources into a project without writing anything.
///
/// Diagnostics are printed here so `build`, `run` and `test` report them identically;
/// callers only decide what to do with a finished project or exit on the returned code.
/// `test_mode` compiles only the `test` blocks and the assertion harness.
/// `test_filter` keeps only the tests whose name contains that substring before anything is
/// compiled, so a filtered run executes the matching tests and nothing else.
fn build_project(
    roots: &[String],
    optimize: bool,
    test_mode: bool,
    test_filter: Option<&str>,
    passes: heddle_opt::Passes,
) -> Result<Built, ExitCode> {
    let files = match collect(roots) {
        Ok(files) => files,
        Err(message) => {
            eprintln!("heddle: {message}");
            return Err(ExitCode::FAILURE);
        }
    };
    if files.is_empty() {
        eprintln!("heddle: no .hd files found");
        return Err(ExitCode::FAILURE);
    }

    let mut sources = Vec::new();
    for path in &files {
        match SourceFile::read(path) {
            Ok(file) => sources.push(file),
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                return Err(ExitCode::FAILURE);
            }
        }
    }

    let built = match heddle_driver::build_sources(
        &sources,
        &heddle_driver::BuildOptions {
            optimize,
            test_mode,
            test_filter: test_filter.map(str::to_owned),
            passes,
        },
    ) {
        Ok(built) => built,
        Err(heddle_driver::BuildError::Diagnostics(diagnostics)) => {
            for diagnostic in &diagnostics {
                let text = sources
                    .iter()
                    .find(|file| file.path == diagnostic.path)
                    .map_or("", |file| file.text.as_str());
                println!("{}", diagnostic.render(text));
            }
            return Err(ExitCode::FAILURE);
        }
        Err(heddle_driver::BuildError::Messages(messages)) => {
            for message in &messages {
                eprintln!("heddle: {message}");
            }
            return Err(ExitCode::FAILURE);
        }
    };

    Ok(Built {
        sb3: built.sb3,
        map_json: built.map_json,
        blocks: built.blocks,
        stats: built.stats,
        hoisted: built.hoisted,
        pruned: built.pruned,
        tests: built
            .tests
            .into_iter()
            .map(|test| TestSpec {
                name: test.name,
                steps: test.steps,
            })
            .collect(),
    })
}

/// Runs the IR pipeline over a compiled project and returns what the passes changed, plus
/// the source map that describes the graph the pipeline emitted.
///
/// The emitter builds the IR directly, so there is nothing to convert on the way in and no
/// fallback for a project the IR cannot represent: the graph a pass rewrites is the graph
/// codegen made. The source map travels on the IR rather than beside it, so a pass can
/// attach a span to a block it creates; after the passes the table is pruned to the blocks
/// that survived, which keeps "one entry per emitted block" true of the file that is written.
fn optimize_ir(
    project: &mut heddle_ir::ProjectIr,
    passes: heddle_opt::Passes,
) -> (heddle_opt::PassStats, heddle_ir::SourceMap) {
    heddle_driver::optimize_ir(project, passes)
}

/// Command `run`: execute a project and report what the VM observed.
fn cmd_run(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut steps = heddle_vmt::DEFAULT_STEPS;
    let mut json = false;
    let mut registry_arg: Option<PathBuf> = None;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--registry-dir" => match args.get(index + 1) {
                Some(value) => {
                    registry_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --registry-dir expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--steps" | "-n" => match args.get(index + 1).map(|value| value.parse::<u32>()) {
                Some(Ok(parsed)) => {
                    steps = parsed;
                    index += 1;
                }
                Some(Err(_)) => {
                    eprintln!("heddle: --steps expects a whole number of runtime steps");
                    return ExitCode::FAILURE;
                }
                None => {
                    eprintln!("heddle: --steps expects a value");
                    return ExitCode::FAILURE;
                }
            },
            "--json" => json = true,
            other if !other.starts_with('-') => input = Some(PathBuf::from(other)),
            other => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
        }
        index += 1;
    }

    let Some(input) = input else {
        eprintln!("usage: heddle run <file.sb3|file.hd> [--steps N] [--json]");
        return ExitCode::FAILURE;
    };

    let registry_dir = registry_dir_for(registry_arg.as_deref());
    let project = match project_bytes(&input, &registry_dir) {
        Ok(bytes) => bytes,
        Err(code) => return code,
    };

    let trace = match heddle_vmt::run(&project, steps) {
        Ok(trace) => trace,
        Err(error) => {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    };

    if json {
        return match trace.to_json() {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("heddle: {error}");
                ExitCode::FAILURE
            }
        };
    }

    print_trace(&trace);
    ExitCode::SUCCESS
}

/// The bytes to run: an `.sb3` is read as-is, Heddle source is compiled first.
///
/// Source is compiled from the file's parent directory, which is exactly what
/// `heddle build <dir>` compiles, so `run` executes the project `build` would produce.
fn project_bytes(path: &Path, registry_dir: &Path) -> Result<Vec<u8>, ExitCode> {
    let extension = path.extension().and_then(|extension| extension.to_str());

    if extension == Some("sb3") {
        return fs::read(path).map_err(|error| {
            eprintln!("{}: {error}", path.display());
            ExitCode::FAILURE
        });
    }

    let root = if path.is_dir() {
        path
    } else if extension == Some("hd") {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    } else {
        eprintln!(
            "heddle: `{}` is not a directory, an .hd file or an .sb3 project",
            path.display()
        );
        return Err(ExitCode::FAILURE);
    };

    let roots = vec![root.display().to_string()];
    let manifest = load_manifest(None, &roots)?;
    let roots = roots_with_dependencies(&roots, &manifest, None, registry_dir)?;
    let passes = passes_from_manifest(&manifest, false);
    let built = build_project(&roots, true, false, None, passes)?;
    built.sb3.to_bytes().map_err(|error| {
        eprintln!("heddle: could not encode the project: {error}");
        ExitCode::FAILURE
    })
}

/// Prints a trace the way a human reads it: one target at a time.
fn print_trace(trace: &Trace) {
    if trace.targets.is_empty() {
        println!("no targets");
        return;
    }

    for (name, target) in &trace.targets {
        println!("{name}");
        for (variable, value) in &target.variables {
            println!("  {variable} = {value}");
        }
        for (list, values) in &target.lists {
            println!("  {list} = [{}]", values.join(", "));
        }
        println!(
            "  position ({}, {}), direction {}",
            target.x, target.y, target.direction
        );
    }
}

/// The outcome of a test run, derived from the VM trace.
#[derive(Debug, Default, PartialEq, Eq)]
struct TestReport {
    /// Tests that ran and recorded no failure.
    passed: Vec<String>,
    /// Tests that ran but recorded at least one failed assertion.
    failed: Vec<String>,
    /// Tests declared in source that never started.
    missed: Vec<String>,
    /// Failure entries that name no declared test.
    ///
    /// These are never silently dropped: a run with any of them is not green, because a
    /// recorded failure that cannot be attributed still means the code is wrong.
    unattributed: Vec<String>,
    /// Recorded failure entries per failed test, joined for the JSON report.
    ///
    /// The human output prints the raw entries; the machine report needs them attached to
    /// the test they name, so a consumer never has to parse a log line.
    messages: std::collections::BTreeMap<String, String>,
}

/// Reads the harness lists out of a trace.
///
/// `expected` is the list of `test` block names the source declared. A test that never
/// appears in `heddle_tests_run` is reported as missed, not passed, so a test that crashes
/// or loops forever cannot pass silently. Failure entries are attributed by their `"name: "`
/// prefix; one that matches no declared test is reported as unattributed and fails the run.
fn interpret_tests(expected: &[String], trace: &Trace) -> TestReport {
    let stage = trace.targets.get("Stage [stage]");
    let ran: std::collections::BTreeSet<String> = stage
        .and_then(|target| target.lists.get("heddle_tests_run"))
        .map(|names| names.iter().cloned().collect())
        .unwrap_or_default();
    let entries: Vec<String> = stage
        .and_then(|target| target.lists.get("heddle_tests_failed"))
        .cloned()
        .unwrap_or_default();

    let mut attributed: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut unattributed = Vec::new();
    for entry in entries {
        match entry.split_once(": ") {
            Some((name, _)) if expected.iter().any(|candidate| candidate == name) => {
                attributed.entry(name.to_owned()).or_default().push(entry);
            }
            _ => unattributed.push(entry),
        }
    }

    let mut report = TestReport::default();
    for name in expected {
        if !ran.contains(name) {
            report.missed.push(name.clone());
        } else if let Some(entries) = attributed.get(name) {
            report.failed.push(name.clone());
            report.messages.insert(name.clone(), entries.join("; "));
        } else {
            report.passed.push(name.clone());
        }
    }
    report.unattributed = unattributed;
    report
}

impl TestReport {
    /// Machine-readable form of the report, for CI that should not scrape human output.
    ///
    /// The shape is `{total, passed, failed, missed, steps, tests: [{name, ok, message}],
    /// unattributed}`. `total` counts declared tests, so `passed + failed + missed == total`.
    /// A missed test is `ok: false` with `message: "did not run"`: it did not pass, and a
    /// consumer that only looks at `ok` must not read it as green.
    fn to_json(&self, steps: u32) -> String {
        let mut tests =
            Vec::with_capacity(self.passed.len() + self.failed.len() + self.missed.len());
        for name in &self.passed {
            tests.push(format!(
                "{{\"name\":{},\"ok\":true,\"message\":null}}",
                json_string(name)
            ));
        }
        for name in &self.failed {
            let message = self
                .messages
                .get(name)
                .map_or_else(|| "null".to_owned(), |message| json_string(message));
            tests.push(format!(
                "{{\"name\":{},\"ok\":false,\"message\":{message}}}",
                json_string(name)
            ));
        }
        for name in &self.missed {
            tests.push(format!(
                "{{\"name\":{},\"ok\":false,\"message\":\"did not run\"}}",
                json_string(name)
            ));
        }

        let unattributed: Vec<String> = self
            .unattributed
            .iter()
            .map(|entry| json_string(entry))
            .collect();
        format!(
            "{{\"total\":{},\"passed\":{},\"failed\":{},\"missed\":{},\"steps\":{},\"tests\":[{}],\"unattributed\":[{}]}}",
            self.passed.len() + self.failed.len() + self.missed.len(),
            self.passed.len(),
            self.failed.len(),
            self.missed.len(),
            steps,
            tests.join(","),
            unattributed.join(",")
        )
    }
}

/// Encodes one string as a JSON string literal, including the surrounding quotes.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Runtime steps to give a test run.
///
/// The tests run one after another, so the VM's single step counter covers the whole
/// chain: the run length is the sum of the declared budgets, and `--steps` replaces every
/// budget with one value. A test that declares nothing gets [`heddle_vmt::DEFAULT_STEPS`],
/// and the run always gets at least one step so the VM has something to execute.
fn run_steps(step_override: Option<u32>, tests: &[TestSpec]) -> u32 {
    let total = match step_override {
        Some(steps) => steps.saturating_mul(u32::try_from(tests.len()).unwrap_or(u32::MAX)),
        None => tests.iter().fold(0_u32, |total, test| {
            total.saturating_add(test.steps.unwrap_or(heddle_vmt::DEFAULT_STEPS))
        }),
    };
    total.max(1)
}

/// Command `test`: compile only the `test` blocks and run them in the headless VM.
fn cmd_test(args: &[String]) -> ExitCode {
    let mut step_override: Option<u32> = None;
    let mut filter: Option<String> = None;
    let mut json = false;
    let mut registry_arg: Option<PathBuf> = None;
    let mut roots: Vec<String> = Vec::new();
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--registry-dir" => match args.get(index + 1) {
                Some(value) => {
                    registry_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --registry-dir expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--steps" | "-n" => match args.get(index + 1).map(|value| value.parse::<u32>()) {
                Some(Ok(parsed)) => {
                    step_override = Some(parsed);
                    index += 1;
                }
                Some(Err(_)) => {
                    eprintln!("heddle: --steps expects a whole number of runtime steps");
                    return ExitCode::FAILURE;
                }
                None => {
                    eprintln!("heddle: --steps expects a value");
                    return ExitCode::FAILURE;
                }
            },
            "--filter" | "-f" => match args.get(index + 1) {
                Some(value) => {
                    filter = Some(value.clone());
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --filter expects a substring of a test name");
                    return ExitCode::FAILURE;
                }
            },
            "--json" => json = true,
            other if !other.starts_with('-') => roots.push(other.to_owned()),
            other => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
        }
        index += 1;
    }

    if roots.is_empty() {
        eprintln!("usage: heddle test <path...> [--steps N] [--filter TEXT] [--json]");
        return ExitCode::FAILURE;
    }

    let manifest = match load_manifest(None, &roots) {
        Ok(manifest) => manifest,
        Err(code) => return code,
    };
    let registry_dir = registry_dir_for(registry_arg.as_deref());
    let roots = match roots_with_dependencies(&roots, &manifest, None, &registry_dir) {
        Ok(roots) => roots,
        Err(code) => return code,
    };
    let passes = passes_from_manifest(&manifest, false);
    let built = match build_project(&roots, true, true, filter.as_deref(), passes) {
        Ok(built) => built,
        Err(code) => return code,
    };

    if built.tests.is_empty() {
        println!("no tests found");
        return ExitCode::SUCCESS;
    }

    let bytes = match built.sb3.to_bytes() {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("heddle: could not encode the project: {error}");
            return ExitCode::FAILURE;
        }
    };

    let steps = run_steps(step_override, &built.tests);
    let trace = match heddle_vmt::run(&bytes, steps) {
        Ok(trace) => trace,
        Err(error) => {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    };

    let names: Vec<String> = built.tests.iter().map(|test| test.name.clone()).collect();
    let report = interpret_tests(&names, &trace);
    if json {
        println!("{}", report.to_json(steps));
    } else {
        println!(
            "running {} test{} in {steps} steps, one after another",
            built.tests.len(),
            if built.tests.len() == 1 { "" } else { "s" }
        );
        for name in &report.passed {
            println!("  ok    {name}");
        }
        for name in &report.failed {
            println!("  FAIL  {name}");
        }
        for name in &report.missed {
            println!("  MISS  {name} (did not run)");
        }
        for entry in &report.unattributed {
            println!("  FAIL  (no test named) {entry}");
        }
        if let Some(entries) = trace
            .targets
            .get("Stage [stage]")
            .and_then(|stage| stage.lists.get("heddle_tests_failed"))
        {
            for entry in entries {
                println!("        {entry}");
            }
        }

        println!(
            "ran {} of {}: {} passed, {} failed, {} missed, {} unattributed",
            report.passed.len() + report.failed.len(),
            built.tests.len(),
            report.passed.len(),
            report.failed.len(),
            report.missed.len(),
            report.unattributed.len()
        );
    }

    if report.failed.is_empty() && report.missed.is_empty() && report.unattributed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_bench(args: &[String]) -> ExitCode {
    let mut roots: Vec<String> = Vec::new();
    let mut run_vm = false;
    let mut json = false;
    let mut steps = heddle_vmt::DEFAULT_STEPS;
    let mut calibrate = false;
    let mut check = false;
    let mut iterations = 200_000;
    let mut repeats = 3;
    let mut manifest_path = None;
    let mut registry_arg: Option<PathBuf> = None;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--registry-dir" => match args.get(index + 1) {
                Some(value) => {
                    registry_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --registry-dir expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--vm" => run_vm = true,
            "--json" => json = true,
            "--calibrate" => calibrate = true,
            "--check" => check = true,
            "--manifest" => match args.get(index + 1) {
                Some(value) => {
                    manifest_path = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --manifest expects a path");
                    return ExitCode::FAILURE;
                }
            },
            "--iterations" | "--repeat" => {
                let option = args[index].clone();
                match args.get(index + 1).map(|value| value.parse::<u32>()) {
                    Some(Ok(parsed)) if parsed > 0 => {
                        if option == "--iterations" {
                            iterations = parsed;
                        } else {
                            repeats = parsed;
                        }
                        index += 1;
                    }
                    _ => {
                        eprintln!("heddle: {option} expects a whole number greater than zero");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--steps" | "-n" => match args.get(index + 1).map(|value| value.parse::<u32>()) {
                Some(Ok(parsed)) => {
                    steps = parsed;
                    index += 1;
                }
                Some(Err(_)) => {
                    eprintln!("heddle: --steps expects a whole number of runtime steps");
                    return ExitCode::FAILURE;
                }
                None => {
                    eprintln!("heddle: --steps expects a value");
                    return ExitCode::FAILURE;
                }
            },
            other if other.starts_with('-') => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
            other => roots.push(other.to_owned()),
        }
        index += 1;
    }

    if calibrate {
        return cmd_calibrate(iterations, repeats, json, check);
    }

    if check {
        eprintln!("heddle: --check only applies to --calibrate");
        return ExitCode::FAILURE;
    }

    if roots.is_empty() {
        roots = vec!["std".to_owned(), "examples".to_owned()];
    }

    let mut rows: Vec<BenchRow> = Vec::new();

    for root in &roots {
        let mut files = match collect_sources(root) {
            Ok(files) => files,
            Err(error) => {
                eprintln!("heddle: {root}: {error}");
                return ExitCode::FAILURE;
            }
        };
        if files.is_empty() {
            eprintln!("heddle: {root}: no .hd files");
            continue;
        }

        let manifest = match load_manifest(manifest_path.as_deref(), std::slice::from_ref(root)) {
            Ok(manifest) => manifest,
            Err(code) => return code,
        };
        let manifest_dir = manifest_dir_for(manifest_path.as_deref(), std::slice::from_ref(root));
        let registry_dir = registry_dir_for(registry_arg.as_deref());
        let dep_roots = match heddle_driver::dependency_source_roots(
            &manifest,
            &manifest_dir,
            Some(&registry_dir),
        ) {
            Ok(roots) => roots,
            Err(message) => {
                eprintln!("heddle: {message}");
                return ExitCode::FAILURE;
            }
        };
        for dep_root in &dep_roots {
            match collect_sources(dep_root) {
                Ok(mut dep_files) => files.append(&mut dep_files),
                Err(error) => {
                    eprintln!("heddle: {}: {error}", dep_root.display());
                    return ExitCode::FAILURE;
                }
            }
        }
        files.sort();
        files.dedup();

        let mut sources = Vec::with_capacity(files.len());
        for path in &files {
            match SourceFile::read(path) {
                Ok(file) => sources.push(file),
                Err(error) => {
                    eprintln!("{}: {error}", path.display());
                    return ExitCode::FAILURE;
                }
            }
        }

        let hir_sources: Vec<HirSource<'_>> = sources
            .iter()
            .map(|file| HirSource {
                path: file.path.to_str().unwrap_or("?"),
                text: &file.text,
            })
            .collect();
        let analysis = analyze(&hir_sources);
        if !analysis.diagnostics.is_empty() {
            for diagnostic in &analysis.diagnostics {
                let file = &sources[diagnostic.file];
                let (line, column) =
                    LineIndex::new(&file.text).line_col(&file.text, diagnostic.span.start());
                println!(
                    "{}:{line}:{column}: error: {}",
                    file.path.display(),
                    diagnostic.message
                );
            }
            return ExitCode::FAILURE;
        }

        let parses: Vec<heddle_syntax::Parse> =
            sources.iter().map(|file| parse(&file.text)).collect();
        let mut optimised = compile_with(
            &analysis.project,
            &parses,
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        let raw = compile_with(
            &analysis.project,
            &parses,
            Options {
                optimize: false,
                test_mode: false,
                test_filter: None,
            },
        );
        if !optimised.diagnostics.is_empty() {
            eprintln!("heddle: {root}: code generation failed");
            return ExitCode::FAILURE;
        }

        let passes = passes_from_manifest(&manifest, true);
        let unknown = unknown_manifest_marks(&optimised.project, &passes);
        if !unknown.is_empty() {
            for message in &unknown {
                eprintln!("heddle: {root}: {message}");
            }
            return ExitCode::FAILURE;
        }
        let (pass_stats, _) = optimize_ir(&mut optimised.project, passes);
        let hoisted = pass_stats.hoisted;
        let pruned = pass_stats.pruned_variables + pass_stats.pruned_lists;
        let optimised_blocks = optimised.project.block_count();

        let (optimised_vm, raw_vm) = if run_vm {
            let opt_bytes = match (Sb3 {
                project: optimised.project.to_project(),
                assets: optimised.assets.clone(),
            })
            .to_bytes()
            {
                Ok(bytes) => bytes,
                Err(error) => {
                    eprintln!("heddle: {root}: could not encode the project: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let raw_bytes = match (Sb3 {
                project: raw.project.to_project(),
                assets: raw.assets.clone(),
            })
            .to_bytes()
            {
                Ok(bytes) => bytes,
                Err(error) => {
                    eprintln!("heddle: {root}: could not encode the raw project: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let optimised_bench = match heddle_vmt::bench(&opt_bytes, steps) {
                Ok(bench) => bench,
                Err(error) => {
                    eprintln!("heddle: {root}: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let raw_bench = match heddle_vmt::bench(&raw_bytes, steps) {
                Ok(bench) => bench,
                Err(error) => {
                    eprintln!("heddle: {root}: {error}");
                    return ExitCode::FAILURE;
                }
            };
            (Some(optimised_bench), Some(raw_bench))
        } else {
            (None, None)
        };

        rows.push(BenchRow {
            input: root.clone(),
            blocks: optimised_blocks,
            raw_blocks: raw.blocks,
            folded: optimised.stats.folded,
            simplified: optimised.stats.simplified,
            hoisted,
            pruned,
            optimised: optimised_vm,
            raw: raw_vm,
        });
    }

    if json {
        print_bench_json(&rows);
        return ExitCode::SUCCESS;
    }

    if run_vm {
        print_bench_vm_table(&rows);
    } else {
        print_bench_table(&rows);
    }

    ExitCode::SUCCESS
}

/// Runs the calibration corpus and prints the weights, or verifies the corpus.
fn cmd_calibrate(iterations: u32, repeats: u32, json: bool, check: bool) -> ExitCode {
    if check {
        let verified = match calibrate::verify(iterations) {
            Ok(verified) => verified,
            Err(error) => {
                eprintln!("heddle: {error}");
                return ExitCode::FAILURE;
            }
        };
        let printed = if json {
            calibrate::print_verification_json(&verified, iterations)
        } else {
            calibrate::print_verification(&verified, iterations);
            Ok(())
        };
        if let Err(error) = printed {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    let rows = match calibrate::measure(iterations, repeats) {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    };

    if json {
        if let Err(error) = calibrate::print_json(&rows, iterations, repeats) {
            eprintln!("heddle: {error}");
            return ExitCode::FAILURE;
        }
    } else {
        calibrate::print_table(&rows, iterations, repeats);
    }
    ExitCode::SUCCESS
}

/// One row of `heddle bench`: the static block counts and, with `--vm`, the measured work.
struct BenchRow {
    input: String,
    blocks: usize,
    raw_blocks: usize,
    folded: u64,
    simplified: u64,
    hoisted: u64,
    pruned: u64,
    optimised: Option<heddle_vmt::BenchTrace>,
    raw: Option<heddle_vmt::BenchTrace>,
}

impl BenchRow {
    /// Percentage of blocks saved against the unoptimised build, rounded as printed.
    fn saved(&self) -> f64 {
        if self.raw_blocks == 0 {
            0.0
        } else {
            100.0 * (1.0 - self.blocks as f64 / self.raw_blocks as f64)
        }
    }
}

fn totals(rows: &[BenchRow], pick: impl Fn(&BenchRow) -> usize) -> usize {
    rows.iter().map(pick).sum()
}

fn print_bench_table(rows: &[BenchRow]) {
    println!(
        "{:<24} {:>8} {:>8} {:>8} {:>7} {:>8}",
        "input", "blocks", "raw", "saved", "folded", "simple"
    );
    for row in rows {
        println!(
            "{:<24} {:>8} {:>8} {:>7.1}% {:>7} {:>8}",
            row.input,
            row.blocks,
            row.raw_blocks,
            row.saved(),
            row.folded,
            row.simplified
        );
    }

    if rows.len() > 1 {
        let blocks = totals(rows, |row| row.blocks);
        let raw = totals(rows, |row| row.raw_blocks);
        let saved = if raw == 0 {
            0.0
        } else {
            100.0 * (1.0 - blocks as f64 / raw as f64)
        };
        println!(
            "{:<24} {:>8} {:>8} {:>7.1}% {:>7} {:>8}",
            "total",
            blocks,
            raw,
            saved,
            totals(rows, |row| row.folded as usize),
            totals(rows, |row| row.simplified as usize)
        );
    }
}

fn print_bench_vm_table(rows: &[BenchRow]) {
    println!(
        "{:<24} {:>8} {:>8} {:>7} {:>11} {:>11} {:>8} {:>8}",
        "input", "blocks", "raw", "saved", "exec", "raw-exec", "ms", "raw-ms"
    );
    for row in rows {
        let exec = row
            .optimised
            .as_ref()
            .map_or(0, |bench| bench.executed_blocks);
        let raw_exec = row.raw.as_ref().map_or(0, |bench| bench.executed_blocks);
        let ms = row.optimised.as_ref().map_or(0.0, |bench| bench.elapsed_ms);
        let raw_ms = row.raw.as_ref().map_or(0.0, |bench| bench.elapsed_ms);
        println!(
            "{:<24} {:>8} {:>8} {:>6.1}% {:>11} {:>11} {:>8.1} {:>8.1}",
            row.input,
            row.blocks,
            row.raw_blocks,
            row.saved(),
            exec,
            raw_exec,
            ms,
            raw_ms
        );
    }

    if rows.len() > 1 {
        let blocks = totals(rows, |row| row.blocks);
        let raw = totals(rows, |row| row.raw_blocks);
        let saved = if raw == 0 {
            0.0
        } else {
            100.0 * (1.0 - blocks as f64 / raw as f64)
        };
        let exec = totals(rows, |row| {
            row.optimised
                .as_ref()
                .map_or(0, |bench| bench.executed_blocks as usize)
        });
        let raw_exec = totals(rows, |row| {
            row.raw
                .as_ref()
                .map_or(0, |bench| bench.executed_blocks as usize)
        });
        let ms: f64 = rows
            .iter()
            .map(|row| row.optimised.as_ref().map_or(0.0, |bench| bench.elapsed_ms))
            .sum();
        let raw_ms: f64 = rows
            .iter()
            .map(|row| row.raw.as_ref().map_or(0.0, |bench| bench.elapsed_ms))
            .sum();
        println!(
            "{:<24} {:>8} {:>8} {:>6.1}% {:>11} {:>11} {:>8.1} {:>8.1}",
            "total", blocks, raw, saved, exec, raw_exec, ms, raw_ms
        );
    }
}

fn print_bench_json(rows: &[BenchRow]) {
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        entries.push(format!(
            "{{\"input\":{},\"blocks\":{},\"raw_blocks\":{},\"saved_pct\":{:.1},\"folded\":{},\"simplified\":{},\"hoisted\":{},\"pruned\":{},\"optimised\":{},\"raw\":{}}}",
            json_string(&row.input),
            row.blocks,
            row.raw_blocks,
            row.saved(),
            row.folded,
            row.simplified,
            row.hoisted,
            row.pruned,
            bench_json(row.optimised.as_ref()),
            bench_json(row.raw.as_ref())
        ));
    }
    println!("[{}]", entries.join(","));
}

/// One measured build as JSON, or `null` when `--vm` was not asked for.
fn bench_json(bench: Option<&heddle_vmt::BenchTrace>) -> String {
    let Some(bench) = bench else {
        return "null".to_owned();
    };
    let operators: Vec<String> = bench
        .operators
        .iter()
        .map(|(opcode, count)| format!("{}:{}", json_string(opcode), count))
        .collect();
    format!(
        "{{\"steps\":{},\"elapsed_ms\":{},\"executed_blocks\":{},\"operators\":{{{}}}}}",
        bench.steps,
        bench.elapsed_ms,
        bench.executed_blocks,
        operators.join(",")
    )
}

fn cmd_decompile(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--out" | "-o" => match args.get(index + 1) {
                Some(value) => {
                    out = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: {} expects a path", args[index]);
                    return ExitCode::FAILURE;
                }
            },
            other => input = Some(PathBuf::from(other)),
        }
        index += 1;
    }

    let Some(input) = input else {
        eprintln!("usage: heddle decompile <file.sb3> [--out path]");
        return ExitCode::FAILURE;
    };

    let bytes = match fs::read(&input) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("{}: {error}", input.display());
            return ExitCode::FAILURE;
        }
    };

    let decompiled = match decompile_bytes(&bytes) {
        Ok(decompiled) => decompiled,
        Err(error) => {
            eprintln!("{}: {error}", input.display());
            return ExitCode::FAILURE;
        }
    };

    for warning in &decompiled.warnings {
        eprintln!("warning: {warning}");
    }

    match out {
        Some(path) => {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Err(error) = fs::write(&path, &decompiled.source) {
                eprintln!("{}: {error}", path.display());
                return ExitCode::FAILURE;
            }
            println!("wrote {}", path.display());
        }
        None => print!("{}", decompiled.source),
    }

    ExitCode::SUCCESS
}

fn read_project(path: &str) -> Result<Sb3, ExitCode> {
    let bytes = fs::read(path).map_err(|error| {
        eprintln!("{path}: {error}");
        ExitCode::FAILURE
    })?;
    Sb3::project_from_bytes(&bytes)
        .map(Sb3::new)
        .map_err(|error| {
            eprintln!("{path}: {error}");
            ExitCode::FAILURE
        })
}

fn cmd_diff(args: &[String]) -> ExitCode {
    let files: Vec<&String> = args.iter().filter(|arg| !arg.starts_with("--")).collect();
    if files.len() != 2 {
        eprintln!("usage: heddle diff <a.sb3> <b.sb3>");
        return ExitCode::FAILURE;
    }

    let left = match read_project(files[0]) {
        Ok(project) => project,
        Err(code) => return code,
    };
    let right = match read_project(files[1]) {
        Ok(project) => project,
        Err(code) => return code,
    };

    let changes = diff_projects(&left.project, &right.project);
    if changes.is_empty() {
        println!("no structural differences");
        return ExitCode::SUCCESS;
    }

    for change in &changes {
        println!("{}", change.render());
    }
    eprintln!("{} difference(s)", changes.len());
    ExitCode::FAILURE
}

fn collect(args: &[String]) -> Result<Vec<PathBuf>, String> {
    let roots: Vec<String> = if args.is_empty() {
        vec![".".to_owned()]
    } else {
        args.to_vec()
    };

    let mut files = Vec::new();
    for root in roots {
        let found = collect_sources(&root).map_err(|error| format!("{root}: {error}"))?;
        files.extend(found);
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn cmd_check(args: &[String]) -> ExitCode {
    let mut show_effects = false;
    let mut registry_arg: Option<PathBuf> = None;
    let mut roots: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--effects" => show_effects = true,
            "--registry-dir" => match args.get(index + 1) {
                Some(value) => {
                    registry_arg = Some(PathBuf::from(value));
                    index += 1;
                }
                None => {
                    eprintln!("heddle: --registry-dir expects a path");
                    return ExitCode::FAILURE;
                }
            },
            other if other.starts_with("--") => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
            other => roots.push(other.to_owned()),
        }
        index += 1;
    }
    let registry_dir = registry_dir_for(registry_arg.as_deref());

    // Path dependencies join the checked set: discover each root's manifest
    // (an absent one is empty; a malformed one is an error, as in `build`)
    // and append its dependency roots before collecting.
    let effective_roots: Vec<String> = if roots.is_empty() {
        vec![".".to_owned()]
    } else {
        roots.clone()
    };
    let mut extended_roots = effective_roots.clone();
    for root in &effective_roots {
        let manifest_dir = heddle_driver::manifest_dir_for(Path::new(root));
        let manifest = match heddle_pkg::Manifest::discover(&manifest_dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                eprintln!("heddle: {error}");
                return ExitCode::FAILURE;
            }
        };
        match dependency_roots_for(&manifest, &manifest_dir, &registry_dir) {
            Ok(dep_roots) => extended_roots.extend(dep_roots),
            Err(code) => return code,
        }
    }

    let files = match collect(&extended_roots) {
        Ok(files) => files,
        Err(message) => {
            eprintln!("heddle: {message}");
            return ExitCode::FAILURE;
        }
    };

    if files.is_empty() {
        eprintln!("heddle: no .hd files found");
        return ExitCode::FAILURE;
    }

    let mut sources_files = Vec::with_capacity(files.len());
    for path in &files {
        match SourceFile::read(path) {
            Ok(file) => sources_files.push(file),
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                return ExitCode::FAILURE;
            }
        }
    }

    let analysis = heddle_driver::analyze_files(&sources_files);

    if show_effects && !analysis.project.fns.is_empty() {
        for function in &analysis.project.fns {
            println!(
                "{}::{}  {}",
                function.module.name(),
                function.name,
                function.effects.label()
            );
        }
        println!();
    }

    let diagnostics = heddle_driver::diagnostics_from_analysis(&sources_files, &analysis);
    let mut errors = 0_usize;

    for diagnostic in &diagnostics {
        let text = sources_files
            .iter()
            .find(|file| file.path == diagnostic.path)
            .map(|file| file.text.as_str())
            .unwrap_or("");
        println!("{}", diagnostic.render(text));
        errors += 1;
    }

    if errors == 0 {
        println!(
            "checked {} file(s) across {} module(s): no errors",
            files.len(),
            analysis.project.modules.len()
        );
        ExitCode::SUCCESS
    } else {
        eprintln!("{errors} error(s) across {} file(s)", files.len());
        ExitCode::FAILURE
    }
}

fn cmd_fmt(args: &[String]) -> ExitCode {
    let mut check_only = false;
    let mut roots: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--check" => check_only = true,
            other if other.starts_with("--") => {
                eprintln!("heddle: unknown option `{other}`");
                return ExitCode::FAILURE;
            }
            other => roots.push(other.to_owned()),
        }
    }

    let files = match collect(&roots) {
        Ok(files) => files,
        Err(message) => {
            eprintln!("heddle: {message}");
            return ExitCode::FAILURE;
        }
    };

    let mut changed = 0_usize;
    for path in &files {
        let file = match SourceFile::read(path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                return ExitCode::FAILURE;
            }
        };

        let formatted = formatted(&file.text);
        if formatted == file.text {
            continue;
        }

        changed += 1;
        if check_only {
            println!("would reformat {}", file.path.display());
        } else if let Err(error) = fs::write(&file.path, &formatted) {
            eprintln!("{}: {error}", file.path.display());
            return ExitCode::FAILURE;
        } else {
            println!("reformatted {}", file.path.display());
        }
    }

    if check_only && changed > 0 {
        eprintln!("{changed} file(s) need formatting");
        return ExitCode::FAILURE;
    }

    if changed == 0 {
        println!("{} file(s) already formatted", files.len());
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::{
        BenchRow, TestSpec, bench_json, cmd_add_in, cmd_build, cmd_check, cmd_decompile, cmd_fmt,
        cmd_lock_in, cmd_new, interpret_tests, json_string, optimize_ir, passes_from_manifest,
        run_steps, select_tests, unknown_manifest_marks,
    };
    use heddle_codegen::{Options, compile_with};
    use heddle_hir::{Source as HirSource, analyze};
    use heddle_vmt::{TargetTrace, Trace};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Compiles one inline module the way `build` does, stopping before the IR pipeline,
    /// and hands back the graph and the source map codegen made for it.
    fn compiled(text: &str) -> heddle_ir::ProjectIr {
        let sources = [HirSource {
            path: "inline.hd",
            text,
        }];
        let analysis = analyze(&sources);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let parses = [heddle_syntax::parse(text)];
        let output = compile_with(
            &analysis.project,
            &parses,
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
        output.project
    }

    #[test]
    fn a_manifest_marks_its_private_variables_and_lists_in_the_pass_options() {
        let manifest = heddle_pkg::Manifest::parse(
            r#"{"private_variables":{"Cat":["scratch"],"Stage":["counter"]},"private_lists":{"Cat":["queue"],"Stage":["log"]}}"#,
        )
        .expect("valid manifest");
        let passes = passes_from_manifest(&manifest, false);
        assert!(!passes.hoist);
        assert!(passes.private_variables.contains("Cat", "scratch"));
        assert!(passes.private_variables.contains("Stage", "counter"));
        assert!(!passes.private_variables.contains("Cat", "counter"));
        assert!(passes.private_lists.contains("Cat", "queue"));
        assert!(passes.private_lists.contains("Stage", "log"));
        assert!(!passes.private_lists.contains("Cat", "scratch"));
        let empty = passes_from_manifest(&heddle_pkg::Manifest::default(), false);
        assert!(empty.private_variables.is_empty());
        assert!(empty.private_lists.is_empty());
    }

    #[test]
    fn a_manifest_mark_naming_no_target_variable_or_list_is_reported() {
        let project = compiled(
            "sprite Cat {\n    var total: f64 = 0\n    var items: list<f64> = []\n\n    when flag {\n        total = 1.0\n    }\n}",
        );
        let mut private_variables = heddle_opt::PrivateVariables::new();
        private_variables.insert("Cat", "total");
        private_variables.insert("Cat", "typo");
        let passes = heddle_opt::Passes {
            private_variables,
            ..heddle_opt::Passes::default()
        };
        assert_eq!(
            unknown_manifest_marks(&project, &passes),
            vec!["manifest marks unknown variable `Cat.typo`".to_owned()]
        );

        let mut private_variables = heddle_opt::PrivateVariables::new();
        private_variables.insert("Cat", "missing");
        private_variables.insert("Cat", "typo");
        private_variables.insert("Dog", "total");
        let passes = heddle_opt::Passes {
            private_variables,
            ..heddle_opt::Passes::default()
        };
        assert_eq!(
            unknown_manifest_marks(&project, &passes),
            vec![
                "manifest marks unknown variable `Cat.missing`".to_owned(),
                "manifest marks unknown variable `Cat.typo`".to_owned(),
                "manifest marks unknown target `Dog`".to_owned(),
            ]
        );

        let mut private_lists = heddle_opt::PrivateLists::new();
        private_lists.insert("Cat", "items");
        private_lists.insert("Cat", "typo_list");
        private_lists.insert("Dog", "items");
        let passes = heddle_opt::Passes {
            private_lists,
            ..heddle_opt::Passes::default()
        };
        assert_eq!(
            unknown_manifest_marks(&project, &passes),
            vec![
                "manifest marks unknown list `Cat.typo_list`".to_owned(),
                "manifest marks unknown target `Dog`".to_owned(),
            ]
        );
    }

    #[test]
    fn the_empty_pipeline_changes_nothing() {
        // The empty pipeline has to be an identity, or enabling no optimisation would still
        // change the program.
        let mut project = compiled(
            "sprite Cat {\n    var total: f64 = 0\n\n    when flag {\n        total = 1.0\n    }\n}",
        );
        let before = project.clone();
        let before_map = project.source_map.len();
        let (stats, map) = optimize_ir(&mut project, heddle_opt::Passes::default());
        assert_eq!(stats.hoisted, 0);
        assert_eq!(stats.pruned_variables, 0);
        assert_eq!(project, before, "the empty pipeline changed the build");
        assert_eq!(map.len(), before_map, "the empty pipeline dropped sources");
    }

    #[test]
    fn the_source_map_describes_the_graph_the_passes_emitted() {
        // Hoisting creates a store and a read the emitter never made: they must stay out of
        // the map, and every entry that is left must name a block the project still has.
        let mut project = compiled(
            "sprite Cat {\n    var radius: f64 = 5\n\n    when flag {\n        \
             repeat 10 {\n            change_x(radius * 3)\n        }\n    }\n}",
        );
        let emitter_blocks = project.source_map.len();
        let (stats, map) = optimize_ir(
            &mut project,
            heddle_opt::Passes {
                hoist: true,
                ..heddle_opt::Passes::default()
            },
        );
        assert!(stats.hoisted > 0, "the fixture must exercise the pass");

        for id in map.blocks.keys() {
            assert!(
                project
                    .targets
                    .iter()
                    .any(|target| target.blocks.contains_key(id)),
                "the map names {id}, which the project does not have"
            );
        }
        assert_eq!(
            map.len(),
            emitter_blocks,
            "a pass-created block has no source and must not enter the map"
        );
        assert!(
            map.len() < project.targets[1].blocks.len(),
            "the pass must have added blocks the map does not describe"
        );
    }

    fn stage(run: &[&str], failed: &[&str]) -> Trace {
        let mut lists = BTreeMap::new();
        lists.insert(
            "heddle_tests_run".to_owned(),
            run.iter().map(|name| (*name).to_owned()).collect(),
        );
        lists.insert(
            "heddle_tests_failed".to_owned(),
            failed.iter().map(|name| (*name).to_owned()).collect(),
        );
        let target = TargetTrace {
            variables: BTreeMap::new(),
            lists,
            x: 0.0,
            y: 0.0,
            direction: 90.0,
        };
        let mut targets = BTreeMap::new();
        targets.insert("Stage [stage]".to_owned(), target);
        Trace { targets }
    }

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn interpret_reports_pass_fail_and_missed() {
        let expected = names(&["a", "b", "c"]);
        let trace = stage(&["a", "b"], &["b: assert_eq failed"]);
        let report = interpret_tests(&expected, &trace);
        assert_eq!(report.passed, names(&["a"]));
        assert_eq!(report.failed, names(&["b"]));
        assert_eq!(report.missed, names(&["c"]));
    }

    #[test]
    fn interpret_passes_when_nothing_is_logged() {
        let expected = names(&["only"]);
        let report = interpret_tests(&expected, &stage(&["only"], &[]));
        assert_eq!(report.passed, expected);
        assert!(report.failed.is_empty());
        assert!(report.missed.is_empty());
    }

    #[test]
    fn interpret_treats_an_empty_trace_as_missed() {
        let expected = names(&["x"]);
        let report = interpret_tests(&expected, &Trace::default());
        assert_eq!(report.missed, expected);
        assert!(report.passed.is_empty());
        assert!(report.failed.is_empty());
    }

    #[test]
    fn interpret_never_swallows_a_failure_that_names_no_test() {
        let expected = names(&["only"]);
        let report = interpret_tests(&expected, &stage(&["only"], &["ghost: assert failed"]));
        assert_eq!(report.unattributed, names(&["ghost: assert failed"]));
        assert!(report.failed.is_empty());
        // The test itself did not fail by name, so it still reports as passed; the run is
        // not green because `unattributed` is non-empty (see `cmd_test`).
        assert_eq!(report.passed, expected);
    }

    #[test]
    fn interpret_reports_an_entry_without_a_name_verbatim() {
        let expected = names(&["only"]);
        let report = interpret_tests(&expected, &stage(&["only"], &["assert failed"]));
        assert_eq!(report.unattributed, names(&["assert failed"]));
        assert!(report.failed.is_empty());
    }

    fn spec(name: &str, steps: Option<u32>) -> TestSpec {
        TestSpec {
            name: name.to_owned(),
            steps,
        }
    }

    #[test]
    fn a_run_without_an_override_sums_the_declared_budgets() {
        // Tests run one after another, so each declared budget adds to the run length.
        let tests = vec![spec("a", Some(200)), spec("b", None), spec("c", Some(10))];
        assert_eq!(
            run_steps(None, &tests),
            200 + heddle_vmt::DEFAULT_STEPS + 10
        );
    }

    #[test]
    fn steps_overrides_every_budget() {
        let tests = vec![spec("a", Some(200)), spec("b", None)];
        assert_eq!(run_steps(Some(30), &tests), 60);
    }

    #[test]
    fn a_run_always_gets_at_least_one_step() {
        // A project started but never stepped has not run; 0 steps would report a miss for
        // every test without executing anything.
        assert_eq!(run_steps(Some(0), &[spec("a", Some(0))]), 1);
        assert_eq!(run_steps(None, &[]), 1);
    }

    #[test]
    fn a_huge_budget_saturates_instead_of_wrapping() {
        let tests = vec![spec("a", Some(u32::MAX)), spec("b", Some(u32::MAX))];
        assert_eq!(run_steps(None, &tests), u32::MAX);
        assert_eq!(run_steps(Some(u32::MAX), &tests), u32::MAX);
    }

    fn test_def(name: &str) -> heddle_hir::TestDef {
        heddle_hir::TestDef {
            name: name.to_owned(),
            steps: None,
            module: heddle_hir::ModulePath(Vec::new()),
            file: 0,
            span: heddle_syntax::Span::default(),
        }
    }

    #[test]
    fn a_filter_keeps_only_matching_tests_in_declared_order() {
        let tests = vec![
            test_def("first counts up"),
            test_def("a hundred iterations"),
            test_def("second sees the finished first test"),
        ];
        let selected = select_tests(&tests, Some("hundred"));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "a hundred iterations");

        // No filter selects everything, and a filter that matches nothing selects nothing.
        // The caller distinguishes the latter from a source with no tests at all.
        assert_eq!(select_tests(&tests, None).len(), 3);
        assert!(select_tests(&tests, Some("no such test")).is_empty());
    }

    #[test]
    fn the_json_report_is_well_formed_and_counts_every_declared_test() {
        let expected = names(&["a", "b", "c"]);
        let trace = stage(&["a", "b"], &["b: assert_eq failed: 1 is not 2"]);
        let report = interpret_tests(&expected, &trace);
        assert_eq!(
            report.to_json(90),
            "{\"total\":3,\"passed\":1,\"failed\":1,\"missed\":1,\"steps\":90,\"tests\":[\
             {\"name\":\"a\",\"ok\":true,\"message\":null},\
             {\"name\":\"b\",\"ok\":false,\"message\":\"b: assert_eq failed: 1 is not 2\"},\
             {\"name\":\"c\",\"ok\":false,\"message\":\"did not run\"}],\"unattributed\":[]}"
        );
    }

    #[test]
    fn the_json_report_carries_an_unattributed_failure() {
        let report = interpret_tests(
            &names(&["only"]),
            &stage(&["only"], &["ghost: assert failed"]),
        );
        let json = report.to_json(7);
        assert!(
            json.contains("\"unattributed\":[\"ghost: assert failed\"]"),
            "{json}"
        );
    }

    #[test]
    fn json_strings_escape_quotes_newlines_and_control_characters() {
        assert_eq!(json_string("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(json_string("a\nb\tc\\d"), "\"a\\nb\\tc\\\\d\"");
        assert_eq!(json_string("\u{1}"), "\"\\u0001\"");
    }

    fn bench_row(blocks: usize, raw_blocks: usize) -> BenchRow {
        BenchRow {
            input: "examples/hoist.hd".to_owned(),
            blocks,
            raw_blocks,
            folded: 0,
            simplified: 0,
            hoisted: 0,
            pruned: 0,
            optimised: None,
            raw: None,
        }
    }

    #[test]
    fn the_saved_percentage_is_relative_to_the_raw_build() {
        assert!((bench_row(90, 100).saved() - 10.0).abs() < 1e-9);
        assert!((bench_row(100, 100).saved() - 0.0).abs() < 1e-9);
        // A hoisted build can be larger than the raw one; the sign must survive.
        assert!((bench_row(110, 100).saved() + 10.0).abs() < 1e-9);
        assert!((bench_row(10, 0).saved() - 0.0).abs() < 1e-9);
    }

    #[test]
    fn bench_json_is_null_without_a_measurement() {
        assert_eq!(bench_json(None), "null");
    }

    fn argument_vec(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn check_rejects_an_unknown_long_option() {
        assert_eq!(
            cmd_check(&argument_vec(&["--bogus", "std"])),
            std::process::ExitCode::FAILURE
        );
    }

    #[test]
    fn fmt_rejects_an_unknown_long_option() {
        assert_eq!(
            cmd_fmt(&argument_vec(&["--chek", "std"])),
            std::process::ExitCode::FAILURE
        );
    }

    #[test]
    fn build_rejects_a_valueless_out_option() {
        assert_eq!(
            cmd_build(&argument_vec(&["examples", "--out"])),
            std::process::ExitCode::FAILURE
        );
        assert_eq!(
            cmd_build(&argument_vec(&["examples", "-o"])),
            std::process::ExitCode::FAILURE
        );
    }

    #[test]
    fn decompile_rejects_a_valueless_out_option() {
        assert_eq!(
            cmd_decompile(&argument_vec(&["input.sb3", "--out"])),
            std::process::ExitCode::FAILURE
        );
    }

    #[test]
    fn bench_json_carries_the_measured_shape() {
        let bench = heddle_vmt::BenchTrace {
            steps: 30,
            elapsed_ms: 3.2,
            executed_blocks: 26,
            operators: BTreeMap::from([("operator_multiply".to_owned(), 1_u64)]),
            increments: BTreeMap::new(),
        };
        assert_eq!(
            bench_json(Some(&bench)),
            "{\"steps\":30,\"elapsed_ms\":3.2,\"executed_blocks\":26,\"operators\":{\"operator_multiply\":1}}"
        );
    }

    /// A unique scratch project path under the system temp dir, cleared first so a
    /// crashed earlier run cannot leak state into this one. Tests remove it again.
    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("heddle-new-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn dir_arg(dir: &std::path::Path) -> Vec<String> {
        vec![dir.to_string_lossy().into_owned()]
    }

    #[test]
    fn new_scaffolds_a_project_that_checks() {
        let dir = temp_project("creates");
        assert_eq!(cmd_new(&dir_arg(&dir)), std::process::ExitCode::SUCCESS);

        let manifest_text =
            fs::read_to_string(dir.join("heddle.json")).expect("heddle.json was written");
        heddle_pkg::Manifest::parse(&manifest_text).expect("scaffolded manifest parses");
        let main =
            fs::read_to_string(dir.join("src").join("main.hd")).expect("src/main.hd was written");
        assert!(main.contains("sprite Cat"), "{main}");
        assert_eq!(cmd_check(&dir_arg(&dir)), std::process::ExitCode::SUCCESS);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_refuses_a_non_empty_dir_without_clobbering_it() {
        let dir = temp_project("non-empty");
        fs::create_dir_all(&dir).expect("fixture dir");
        fs::write(dir.join("keep.txt"), "keep").expect("fixture file");

        assert_eq!(cmd_new(&dir_arg(&dir)), std::process::ExitCode::FAILURE);
        assert_eq!(
            fs::read_to_string(dir.join("keep.txt")).expect("keep.txt survives"),
            "keep"
        );
        assert!(!dir.join("heddle.json").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_uses_an_existing_empty_dir() {
        let dir = temp_project("empty");
        fs::create_dir_all(&dir).expect("fixture dir");

        assert_eq!(cmd_new(&dir_arg(&dir)), std::process::ExitCode::SUCCESS);
        assert!(dir.join("heddle.json").exists());
        assert!(dir.join("src").join("main.hd").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_rejects_missing_extra_and_option_arguments() {
        assert_eq!(cmd_new(&[]), std::process::ExitCode::FAILURE);
        assert_eq!(
            cmd_new(&argument_vec(&["--bogus"])),
            std::process::ExitCode::FAILURE
        );

        let dir = temp_project("extra");
        let mut two = dir_arg(&dir);
        two.push("second".to_owned());
        assert_eq!(cmd_new(&two), std::process::ExitCode::FAILURE);
        assert!(!dir.exists());
    }

    #[test]
    fn add_writes_a_relative_path_dependency_and_replaces_it() {
        let dir = temp_project("add-writes");
        let dep = dir.join("libs").join("vec");
        let other = dir.join("libs").join("other");
        fs::create_dir_all(&dep).expect("dep dir");
        fs::create_dir_all(&other).expect("other dir");
        fs::write(dir.join("heddle.json"), "{}\n").expect("manifest");

        let args = vec![
            "vec".to_owned(),
            "--path".to_owned(),
            dep.to_string_lossy().into_owned(),
        ];
        assert_eq!(cmd_add_in(&args, &dir), std::process::ExitCode::SUCCESS);
        let manifest =
            heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest parses");
        assert_eq!(
            manifest.dependencies()["vec"].path(),
            Some(PathBuf::from("libs").join("vec").as_path()),
            "a dependency under the project stores a relative path"
        );

        let args = vec![
            "vec".to_owned(),
            "--path".to_owned(),
            other.to_string_lossy().into_owned(),
        ];
        assert_eq!(cmd_add_in(&args, &dir), std::process::ExitCode::SUCCESS);
        let manifest =
            heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest parses");
        assert_eq!(manifest.dependencies().len(), 1);
        assert_eq!(
            manifest.dependencies()["vec"].path(),
            Some(PathBuf::from("libs").join("other").as_path())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_rejects_missing_manifest_bad_names_and_bad_paths() {
        let dir = temp_project("add-rejects");
        fs::create_dir_all(&dir).expect("project dir");
        let dep = dir.join("dep");
        fs::create_dir_all(&dep).expect("dep dir");

        // No heddle.json in the manifest directory.
        let args = argument_vec(&["vec", "--path", &dep.to_string_lossy()]);
        assert_eq!(cmd_add_in(&args, &dir), std::process::ExitCode::FAILURE);

        fs::write(dir.join("heddle.json"), "{}\n").expect("manifest");
        // Neither --path nor --version is a usage error.
        assert_eq!(
            cmd_add_in(&argument_vec(&["vec"]), &dir),
            std::process::ExitCode::FAILURE
        );
        // --path without a value, and an unknown option.
        assert_eq!(
            cmd_add_in(&argument_vec(&["vec", "--path"]), &dir),
            std::process::ExitCode::FAILURE
        );
        assert_eq!(
            cmd_add_in(&argument_vec(&["vec", "--bogus", "x"]), &dir),
            std::process::ExitCode::FAILURE
        );
        // Invalid names.
        for bad in ["", "bad.name", "bad/name", "bad name"] {
            let args = vec![
                bad.to_owned(),
                "--path".to_owned(),
                dep.to_string_lossy().into_owned(),
            ];
            assert_eq!(
                cmd_add_in(&args, &dir),
                std::process::ExitCode::FAILURE,
                "name `{bad}`"
            );
        }
        // Nonexistent path, and a path that is a file.
        let missing = dir.join("missing");
        let args = argument_vec(&["vec", "--path", &missing.to_string_lossy()]);
        assert_eq!(cmd_add_in(&args, &dir), std::process::ExitCode::FAILURE);
        let file = dir.join("heddle.json");
        let args = argument_vec(&["vec", "--path", &file.to_string_lossy()]);
        assert_eq!(cmd_add_in(&args, &dir), std::process::ExitCode::FAILURE);

        // Nothing was recorded by the rejected calls.
        let manifest =
            heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest parses");
        assert!(manifest.dependencies().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_and_build_resolve_a_path_dependency() {
        let base = temp_project("dep-project");
        let app = base.join("app");
        let dep = base.join("dep");
        fs::create_dir_all(app.join("src")).expect("app src");
        fs::create_dir_all(&dep).expect("dep dir");
        fs::write(
            app.join("heddle.json"),
            "{\"dependencies\":{\"dep\":{\"path\":\"../dep\"}}}\n",
        )
        .expect("app manifest");
        fs::write(
            app.join("src").join("main.hd"),
            "module app\n\nuse dep/lib.{answer}\n\nsprite Cat {\n    costume \"costume1\"\n\n    var total: f64 = 0.0\n\n    when flag {\n        total = answer()\n    }\n\n    test \"answer is 42\" {\n        assert_eq(answer(), 42.0)\n    }\n}\n",
        )
        .expect("app source");
        fs::write(
            dep.join("lib.hd"),
            "module dep/lib\n\nfn answer() -> f64 {\n    42.0\n}\n",
        )
        .expect("dep source");

        assert_eq!(cmd_check(&dir_arg(&app)), std::process::ExitCode::SUCCESS);

        let out = base.join("out.sb3");
        let build_args = vec![
            app.to_string_lossy().into_owned(),
            "--out".to_owned(),
            out.to_string_lossy().into_owned(),
        ];
        assert_eq!(cmd_build(&build_args), std::process::ExitCode::SUCCESS);
        assert!(out.exists(), "built .sb3 exists");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lock_writes_a_deterministic_lockfile_and_check_proves_it() {
        let base = temp_project("lock-writes");
        let app = base.join("app");
        let dep = base.join("dep");
        fs::create_dir_all(app.join("src")).expect("app src");
        fs::create_dir_all(dep.join("lib")).expect("dep dir");
        fs::write(
            app.join("heddle.json"),
            "{\"dependencies\":{\"dep\":{\"path\":\"../dep\"}}}\n",
        )
        .expect("app manifest");
        fs::write(dep.join("lib.hd"), "module dep/lib\n").expect("dep source");
        fs::write(dep.join("lib").join("a.hd"), "module dep/lib/a\n").expect("dep nested source");

        // --check before any lockfile exists fails without writing one.
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--check"]), &app),
            std::process::ExitCode::FAILURE
        );
        assert!(!app.join("heddle.lock").exists());

        assert_eq!(cmd_lock_in(&[], &app), std::process::ExitCode::SUCCESS);
        let lock_path = app.join("heddle.lock");
        let first = fs::read(&lock_path).expect("lockfile was written");
        let parsed = heddle_pkg::lock::Lockfile::parse(
            std::str::from_utf8(&first).expect("lockfile is text"),
        )
        .expect("lockfile parses");
        assert_eq!(parsed.packages().len(), 1);
        assert_eq!(parsed.packages()[0].name, "dep");
        assert_eq!(parsed.packages()[0].files, ["lib.hd", "lib/a.hd"]);

        // A second lock rewrites identical bytes, and --check passes.
        assert_eq!(cmd_lock_in(&[], &app), std::process::ExitCode::SUCCESS);
        assert_eq!(fs::read(&lock_path).expect("lockfile re-read"), first);
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--check"]), &app),
            std::process::ExitCode::SUCCESS
        );

        // Editing a dependency source makes --check fail.
        fs::write(
            dep.join("lib").join("a.hd"),
            "module dep/lib/a\n// changed\n",
        )
        .expect("edit dep source");
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--check"]), &app),
            std::process::ExitCode::FAILURE
        );

        // --manifest names the manifest explicitly from another directory;
        // its directory still receives the lockfile.
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&["--manifest", &app.join("heddle.json").to_string_lossy()]),
                &base
            ),
            std::process::ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&[
                    "--check",
                    "--manifest",
                    &app.join("heddle.json").to_string_lossy()
                ]),
                &base
            ),
            std::process::ExitCode::SUCCESS
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn build_locked_requires_a_fresh_lockfile() {
        let base = temp_project("build-locked");
        let app = base.join("app");
        let dep = base.join("dep");
        fs::create_dir_all(app.join("src")).expect("app src");
        fs::create_dir_all(&dep).expect("dep dir");
        fs::write(
            app.join("heddle.json"),
            "{\"dependencies\":{\"dep\":{\"path\":\"../dep\"}}}\n",
        )
        .expect("app manifest");
        fs::write(
            app.join("src").join("main.hd"),
            "module app\n\nuse dep/lib.{answer}\n\nsprite Cat {\n    costume \"costume1\"\n\n    var total: f64 = 0.0\n\n    when flag {\n        total = answer()\n    }\n}\n",
        )
        .expect("app source");
        fs::write(
            dep.join("lib.hd"),
            "module dep/lib\n\nfn answer() -> f64 {\n    42.0\n}\n",
        )
        .expect("dep source");

        let build = |out: &Path, locked: bool| {
            let mut args = vec![
                app.to_string_lossy().into_owned(),
                "--out".to_owned(),
                out.to_string_lossy().into_owned(),
            ];
            if locked {
                args.push("--locked".to_owned());
            }
            cmd_build(&args)
        };

        // No lockfile: `--locked` refuses and writes nothing, while an
        // ordinary build is unaffected.
        let missing_out = base.join("missing.sb3");
        assert_eq!(build(&missing_out, true), std::process::ExitCode::FAILURE);
        assert!(
            !missing_out.exists(),
            "no output written without a lockfile"
        );
        let unlocked_out = base.join("unlocked.sb3");
        assert_eq!(build(&unlocked_out, false), std::process::ExitCode::SUCCESS);
        assert!(unlocked_out.exists(), "unlocked build still writes");

        // A fresh lockfile lets the locked build through.
        assert_eq!(cmd_lock_in(&[], &app), std::process::ExitCode::SUCCESS);
        let locked_out = base.join("locked.sb3");
        assert_eq!(build(&locked_out, true), std::process::ExitCode::SUCCESS);
        assert!(locked_out.exists(), "locked build writes when fresh");

        // Editing a dependency source makes the lockfile stale: `--locked`
        // refuses and writes nothing; an unlocked build still succeeds.
        fs::write(
            dep.join("lib.hd"),
            "module dep/lib\n\nfn answer() -> f64 {\n    43.0\n}\n",
        )
        .expect("edit dep source");
        let stale_out = base.join("stale.sb3");
        assert_eq!(build(&stale_out, true), std::process::ExitCode::FAILURE);
        assert!(!stale_out.exists(), "no output written when stale");
        assert_eq!(build(&stale_out, false), std::process::ExitCode::SUCCESS);
        assert!(
            stale_out.exists(),
            "unlocked build ignores a stale lockfile"
        );

        // An unparseable lockfile also refuses.
        fs::write(app.join("heddle.lock"), "not a lockfile\n").expect("corrupt lockfile");
        let corrupt_out = base.join("corrupt.sb3");
        assert_eq!(build(&corrupt_out, true), std::process::ExitCode::FAILURE);
        assert!(!corrupt_out.exists(), "no output written when corrupt");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn add_version_writes_a_registry_dependency() {
        let dir = temp_project("add-version");
        fs::create_dir_all(&dir).expect("project dir");
        fs::write(dir.join("heddle.json"), "{}\n").expect("manifest");

        assert_eq!(
            cmd_add_in(&argument_vec(&["math", "--version", "^0.2"]), &dir),
            std::process::ExitCode::SUCCESS
        );
        let manifest =
            heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest parses");
        assert_eq!(
            manifest.dependencies()["math"],
            heddle_pkg::Dependency::Registry {
                registry: "local".to_owned(),
                version: "^0.2".to_owned(),
            }
        );
        let text = fs::read_to_string(dir.join("heddle.json")).expect("manifest text");
        assert!(text.contains("\"version\": \"^0.2\""), "{text}");
        assert!(!text.contains("\"registry\""), "{text}");

        // Re-adding with a path replaces the registry entry, and back.
        assert_eq!(
            cmd_add_in(&argument_vec(&["math", "--version", "~0.2.1"]), &dir),
            std::process::ExitCode::SUCCESS
        );
        let manifest =
            heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest parses");
        assert_eq!(
            manifest.dependencies()["math"],
            heddle_pkg::Dependency::Registry {
                registry: "local".to_owned(),
                version: "~0.2.1".to_owned(),
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_rejects_both_path_and_version_and_bad_constraints() {
        let dir = temp_project("add-version-rejects");
        fs::create_dir_all(&dir).expect("project dir");
        let dep = dir.join("dep");
        fs::create_dir_all(&dep).expect("dep dir");
        fs::write(dir.join("heddle.json"), "{}\n").expect("manifest");

        // Both --path and --version.
        let both = vec![
            "math".to_owned(),
            "--path".to_owned(),
            dep.to_string_lossy().into_owned(),
            "--version".to_owned(),
            "^0.2".to_owned(),
        ];
        assert_eq!(cmd_add_in(&both, &dir), std::process::ExitCode::FAILURE);
        // --version without a value.
        assert_eq!(
            cmd_add_in(&argument_vec(&["math", "--version"]), &dir),
            std::process::ExitCode::FAILURE
        );
        // A malformed constraint.
        assert_eq!(
            cmd_add_in(&argument_vec(&["math", "--version", "*"]), &dir),
            std::process::ExitCode::FAILURE
        );
        assert_eq!(
            cmd_add_in(
                &argument_vec(&["math", "--version", "^1.2.3 || ^2.0.0"]),
                &dir
            ),
            std::process::ExitCode::FAILURE
        );
        // --registry-dir is not an `add` option (the registry is chosen at
        // resolve time, not recorded per dependency beyond "local").
        assert_eq!(
            cmd_add_in(
                &argument_vec(&["math", "--version", "^0.2", "--registry-dir", "somewhere"]),
                &dir
            ),
            std::process::ExitCode::FAILURE
        );

        let manifest =
            heddle_pkg::Manifest::load(&dir.join("heddle.json")).expect("manifest parses");
        assert!(
            manifest.dependencies().is_empty(),
            "rejected adds record nothing"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// A temp registry with `math` at 0.2.0 and 0.2.1 under `base/registry`,
    /// plus an app at `base/app` depending on it by `^0.2`.
    fn registry_project(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = temp_project(tag);
        let app = base.join("app");
        let registry_root = base.join("registry");
        fs::create_dir_all(app.join("src")).expect("app src");
        fs::write(
            app.join("heddle.json"),
            "{\"dependencies\":{\"math\":{\"version\":\"^0.2\"}}}\n",
        )
        .expect("app manifest");
        fs::write(
            app.join("src").join("main.hd"),
            "module app\n\nuse math/lib.{answer}\n\nsprite Cat {\n    costume \"costume1\"\n\n    var total: f64 = 0.0\n\n    when flag {\n        total = answer()\n    }\n\n    test \"answer is 42\" {\n        assert_eq(answer(), 42.0)\n    }\n}\n",
        )
        .expect("app source");
        for version in ["0.2.0", "0.2.1"] {
            let dir = registry_root.join("math").join(version);
            fs::create_dir_all(&dir).expect("registry package dir");
            fs::write(
                dir.join("lib.hd"),
                "module math/lib\n\nfn answer() -> f64 {\n    42.0\n}\n",
            )
            .expect("registry package source");
        }
        (base, app, registry_root)
    }

    #[test]
    fn lock_and_locked_build_resolve_a_registry_dependency() {
        let (base, app, registry_root) = registry_project("registry-locked");
        let registry_arg = registry_root.to_string_lossy().into_owned();

        // Locking against a missing registry fails; with the real
        // --registry-dir it pins math 0.2.1 (the highest ^0.2 match) in a
        // version 2 lockfile.
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&[
                    "--registry-dir",
                    &base.join("no-such-registry").to_string_lossy()
                ]),
                &app
            ),
            std::process::ExitCode::FAILURE
        );
        assert!(!app.join("heddle.lock").exists());
        let lock_args = argument_vec(&["--registry-dir", &registry_arg]);
        assert_eq!(
            cmd_lock_in(&lock_args, &app),
            std::process::ExitCode::SUCCESS
        );
        let lock_text = fs::read_to_string(app.join("heddle.lock")).expect("lockfile was written");
        assert!(lock_text.contains("\"version\": 2"), "{lock_text}");
        assert!(lock_text.contains("\"kind\": \"registry\""), "{lock_text}");
        assert!(lock_text.contains("\"version\": \"0.2.1\""), "{lock_text}");
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&["--check", "--registry-dir", &registry_arg]),
                &app
            ),
            std::process::ExitCode::SUCCESS
        );

        // Checking resolves the same registry dependency for `check`.
        let mut check_args = dir_arg(&app);
        check_args.push("--registry-dir".to_owned());
        check_args.push(registry_arg.clone());
        assert_eq!(cmd_check(&check_args), std::process::ExitCode::SUCCESS);

        // A locked build through the registry succeeds and writes output.
        let out = base.join("locked.sb3");
        let build_args = vec![
            app.to_string_lossy().into_owned(),
            "--out".to_owned(),
            out.to_string_lossy().into_owned(),
            "--locked".to_owned(),
            "--registry-dir".to_owned(),
            registry_arg.clone(),
        ];
        assert_eq!(cmd_build(&build_args), std::process::ExitCode::SUCCESS);
        assert!(out.exists(), "locked registry build writes");

        // Editing the registry package source makes the lockfile stale.
        fs::write(
            registry_root.join("math").join("0.2.1").join("lib.hd"),
            "module math/lib\n\nfn answer() -> f64 {\n    43.0\n}\n",
        )
        .expect("edit registry source");
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&["--check", "--registry-dir", &registry_arg]),
                &app
            ),
            std::process::ExitCode::FAILURE,
            "stale after a registry package edit"
        );
        let stale_out = base.join("stale.sb3");
        let stale_args = vec![
            app.to_string_lossy().into_owned(),
            "--out".to_owned(),
            stale_out.to_string_lossy().into_owned(),
            "--locked".to_owned(),
            "--registry-dir".to_owned(),
            registry_arg.clone(),
        ];
        assert_eq!(cmd_build(&stale_args), std::process::ExitCode::FAILURE);
        assert!(
            !stale_out.exists(),
            "no output when the registry lock is stale"
        );

        // Restoring the source and tightening the constraint re-pins to
        // 0.2.0, which the lockfile reports as a change (version differs).
        fs::write(
            registry_root.join("math").join("0.2.1").join("lib.hd"),
            "module math/lib\n\nfn answer() -> f64 {\n    42.0\n}\n",
        )
        .expect("restore registry source");
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&["--check", "--registry-dir", &registry_arg]),
                &app
            ),
            std::process::ExitCode::SUCCESS
        );
        fs::write(
            app.join("heddle.json"),
            "{\"dependencies\":{\"math\":{\"version\":\"=0.2.0\"}}}\n",
        )
        .expect("tightened manifest");
        assert_eq!(
            cmd_lock_in(
                &argument_vec(&["--check", "--registry-dir", &registry_arg]),
                &app
            ),
            std::process::ExitCode::FAILURE,
            "stale after the pinned version changes"
        );
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--registry-dir", &registry_arg]), &app),
            std::process::ExitCode::SUCCESS
        );
        let relocked = fs::read_to_string(app.join("heddle.lock")).expect("relocked lockfile");
        assert!(relocked.contains("\"version\": \"0.2.0\""), "{relocked}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lock_rejects_a_missing_manifest_and_bad_options() {
        let dir = temp_project("lock-rejects");
        fs::create_dir_all(&dir).expect("project dir");

        // No heddle.json in the manifest directory.
        assert_eq!(cmd_lock_in(&[], &dir), std::process::ExitCode::FAILURE);
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--check"]), &dir),
            std::process::ExitCode::FAILURE
        );

        fs::write(dir.join("heddle.json"), "{}\n").expect("manifest");
        // Unknown option, valueless --manifest, and a positional argument.
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--bogus"]), &dir),
            std::process::ExitCode::FAILURE
        );
        assert_eq!(
            cmd_lock_in(&argument_vec(&["--manifest"]), &dir),
            std::process::ExitCode::FAILURE
        );
        assert_eq!(
            cmd_lock_in(&argument_vec(&["somewhere"]), &dir),
            std::process::ExitCode::FAILURE
        );
        assert!(!dir.join("heddle.lock").exists());

        // An empty manifest locks to zero packages.
        assert_eq!(cmd_lock_in(&[], &dir), std::process::ExitCode::SUCCESS);
        assert_eq!(
            fs::read_to_string(dir.join("heddle.lock")).expect("lockfile was written"),
            "{\n  \"version\": 2,\n  \"packages\": []\n}\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
