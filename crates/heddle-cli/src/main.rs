//! The `heddle` command line tool.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use heddle_codegen::{Options, compile_with};
use heddle_driver::{LineIndex, SourceFile, collect_sources, formatted};
use heddle_hir::{Source as HirSource, analyze};
use heddle_sb3::{Sb3, decompile_bytes, diff_projects};
use heddle_syntax::parse;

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

    let mut sources = Vec::new();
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
        return ExitCode::FAILURE;
    }

    if let Some(parent) = out.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(error) = output.sb3.write(&out) {
        eprintln!("{}: {error}", out.display());
        return ExitCode::FAILURE;
    }

    let map_path = PathBuf::from(format!("{}.map.json", out.display()));
    let files: Vec<String> = sources
        .iter()
        .map(|file| file.path.display().to_string())
        .collect();
    if let Err(error) = fs::write(&map_path, output.map.to_json(&files)) {
        eprintln!("{}: {error}", map_path.display());
        return ExitCode::FAILURE;
    }

    println!(
        "wrote {} ({} blocks, {} targets; {} folded, {} simplified, {} inlined)",
        out.display(),
        output.blocks,
        output.sb3.project.targets.len(),
        output.stats.folded,
        output.stats.simplified,
        output.stats.inlined
    );
    ExitCode::SUCCESS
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
