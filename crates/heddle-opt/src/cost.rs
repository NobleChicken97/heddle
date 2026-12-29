//! A calibrated cost per opcode, measured in the real Scratch VM.
//!
//! The table is the numeric answer to "is this rewrite worth it?", which the optimiser
//! cannot get from block counts: a Scratch block is not one unit of work. Every weight is
//! a multiple of one `operator_add` executed inside a `repeat` loop with literal operands.
//!
//! # How the numbers were measured
//!
//! `heddle bench --calibrate` builds a pair of programs per opcode: a baseline loop and a
//! loop identical except for the measured block. Arithmetic is chained 32 deep inside one
//! store, a variable read feeds 8 stores, and a statement is chained 8 times, so the
//! measured work is a large share of the run and not a rounding error. Both halves run to
//! completion in the real VM through `heddle-vmt`, back to back in one Node process, and the
//! median of the per-round differences divided by the execution count is the marginal cost.
//!
//! The profiler's per-opcode counts must differ by exactly that many executions of the
//! measured opcode and nothing else, or the measurement is rejected, so a table entry cannot
//! describe a program that ran something else.
//!
//! Measured 2026-12-14 on Windows 11 x86-64, Node 26, `tools/vm-probe`'s `scratch-vm`,
//! 200,000 iterations per program, median of 5 rounds. Two independent runs of the command
//! agreed within about 10% for arithmetic and 20% for variable access. Re-run the command on
//! the machine that matters; the weights are wall-clock ratios, not a specification.
//!
//! # What the numbers mean for a pass
//!
//! A variable read costs several arithmetic operations, not a fraction of one: `scratch-vm`
//! looks the variable up by id and converts it through Scratch's string-cast rules. That is
//! why hoisting (replace an expression with a store plus a read) is only a win for loops
//! that run several times, and why [`hoisting_pays`] exists rather than a fixed rule.

use heddle_ir::{ProjectIr, TargetIr, ValueRef};

/// The weight of a block that was never measured.
///
/// One unit is the point of the table: an unmeasured statement costs about what a plain
/// block does, and inventing a finer number for it would be a guess.
pub const DEFAULT_WEIGHT: f64 = 1.0;

/// The opcode every weight is a multiple of.
pub const UNIT_OPCODE: &str = "operator_add";

/// The weight of a variable read, which every hoisted expression trades against.
pub const READ_OPCODE: &str = "data_variable";

/// The weight of the store a hoisted expression needs.
pub const STORE_OPCODE: &str = "data_setvariableto";

/// Measured weights, in units of one `operator_add`.
///
/// The list follows what a pass can trade: the arithmetic in the hoisting whitelist, and
/// variable access, which is what a hoist trades against. An opcode not listed here gets
/// [`DEFAULT_WEIGHT`] rather than a number measured at the edge of the noise floor.
///
/// The list is kept in two-decimal form because that is the measurement's resolution; more
/// digits would claim precision the run does not have.
const MEASURED: [(&str, f64); 8] = [
    ("operator_add", 1.00),
    ("operator_subtract", 0.98),
    ("operator_multiply", 1.03),
    ("operator_divide", 1.12),
    ("operator_mod", 1.35),
    ("data_variable", 2.15),
    ("data_setvariableto", 3.98),
    ("data_changevariableby", 4.66),
];

/// The measured weight of one execution of `opcode`.
///
/// # Examples
///
/// ```
/// assert_eq!(heddle_opt::cost::opcode_weight(heddle_opt::cost::UNIT_OPCODE), 1.0);
/// assert_eq!(heddle_opt::cost::opcode_weight("no_such_opcode"), 1.0);
/// ```
#[must_use]
pub fn opcode_weight(opcode: &str) -> f64 {
    MEASURED
        .iter()
        .find(|(name, _)| *name == opcode)
        .map_or(DEFAULT_WEIGHT, |(_, weight)| *weight)
}

/// The weighted cost of a block multiset: every block counted once.
pub fn weighted_blocks<'a>(opcodes: impl IntoIterator<Item = &'a str>) -> f64 {
    opcodes.into_iter().map(opcode_weight).sum()
}

/// The weighted cost of a whole project as emitted: every block counted once.
///
/// A loop body counts once, not once per iteration; use [`weighted_executions`] with a
/// measured trace when the loop count matters.
#[must_use]
pub fn weighted_cost(project: &ProjectIr) -> f64 {
    weighted_blocks(
        project
            .targets
            .iter()
            .flat_map(|target| target.blocks.values())
            .map(|block| block.opcode.as_str()),
    )
}

/// The weighted cost of a measured execution profile.
pub fn weighted_executions<'a>(executions: impl IntoIterator<Item = (&'a str, u64)>) -> f64 {
    executions
        .into_iter()
        .map(|(opcode, count)| opcode_weight(opcode) * count as f64)
        .sum()
}

