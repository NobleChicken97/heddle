//! The opcode-cost calibration corpus behind `heddle bench --calibrate`.
//!
//! A weight is only meaningful if it came from the real VM, so the corpus is built as
//! `.sb3` bytes and run through `heddle-vmt` rather than through the Heddle front end: no
//! optimiser, no literal folding, and exactly the measured block as the only difference
//! between a pair of programs.
//!
//! Wall clock is the only clock the VM exposes, and a single reporter costs tens of
//! nanoseconds, so each program repeats the measured block enough times for the difference
//! to clear the noise:
//!
//! - **Nested** reporters (the arithmetic the optimiser trades) are chained [`DEPTH`] deep
//!   inside one store, so every iteration executes [`DEPTH`] of them and the stores cancel.
//! - **Reporter** probes that cannot be nested (a variable read) are the `VALUE` of
//!   [`COPIES`] stores per iteration.
//! - **Statement** probes (a store, a change) are chained [`COPIES`] times per iteration.
//!
//! Both programs in a pair run to completion, back to back, in one Node process. The
//! difference in wall clock divided by the number of executions isolates the marginal cost,
//! and the difference in the profiler's per-opcode counts proves the isolation: every opcode
//! other than the measured one must execute the same number of times in both programs. A
//! measurement that does not prove that is rejected, so the table can never silently
//! describe the wrong loop.

use heddle_sb3::{Block, Sb3, input};
use heddle_vmt::BenchTrace;
use serde_json::json;

/// Stores, statements or copies per loop iteration for the slots that cannot be nested.
pub(crate) const COPIES: u32 = 8;

/// Nested reporters per store for the arithmetic probes.
///
/// A nested chain keeps one store per iteration, so the measured operator is most of the
/// work in the test run instead of a rounding error beside the store.
pub(crate) const DEPTH: u32 = 32;

/// Where the measured block sits in the loop body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A numeric reporter nested `DEPTH` deep inside one store's `VALUE`.
    Nested,
    /// A reporter consumed by each of `COPIES` stores.
    Reporter,
    /// A statement chained `COPIES` times after the baseline store.
    Statement,
}

/// One opcode under measurement and the block that executes it.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    /// The opcode the profiler must count, and the table key.
    pub(crate) opcode: &'static str,
    /// The block, with literal operands only.
    pub(crate) block: Block,
    /// How the block is attached to the loop body.
    pub(crate) slot: Slot,
}

impl Probe {
    /// Executions the test program adds per loop iteration.
    pub(crate) fn factor(&self) -> u32 {
        match self.slot {
            Slot::Nested => DEPTH,
            Slot::Reporter | Slot::Statement => COPIES,
        }
    }

    /// Stores in the baseline and in a reporter/statement test.
    pub(crate) fn stores(&self) -> u32 {
        match self.slot {
            Slot::Nested => 1,
            Slot::Reporter | Slot::Statement => COPIES,
        }
    }
}

/// The measured cost of one opcode execution.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    /// The measured opcode.
    pub(crate) opcode: &'static str,
    /// Executions of the opcode the test program adds over its baseline.
    pub(crate) executions: u64,
    /// Best (median) wall clock of the baseline, in milliseconds.
    pub(crate) base_ms: f64,
    /// Wall clock of the test program in the same round, in milliseconds.
    pub(crate) test_ms: f64,
    /// Marginal nanoseconds per execution.
    pub(crate) ns_per_op: f64,
    /// Cost relative to one `operator_add`, which is the unit.
    pub(crate) weight: f64,
    /// Whether the marginal cost rose above the measurement noise.
    pub(crate) above_noise: bool,
}

/// The opcode every weight is a multiple of.
pub(crate) const UNIT_OPCODE: &str = "operator_add";

