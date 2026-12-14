//! Headless execution of compiled projects.
//!
//! The real Scratch VM is the only authority on what a project does, so this crate drives
//! the Node harness in `tools/vm-probe` rather than reimplementing the VM. The Rust side
//! marshals the project bytes to a temporary file, runs one fixed number of runtime steps,
//! and brings the observable state back as typed data.
//!
//! A capability that only exists as a one-off shell script is not shipped; this crate is
//! what makes "run the project and look at the state" available to the CLI and to tests.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Environment variable naming the directory that holds the Node harness.
///
/// When set it is authoritative: a stale value is an error, never a silent fallback to
/// the workspace copy.
pub const HEDDLE_VM_DIR: &str = "HEDDLE_VM_DIR";

/// Steps run when the caller does not ask for a specific count.
pub const DEFAULT_STEPS: u32 = 60;

/// The harness script this crate runs, inside [`harness_dir`].
const HARNESS: &str = "run.js";

/// The execution-count harness, alongside [`HARNESS`].
const BENCH: &str = "bench.js";

/// The multi-project timing harness behind [`bench_pairs`].
const CALIBRATE: &str = "calibrate.js";

/// Observable state of one target after a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetTrace {
    /// Named variables, rendered as strings because that is what the VM stores.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Named lists, each element rendered as a string.
    #[serde(default)]
    pub lists: BTreeMap<String, Vec<String>>,
    /// Stage position on the x axis.
    #[serde(default)]
    pub x: f64,
    /// Stage position on the y axis.
    #[serde(default)]
    pub y: f64,
    /// Facing, in Scratch's degrees.
    #[serde(default = "default_direction")]
    pub direction: f64,
}

/// State of every target after a run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    /// One entry per target, keyed by name; the stage is suffixed ` [stage]`.
    #[serde(default)]
    pub targets: BTreeMap<String, TargetTrace>,
}

impl Trace {
    /// Encodes the trace as JSON, the same shape [`run`] parses back.
    ///
    /// # Errors
    ///
    /// Returns [`VmtError::Encode`] if the trace cannot be written as JSON.
    pub fn to_json(&self) -> Result<String, VmtError> {
        serde_json::to_string_pretty(self).map_err(|source| VmtError::Encode { source })
    }
}

/// What one benchmark run observed: how much work the VM did, and how long it took.
///
/// Counts are exact for a program whose loops terminate, because every iteration runs
/// exactly once regardless of how the scheduler splits them across steps. For a program
/// that never finishes, the counts depend on how many iterations fit in the steps asked
/// for, so treat them as a profile of that many steps rather than a fixed total.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BenchTrace {
    /// Runtime steps actually driven.
    #[serde(default)]
    pub steps: u32,
    /// Wall-clock milliseconds spent driving those steps.
    #[serde(default)]
    pub elapsed_ms: f64,
    /// Every block operation executed, summed across opcodes.
    #[serde(default)]
    pub executed_blocks: u64,
    /// Executions per opcode, for example `operator_multiply`.
    #[serde(default)]
    pub operators: BTreeMap<String, u64>,
    /// Scheduler events per name, for example `Sequencer.stepThread`.
    #[serde(default)]
    pub increments: BTreeMap<String, u64>,
}

impl BenchTrace {
    /// How many times a single opcode executed.
    #[must_use]
    pub fn opcode_executions(&self, opcode: &str) -> u64 {
        self.operators.get(opcode).copied().unwrap_or(0)
    }

    /// Total executions of every opcode that starts with `prefix`.
    #[must_use]
    pub fn executions_matching(&self, prefix: &str) -> u64 {
        self.operators
            .iter()
            .filter(|(opcode, _)| opcode.starts_with(prefix))
            .map(|(_, count)| count)
            .sum()
    }

    /// Encodes the benchmark as JSON, the same shape [`bench`] parses back.
    ///
    /// # Errors
    ///
    /// Returns [`VmtError::Encode`] if the benchmark cannot be written as JSON.
    pub fn to_json(&self) -> Result<String, VmtError> {
        serde_json::to_string_pretty(self).map_err(|source| VmtError::Encode { source })
    }
}