/// The weighted cost of the expression rooted at `root`, including the reporters it reads.
///
/// Statements are not expressions, but a pass that moves a reporter also moves whatever it
/// reads, so the walk follows every input slot.
#[must_use]
pub fn expression_cost(target: &TargetIr, root: &str) -> f64 {
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![root.to_owned()];
    let mut total = 0.0;
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(block) = target.blocks.get(&id) else {
            continue;
        };
        total += opcode_weight(&block.opcode);
        for value in block.inputs.values() {
            if let Some(child) = value.block() {
                stack.push(child.clone());
            }
        }
    }
    total
}

/// The trip count at which hoisting stops losing, if there is one.
///
/// Before hoisting, the expression costs `expression` per iteration. After, it is evaluated
/// once, stored once, and every iteration pays a read instead. The rewrite therefore pays
/// when
///
/// ```text
/// trips * (expression - read) > expression + store
/// ```
///
/// and there is no break-even at all when a read costs as much as the expression.
#[must_use]
pub fn break_even_trips(expression: f64, read: f64, store: f64) -> Option<f64> {
    let saved = expression - read;
    (saved > 0.0).then_some((expression + store) / saved)
}

/// Whether hoisting `root` out of a loop that runs `trips` times is worth the blocks.
///
/// `None` means the trip count is not a literal. A computed count is treated as many
/// iterations: a `repeat` whose count is a reporter, a `repeat until`, and a `forever` are
/// the shapes a hoist is for, and refusing them would silently disable the pass. A literal
/// count can prove a loss, and then the expression stays where it is.
#[must_use]
pub fn hoisting_pays(target: &TargetIr, root: &str, trips: Option<u64>) -> bool {
    let expression = expression_cost(target, root);
    let read = opcode_weight(READ_OPCODE);
    let store = opcode_weight(STORE_OPCODE);
    match (break_even_trips(expression, read, store), trips) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(threshold), Some(trips)) => trips as f64 >= threshold,
    }
}

