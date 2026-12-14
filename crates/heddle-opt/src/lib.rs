//! Optimization passes over the Heddle IR.
//!
//! The first pass is loop-invariant hoisting: an arithmetic reporter whose operands cannot
//! change during a loop is evaluated once before the loop and read from a temporary inside
//! it. The rule is deliberately narrow â€” whitelisted numeric operators, operands that are
//! literals or reads of variables the loop never assigns, and no procedure calls, yields,
//! broadcasts or clones anywhere in the body. A pure reporter that reads a variable assigned
//! by the loop is not invariant, and a volatile reporter (`mouse_x`, `timer`, ...) is not in
//! the whitelist at all, so neither can be hoisted.
//!
//! Correctness is not the only gate: a hoist replaces a per-iteration expression with a
//! per-iteration variable read and a one-off store, and [`cost`] says a read costs several
//! arithmetic operations in the real VM. A loop whose literal count cannot pay that back is
//! left alone (ADR-0009).

pub mod cost;

use std::collections::BTreeSet;

use heddle_ir::{Block, Field, Id, ProjectIr, TargetIr, ValueRef, ids::IdAllocator};

/// What a pass changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoistStats {
    /// Number of expressions moved out of a loop.
    pub hoisted: u64,
}

/// Which passes the pipeline runs, and therefore which rewrites a build may perform.
///
/// The default runs nothing, so a build that asks for no optimisation still converts to the
/// IR and back — the pipeline is the build path, not an add-on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Passes {
    /// Loop-invariant hoisting. Off by default: most of the corpus loops too few times to
    /// pay for the store and the read (ADR-0009).
    pub hoist: bool,
}

/// What one pipeline run changed, summed over every pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PassStats {
    /// Number of expressions moved out of a loop.
    pub hoisted: u64,
}

/// Runs every enabled pass over `project`, in a fixed order.
///
/// The order is part of the contract. A pass that prices a loop body runs after the passes
/// that shrink it, so hoisting is last (and currently the only pass). Adding a pass means
/// adding a field to [`Passes`] and one call here, rather than another `Sb3 -> IR -> Sb3`
/// round trip at the call site.
pub fn run(project: &mut ProjectIr, passes: Passes) -> PassStats {
    let mut stats = PassStats::default();
    if passes.hoist {
        stats.hoisted = hoist(project).hoisted;
    }
    stats
}

/// Hoists loop-invariant arithmetic in every target.
pub fn hoist(project: &mut ProjectIr) -> HoistStats {
    let mut stats = HoistStats::default();
    // Seeded from the whole project before any target is borrowed mutably, so an id the pass
    // allocates can never collide with one the emitter made in another target.
    let mut ids = IdAllocator::for_project(project);
    for target in &mut project.targets {
        stats.hoisted += hoist_target(target, &mut ids);
    }
    stats
}

/// Numeric reporters with no side effects and no volatile read.
const PURE: [&str; 5] = [
    "operator_add",
    "operator_subtract",
    "operator_multiply",
    "operator_divide",
    "operator_mod",
];

/// Anything that can yield, spawn or call code the pass cannot see through.
const OPAQUE: [&str; 8] = [
    "control_wait",
    "control_wait_until",
    "event_broadcast",
    "event_broadcastandwait",
    "control_create_clone_of",
    "control_stop",
    "control_start_as_clone",
    "procedures_call",
];

