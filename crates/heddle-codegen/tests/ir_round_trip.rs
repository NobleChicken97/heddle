//! Every example — and the aggregate with all of them in one project — survives
//! `project -> IR -> project` unchanged.
//!
//! This is the IR crate's end-to-end proof, and it lives here because this is the crate that
//! produces the corpus. A round trip that loses a block, mangles an input encoding or
//! renumbers an id would break the source map, so the comparison is exact.

use std::fs;
use std::path::{Path, PathBuf};

use heddle_codegen::{Options, compile_with};
use heddle_hir::{Source as HirSource, analyze};
use heddle_ir::ProjectIr;
use heddle_sb3::Sb3;

fn examples() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut files: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("{}: {error}", root.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "hd"))
        .collect();
    files.sort();
    files
}

fn compile(files: &[PathBuf], optimize: bool) -> Sb3 {
    let sources: Vec<(String, String)> = files
        .iter()
        .map(|path| {
            let text = fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            (path.display().to_string(), text)
        })
        .collect();

    let hir_sources: Vec<HirSource<'_>> = sources
        .iter()
        .map(|(path, text)| HirSource {
            path: path.as_str(),
            text: text.as_str(),
        })
        .collect();
    let analysis = analyze(&hir_sources);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );

    let parses: Vec<heddle_syntax::Parse> = sources
        .iter()
        .map(|(_, text)| heddle_syntax::parse(text))
        .collect();
    let output = compile_with(
        &analysis.project,
        &parses,
        Options {
            optimize,
            ..Options::default()
        },
    );
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    output.into_sb3()
}

#[track_caller]
fn round_trip(sb3: &Sb3, label: &str) {
    let emitted: usize = sb3
        .project
        .targets
        .iter()
        .map(|target| target.blocks.len())
        .sum();

    let ir = ProjectIr::from_project(&sb3.project)
        .unwrap_or_else(|errors| panic!("{label}: the project was rejected: {errors:?}"));
    assert_eq!(
        ir.block_count(),
        emitted,
        "{label}: the block count changed"
    );
    assert!(ir.validate().is_empty(), "{label}: {:?}", ir.validate());
    assert_eq!(
        ir.to_project(),
        sb3.project,
        "{label}: the project did not round-trip"
    );
}

#[test]
fn every_example_round_trips_through_the_ir() {
    let files = examples();
    assert!(
        files.len() >= 8,
        "expected the example corpus, found {}",
        files.len()
    );

    for path in &files {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into(),
        );
        for (optimize, variant) in [(true, "optimised"), (false, "raw")] {
            let sb3 = compile(std::slice::from_ref(path), optimize);
            let blocks: usize = sb3
                .project
                .targets
                .iter()
                .map(|target| target.blocks.len())
                .sum();
            assert!(
                blocks > 0,
                "{name} ({variant}): the build emitted no blocks"
            );
            round_trip(&sb3, &format!("{name} ({variant})"));
        }
    }
}

#[test]
fn the_aggregate_round_trips_through_the_ir() {
    let files = examples();
    let sb3 = compile(&files, true);

    // The aggregate carries one target per sprite declaration, so several share a name and
    // the round trip has to keep them apart by position and id, exactly as `heddle diff` does.
    round_trip(&sb3, "aggregate");

    let mut names: Vec<&str> = sb3
        .project
        .targets
        .iter()
        .filter(|target| !target.is_stage)
        .map(|target| target.name.as_str())
        .collect();
    assert!(
        names.len() >= files.len(),
        "the aggregate should hold one sprite per file: {} sprites, {} files",
        names.len(),
        files.len()
    );
    names.sort_unstable();
    assert!(
        names.windows(2).any(|pair| pair[0] == pair[1]),
        "the aggregate should hold targets that share a name: {names:?}"
    );
}