/// The literal trip count of a `repeat` loop, or `None` when it is not a literal.
#[must_use]
pub fn literal_trips(block: &heddle_ir::Block) -> Option<u64> {
    match block.inputs.get("TIMES")? {
        ValueRef::Literal(heddle_ir::Literal::Number { value, .. }) => {
            (*value >= 0.0).then_some(*value as u64)
        }
        ValueRef::Menu(_)
        | ValueRef::Block(_)
        | ValueRef::Literal(_)
        | ValueRef::Shadowed { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use heddle_ir::ProjectIr;
    use heddle_sb3::{Block, Project, Target};
    use serde_json::json;

    use super::{
        DEFAULT_WEIGHT, READ_OPCODE, STORE_OPCODE, UNIT_OPCODE, break_even_trips, expression_cost,
        hoisting_pays, literal_trips, opcode_weight, weighted_blocks, weighted_cost,
        weighted_executions,
    };

    #[test]
    fn the_unit_and_unknown_opcodes_are_one() {
        assert!((opcode_weight(UNIT_OPCODE) - 1.0).abs() < f64::EPSILON);
        assert!((opcode_weight("motion_movesteps") - DEFAULT_WEIGHT).abs() < f64::EPSILON);
    }

    #[test]
    fn a_read_costs_more_than_an_arithmetic_operation() {
        // The measured fact the hoisting decision turns on; if this flips, ADR-0009 is wrong.
        assert!(opcode_weight(READ_OPCODE) > opcode_weight("operator_multiply"));
        assert!(opcode_weight(STORE_OPCODE) > opcode_weight("operator_add"));
    }

    #[test]
    fn weighted_blocks_and_executions_agree_on_one_execution() {
        let opcodes = ["operator_add", "operator_multiply", "data_variable"];
        let once = weighted_blocks(opcodes);
        assert!((weighted_executions(opcodes.iter().map(|op| (*op, 1))) - once).abs() < 1e-9);
        assert!((weighted_executions(opcodes.iter().map(|op| (*op, 2))) - 2.0 * once).abs() < 1e-9);
    }

    #[test]
    fn a_written_expression_is_priced_with_its_operands() {
        let ir = ProjectIr::from_project(&expression_project()).expect("valid project");
        let target = &ir.targets[1];
        let total = expression_cost(target, "mul");

        let expected = opcode_weight("operator_multiply") + opcode_weight("data_variable");
        assert!((total - expected).abs() < 1e-9, "{total} != {expected}");

        let every_block: f64 = target
            .blocks
            .values()
            .map(|block| opcode_weight(&block.opcode))
            .sum();
        assert!((weighted_cost(&ir) - every_block).abs() < 1e-9);
        assert!(
            weighted_cost(&ir) > total,
            "the project holds more than the expression"
        );
    }

    #[test]
    fn break_even_is_where_the_store_and_the_expression_are_paid_back() {
        // Saving 1 per iteration, paying 3 once: three iterations break even.
        let threshold = break_even_trips(2.0, 1.0, 1.0).expect("a saving exists");
        assert!((threshold - 3.0).abs() < 1e-9);
        // A read that costs as much as the expression can never pay.
        assert!(break_even_trips(1.0, 1.0, 1.0).is_none());
        assert!(break_even_trips(0.5, 1.0, 1.0).is_none());
    }

    #[test]
    fn a_single_iteration_loop_never_pays_and_an_unknown_count_does() {
        let ir = ProjectIr::from_project(&expression_project()).expect("valid project");
        let target = &ir.targets[1];
        assert!(!hoisting_pays(target, "mul", Some(1)));
        assert!(hoisting_pays(target, "mul", None));
    }

    #[test]
    fn the_measured_break_even_for_the_example_expression_is_reachable() {
        // `radius * 3` inside a loop: one multiply plus one read per iteration, replaced by
        // one read plus a one-off store. Measured weights put the break-even in the tens.
        let ir = ProjectIr::from_project(&expression_project()).expect("valid project");
        let target = &ir.targets[1];
        let expression = expression_cost(target, "mul");
        let threshold = break_even_trips(
            expression,
            opcode_weight(READ_OPCODE),
            opcode_weight(STORE_OPCODE),
        )
        .expect("a multiply is worth hoisting eventually");
        assert!(
            (2.0..=64.0).contains(&threshold),
            "break-even of {threshold} iterations is outside the plausible range"
        );
        assert!(hoisting_pays(target, "mul", Some(64)));
    }

    #[test]
    fn literal_trip_counts_are_read_from_the_times_input() {
        let ir = ProjectIr::from_project(&expression_project()).expect("valid project");
        let repeat = &ir.targets[1].blocks["repeat"];
        assert_eq!(literal_trips(repeat), Some(12));
    }

    /// `repeat 12 { total = radius * 3 }` — the shape `examples/hoist.hd` uses.
    fn expression_project() -> Project {
        let stage = Target::stage();
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("vradius".to_owned(), ("radius".to_owned(), json!(2)));
        sprite
            .variables
            .insert("vtotal".to_owned(), ("total".to_owned(), json!(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.next = Some("repeat".to_owned());

        let mut repeat = Block::new("control_repeat");
        repeat
            .inputs
            .insert("TIMES".to_owned(), json!([1, [6, "12"]]));
        repeat
            .inputs
            .insert("SUBSTACK".to_owned(), json!([2, "set"]));
        repeat.parent = Some("hat".to_owned());

        let mut set = Block::new("data_setvariableto");
        set.fields
            .insert("VARIABLE".to_owned(), json!(["total", "vtotal"]));
        set.inputs
            .insert("VALUE".to_owned(), json!([3, "add", [4, "0"]]));
        set.parent = Some("repeat".to_owned());

        let mut add = Block::new("operator_add");
        add.inputs
            .insert("NUM1".to_owned(), json!([3, "read_total", [4, "0"]]));
        add.inputs
            .insert("NUM2".to_owned(), json!([3, "mul", [4, "0"]]));
        add.parent = Some("set".to_owned());

        let mut mul = Block::new("operator_multiply");
        mul.inputs
            .insert("NUM1".to_owned(), json!([3, "read_radius", [4, "0"]]));
        mul.inputs.insert("NUM2".to_owned(), json!([1, [4, "3"]]));
        mul.parent = Some("add".to_owned());

        let mut read_total = Block::new("data_variable");
        read_total
            .fields
            .insert("VARIABLE".to_owned(), json!(["total", "vtotal"]));
        read_total.parent = Some("add".to_owned());

        let mut read_radius = Block::new("data_variable");
        read_radius
            .fields
            .insert("VARIABLE".to_owned(), json!(["radius", "vradius"]));
        read_radius.parent = Some("mul".to_owned());

        sprite.blocks.insert("hat".to_owned(), hat);
        sprite.blocks.insert("repeat".to_owned(), repeat);
        sprite.blocks.insert("set".to_owned(), set);
        sprite.blocks.insert("add".to_owned(), add);
        sprite.blocks.insert("mul".to_owned(), mul);
        sprite.blocks.insert("read_total".to_owned(), read_total);
        sprite.blocks.insert("read_radius".to_owned(), read_radius);

        Project {
            targets: vec![stage, sprite],
            ..Project::default()
        }
    }
}