/// Builds the corpus: one probe per opcode the optimiser can trade.
///
/// The list follows what a pass actually needs a price for — the arithmetic in the hoisting
/// whitelist, and variable access, which is what a hoist trades against. Other opcodes keep
/// [`heddle_opt::cost::DEFAULT_WEIGHT`] rather than a number measured at the edge of the
/// noise floor.
#[must_use]
pub(crate) fn probes() -> Vec<Probe> {
    fn nested(opcode: &'static str, left: f64, right: f64) -> Probe {
        let mut block = Block::new(opcode);
        block.inputs.insert("NUM1".to_owned(), input::number(left));
        block.inputs.insert("NUM2".to_owned(), input::number(right));
        Probe {
            opcode,
            block,
            slot: Slot::Nested,
        }
    }

    let mut read = Block::new("data_variable");
    read.fields
        .insert("VARIABLE".to_owned(), json!(["y", "vy"]));

    let mut set = Block::new("data_setvariableto");
    set.fields.insert("VARIABLE".to_owned(), json!(["x", "vx"]));
    set.inputs.insert("VALUE".to_owned(), input::number(9.0));

    let mut change = Block::new("data_changevariableby");
    change
        .fields
        .insert("VARIABLE".to_owned(), json!(["y", "vy"]));
    change.inputs.insert("VALUE".to_owned(), input::number(1.0));

    vec![
        nested(UNIT_OPCODE, 2.0, 3.0),
        nested("operator_subtract", 7.0, 2.0),
        nested("operator_multiply", 2.0, 3.0),
        nested("operator_divide", 7.0, 2.0),
        nested("operator_mod", 7.0, 3.0),
        Probe {
            opcode: "data_variable",
            block: read,
            slot: Slot::Reporter,
        },
        Probe {
            opcode: "data_setvariableto",
            block: set,
            slot: Slot::Statement,
        },
        Probe {
            opcode: "data_changevariableby",
            block: change,
            slot: Slot::Statement,
        },
    ]
}

/// One program of the corpus: a green-flag hat over `repeat iterations { body }`.
///
/// `stores` is the number of baseline stores, which the caller takes from
/// [`Probe::stores`] so both halves of a pair agree.
fn build(iterations: u32, stores: u32, probe: Option<&Probe>) -> Sb3 {
    let mut sb3 = Sb3::minimal();
    let sprite = &mut sb3.project.targets[1];
    sprite
        .variables
        .insert("vx".to_owned(), ("x".to_owned(), json!(0)));
    sprite
        .variables
        .insert("vy".to_owned(), ("y".to_owned(), json!(2)));

    let mut hat = Block::hat("event_whenflagclicked", 0, 0);
    hat.next = Some("repeat".to_owned());

    let mut repeat = Block::new("control_repeat");
    repeat
        .inputs
        .insert("TIMES".to_owned(), input::number(f64::from(iterations)));
    repeat
        .inputs
        .insert("SUBSTACK".to_owned(), input::substack("set0"));
    repeat.parent = Some("hat".to_owned());

    let statements = probe.filter(|probe| probe.slot == Slot::Statement);
    for copy in 0..stores {
        let last = copy + 1 == stores;
        let mut set = Block::new("data_setvariableto");
        set.fields.insert("VARIABLE".to_owned(), json!(["x", "vx"]));
        set.parent = Some(if copy == 0 {
            "repeat".to_owned()
        } else {
            format!("set{}", copy - 1)
        });
        set.next = if last {
            statements.map(|_| "probe0".to_owned())
        } else {
            Some(format!("set{}", copy + 1))
        };

        match probe {
            Some(probe) if probe.slot == Slot::Reporter => {
                set.inputs.insert(
                    "VALUE".to_owned(),
                    input::over_number(&format!("probe{copy}")),
                );
                let mut block = probe.block.clone();
                block.parent = Some(format!("set{copy}"));
                sprite.blocks.insert(format!("probe{copy}"), block);
            }
            Some(probe) if probe.slot == Slot::Nested => {
                set.inputs.insert(
                    "VALUE".to_owned(),
                    input::over_number(&format!("probe{}", DEPTH - 1)),
                );
                add_nested(sprite, probe);
            }
            _ => {
                set.inputs.insert("VALUE".to_owned(), input::number(1.0));
            }
        }
        sprite.blocks.insert(format!("set{copy}"), set);
    }

    if let Some(probe) = statements {
        for copy in 0..COPIES {
            let mut block = probe.block.clone();
            block.parent = Some(if copy == 0 {
                format!("set{}", stores - 1)
            } else {
                format!("probe{}", copy - 1)
            });
            block.next = (copy + 1 < COPIES).then(|| format!("probe{}", copy + 1));
            sprite.blocks.insert(format!("probe{copy}"), block);
        }
    }

    sprite.blocks.insert("hat".to_owned(), hat);
    sprite.blocks.insert("repeat".to_owned(), repeat);
    sb3
}

