//! Structural checks over an IR graph.
//!
//! [`ProjectIr::from_project`](crate::ProjectIr::from_project) reports what it cannot
//! *read*. [`ProjectIr::validate`] reports a graph that cannot be *trusted*: an edge that
//! points nowhere, a block no script reaches, or a back-edge that disagrees with the edge
//! it mirrors. The two are separate because a real project may legitimately hold a block
//! nothing starts (an orphan reporter sitting on the canvas), while a pass must not
//! produce one by accident.

use std::collections::BTreeSet;
use std::fmt;

use crate::model::{Block, Id, ProjectIr, TargetIr};

/// One way an IR graph, or the encoding it came from, is unrepresentable or inconsistent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrDiagnostic {
    /// The target the problem is in.
    pub target: String,
    /// The block it is in, when the problem is attached to one.
    pub block: Option<Id>,
    /// What is wrong.
    pub message: String,
}

impl IrDiagnostic {
    /// A diagnostic for one target, optionally naming the block.
    #[must_use]
    pub fn new(target: impl Into<String>, block: Option<Id>, message: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            block,
            message: message.into(),
        }
    }
}

impl fmt::Display for IrDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.target)?;
        if let Some(block) = &self.block {
            write!(f, "block {block}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl ProjectIr {
    /// Every way the graph is inconsistent, in target order then block id order.
    ///
    /// An empty result means every script root exists, every edge lands on a block, every
    /// block is reachable from a script, no block is named by two scripts, and every
    /// `parent` agrees with an edge that actually names its block.
    #[must_use]
    pub fn validate(&self) -> Vec<IrDiagnostic> {
        let mut diagnostics = Vec::new();
        for target in &self.targets {
            validate_target(target, &mut diagnostics);
        }
        diagnostics
    }
}

fn validate_target(target: &TargetIr, diagnostics: &mut Vec<IrDiagnostic>) {
    let name = &target.name;
    let mut roots: BTreeSet<&Id> = BTreeSet::new();

    for script in &target.scripts {
        if !target.blocks.contains_key(&script.root) {
            diagnostics.push(IrDiagnostic::new(
                name,
                Some(script.root.clone()),
                "a script root is not a block",
            ));
        } else if !roots.insert(&script.root) {
            diagnostics.push(IrDiagnostic::new(
                name,
                Some(script.root.clone()),
                "two scripts share a root",
            ));
        }
    }

    for (id, block) in &target.blocks {
        if let Some(next) = &block.next {
            if !target.blocks.contains_key(next) {
                diagnostics.push(IrDiagnostic::new(
                    name,
                    Some(id.clone()),
                    format!("next points at block {next}, which does not exist"),
                ));
            }
        }
        for (slot, value) in &block.inputs {
            if let Some(child) = value.block() {
                if !target.blocks.contains_key(child) {
                    diagnostics.push(IrDiagnostic::new(
                        name,
                        Some(id.clone()),
                        format!("input {slot} points at block {child}, which does not exist"),
                    ));
                }
            }
        }
        if let Some(parent) = &block.parent {
            match target.blocks.get(parent) {
                None => diagnostics.push(IrDiagnostic::new(
                    name,
                    Some(id.clone()),
                    format!("parent is block {parent}, which does not exist"),
                )),
                Some(owner) if !names(owner, id) => diagnostics.push(IrDiagnostic::new(
                    name,
                    Some(id.clone()),
                    format!("parent is block {parent}, which does not name this block"),
                )),
                Some(_) => {}
            }
        }
    }

    let mut reached: BTreeSet<&Id> = BTreeSet::new();
    let mut pending: Vec<&Id> = roots.iter().copied().collect();
    while let Some(id) = pending.pop() {
        if !reached.insert(id) {
            continue;
        }
        let Some(block) = target.blocks.get(id) else {
            continue;
        };
        if let Some(next) = &block.next {
            pending.push(next);
        }
        for value in block.inputs.values() {
            if let Some(child) = value.block() {
                pending.push(child);
            }
        }
    }
    for id in target.blocks.keys() {
        if !reached.contains(id) {
            diagnostics.push(IrDiagnostic::new(
                name,
                Some(id.clone()),
                "no script reaches this block",
            ));
        }
    }
}

/// Whether `owner` names `child` through a stack edge or an input slot.
fn names(owner: &Block, child: &Id) -> bool {
    owner.next.as_ref() == Some(child)
        || owner
            .inputs
            .values()
            .any(|value| value.block() == Some(child))
}