/// Why a run did not produce a [`Trace`].
#[derive(Debug)]
pub enum VmtError {
    /// No directory holding the harness script could be found.
    HarnessNotFound {
        /// Every location that was checked, in order.
        searched: Vec<PathBuf>,
    },
    /// A temporary file could not be written, so the run never started.
    Temporary {
        /// The file that could not be written.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The `node` process could not be started at all.
    NodeMissing {
        /// The underlying I/O error from spawning.
        source: std::io::Error,
    },
    /// `node` started but exited non-zero, so there is no trace to trust.
    NodeFailed {
        /// Process exit code, or `None` when the process was killed by a signal.
        status: Option<i32>,
        /// Everything the harness wrote to stderr, trimmed.
        stderr: String,
    },
    /// The harness exited cleanly but printed something that is not a [`Trace`].
    Json {
        /// What the harness printed.
        stdout: String,
        /// Why that is not a trace.
        source: serde_json::Error,
    },
    /// A trace could not be encoded back to JSON.
    Encode {
        /// The underlying serialization error.
        source: serde_json::Error,
    },
}

impl fmt::Display for VmtError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HarnessNotFound { searched } => {
                let places: Vec<String> =
                    searched.iter().map(|p| p.display().to_string()).collect();
                write!(
                    formatter,
                    "cannot find the Scratch VM harness `{HARNESS}`; looked in: {}. \
                     Set {HEDDLE_VM_DIR} to the directory that holds it (see tools/vm-probe)",
                    places.join(", ")
                )
            }
            Self::Temporary { path, source } => {
                write!(formatter, "{}: {source}", path.display())
            }
            Self::NodeMissing { source } => write!(
                formatter,
                "could not start `node` ({source}); install Node.js and put it on PATH"
            ),
            Self::NodeFailed { status, stderr } => {
                let status = status.map_or_else(|| "signal".to_owned(), |code| code.to_string());
                if stderr.is_empty() {
                    write!(
                        formatter,
                        "the Scratch VM harness failed (exit status {status})"
                    )
                } else {
                    write!(
                        formatter,
                        "the Scratch VM harness failed (exit status {status}):\n{stderr}"
                    )
                }
            }
            Self::Json { stdout, source } => write!(
                formatter,
                "the Scratch VM harness printed invalid JSON ({source}); stdout was:\n{stdout}"
            ),
            Self::Encode { source } => write!(formatter, "could not encode the trace: {source}"),
        }
    }
}

impl Error for VmtError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Temporary { source, .. } | Self::NodeMissing { source } => Some(source),
            Self::Json { source, .. } | Self::Encode { source } => Some(source),
            Self::HarnessNotFound { .. } | Self::NodeFailed { .. } => None,
        }
    }
}

/// Runs `project` for `steps` runtime steps and reports the resulting state.
///
/// # Errors
///
/// Returns [`VmtError`] when the harness cannot be found, `node` cannot be started or
/// fails, or the harness prints something that is not a [`Trace`]. Pass at least one step:
/// a project observed before its first step has not run.
pub fn run(project: &[u8], steps: u32) -> Result<Trace, VmtError> {
    let harness = harness_dir()?;
    run_in(&harness, project, steps)
}

/// Runs `project` against a specific harness directory, bypassing [`harness_dir`].
///
/// Split out so the resolution logic can be tested on any machine, with or without Node.
fn run_in(harness: &Path, project: &[u8], steps: u32) -> Result<Trace, VmtError> {
    let stdout = run_script(harness, HARNESS, project, steps)?;
    serde_json::from_str(stdout.trim()).map_err(|source| VmtError::Json { stdout, source })
}

/// Runs `project` for `steps` runtime steps and reports how much work the VM did.
///
/// `steps == 0` drives until every thread finishes (the harness caps the wait), which is
/// the only mode whose counts are deterministic: a terminating program runs each of its
/// iterations exactly once no matter how the scheduler splits them across steps.
///
/// # Errors
///
/// Returns [`VmtError`] on the same conditions as [`run`].
pub fn bench(project: &[u8], steps: u32) -> Result<BenchTrace, VmtError> {
    let harness = harness_dir()?;
    bench_in(&harness, project, steps)
}