fn hoist_target(target: &mut TargetIr, ids: &mut IdAllocator) -> u64 {
    let loops: Vec<Id> = target
        .blocks
        .iter()
        .filter(|(_, block)| {
            matches!(
                block.opcode.as_str(),
                "control_repeat" | "control_forever" | "control_repeat_until"
            )
        })
        .map(|(id, _)| id.clone())
        .collect();

    let mut count = 0;
    for loop_id in loops {
        if !target.blocks.contains_key(&loop_id) {
            continue;
        }
        let Some(body) = body_of(target, &loop_id) else {
            continue;
        };
        let reachable = reachable_blocks(target, &body);
        if reachable.iter().any(|id| {
            target.blocks.get(id).is_some_and(|block| {
                OPAQUE.contains(&block.opcode.as_str())
                    || block.opcode.starts_with("procedures_call")
            })
        }) {
            continue;
        }

        let assigned = assigned_variables(target, &reachable);
        let trips = target.blocks.get(&loop_id).and_then(cost::literal_trips);
        let mut guard = 0;
        while guard < 64 {
            guard += 1;
            // Recompute reachability: a hoisted expression moves out of the body, and must
            // not be found again on the next round.
            let current = reachable_blocks(target, &body);
            let Some(candidate) = first_candidate(target, &current, &assigned, trips) else {
                break;
            };
            if !hoist_one(target, &loop_id, &candidate, ids) {
                break;
            }
            count += 1;
        }
    }
    count
}

fn body_of(target: &TargetIr, loop_id: &str) -> Option<Id> {
    target
        .blocks
        .get(loop_id)?
        .inputs
        .get("SUBSTACK")?
        .block()
        .cloned()
}

/// Every block reachable from a stack: its successors and every block in its inputs.
fn reachable_blocks(target: &TargetIr, start: &str) -> BTreeSet<Id> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start.to_owned()];
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(block) = target.blocks.get(&id) else {
            continue;
        };
        if let Some(next) = &block.next {
            stack.push(next.clone());
        }
        for value in block.inputs.values() {
            if let Some(child) = value.block() {
                stack.push(child.clone());
            }
        }
    }
    seen
}

fn bound_id(block: &Block, field: &str) -> Option<Id> {
    match block.fields.get(field)? {
        Field::Bound { id, .. } => Some(id.clone()),
        Field::Value(_) | Field::NullValue(_) => None,
    }
}

/// Variables written anywhere in the loop body.
fn assigned_variables(target: &TargetIr, reachable: &BTreeSet<Id>) -> BTreeSet<Id> {
    let mut assigned = BTreeSet::new();
    for id in reachable {
        let Some(block) = target.blocks.get(id) else {
            continue;
        };
        if matches!(
            block.opcode.as_str(),
            "data_setvariableto" | "data_changevariableby"
        ) {
            if let Some(variable) = bound_id(block, "VARIABLE") {
                assigned.insert(variable);
            }
        }
    }
    assigned
}

fn invariant(target: &TargetIr, value: &ValueRef, assigned: &BTreeSet<Id>) -> bool {
    match value {
        ValueRef::Literal(_) | ValueRef::Menu(_) => true,
        ValueRef::Block(id) | ValueRef::Shadowed { block: id, .. } => {
            target.blocks.get(id).is_some_and(|block| {
                block.opcode == "data_variable"
                    && bound_id(block, "VARIABLE").is_some_and(|id| !assigned.contains(&id))
            })
        }
    }
}

fn first_candidate(
    target: &TargetIr,
    reachable: &BTreeSet<Id>,
    assigned: &BTreeSet<Id>,
    trips: Option<u64>,
) -> Option<Id> {
    for id in reachable {
        let Some(block) = target.blocks.get(id) else {
            continue;
        };
        if !PURE.contains(&block.opcode.as_str()) {
            continue;
        }
        let operands: Vec<&ValueRef> = block
            .inputs
            .iter()
            .filter(|(name, _)| matches!(name.as_str(), "NUM1" | "NUM2"))
            .map(|(_, value)| value)
            .collect();
        if operands.len() != 2
            || !operands
                .iter()
                .all(|value| invariant(target, value, assigned))
        {
            continue;
        }
        // A read with no computation attached is not worth a store of its own.
        if operands.iter().all(|value| value.block().is_none()) {
            continue;
        }
        // A loop whose literal count cannot pay for the store and the read is left alone.
        if !cost::hoisting_pays(target, id, trips) {
            continue;
        }
        return Some(id.clone());
    }
    None
}

