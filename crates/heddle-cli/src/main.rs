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

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exit code for a command that is recognised but not implemented yet.
const NOT_IMPLEMENTED: u8 = 2;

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
        Some("test" | "new" | "add") => {
            let command = args.first().map_or("", String::as_str);
            eprintln!("heddle: `{command}` is not implemented yet (see docs/PLAN.md)");
            ExitCode::from(NOT_IMPLEMENTED)
        }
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
    println!("  check       parse and type-check files, reporting diagnostics");
    println!("    --effects list each function's inferred effects");
    println!("  fmt         rewrite files in canonical format");
    println!("    --check   report files that would change, without writing");
    println!("  build       compile to an .sb3");
    println!("    --out     output path (default dist/heddle.sb3)");
    println!("    --no-opt  disable constant folding and algebraic identities");
    println!("  run         execute a built project in the headless Scratch VM");
    println!("    --steps   runtime steps to execute (default 60)");
    println!("    --json    print the observed state as JSON");
    println!("  bench       compare optimised and unoptimised block counts");
    println!("  decompile   turn an .sb3 back into Heddle source");
    println!("    --out     write to a file instead of stdout");
    println!("  diff        compare two .sb3 projects structurally");
    println!();
    println!("planned:");
    println!("  test        run the test suite against a real Scratch VM");
}

fn cmd_build(args: &[String]) -> ExitCode {
    let mut out = PathBuf::from("dist/heddle.sb3");
    let mut optimize = true;
    let mut roots = Vec::new();
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--out" | "-o" => {
                if let Some(value) = args.get(index + 1) {
                    out = PathBuf::from(value);
                    index += 1;
                }
            }
            "--no-opt" => optimize = false,
            other => roots.push(other.to_owned()),
        }
        index += 1;
    }

    let built = match build_project(&roots, optimize) {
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
        "wrote {} ({} blocks, {} targets; {} folded, {} simplified, {} inlined)",
        out.display(),
        built.blocks,
        built.sb3.project.targets.len(),
        built.stats.folded,
        built.stats.simplified,
        built.stats.inlined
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
}

/// Collects, analyses and compiles sources into a project without writing anything.
///
/// Diagnostics are printed here so `build` and `run` report them identically; callers only
/// decide what to do with a finished project or exit on the returned code.
fn build_project(roots: &[String], optimize: bool) -> Result<Built, ExitCode> {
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
        return Err(ExitCode::FAILURE);
    }

    let parses: Vec<heddle_syntax::Parse> = sources.iter().map(|file| parse(&file.text)).collect();
    let output = compile_with(&analysis.project, &parses, Options { optimize });

    if !output.diagnostics.is_empty() {
        for diagnostic in &output.diagnostics {
            let file = &sources[diagnostic.file];
            let (line, column) =
                LineIndex::new(&file.text).line_col(&file.text, diagnostic.span.start());
            println!(
                "{}:{line}:{column}: error: {}",
                file.path.display(),
                diagnostic.message
            );
        }
        return Err(ExitCode::FAILURE);
    }

    let map_files: Vec<String> = sources
        .iter()
        .map(|file| file.path.display().to_string())
        .collect();

    Ok(Built {
        sb3: output.sb3,
        map_json: output.map.to_json(&map_files),
        blocks: output.blocks,
        stats: output.stats,
    })
}

/// Command `run`: execute a project and report what the VM observed.
fn cmd_run(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut steps = heddle_vmt::DEFAULT_STEPS;
    let mut json = false;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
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

    let project = match project_bytes(&input) {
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
fn project_bytes(path: &Path) -> Result<Vec<u8>, ExitCode> {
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

    let built = build_project(&[root.display().to_string()], true)?;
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

fn cmd_bench(args: &[String]) -> ExitCode {
    let roots: Vec<String> = if args.is_empty() {
        vec!["std".to_owned(), "examples".to_owned()]
    } else {
        args.to_vec()
    };

    println!(
        "{:<24} {:>8} {:>8} {:>8} {:>7} {:>8}",
        "input", "blocks", "raw", "saved", "folded", "simple"
    );

    let mut total_blocks = 0_usize;
    let mut total_raw = 0_usize;
    let mut total_folded = 0_u64;
    let mut total_simplified = 0_u64;

    for root in &roots {
        let files = match collect_sources(root) {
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
        let optimised = compile_with(&analysis.project, &parses, Options { optimize: true });
        let raw = compile_with(&analysis.project, &parses, Options { optimize: false });
        if !optimised.diagnostics.is_empty() {
            eprintln!("heddle: {root}: code generation failed");
            return ExitCode::FAILURE;
        }

        let saved = if raw.blocks == 0 {
            0.0
        } else {
            100.0 * (1.0 - optimised.blocks as f64 / raw.blocks as f64)
        };
        println!(
            "{:<24} {:>8} {:>8} {:>7.1}% {:>7} {:>8}",
            root,
            optimised.blocks,
            raw.blocks,
            saved,
            optimised.stats.folded,
            optimised.stats.simplified
        );

        total_blocks += optimised.blocks;
        total_raw += raw.blocks;
        total_folded += optimised.stats.folded;
        total_simplified += optimised.stats.simplified;
    }

    if roots.len() > 1 {
        let saved = if total_raw == 0 {
            0.0
        } else {
            100.0 * (1.0 - total_blocks as f64 / total_raw as f64)
        };
        println!(
            "{:<24} {:>8} {:>8} {:>7.1}% {:>7} {:>8}",
            "total", total_blocks, total_raw, saved, total_folded, total_simplified
        );
    }

    ExitCode::SUCCESS
}

fn cmd_decompile(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--out" | "-o" => {
                if let Some(value) = args.get(index + 1) {
                    out = Some(PathBuf::from(value));
                    index += 1;
                }
            }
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
    Sb3::from_bytes(&bytes).map_err(|error| {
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
    let show_effects = args.iter().any(|arg| arg == "--effects");
    let roots: Vec<String> = args
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .cloned()
        .collect();

    let files = match collect(&roots) {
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

    let sources: Vec<HirSource<'_>> = sources_files
        .iter()
        .map(|file| HirSource {
            path: file.path.to_str().unwrap_or(""),
            text: &file.text,
        })
        .collect();

    let analysis = analyze(&sources);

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

    let mut errors = 0_usize;

    for diagnostic in &analysis.diagnostics {
        let Some(file) = sources_files.get(diagnostic.file) else {
            continue;
        };
        let index = LineIndex::new(&file.text);
        let (line, column) = index.line_col(&file.text, diagnostic.span.start());
        println!(
            "{}:{line}:{column}: error: {}",
            file.path.display(),
            diagnostic.message
        );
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
    let check_only = args.iter().any(|arg| arg == "--check");
    let roots: Vec<String> = args
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .cloned()
        .collect();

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