/// Runs a benchmark against a specific harness directory.
fn bench_in(harness: &Path, project: &[u8], steps: u32) -> Result<BenchTrace, VmtError> {
    let stdout = run_script(harness, BENCH, project, steps)?;
    serde_json::from_str(stdout.trim()).map_err(|source| VmtError::Json { stdout, source })
}

/// Runs each pair of projects `rounds` times in one Node process and keeps the median
/// difference of each pair, in input order.
///
/// Timing a project in its own process mixes the work it does with process start-up and JIT
/// warm-up, which is larger than a single block's cost. One process, with the baseline
/// measured immediately before its test, is what makes a per-opcode difference measurable;
/// the calibration corpus in the CLI is the only caller.
///
/// # Errors
///
/// Returns [`VmtError`] on the same conditions as [`bench`], plus when the report does not
/// contain one entry per pair.
pub fn bench_pairs(pairs: &[(Vec<u8>, Vec<u8>)], rounds: u32) -> Result<Vec<PairRun>, VmtError> {
    if pairs.is_empty() {
        return Ok(Vec::new());
    }
    let harness = harness_dir()?;
    let directory = batch_directory();

    let result = pairs_in(&harness, &directory, pairs, rounds);
    let _ = fs::remove_dir_all(&directory);
    result
}

/// Writes the pairs to a scratch directory, runs them once, and parses the report.
fn pairs_in(
    harness: &Path,
    directory: &Path,
    pairs: &[(Vec<u8>, Vec<u8>)],
    rounds: u32,
) -> Result<Vec<PairRun>, VmtError> {
    fs::create_dir_all(directory).map_err(|source| VmtError::Temporary {
        path: directory.to_path_buf(),
        source,
    })?;

    let mut entries = Vec::with_capacity(pairs.len());
    for (index, (base, test)) in pairs.iter().enumerate() {
        let base_path = directory.join(format!("pair-{index}-base.sb3"));
        let test_path = directory.join(format!("pair-{index}-test.sb3"));
        for (path, bytes) in [(&base_path, base), (&test_path, test)] {
            fs::write(path, bytes).map_err(|source| VmtError::Temporary {
                path: path.clone(),
                source,
            })?;
        }
        entries.push(serde_json::json!({ "base": base_path, "test": test_path }));
    }

    let spec = directory.join("spec.json");
    let spec_json = serde_json::json!({ "pairs": entries });
    fs::write(&spec, spec_json.to_string()).map_err(|source| VmtError::Temporary {
        path: spec.clone(),
        source,
    })?;

    let output = Command::new("node")
        .arg(harness.join(CALIBRATE))
        .arg(&spec)
        .arg(rounds.max(1).to_string())
        .output()
        .map_err(|source| VmtError::NodeMissing { source })?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VmtError::NodeFailed {
            status: output.status.code(),
            stderr: stderr.trim_end().to_owned(),
        });
    }

    let report: PairReport =
        serde_json::from_str(stdout.trim()).map_err(|source| VmtError::Json {
            stdout: stdout.clone(),
            source,
        })?;
    if report.runs.len() != pairs.len() {
        return Err(VmtError::NodeFailed {
            status: None,
            stderr: format!(
                "the calibration harness returned {} runs for {} pairs",
                report.runs.len(),
                pairs.len()
            ),
        });
    }
    Ok(report.runs)
}

/// One pair's measurement from a [`bench_pairs`] run.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PairRun {
    /// The baseline run whose difference is the median.
    pub base: BenchTrace,
    /// The test run whose difference is the median.
    pub test: BenchTrace,
    /// Milliseconds the test took over its own baseline, the median over the rounds.
    pub delta_ms: f64,
}

/// The pair harness report, as `calibrate.js` prints it.
#[derive(Debug, Deserialize)]
struct PairReport {
    runs: Vec<PairRun>,
}

