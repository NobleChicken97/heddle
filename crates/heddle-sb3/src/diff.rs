//! Structural diff between two projects.
//!
//! Two builds of the same source have different block ids, so the diff compares what a
//! reader cares about: which targets exist, their variables and lists, their costumes,
//! and the multiset of opcodes. That answers "what changed" without pretending block ids
//! are meaningful across builds.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::model::{Project, Target};

/// How a thing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Present only on the right.
    Added,
    /// Present only on the left.
    Removed,
    /// Present on both with a different value.
    Changed,
}

/// One difference, scoped to a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Target name.
    pub scope: String,
    /// Direction of the change.
    pub kind: ChangeKind,
    /// What changed.
    pub detail: String,
}

impl Change {
    /// A single line, in the shape `<scope> <marker> <detail>`.
    #[must_use]
    pub fn render(&self) -> String {
        let marker = match self.kind {
            ChangeKind::Added => '+',
            ChangeKind::Removed => '-',
            ChangeKind::Changed => '~',
        };
        format!("{} {} {}", self.scope, marker, self.detail)
    }
}

/// Diffs two projects. An empty result means they are structurally identical.
///
/// Targets are paired **by position**, not by name: Scratch permits two sprites to share a
/// name, and naming the pair would silently compare only one of them. A duplicated name is
/// labelled `Cat#2` so the report still says which one changed.
#[must_use]
pub fn diff_projects(left: &Project, right: &Project) -> Vec<Change> {
    let mut changes = Vec::new();
    let count = left.targets.len().max(right.targets.len());

    for index in 0..count {
        match (left.targets.get(index), right.targets.get(index)) {
            (Some(before), Some(after)) => {
                let scope = label(left, index);
                compare_target(&scope, before, after, &mut changes);
            }
            (Some(_), None) => changes.push(Change {
                scope: label(left, index),
                kind: ChangeKind::Removed,
                detail: "target removed".to_owned(),
            }),
            (None, Some(_)) => changes.push(Change {
                scope: label(right, index),
                kind: ChangeKind::Added,
                detail: "target added".to_owned(),
            }),
            (None, None) => {}
        }
    }

    changes
}

fn label(project: &Project, index: usize) -> String {
    let target = &project.targets[index];
    let total = project
        .targets
        .iter()
        .filter(|other| other.name == target.name)
        .count();
    if total <= 1 {
        return target.name.clone();
    }
    let occurrence = project.targets[..=index]
        .iter()
        .filter(|other| other.name == target.name)
        .count();
    format!("{}#{occurrence}", target.name)
}

fn compare_target(scope: &str, left: &Target, right: &Target, changes: &mut Vec<Change>) {
    let left_vars = variables(left);
    let right_vars = variables(right);
    for name in union(left_vars.keys(), right_vars.keys()) {
        match (left_vars.get(&name), right_vars.get(&name)) {
            (Some(before), Some(after)) if before != after => changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Changed,
                detail: format!("variable `{name}`: {before} -> {after}"),
            }),
            (Some(before), None) => changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Removed,
                detail: format!("variable `{name}` ({before})"),
            }),
            (None, Some(after)) => changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Added,
                detail: format!("variable `{name}` ({after})"),
            }),
            _ => {}
        }
    }

    let left_lists = lists(left);
    let right_lists = lists(right);
    for name in union(left_lists.keys(), right_lists.keys()) {
        match (left_lists.get(&name), right_lists.get(&name)) {
            (Some(before), Some(after)) if before != after => changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Changed,
                detail: format!("list `{name}`: {before} -> {after}"),
            }),
            (Some(before), None) => changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Removed,
                detail: format!("list `{name}` ({before})"),
            }),
            (None, Some(after)) => changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Added,
                detail: format!("list `{name}` ({after})"),
            }),
            _ => {}
        }
    }

    let left_costumes: BTreeSet<&str> = left
        .costumes
        .iter()
        .map(|costume| costume.name.as_str())
        .collect();
    let right_costumes: BTreeSet<&str> = right
        .costumes
        .iter()
        .map(|costume| costume.name.as_str())
        .collect();
    for name in left_costumes.difference(&right_costumes) {
        changes.push(Change {
            scope: scope.to_owned(),
            kind: ChangeKind::Removed,
            detail: format!("costume `{name}`"),
        });
    }
    for name in right_costumes.difference(&left_costumes) {
        changes.push(Change {
            scope: scope.to_owned(),
            kind: ChangeKind::Added,
            detail: format!("costume `{name}`"),
        });
    }

    let left_opcodes = opcodes(left);
    let right_opcodes = opcodes(right);
    for opcode in union(left_opcodes.keys(), right_opcodes.keys()) {
        let before = left_opcodes.get(&opcode).copied().unwrap_or(0);
        let after = right_opcodes.get(&opcode).copied().unwrap_or(0);
        if before != after {
            changes.push(Change {
                scope: scope.to_owned(),
                kind: ChangeKind::Changed,
                detail: format!("block `{opcode}`: {before} -> {after}"),
            });
        }
    }
}

