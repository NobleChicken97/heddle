//! Scratch 3 project format: model, deterministic writer, reader, input encoding.
//!
//! An `.sb3` is a zip holding `project.json` plus one file per asset, named by the
//! asset's content hash. Everything here is deterministic: no timestamps, no hash-map
//! iteration order, and assets keyed by name, so rebuilding unchanged source produces a
//! byte-identical file.

pub mod assets;
pub mod decompile;
pub mod diff;
pub mod model;

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

pub use assets::default_costume;
pub use decompile::{Decompiled, decompile_bytes, decompile_project};
pub use diff::{Change, ChangeKind, diff_projects};
pub use model::{Block, Costume, Id, List, Meta, Project, Target, Variable};

/// Largest accepted `project.json` entry, decompressed. Real projects are far
/// smaller; the bound stops a crafted archive from expanding without limit.
pub const MAX_PROJECT_JSON_BYTES: usize = 64 * 1024 * 1024;
/// Largest accepted single asset entry, decompressed.
pub const MAX_ASSET_BYTES: usize = 64 * 1024 * 1024;
/// Largest accepted sum of all asset entries, decompressed.
pub const MAX_TOTAL_ASSET_BYTES: usize = 256 * 1024 * 1024;
/// Largest accepted number of entries in one archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 10_000;

/// A project plus the asset bytes that travel with it.
#[derive(Debug, Clone, PartialEq)]
pub struct Sb3 {
    /// The contents of `project.json`.
    pub project: Project,
    /// Asset bytes keyed by `md5ext`.
    pub assets: BTreeMap<String, Vec<u8>>,
}

impl Sb3 {
    /// Wraps a project with no assets.
    #[must_use]
    pub fn new(project: Project) -> Self {
        Self {
            project,
            assets: BTreeMap::new(),
        }
    }

    /// A stage and one sprite, each with a generated costume.
    #[must_use]
    pub fn minimal() -> Self {
        let (stage_costume, stage_bytes) = default_costume("backdrop1");
        let (sprite_costume, sprite_bytes) = default_costume("costume1");

        let mut stage = Target::stage();
        stage.costumes.push(stage_costume);
        let mut sprite = Target::sprite("Sprite1", 1);
        sprite.costumes.push(sprite_costume);

        let mut sb3 = Self::new(Project {
            targets: vec![stage, sprite],
            ..Project::default()
        });
        sb3.insert_asset(&stage_bytes);
        sb3.insert_asset(&sprite_bytes);
        sb3
    }

    /// Adds an asset, deriving its file name from its content hash.
    pub fn insert_asset(&mut self, bytes: &[u8]) -> String {
        let name = asset_name(bytes);
        self.assets.insert(name.clone(), bytes.to_vec());
        name
    }

    /// Serialises to `.sb3` bytes.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the zip stream or the JSON cannot be written.
    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let json = serde_json::to_vec(&self.project)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            // `default_for_write()` is the current time when the `time` feature is on,
            // which would make every build differ. The DOS epoch is the reproducible choice.
            .last_modified_time(DateTime::default());

        writer
            .start_file("project.json", options)
            .map_err(io::Error::other)?;
        writer.write_all(&json)?;

        for (name, bytes) in &self.assets {
            writer
                .start_file(name.as_str(), options)
                .map_err(io::Error::other)?;
            writer.write_all(bytes)?;
        }