/// Chains the probe block [`DEPTH`] deep: `probe31` wraps `probe30` ... wraps `probe0`.
fn add_nested(sprite: &mut heddle_sb3::Target, probe: &Probe) {
    for level in 0..DEPTH {
        let mut block = probe.block.clone();
        if level > 0 {
            block.inputs.insert(
                "NUM1".to_owned(),
                input::over_number(&format!("probe{}", level - 1)),
            );
        }
        block.parent = Some(if level + 1 < DEPTH {
            format!("probe{}", level + 1)
        } else {
            "set0".to_owned()
        });
        sprite.blocks.insert(format!("probe{level}"), block);
    }
}

/// Encodes one program of the corpus.
fn bytes(iterations: u32, stores: u32, probe: Option<&Probe>) -> Result<Vec<u8>, String> {
    build(iterations, stores, probe)
        .to_bytes()
        .map_err(|error| format!("could not encode the calibration program: {error}"))
}

/// Encodes the baseline and the test program for one probe.
///
/// # Errors
///
/// Returns an error when a project cannot be written as `.sb3`.
pub(crate) fn pair(iterations: u32, probe: &Probe) -> Result<(Vec<u8>, Vec<u8>), String> {
    let stores = probe.stores();
    Ok((
        bytes(iterations, stores, None)?,
        bytes(iterations, stores, Some(probe))?,
    ))
}

/// Proves that the two programs differ only by `expected` executions of `opcode`.
fn check_delta(
    opcode: &str,
    base: &BenchTrace,
    test: &BenchTrace,
    expected: u64,
) -> Result<(), String> {
    let mut keys: Vec<&String> = base.operators.keys().chain(test.operators.keys()).collect();
    keys.sort_unstable();
    keys.dedup();

    for key in keys {
        let before = i128::from(base.opcode_executions(key));
        let after = i128::from(test.opcode_executions(key));
        let wanted = if key == opcode {
            i128::from(expected)
        } else {
            0
        };
        let actual = after - before;
        if actual != wanted {
            return Err(format!(
                "the `{opcode}` corpus is not isolated: `{key}` executed {before} times in \
                 the baseline and {after} in the test (expected a difference of {wanted})"
            ));
        }
    }
    Ok(())
}

/// Runs the corpus once and proves every pair is isolated, without measuring weights.
///
/// This is the check CI can afford: it depends only on the profiler's counts, so it cannot
/// be flaky on a shared runner the way a wall clock can.
///
/// # Errors
///
/// Returns an error when a program cannot be encoded or run, or when a pair is not isolated.
pub(crate) fn verify(iterations: u32) -> Result<Vec<(&'static str, u64)>, String> {
    if iterations == 0 {
        return Err("--iterations must be at least 1".to_owned());
    }
    run(iterations, 1, false).map(|rows| {
        rows.into_iter()
            .map(|row| (row.opcode, row.executions))
            .collect()
    })
}

/// Measures every probe against its own baseline.
///
/// A pair whose marginal cost is not above the noise is reported with `above_noise: false`
/// rather than rejected: isolation is still proven, and a short run is a fast way to check
/// the corpus. Filling the table takes a long one.
///
/// # Errors
///
/// Returns an error when a program cannot be encoded or run, when a pair is not isolated, or
/// when the unit itself is not measurable.
pub(crate) fn measure(iterations: u32, rounds: u32) -> Result<Vec<Row>, String> {
    if iterations == 0 {
        return Err("--iterations must be at least 1".to_owned());
    }
    let mut rows = run(iterations, rounds, true)?;

    let unit = rows
        .iter()
        .find(|row| row.opcode == UNIT_OPCODE)
        .map(|row| row.ns_per_op)
        .filter(|unit| *unit > 0.0)
        .ok_or_else(|| {
            format!(
                "the `{UNIT_OPCODE}` measurement is not above the noise, so there is no unit \
                 to normalise against; raise --iterations or --repeat"
            )
        })?;
    for row in &mut rows {
        row.weight = row.ns_per_op / unit;
    }
    Ok(rows)
}