fn hoist_one(target: &mut TargetIr, loop_id: &str, candidate: &str, ids: &mut IdAllocator) -> bool {
    let Some(predecessor) = predecessor_of(target, loop_id) else {
        // A root loop has no stack position in front of it to insert a store into.
        return false;
    };

    let variable_name = fresh_name(target);
    let variable_id = heddle_ir::ids::variable_id(&target.name, &variable_name);
    target.variables.insert(
        variable_id.clone(),
        heddle_ir::Variable {
            name: variable_name.clone(),
            value: heddle_ir::Value::Int(0),
        },
    );

    let store_id = ids.block();
    let mut store = Block::new("data_setvariableto");
    store.fields.insert(
        "VARIABLE".to_owned(),
        Field::Bound {
            value: variable_name.clone(),
            id: variable_id.clone(),
        },
    );
    // The expression itself becomes the store's VALUE, so it runs once in front of the
    // loop; the store's input is a shadowed reporter, the shape the emitter writes.
    store.inputs.insert(
        "VALUE".to_owned(),
        ValueRef::Shadowed {
            block: candidate.to_owned(),
            shadow: heddle_ir::Literal::Number {
                value: 0.0,
                kind: heddle_ir::NumberKind::Plain,
            },
        },
    );
    store.parent = Some(predecessor.clone());
    store.next = Some(loop_id.to_owned());

    insert_before(target, &predecessor, loop_id, &store_id);
    target.blocks.insert(store_id.clone(), store);
    if let Some(candidate_block) = target.blocks.get_mut(candidate) {
        candidate_block.parent = Some(store_id.clone());
    }
    if let Some(loop_block) = target.blocks.get_mut(loop_id) {
        loop_block.parent = Some(store_id.clone());
    }

    replace_uses(
        target,
        candidate,
        &store_id,
        &variable_id,
        &variable_name,
        ids,
    );
    true
}

/// The block that currently points at the loop, either through `next` or an input slot.
fn predecessor_of(target: &TargetIr, loop_id: &str) -> Option<Id> {
    if let Some((id, _)) = target
        .blocks
        .iter()
        .find(|(_, block)| block.next.as_deref() == Some(loop_id))
    {
        return Some(id.clone());
    }
    target
        .blocks
        .iter()
        .find(|(_, block)| {
            block
                .inputs
                .values()
                .any(|value| value.block().map(String::as_str) == Some(loop_id))
        })
        .map(|(id, _)| id.clone())
}

fn insert_before(target: &mut TargetIr, predecessor: &str, loop_id: &str, store_id: &str) {
    let Some(block) = target.blocks.get_mut(predecessor) else {
        return;
    };
    if block.next.as_deref() == Some(loop_id) {
        block.next = Some(store_id.to_owned());
        return;
    }
    for value in block.inputs.values_mut() {
        if value.block().map(String::as_str) == Some(loop_id) {
            match value {
                ValueRef::Menu(id) | ValueRef::Block(id) => *id = store_id.to_owned(),
                ValueRef::Shadowed { block, .. } => *block = store_id.to_owned(),
                ValueRef::Literal(_) => {}
            }
        }
    }
}

/// Points every read of the hoisted value at a fresh variable reporter.
///
/// The store itself is skipped: it is the one place that still reads the expression.
fn replace_uses(
    target: &mut TargetIr,
    candidate: &str,
    store: &str,
    variable_id: &str,
    variable_name: &str,
    ids: &mut IdAllocator,
) {
    let users: Vec<Id> = target
        .blocks
        .iter()
        .filter(|(id, block)| {
            id.as_str() != candidate
                && id.as_str() != store
                && block
                    .inputs
                    .values()
                    .any(|value| value.block().map(String::as_str) == Some(candidate))
        })
        .map(|(id, _)| id.clone())
        .collect();

    for user in users {
        let read_id = ids.block();
        let mut read = Block::new("data_variable");
        read.fields.insert(
            "VARIABLE".to_owned(),
            Field::Bound {
                value: variable_name.to_owned(),
                id: variable_id.to_owned(),
            },
        );
        read.parent = Some(user.clone());
        target.blocks.insert(read_id.clone(), read);

        if let Some(block) = target.blocks.get_mut(&user) {
            for value in block.inputs.values_mut() {
                if value.block().map(String::as_str) == Some(candidate) {
                    *value = ValueRef::Block(read_id.clone());
                }
            }
        }
    }
}