        let cursor = writer.finish().map_err(io::Error::other)?;
        Ok(cursor.into_inner())
    }

    /// Parses `.sb3` bytes.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the archive has no readable `project.json`.
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
        if archive.len() > MAX_ARCHIVE_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "archive has {} entries, over the {MAX_ARCHIVE_ENTRIES} limit",
                    archive.len()
                ),
            ));
        }

        let project = read_project(&mut archive)?;

        let mut assets = BTreeMap::new();
        let mut total = 0usize;
        for index in 0..archive.len() {
            let mut file = archive.by_index(index).map_err(io::Error::other)?;
            let name = file.name().to_owned();
            if name == "project.json" || name.ends_with('/') {
                continue;
            }
            if file.size() > MAX_ASSET_BYTES as u64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("asset `{name}` exceeds the {MAX_ASSET_BYTES}-byte limit"),
                ));
            }
            let contents = read_capped(&mut file, MAX_ASSET_BYTES, "asset")?;
            total = total.checked_add(contents.len()).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("assets exceed the {MAX_TOTAL_ASSET_BYTES}-byte total limit"),
                )
            })?;
            if total > MAX_TOTAL_ASSET_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("assets exceed the {MAX_TOTAL_ASSET_BYTES}-byte total limit"),
                ));
            }
            assets.insert(name, contents);
        }

        Ok(Self { project, assets })
    }

    /// Parses only `project.json` from `.sb3` bytes, without reading any asset
    /// entry. Callers that work on the block graph alone (decompile, diff) use
    /// this so a crafted archive's assets are never decompressed for them.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the archive has no readable `project.json`, or
    /// if that entry decompresses past [`MAX_PROJECT_JSON_BYTES`].
    pub fn project_from_bytes(bytes: &[u8]) -> io::Result<Project> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
        read_project(&mut archive)
    }

    /// Writes to a file.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if serialisation or writing fails.
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        std::fs::write(path, self.to_bytes()?)
    }
}

/// Reads a zip entry through a cap: at most `cap + 1` decompressed bytes are
/// ever materialised, and one byte past the cap is an `InvalidData` error, so a
/// small compressed entry cannot expand into an unbounded allocation.
fn read_capped(reader: &mut impl Read, cap: usize, what: &str) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    reader.take(cap as u64 + 1).read_to_end(&mut contents)?;
    if contents.len() > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{what} exceeds the {cap}-byte limit"),
        ));
    }
    Ok(contents)
}

