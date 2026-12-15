//! Measures `heddle-driver` whole-project analysis latency against the M8 gate
//! (`< 100 ms` on a 5,000-line workspace).
//!
//! Run with `cargo run --release -p heddle-driver --example diagnostics_latency`.
//! The harness generates 10 modules of 100 functions (5 lines each, 5,000 lines total),
//! writes them to a temporary workspace, overlays one unsaved buffer (the path the LSP
//! uses on `didOpen`/`didChange`), runs the analysis three times and reports the median.

use std::collections::BTreeMap;
use std::fs;
use std::time::Instant;

use heddle_driver::check_workspace_files_with;

const FILES: usize = 10;
const FUNCTIONS_PER_FILE: usize = 100;

fn main() -> std::io::Result<()> {
    let root = std::env::temp_dir().join(format!("heddle-latency-{}", std::process::id()));
    fs::create_dir_all(&root)?;

    let mut lines = 0_usize;
    for module in 0..FILES {
        let mut source = String::new();
        source.push_str(&format!("module bench/m{module}\n\n"));
        for function in 0..FUNCTIONS_PER_FILE {
            source.push_str(&format!(
                "fn f{module}_{function}(x: f64) -> f64 {{\n    let y: f64 = x + {function}\n    y * 2\n}}\n\n"
            ));
        }
        lines += source.lines().count();
        fs::write(root.join(format!("m{module}.hd")), source)?;
    }

    let first = root.join("m0.hd");
    let first_text = fs::read_to_string(&first)?;
    let mut overrides = BTreeMap::new();
    overrides.insert(first, first_text);

    let mut samples = Vec::with_capacity(3);
    let mut diagnostics = 0_usize;
    for _ in 0..3 {
        let started = Instant::now();
        let checked = check_workspace_files_with(&root, &overrides)?;
        let elapsed = started.elapsed();
        diagnostics = checked.iter().map(|(_, list)| list.len()).sum();
        samples.push(elapsed.as_secs_f64() * 1000.0);
    }
    fs::remove_dir_all(&root)?;

    samples.sort_by(|left, right| left.total_cmp(right));
    let median = samples[samples.len() / 2];
    println!(
        "files={FILES} lines={lines} diagnostics={diagnostics} median_ms={median:.2} samples_ms={samples:?}"
    );
    Ok(())
}