/// Runs the whole corpus and returns one row per probe.
fn run(iterations: u32, rounds: u32, measure: bool) -> Result<Vec<Row>, String> {
    let corpus = probes();
    let mut pairs = Vec::with_capacity(corpus.len());
    for probe in &corpus {
        pairs.push(pair(iterations, probe)?);
    }

    // One Node process for the whole corpus: process start-up and JIT warm-up are shared,
    // and each baseline is timed immediately before its own test.
    let runs = heddle_vmt::bench_pairs(&pairs, rounds).map_err(|error| error.to_string())?;

    let mut rows = Vec::with_capacity(corpus.len());
    for (probe, run) in corpus.iter().zip(runs) {
        let expected = u64::from(iterations) * u64::from(probe.factor());
        check_delta(probe.opcode, &run.base, &run.test, expected)?;

        let ns_per_op = if measure {
            (run.delta_ms * 1_000_000.0 / expected as f64).max(0.0)
        } else {
            0.0
        };
        rows.push(Row {
            opcode: probe.opcode,
            executions: expected,
            base_ms: run.base.elapsed_ms,
            test_ms: run.test.elapsed_ms,
            ns_per_op,
            weight: 0.0,
            above_noise: ns_per_op > 0.0,
        });
    }
    Ok(rows)
}

/// Prints the measured table.
pub(crate) fn print_table(rows: &[Row], iterations: u32, rounds: u32) {
    println!(
        "calibrated {iterations} iterations, median of {rounds} rounds, \
         unit = `{UNIT_OPCODE}`"
    );
    println!();
    println!(
        "{:<24} {:>12} {:>10} {:>10} {:>8}  ",
        "opcode", "executions", "ns/op", "weight", "vs unit"
    );
    for row in rows {
        println!(
            "{:<24} {:>12} {:>10.1} {:>10.2} {:>8.2}x  {}",
            row.opcode,
            row.executions,
            row.ns_per_op,
            row.weight,
            row.weight,
            if row.above_noise { "" } else { "below noise" }
        );
    }
    println!();

    let noisy = rows.iter().filter(|row| !row.above_noise).count();
    if noisy > 0 {
        println!(
            "{noisy} opcode(s) did not clear the noise floor; raise --iterations or --repeat \
             before pasting the table"
        );
        println!();
        return;
    }

    println!("paste into crates/heddle-opt/src/cost.rs:");
    println!();
    for row in rows {
        println!("    (\"{}\", {:.2}),", row.opcode, row.weight);
    }
}

/// Prints the measurement as one JSON object.
///
/// # Errors
///
/// Returns an error if the report cannot be encoded.
pub(crate) fn print_json(rows: &[Row], iterations: u32, rounds: u32) -> Result<(), String> {
    let entries: Vec<String> = rows
        .iter()
        .map(|row| {
            format!(
                "{{\"opcode\":{},\"executions\":{},\"ns\":{:.3},\"weight\":{:.4},\
                 \"above_noise\":{}}}",
                crate::json_string(row.opcode),
                row.executions,
                row.ns_per_op,
                row.weight,
                row.above_noise
            )
        })
        .collect();
    let unit = rows
        .iter()
        .find(|row| row.opcode == UNIT_OPCODE)
        .map_or(0.0, |row| row.ns_per_op);
    println!(
        "{{\"iterations\":{iterations},\"rounds\":{rounds},\"copies\":{COPIES},\
         \"depth\":{DEPTH},\"unit\":{},\"unit_ns\":{unit:.3},\"opcodes\":[{}]}}",
        crate::json_string(UNIT_OPCODE),
        entries.join(",")
    );
    Ok(())
}

/// Prints a verification report.
pub(crate) fn print_verification(verified: &[(&str, u64)], iterations: u32) {
    println!(
        "verified {} opcode pairs, {iterations} iterations each (nested x{DEPTH}, \
         else x{COPIES})",
        verified.len()
    );
}