/// A unique scratch directory for one batch.
fn batch_directory() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("heddle-vmt-batch-{}-{serial}", std::process::id()))
}

/// Writes `project` to a scratch file, runs one harness script over it, and returns stdout.
fn run_script(
    harness: &Path,
    script: &str,
    project: &[u8],
    steps: u32,
) -> Result<String, VmtError> {
    let path = scratch_path();
    fs::write(&path, project).map_err(|source| VmtError::Temporary {
        path: path.clone(),
        source,
    })?;

    let output = Command::new("node")
        .arg(harness.join(script))
        .arg(&path)
        .arg(steps.to_string())
        .output();

    // The temp file is scaffolding, not output: clean it up whether or not node ran.
    let _ = fs::remove_file(&path);

    let output = output.map_err(|source| VmtError::NodeMissing { source })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VmtError::NodeFailed {
            status: output.status.code(),
            stderr: stderr.trim_end().to_owned(),
        });
    }

    Ok(stdout)
}

/// Directory holding the Node harness.
///
/// [`HEDDLE_VM_DIR`] wins when set; otherwise the workspace's `tools/vm-probe` is used.
///
/// # Errors
///
/// Returns [`VmtError::HarnessNotFound`] when no checked directory holds the harness.
pub fn harness_dir() -> Result<PathBuf, VmtError> {
    match std::env::var_os(HEDDLE_VM_DIR) {
        Some(dir) => resolve_harness(Some(Path::new(&dir))),
        None => resolve_harness(None),
    }
}

/// Resolves the harness directory, optionally from an explicit override.
///
/// Reading the environment is kept out of this function so the failure path is testable
/// without mutating process-global state (`std::env::set_var` is `unsafe` in edition 2024
/// and this workspace denies `unsafe_code`).
fn resolve_harness(override_dir: Option<&Path>) -> Result<PathBuf, VmtError> {
    let candidates = match override_dir {
        Some(dir) => vec![dir.to_path_buf()],
        None => vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/vm-probe")],
    };

    let mut searched = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if candidate.join(HARNESS).is_file() {
            return Ok(candidate);
        }
        searched.push(candidate);
    }

    Err(VmtError::HarnessNotFound { searched })
}

/// A unique scratch path for one run.
///
/// `process::id` plus a process-local counter keeps concurrent runs from colliding without
/// consulting the clock, so two runs never depend on timing to find their own file.
fn scratch_path() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("heddle-vmt-{}-{serial}.sb3", std::process::id()))
}

