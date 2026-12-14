//! The source map: where each emitted block came from.
//!
//! Scratch has nowhere in `project.json` to store a span, so a build keeps the map beside
//! the graph. It lives on [`ProjectIr`] rather than beside it, because the map has to
//! survive a pass: a pass that rewrites or creates a block can attach the span it came
//! from and the build then writes one map describing the graph it actually emitted. It is a
//! side table, not part of the project — [`ProjectIr::to_project`] ignores it and
//! [`ProjectIr::from_project`] leaves it empty, because the wire format has no field to
//! read it from.
//!
//! The type is independent of the parser: a span is a file index and a byte range, so this
//! crate does not depend on `heddle-syntax` for a type the emitter could not otherwise own.

use std::collections::BTreeMap;

use crate::{Id, ProjectIr};

/// One block's origin: which source file, and which byte range in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpan {
    /// Index into the source list the build was given.
    pub file: usize,
    /// Byte offset of the start, inclusive.
    pub start: u32,
    /// Byte offset of the end, exclusive.
    pub end: u32,
}

impl SourceSpan {
    /// A span from a file index and a byte range.
    #[must_use]
    pub fn new(file: usize, start: u32, end: u32) -> Self {
        Self { file, start, end }
    }

    /// The length of the range, in bytes.
    #[must_use]
    pub fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// Whether the range covers no bytes.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.end <= self.start
    }
}

/// Block id to source position: one entry per block the emitter made.
///
/// A block a pass creates has no entry unless the pass attaches one, which is the point:
/// the map names what came from source, not everything that exists.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SourceMap {
    /// One entry per emitted block.
    pub blocks: BTreeMap<Id, SourceSpan>,
}

impl SourceMap {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many blocks the map describes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    /// Whether the map describes no block.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The span of `block`, if the map has one.
    #[must_use]
    pub fn get(&self, block: &str) -> Option<SourceSpan> {
        self.blocks.get(block).copied()
    }

    /// Records where `block` came from, returning the span it replaced, if any.
    pub fn insert(&mut self, block: Id, span: SourceSpan) -> Option<SourceSpan> {
        self.blocks.insert(block, span)
    }

    /// Serialises as `{"version":1,"files":[...],"blocks":{id:[file,start,end]}}`.
    #[must_use]
    pub fn to_json(&self, files: &[String]) -> String {
        let blocks: BTreeMap<&Id, (usize, u32, u32)> = self
            .blocks
            .iter()
            .map(|(id, source)| (id, (source.file, source.start, source.end)))
            .collect();
        serde_json::json!({
            "version": 1,
            "files": files,
            "blocks": blocks,
        })
        .to_string()
    }
}

impl ProjectIr {
    /// Drops source-map entries whose block this project does not contain, and returns how
    /// many went.
    ///
    /// A pass that deletes a block leaves its entry behind; calling this after the passes
    /// keeps "one entry per emitted block" true of the map that is written. A pass that
    /// creates a block adds no entry, because a block the source never named has no origin
    /// to record.
    pub fn retain_sources(&mut self) -> usize {
        let before = self.source_map.blocks.len();
        self.source_map.blocks.retain(|id, _| {
            self.targets
                .iter()
                .any(|target| target.blocks.contains_key(id))
        });
        before - self.source_map.blocks.len()
    }
}

#[cfg(test)]
mod tests {
    use heddle_sb3::{Block as Sb3Block, Project as Sb3Project, Target as Sb3Target};

    use super::{SourceMap, SourceSpan};
    use crate::ProjectIr;

    fn one_block_project() -> Sb3Project {
        let mut sprite = Sb3Target::sprite("Cat", 1);
        sprite.blocks.insert(
            "root".to_owned(),
            Sb3Block::hat("event_whenflagclicked", 0, 0),
        );
        Sb3Project {
            targets: vec![Sb3Target::stage(), sprite],
            ..Sb3Project::default()
        }
    }

    #[test]
    fn a_span_is_recorded_and_read_back() {
        let mut map = SourceMap::new();
        assert!(map.is_empty());
        assert_eq!(map.get("root"), None);

        let span = SourceSpan::new(0, 10, 13);
        assert_eq!(map.insert("root".to_owned(), span), None);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("root"), Some(span));
        assert_eq!(span.len(), 3);
        assert!(!span.is_empty());

        let longer = SourceSpan::new(1, 0, 4);
        assert_eq!(map.insert("root".to_owned(), longer), Some(span));
        assert_eq!(map.get("root"), Some(longer), "the newest span wins");
    }

    #[test]
    fn the_json_shape_is_the_documented_one() {
        let mut map = SourceMap::new();
        map.insert("b1".to_owned(), SourceSpan::new(2, 10, 13));

        let json = map.to_json(&[String::from("a.hd"), String::from("b.hd")]);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(value["version"], 1);
        assert_eq!(value["files"], serde_json::json!(["a.hd", "b.hd"]));
        assert_eq!(value["blocks"]["b1"], serde_json::json!([2, 10, 13]));
        assert_eq!(
            value["blocks"],
            serde_json::json!({ "b1": [2, 10, 13] }),
            "one entry per recorded block and nothing else"
        );
    }

    #[test]
    fn attaching_a_span_does_not_touch_the_project() {
        // The map is a side table: writing one must not change a single byte of the graph.
        let project = one_block_project();
        let mut ir = ProjectIr::from_project(&project).expect("converts");
        assert!(ir.source_map.is_empty(), "reading cannot invent a source");

        ir.source_map
            .insert("root".to_owned(), SourceSpan::new(0, 0, 4));
        assert_eq!(ir.to_project(), project);
    }

    #[test]
    fn retain_sources_drops_entries_the_graph_lost() {
        let project = one_block_project();
        let mut ir = ProjectIr::from_project(&project).expect("converts");
        ir.source_map
            .insert("root".to_owned(), SourceSpan::new(0, 0, 4));
        ir.source_map
            .insert("gone".to_owned(), SourceSpan::new(0, 5, 9));

        assert_eq!(ir.retain_sources(), 1);
        assert_eq!(ir.source_map.len(), 1);
        assert!(ir.source_map.get("root").is_some());
        assert!(ir.source_map.get("gone").is_none());
        assert_eq!(ir.retain_sources(), 0, "pruning is idempotent");
    }
}