/// The first `__heddle_hoist_{n}` name this target does not already declare.
///
/// Only the name is chosen here; the id comes from [`heddle_ir::ids::variable_id`], the same
/// formula the emitter uses for every variable.
fn fresh_name(target: &TargetIr) -> String {
    let mut index = 0_u64;
    loop {
        let name = format!("__heddle_hoist_{index}");
        let taken = target
            .variables
            .values()
            .any(|variable| variable.name == name);
        if !taken {
            return name;
        }
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use heddle_ir::ProjectIr;
    use heddle_sb3::{Block, Project, Target};
    use serde_json::{Value as Json, json};
    use std::collections::BTreeSet;

    use super::{PassStats, Passes, hoist, run};

    /// `repeat times { total = total + radius * 3 }`, with `radius` optionally written in
    /// the loop.
    fn project(radius_assigned: bool, times: u32) -> Project {
        let stage = Target::stage();
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("vradius".to_owned(), ("radius".to_owned(), Json::from(0)));
        sprite
            .variables
            .insert("vtotal".to_owned(), ("total".to_owned(), Json::from(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("repeat".to_owned());

        let mut repeat = Block::new("control_repeat");
        repeat
            .inputs
            .insert("TIMES".to_owned(), json!([1, [4, times.to_string()]]));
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
        sprite.blocks.insert("add".to_owned(), add);
        sprite.blocks.insert("mul".to_owned(), mul);
        sprite.blocks.insert("read_total".to_owned(), read_total);
        sprite.blocks.insert("read_radius".to_owned(), read_radius);

        if radius_assigned {
            let mut write = Block::new("data_setvariableto");
            write
                .fields
                .insert("VARIABLE".to_owned(), json!(["radius", "vradius"]));
            write
                .inputs
                .insert("VALUE".to_owned(), json!([1, [4, "1"]]));
            write.parent = Some("set".to_owned());
            set.next = Some("write_radius".to_owned());
            sprite.blocks.insert("write_radius".to_owned(), write);
        }

        sprite.blocks.insert("set".to_owned(), set);

        Project {
            targets: vec![stage, sprite],
            ..Project::default()
        }
    }

    fn hoisted_project(radius_assigned: bool, times: u32) -> (ProjectIr, u64) {
        let mut ir =
            ProjectIr::from_project(&project(radius_assigned, times)).expect("valid project");
        let stats = hoist(&mut ir);
        (ir, stats.hoisted)
    }

    #[test]
    fn hoists_a_product_that_cannot_change() {
        let (ir, hoisted) = hoisted_project(false, 12);
        assert_eq!(hoisted, 1);

        let target = &ir.targets[1];
        assert!(
            target
                .variables
                .values()
                .any(|variable| variable.name.starts_with("__heddle_hoist_")),
            "the temporary is declared"
        );

        let hat = target.blocks.get("hat").expect("hat");
        let store_id = hat.next.as_ref().expect("a store follows the hat");
        let store = target.blocks.get(store_id).expect("store block");
        assert_eq!(store.opcode, "data_setvariableto");
        assert_eq!(store.next.as_deref(), Some("repeat"));
        assert_eq!(
            target
                .blocks
                .get("mul")
                .and_then(|block| block.parent.as_deref()),
            Some(store_id.as_str()),
            "the multiply now runs in front of the loop"
        );

        let add = target.blocks.get("add").expect("add");
        let input = add.inputs.get("NUM2").expect("NUM2");
        let read = target
            .blocks
            .get(input.block().expect("the product is read from a variable"))
            .expect("read block");
        assert_eq!(read.opcode, "data_variable");
    }

    #[test]
    fn refuses_a_loop_too_short_to_pay_for_the_store() {
        // A variable read costs several arithmetic operations in the VM (ADR-0009), so
        // hoisting into a one-iteration loop trades a multiply for a store and a read.
        let (ir, hoisted) = hoisted_project(false, 1);
        assert_eq!(hoisted, 0);
        assert!(
            ir.targets[1]
                .blocks
                .values()
                .any(|block| block.opcode == "operator_multiply"),
            "the multiply must stay where it is"
        );
    }

    #[test]
    fn refuses_when_an_operand_is_written_in_the_loop() {
        let (ir, hoisted) = hoisted_project(true, 12);
        assert_eq!(hoisted, 0);
        assert!(
            ir.targets[1]
                .blocks
                .values()
                .any(|block| block.opcode == "operator_multiply"),
            "the multiply must stay"
        );
    }

    #[test]
    fn the_hoisted_temporary_is_named_and_identified_like_a_declared_variable() {
        let (ir, _) = hoisted_project(false, 12);
        let target = &ir.targets[1];
        let (id, _) = target
            .variables
            .iter()
            .find(|(_, variable)| variable.name == "__heddle_hoist_0")
            .expect("the temporary is declared");
        assert_eq!(
            *id,
            heddle_ir::ids::variable_id("Cat", "__heddle_hoist_0"),
            "a pass-created variable uses the emitter's id formula"
        );
    }

    #[test]
    fn the_pass_allocates_block_ids_from_the_emitter_space() {
        let mut ir = ProjectIr::from_project(&project(false, 12)).expect("valid project");
        let before: BTreeSet<String> = ir.targets[1].blocks.keys().cloned().collect();

        assert_eq!(hoist(&mut ir).hoisted, 1);

        let added: Vec<String> = ir.targets[1]
            .blocks
            .keys()
            .filter(|id| !before.contains(*id))
            .cloned()
            .collect();
        assert_eq!(added.len(), 2, "one store and one read");
        for id in added {
            assert!(
                (1..=64).any(|counter| heddle_ir::ids::block_id(counter) == id),
                "`{id}` is not a block id"
            );
        }
    }

    #[test]
    fn hoisting_is_idempotent() {
        let (mut ir, first) = hoisted_project(false, 12);
        assert_eq!(first, 1);
        assert_eq!(hoist(&mut ir).hoisted, 0);
    }

    #[test]
    fn a_pipeline_with_no_passes_is_the_identity() {
        // The build path converts through the IR even when nothing is optimised, so an
        // empty pipeline must give back exactly the project it was handed.
        let original = project(false, 12);
        let mut ir = ProjectIr::from_project(&original).expect("valid project");
        let stats = run(&mut ir, Passes::default());
        assert_eq!(stats, PassStats::default());
        assert_eq!(
            ir.to_project(),
            original,
            "an empty pipeline rewrote the project"
        );
    }

    #[test]
    fn the_pipeline_hoists_only_when_asked() {
        let mut off = ProjectIr::from_project(&project(false, 12)).expect("valid project");
        assert_eq!(run(&mut off, Passes::default()).hoisted, 0);
        assert!(
            off.targets[1]
                .blocks
                .values()
                .any(|block| block.opcode == "operator_multiply"),
            "nothing may move without the flag"
        );

        let mut on = ProjectIr::from_project(&project(false, 12)).expect("valid project");
        let stats = run(&mut on, Passes { hoist: true });
        assert_eq!(stats.hoisted, 1);
        assert!(on.validate().is_empty(), "{:?}", on.validate());
    }

    #[test]
    fn the_pipeline_reports_nothing_when_no_pass_acts() {
        let mut ir = ProjectIr::from_project(&project(false, 3)).expect("valid project");
        assert_eq!(run(&mut ir, Passes { hoist: true }), PassStats::default());
        assert!(ir.validate().is_empty(), "{:?}", ir.validate());
    }
}
