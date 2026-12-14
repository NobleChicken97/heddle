//! The identifier space a Heddle project owns.
//!
//! Every id Heddle writes into `project.json` is derived from a name or a counter, never
//! from a clock, an address or a hash of the file: the same source always yields the same
//! ids, which is what makes two builds byte-identical. One place owns those formulas so the
//! emitter and any pass that creates a block or a variable cannot drift apart.
//!
//! - A block is `hash("heddle:{counter}")` — a bare hash, one flat namespace per project.
//! - A variable is `v{hash("{target}:{name}")}`.
//! - A list is `l{hash("{scope}:{name}")}`, where `scope` is a target name or `Stage` for a
//!   global.
//! - A broadcast is `b{hash(name)}`.

use std::collections::BTreeSet;

use crate::{Id, ProjectIr};

/// FNV-1a, 64-bit, as sixteen lowercase hex digits.
///
/// Deterministic and dependency-free; it is the only hash any Heddle id uses.
#[must_use]
pub fn hash(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The id of the `counter`th block the emitter created.
#[must_use]
pub fn block_id(counter: u64) -> Id {
    hash(&format!("heddle:{counter}"))
}

/// The id of the variable `name` declared in `target`.
#[must_use]
pub fn variable_id(target: &str, name: &str) -> Id {
    format!("v{}", hash(&format!("{target}:{name}")))
}

/// The id of the list `name` declared in `scope` (a target name, or `Stage` for a global).
#[must_use]
pub fn list_id(scope: &str, name: &str) -> Id {
    format!("l{}", hash(&format!("{scope}:{name}")))
}

/// The id of the broadcast message `name`.
#[must_use]
pub fn broadcast_id(name: &str) -> Id {
    format!("b{}", hash(name))
}

/// Hands out block ids that a project does not already use.
///
/// Seeded from the project, so a pass that adds a block cannot collide with one the emitter
/// made, and two runs over the same project allocate the same ids in the same order. The
/// counter walks the emitter's own `heddle:{n}` space, so an added block is indistinguishable
/// from an emitted one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdAllocator {
    counter: u64,
    used: BTreeSet<Id>,
}

impl IdAllocator {
    /// An allocator that will never hand out an id `project` already uses.
    #[must_use]
    pub fn for_project(project: &ProjectIr) -> Self {
        let used = project
            .targets
            .iter()
            .flat_map(|target| target.blocks.keys().cloned())
            .collect();
        Self { counter: 0, used }
    }

    /// The next unused block id.
    pub fn block(&mut self) -> Id {
        loop {
            self.counter += 1;
            let id = block_id(self.counter);
            if self.used.insert(id.clone()) {
                return id;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{IdAllocator, block_id, broadcast_id, hash, list_id, variable_id};
    use crate::ProjectIr;
    use heddle_sb3::{Block, Project, Target};

    #[test]
    fn the_hash_is_fnv1a_64_in_lowercase_hex() {
        // Golden values from FNV-1a 64: the offset basis for the empty string, then the
        // documented value for "a", then the block space's first id.
        assert_eq!(hash(""), "cbf29ce484222325");
        assert_eq!(hash("a"), "af63dc4c8601ec8c");
        assert_eq!(hash("heddle:1"), "845a012859621f80");
    }

    #[test]
    fn every_kind_of_id_has_one_formula() {
        assert_eq!(block_id(1), hash("heddle:1"));
        assert_eq!(
            variable_id("Cat", "radius"),
            format!("v{}", hash("Cat:radius"))
        );
        assert_eq!(
            list_id("Stage", "scores"),
            format!("l{}", hash("Stage:scores"))
        );
        assert_eq!(broadcast_id("start"), format!("b{}", hash("start")));
        // Ids of different kinds cannot collide: each prefix is distinct, and a block id
        // carries none.
        assert!(block_id(7).chars().all(|c| c.is_ascii_hexdigit()));
        assert!(variable_id("Cat", "x").starts_with('v'));
        assert!(list_id("Cat", "x").starts_with('l'));
        assert!(broadcast_id("x").starts_with('b'));
    }

    fn project_with_blocks(ids: &[&str]) -> Project {
        let mut sprite = Target::sprite("Cat", 1);
        for id in ids {
            sprite
                .blocks
                .insert((*id).to_owned(), Block::new("operator_add"));
        }
        Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        }
    }

    #[test]
    fn the_allocator_skips_every_id_the_project_uses() {
        let first = block_id(1);
        let third = block_id(3);
        let project = ProjectIr::from_project(&project_with_blocks(&[&first, &third]))
            .expect("valid project");
        let mut ids = IdAllocator::for_project(&project);

        assert_eq!(ids.block(), block_id(2), "the first free id in the space");
        assert_eq!(ids.block(), block_id(4));
        assert_ne!(ids.block(), first);
        assert_ne!(ids.block(), third);
    }

    #[test]
    fn the_allocator_is_deterministic_and_total() {
        let project = ProjectIr::from_project(&project_with_blocks(&["block_1", "h0"]))
            .expect("valid project");
        let mut one = IdAllocator::for_project(&project);
        let mut two = IdAllocator::for_project(&project);
        let allocated: Vec<String> = (0..5).map(|_| one.block()).collect();
        let again: Vec<String> = (0..5).map(|_| two.block()).collect();
        assert_eq!(allocated, again, "same project, same ids");
        assert_eq!(
            allocated,
            (1..=5).map(block_id).collect::<Vec<_>>(),
            "an unrelated id space does not shift the counter"
        );
    }

    #[test]
    fn the_allocator_hands_out_a_dense_run() {
        let mut ids = IdAllocator::for_project(&ProjectIr::default());
        let allocated: std::collections::BTreeSet<String> = (0..4).map(|_| ids.block()).collect();
        assert_eq!(allocated.len(), 4);
        assert_eq!(
            allocated,
            (1..=4)
                .map(block_id)
                .collect::<std::collections::BTreeSet<String>>()
        );
    }
}