/// Prints a verification report as one JSON object.
///
/// # Errors
///
/// Returns an error if the report cannot be encoded.
pub(crate) fn print_verification_json(
    verified: &[(&str, u64)],
    iterations: u32,
) -> Result<(), String> {
    let entries: Vec<String> = verified
        .iter()
        .map(|(opcode, executions)| {
            format!(
                "{{\"opcode\":{},\"executions\":{executions}}}",
                crate::json_string(opcode)
            )
        })
        .collect();
    println!(
        "{{\"verified\":{},\"iterations\":{iterations},\"copies\":{COPIES},\"depth\":{DEPTH},\
         \"opcodes\":[{}]}}",
        verified.len(),
        entries.join(", ")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use heddle_sb3::Project;

    use super::{COPIES, DEPTH, Slot, build, probes};

    fn opcode_counts(project: &Project) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for target in &project.targets {
            for block in target.blocks.values() {
                *counts.entry(block.opcode.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    #[test]
    fn every_probe_differs_from_its_baseline_by_exactly_its_factor() {
        for probe in probes() {
            let stores = probe.stores();
            let baseline = build(8, stores, None);
            let test = build(8, stores, Some(&probe));
            let base_counts = opcode_counts(&baseline.project);
            let counts = opcode_counts(&test.project);

            let mut keys: Vec<&String> = base_counts.keys().chain(counts.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            for key in keys {
                let before = base_counts.get(key).copied().unwrap_or(0);
                let after = counts.get(key).copied().unwrap_or(0);
                let expected = if key == probe.opcode {
                    probe.factor() as usize
                } else {
                    0
                };
                assert_eq!(
                    after - before,
                    expected,
                    "the `{}` corpus changes the count of `{key}`",
                    probe.opcode
                );
            }
        }
    }

    #[test]
    fn a_nested_probe_chains_one_store_full_of_reporters() {
        let probe = probes()
            .into_iter()
            .find(|probe| probe.opcode == "operator_multiply")
            .expect("the corpus measures a multiply");
        assert_eq!(probe.slot, Slot::Nested);
        let project = build(4, 1, Some(&probe)).project;
        let sprite = &project.targets[1];

        // The store reads the outermost link; each link reads the one before it.
        assert_eq!(
            sprite.blocks["set0"].inputs["VALUE"],
            serde_json::json!([3, format!("probe{}", DEPTH - 1), [4, "0"]])
        );
        assert_eq!(
            sprite.blocks["repeat"].inputs["SUBSTACK"],
            serde_json::json!([2, "set0"])
        );
        for level in 1..DEPTH {
            assert_eq!(
                sprite.blocks[&format!("probe{level}")].inputs["NUM1"],
                serde_json::json!([3, format!("probe{}", level - 1), [4, "0"]])
            );
        }
        assert!(sprite.blocks["probe0"].inputs["NUM1"].is_array());
    }

    #[test]
    fn a_reporter_probe_feeds_each_of_the_stores() {
        let probe = probes()
            .into_iter()
            .find(|probe| probe.opcode == "data_variable")
            .expect("the corpus measures a read");
        assert_eq!(probe.slot, Slot::Reporter);
        let project = build(4, COPIES, Some(&probe)).project;
        for copy in 0..COPIES {
            assert_eq!(
                project.targets[1].blocks[&format!("set{copy}")].inputs["VALUE"],
                serde_json::json!([3, format!("probe{copy}"), [4, "0"]])
            );
            assert_eq!(
                project.targets[1].blocks[&format!("probe{copy}")].opcode,
                "data_variable"
            );
        }
    }

    #[test]
    fn a_statement_probe_is_chained_after_the_stores() {
        let probe = probes()
            .into_iter()
            .find(|probe| probe.opcode == "data_changevariableby")
            .expect("the corpus measures a variable change");
        assert_eq!(probe.slot, Slot::Statement);
        let project = build(4, COPIES, Some(&probe)).project;

        assert_eq!(
            project.targets[1].blocks[&format!("set{}", COPIES - 1)]
                .next
                .as_deref(),
            Some("probe0")
        );
        for copy in 0..COPIES {
            assert_eq!(
                project.targets[1].blocks[&format!("probe{copy}")].opcode,
                "data_changevariableby"
            );
        }
    }

    #[test]
    fn the_baseline_script_runs_the_loop_and_the_loop_runs_the_stores() {
        let project = build(4, COPIES, None).project;
        let sprite = &project.targets[1];
        assert_eq!(sprite.blocks["hat"].next.as_deref(), Some("repeat"));
        assert_eq!(
            sprite.blocks["repeat"].inputs["SUBSTACK"],
            serde_json::json!([2, "set0"])
        );
        assert_eq!(
            sprite.blocks["repeat"].inputs["TIMES"],
            serde_json::json!([1, [4, "4"]])
        );
        for copy in 0..COPIES - 1 {
            assert_eq!(
                sprite.blocks[&format!("set{copy}")].next.as_deref(),
                Some(format!("set{}", copy + 1).as_str())
            );
        }
        assert_eq!(sprite.blocks[&format!("set{}", COPIES - 1)].next, None);
        assert!(!sprite.blocks.keys().any(|id| id.starts_with("probe")));
    }
}