/// Scratch's default facing, used when a harness omits the field.
fn default_direction() -> f64 {
    90.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "targets": {
            "Cat": {
                "variables": { "score": "3" },
                "lists": { "items": ["a", "b"] },
                "x": 12.5,
                "y": -3.0,
                "direction": 90.0
            },
            "Stage [stage]": {
                "variables": {},
                "lists": {},
                "x": 0.0,
                "y": 0.0,
                "direction": 90.0
            }
        }
    }"#;

    #[test]
    fn parses_harness_output() {
        let trace: Trace = serde_json::from_str(SAMPLE).expect("sample trace parses");

        assert_eq!(trace.targets.len(), 2);

        let cat = trace.targets.get("Cat").expect("Cat is present");
        assert_eq!(cat.variables.get("score"), Some(&"3".to_owned()));
        assert_eq!(
            cat.lists.get("items"),
            Some(&vec!["a".to_owned(), "b".to_owned()])
        );
        assert!((cat.x - 12.5).abs() < f64::EPSILON);
        assert!((cat.y + 3.0).abs() < f64::EPSILON);

        let stage = trace
            .targets
            .get("Stage [stage]")
            .expect("stage is present");
        assert!(stage.variables.is_empty());
    }

    #[test]
    fn missing_position_defaults_to_the_stage_origin() {
        let trace: Trace = serde_json::from_str(r#"{"targets":{"Cat":{"variables":{}}}}"#)
            .expect("sparse trace parses");

        let cat = trace.targets.get("Cat").expect("Cat is present");
        assert!((cat.x - 0.0).abs() < f64::EPSILON);
        assert!((cat.direction - 90.0).abs() < f64::EPSILON);
    }

    #[test]
    fn empty_output_is_not_a_trace() {
        // A harness that printed nothing must be an error, not an empty success.
        assert!(serde_json::from_str::<Trace>("").is_err());
    }

    #[test]
    fn round_trips_through_json() {
        let trace: Trace = serde_json::from_str(SAMPLE).expect("sample trace parses");
        let encoded = trace.to_json().expect("trace encodes");
        let decoded: Trace = serde_json::from_str(&encoded).expect("encoded trace parses");
        assert_eq!(trace, decoded);
    }

    #[test]
    fn bogus_harness_dir_is_the_documented_error() {
        let error = resolve_harness(Some(Path::new("heddle-no-such-harness")))
            .expect_err("a missing harness must be an error");

        assert!(matches!(error, VmtError::HarnessNotFound { .. }));
        let message = error.to_string();
        assert!(message.contains(HEDDLE_VM_DIR), "{message}");
        assert!(message.contains("heddle-no-such-harness"), "{message}");
    }

    #[test]
    fn workspace_harness_is_found_when_no_override_is_given() {
        // The repository ships tools/vm-probe/run.js, so resolution must succeed here.
        let directory = resolve_harness(None).expect("workspace harness resolves");
        assert!(directory.join(HARNESS).is_file());
        assert!(directory.join(BENCH).is_file());
        assert!(directory.join(CALIBRATE).is_file());
    }

    #[test]
    fn parses_benchmark_output() {
        let sample = r#"{
            "steps": 30,
            "elapsed_ms": 0.8,
            "executed_blocks": 26,
            "operators": { "operator_multiply": 1, "operator_add": 4, "data_variable": 10 },
            "increments": { "Sequencer.stepThread": 5 }
        }"#;
        let bench: BenchTrace = serde_json::from_str(sample).expect("sample benchmark parses");

        assert_eq!(bench.steps, 30);
        assert_eq!(bench.executed_blocks, 26);
        assert_eq!(bench.opcode_executions("operator_multiply"), 1);
        assert_eq!(bench.executions_matching("operator_"), 5);
        assert_eq!(bench.increments.get("Sequencer.stepThread"), Some(&5));
    }

    #[test]
    fn parses_a_pair_report() {
        let sample = r#"{"rounds":2,"runs":[
            {"base":{"steps":1,"elapsed_ms":1.0,"executed_blocks":1,
                     "operators":{"data_setvariableto":1},"increments":{}},
             "test":{"steps":1,"elapsed_ms":1.5,"executed_blocks":2,
                     "operators":{"operator_add":1,"data_setvariableto":1},"increments":{}},
             "delta_ms":0.25}
        ]}"#;
        let report: PairReport = serde_json::from_str(sample).expect("pair report parses");

        assert_eq!(report.runs.len(), 1);
        assert_eq!(report.runs[0].test.opcode_executions("operator_add"), 1);
        assert_eq!(report.runs[0].base.opcode_executions("operator_add"), 0);
        assert!((report.runs[0].delta_ms - 0.25).abs() < f64::EPSILON);
    }

    #[test]
    fn a_benchmark_with_no_space_left_is_rejected() {
        // A harness that printed nothing must be an error, not an empty benchmark.
        assert!(serde_json::from_str::<BenchTrace>("").is_err());
    }

    #[test]
    fn bench_reports_the_same_harness_error_as_run() {
        let error = bench_in(Path::new("heddle-no-such-harness"), &[], 1)
            .expect_err("a missing harness must be an error");
        // The spawn fails before the directory is consulted, so this is a Node error rather
        // than a parse; either way it must not be a silent empty benchmark.
        assert!(
            matches!(
                error,
                VmtError::NodeMissing { .. } | VmtError::NodeFailed { .. }
            ),
            "{error}"
        );
    }

    #[test]
    fn scratch_paths_are_unique() {
        assert_ne!(scratch_path(), scratch_path());
    }
}