/// Reads and parses the `project.json` entry under [`MAX_PROJECT_JSON_BYTES`].
fn read_project<R: Read + Seek>(archive: &mut ZipArchive<R>) -> io::Result<Project> {
    let mut entry = archive.by_name("project.json").map_err(io::Error::other)?;
    let bytes = read_capped(&mut entry, MAX_PROJECT_JSON_BYTES, "project.json")?;
    let json = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    serde_json::from_str(&json).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// The asset file name for some bytes: `{md5}.{extension}` is chosen by the caller, so
/// this returns only the hash stem.
#[must_use]
pub fn asset_stem(bytes: &[u8]) -> String {
    format!("{:x}", md5::compute(bytes))
}

fn asset_name(bytes: &[u8]) -> String {
    format!("{}.svg", asset_stem(bytes))
}

/// Scratch input encodings.
///
/// An input is an array whose first element selects the shape:
/// `1` a shadowed literal, `2` a block with no shadow, `3` a block that obscures a
/// shadow. Getting these wrong is the most common source of projects that load but
/// silently do nothing, so they live in one place with named constructors.
pub mod input {
    use serde_json::{Value, json};

    /// A numeric literal input.
    #[must_use]
    pub fn number(value: f64) -> Value {
        json!([1, [4, format!("{value}")]])
    }

    /// A string literal input.
    #[must_use]
    pub fn text(value: &str) -> Value {
        json!([1, [10, value]])
    }

    /// A boolean literal input.
    #[must_use]
    pub fn boolean(value: bool) -> Value {
        json!([1, [10, if value { "true" } else { "false" }]])
    }

    /// A reporter that obscures a numeric shadow, for example `move (steps)`.
    #[must_use]
    pub fn over_number(block: &str) -> Value {
        json!([3, block, [4, "0"]])
    }

    /// A reporter that obscures a text shadow.
    #[must_use]
    pub fn over_text(block: &str) -> Value {
        json!([3, block, [10, ""]])
    }

    /// A reporter in an input that has no shadow, for example a condition.
    #[must_use]
    pub fn block(block: &str) -> Value {
        json!([2, block])
    }

    /// A substack: the first block of a nested stack.
    #[must_use]
    pub fn substack(block: &str) -> Value {
        json!([2, block])
    }

    /// A menu reporter referenced by a shadowed input, for example a costume name.
    #[must_use]
    pub fn menu(block: &str) -> Value {
        json!([1, block])
    }

    /// A broadcast reference as a shadowed input: `[1, [11, name, id]]`.
    #[must_use]
    pub fn broadcast(name: &str, id: &str) -> Value {
        json!([1, [11, name, id]])
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PROJECT_JSON_BYTES, Sb3, input, read_capped};
    use crate::model::Project;
    use std::io::Cursor;
    use zip::{DateTime, ZipArchive};

    #[test]
    fn minimal_project_round_trips() {
        let original = Sb3::minimal();
        let bytes = original.to_bytes().expect("write");
        let parsed = Sb3::from_bytes(&bytes).expect("read");
        assert_eq!(original, parsed);
    }

    #[test]
    fn writing_is_deterministic() {
        let project = Sb3::minimal();
        let first = project.to_bytes().expect("write");
        let second = project.to_bytes().expect("write");
        assert_eq!(first, second);

        // Two writes in the same second can match by accident, so pin the recorded
        // timestamp as well: every entry must carry the DOS epoch, not the wall clock.
        let mut archive = ZipArchive::new(Cursor::new(first)).expect("zip");
        for index in 0..archive.len() {
            let file = archive.by_index(index).expect("entry");
            assert_eq!(
                file.last_modified(),
                Some(DateTime::default()),
                "{} carries a wall-clock timestamp",
                file.name()
            );
        }
    }

    #[test]
    fn stage_is_first_and_marked() {
        let sb3 = Sb3::minimal();
        let stage = sb3.project.targets.first().expect("stage");
        assert!(stage.is_stage);
        assert_eq!(stage.name, "Stage");
        assert_eq!(stage.layer_order, 0);

        let sprite = sb3.project.targets.get(1).expect("sprite");
        assert!(!sprite.is_stage);
        assert_eq!(sprite.layer_order, 1);
    }

    #[test]
    fn every_costume_has_bytes() {
        let sb3 = Sb3::minimal();
        for target in &sb3.project.targets {
            for costume in &target.costumes {
                assert!(
                    sb3.assets.contains_key(&costume.md5ext),
                    "missing asset {}",
                    costume.md5ext
                );
            }
        }
    }

    #[test]
    fn input_shapes_match_scratch_encoding() {
        assert_eq!(input::number(1.5).to_string(), r#"[1,[4,"1.5"]]"#);
        assert_eq!(input::number(2.0).to_string(), r#"[1,[4,"2"]]"#);
        assert_eq!(input::text("hi").to_string(), r#"[1,[10,"hi"]]"#);
        assert_eq!(input::boolean(true).to_string(), r#"[1,[10,"true"]]"#);
        assert_eq!(
            input::over_number("abc").to_string(),
            r#"[3,"abc",[4,"0"]]"#
        );
        assert_eq!(input::block("abc").to_string(), r#"[2,"abc"]"#);
    }

    #[test]
    fn oversized_project_json_is_rejected() {
        use std::io::Write;
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        // One MiB past the cap, written to the archive in chunks so the test
        // itself never holds the whole decompressed entry in one buffer.
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("project.json", options).expect("entry");
        let chunk = [b' '; 1024 * 1024];
        for _ in 0..(MAX_PROJECT_JSON_BYTES / chunk.len() + 1) {
            writer.write_all(&chunk).expect("write");
        }
        let bytes = writer.finish().expect("zip").into_inner();

        let error = Sb3::from_bytes(&bytes).expect_err("oversized project.json");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn read_capped_rejects_past_the_cap_and_accepts_at_it() {
        let mut over = Cursor::new(vec![0u8; 5]);
        let error = read_capped(&mut over, 4, "entry").expect_err("one past the cap");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(error.to_string().contains("exceeds"), "{error}");

        let mut exact = Cursor::new(vec![0u8; 4]);
        assert_eq!(
            read_capped(&mut exact, 4, "entry")
                .expect("at the cap")
                .len(),
            4
        );
    }

    #[test]
    fn empty_project_serialises_required_keys() {
        let sb3 = Sb3::new(Project::default());
        let json = serde_json::to_value(&sb3.project).expect("json");
        assert!(json.get("targets").is_some());
        assert!(json.get("meta").is_some());
        assert_eq!(json["meta"]["semver"], "3.0.0");
    }
}