fn union<'a>(
    left: impl Iterator<Item = &'a String>,
    right: impl Iterator<Item = &'a String>,
) -> Vec<String> {
    let names: BTreeSet<&String> = left.chain(right).collect();
    names.into_iter().cloned().collect()
}

fn variables(target: &Target) -> BTreeMap<String, String> {
    target
        .variables
        .values()
        .map(|(name, value)| (name.clone(), value_text(value)))
        .collect()
}

fn lists(target: &Target) -> BTreeMap<String, String> {
    target
        .lists
        .values()
        .map(|(name, items)| {
            let body = items.iter().map(value_text).collect::<Vec<_>>().join(", ");
            (name.clone(), format!("[{body}]"))
        })
        .collect()
}

fn opcodes(target: &Target) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for block in target.blocks.values() {
        *counts.entry(block.opcode.clone()).or_insert(0) += 1;
    }
    counts
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ChangeKind, diff_projects};
    use crate::model::{Block, Project, Target};
    use serde_json::Value;

    fn project(result: i64, with_list: bool, statements: usize) -> Project {
        let mut stage = Target::stage();
        stage
            .costumes
            .push(crate::assets::default_costume("backdrop1").0);

        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("result".to_owned(), Value::from(result)));
        if with_list {
            sprite.lists.insert(
                "l1".to_owned(),
                ("xs".to_owned(), vec![Value::from(1), Value::from(2)]),
            );
        }

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        let mut previous = "h".to_owned();
        sprite.blocks.insert("h".to_owned(), hat);
        for index in 0..statements {
            let id = format!("s{index}");
            let mut say = Block::new("looks_say");
            say.inputs
                .insert("MESSAGE".to_owned(), json!([1, [10, "hi"]]));
            say.parent = Some(previous.clone());
            if let Some(block) = sprite.blocks.get_mut(&previous) {
                block.next = Some(id.clone());
            }
            sprite.blocks.insert(id.clone(), say);
            previous = id;
        }

        Project {
            targets: vec![stage, sprite],
            ..Project::default()
        }
    }

    #[test]
    fn identical_projects_have_no_changes() {
        assert!(diff_projects(&project(1, true, 2), &project(1, true, 2)).is_empty());
    }

    #[test]
    fn reports_variable_list_and_block_changes() {
        let changes = diff_projects(&project(1, true, 1), &project(2, false, 2));
        assert!(changes.iter().any(|change| {
            change.kind == ChangeKind::Changed && change.detail.contains("result")
        }));
        assert!(
            changes.iter().any(|change| {
                change.kind == ChangeKind::Removed && change.detail.contains("xs")
            })
        );
        assert!(changes.iter().any(|change| {
            change.detail.contains("looks_say") && change.detail.ends_with("1 -> 2")
        }));
    }

    #[test]
    fn duplicate_target_names_are_compared_positionally() {
        fn two_cats(second_value: i64) -> Project {
            let stage = Target::stage();
            let mut first = Target::sprite("Cat", 1);
            first
                .variables
                .insert("v1".to_owned(), ("result".to_owned(), Value::from(1)));
            let mut second = Target::sprite("Cat2", 2);
            // Target::sprite deduplicates the name; force the duplicate the model permits.
            second.name = "Cat".to_owned();
            second.variables.insert(
                "v2".to_owned(),
                ("result".to_owned(), Value::from(second_value)),
            );
            Project {
                targets: vec![stage, first, second],
                ..Project::default()
            }
        }

        let changes = diff_projects(&two_cats(2), &two_cats(3));
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].scope, "Cat#2");
        assert!(changes[0].detail.contains("result"));
    }

    #[test]
    fn reports_targets_added_and_removed() {
        let mut before = project(0, false, 0);
        before.targets.pop();
        let changes = diff_projects(&before, &project(0, false, 0));
        assert!(
            changes
                .iter()
                .any(|change| { change.scope == "Cat" && change.kind == ChangeKind::Added })
        );
    }
}
