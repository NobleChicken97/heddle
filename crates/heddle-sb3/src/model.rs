//! The Scratch 3 project data model.
//!
//! Field names and shapes follow `project.json` as `scratch-vm` reads it. Maps are
//! `BTreeMap` so serialisation is byte-stable: the same model always produces the same
//! JSON, which is what makes reproducible builds possible.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A block, costume, variable or broadcast identifier.
pub type Id = String;

/// A `[name, value]` variable pair, as Scratch stores it.
pub type Variable = (String, Value);

/// A `[name, contents]` list pair, as Scratch stores it.
pub type List = (String, Vec<Value>);

/// A whole project; the contents of `project.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Stage first, then sprites, in `layerOrder` order.
    pub targets: Vec<Target>,
    /// Variable monitors shown on stage.
    #[serde(default)]
    pub monitors: Vec<Value>,
    /// Loaded extension ids.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Format and tool metadata.
    pub meta: Meta,
}

/// `meta` in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// File format version, always `3.0.0` for sb3.
    pub semver: String,
    /// The VM that produced the file.
    pub vm: String,
    /// The tool that produced the file.
    pub agent: String,
}

impl Default for Meta {
    fn default() -> Self {
        Self {
            semver: "3.0.0".to_owned(),
            vm: "0.2.0".to_owned(),
            agent: "heddle".to_owned(),
        }
    }
}

/// The stage or a sprite.
///
/// Stage-only and sprite-only fields are optional and skipped when absent, so one type
/// covers both shapes without emitting fields the other kind must not have.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    /// Whether this target is the stage.
    pub is_stage: bool,
    /// Display name. Scratch does not require it to be unique, and Heddle keeps it that
    /// way: two `sprite Cat` blocks are two targets that happen to share a name, paired
    /// with their declarations by position.
    pub name: String,
    /// Global variable on the stage; local variable on a sprite.
    #[serde(default)]
    pub variables: BTreeMap<Id, Variable>,
    /// Lists, scoped like variables.
    #[serde(default)]
    pub lists: BTreeMap<Id, List>,
    /// Broadcast messages, always stage-owned.
    #[serde(default)]
    pub broadcasts: BTreeMap<Id, String>,
    /// Scripts and reporters, keyed by block id.
    #[serde(default)]
    pub blocks: BTreeMap<Id, Block>,
    /// Block comments, keyed by id.
    #[serde(default)]
    pub comments: BTreeMap<Id, Value>,
    /// Index into `costumes`.
    pub current_costume: u32,
    /// Costumes in order.
    pub costumes: Vec<Costume>,
    /// Sounds in order.
    #[serde(default)]
    pub sounds: Vec<Value>,
    /// Volume percentage.
    pub volume: f64,
    /// Paint order; the stage is always 0.
    pub layer_order: i64,

    // Stage only.
    /// Beats per minute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tempo: Option<f64>,
    /// Video transparency percentage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_transparency: Option<f64>,
    /// `on`, `off`, or `on-flipped`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_state: Option<String>,
    /// Text-to-speech language, or none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_to_speech_language: Option<String>,

    // Sprite only.
    /// Whether the sprite is shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    /// Stage x position.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Stage y position.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Size percentage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// Direction in degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<f64>,
    /// Whether the sprite can be dragged in the player.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draggable: Option<bool>,
    /// `all around`, `left-right`, or `don't rotate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation_style: Option<String>,
}

impl Target {
    /// A stage with one placeholder costume and no scripts.
    #[must_use]
    pub fn stage() -> Self {
        Self {
            is_stage: true,
            name: "Stage".to_owned(),
            variables: BTreeMap::new(),
            lists: BTreeMap::new(),
            broadcasts: BTreeMap::new(),
            blocks: BTreeMap::new(),
            comments: BTreeMap::new(),
            current_costume: 0,
            costumes: Vec::new(),
            sounds: Vec::new(),
            volume: 100.0,
            layer_order: 0,
            tempo: Some(60.0),
            video_transparency: Some(50.0),
            video_state: Some("on".to_owned()),
            text_to_speech_language: None,
            visible: None,
            x: None,
            y: None,
            size: None,
            direction: None,
            draggable: None,
            rotation_style: None,
        }
    }

    /// A sprite at the origin.
    #[must_use]
    pub fn sprite(name: impl Into<String>, layer_order: i64) -> Self {
        Self {
            is_stage: false,
            name: name.into(),
            variables: BTreeMap::new(),
            lists: BTreeMap::new(),
            broadcasts: BTreeMap::new(),
            blocks: BTreeMap::new(),
            comments: BTreeMap::new(),
            current_costume: 0,
            costumes: Vec::new(),
            sounds: Vec::new(),
            volume: 100.0,
            layer_order,
            tempo: None,
            video_transparency: None,
            video_state: None,
            text_to_speech_language: None,
            visible: Some(true),
            x: Some(0.0),
            y: Some(0.0),
            size: Some(100.0),
            direction: Some(90.0),
            draggable: Some(false),
            rotation_style: Some("all around".to_owned()),
        }
    }
}

/// One block, or a shadow (a literal slot) inside an input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    /// Scratch opcode, for example `motion_movesteps`.
    pub opcode: String,
    /// The next block in this stack, if any.
    pub next: Option<Id>,
    /// The block this one is attached to, if any.
    pub parent: Option<Id>,
    /// Named inputs. Each value is a Scratch input array.
    #[serde(default)]
    pub inputs: BTreeMap<String, Value>,
    /// Named fields, for example `VARIABLE`.
    #[serde(default)]
    pub fields: BTreeMap<String, Value>,
    /// Whether this block is a shadow rather than a stack block.
    #[serde(default)]
    pub shadow: bool,
    /// Whether this block starts a script or holds a reporter root.
    pub top_level: bool,
    /// Canvas x for a top-level block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i64>,
    /// Canvas y for a top-level block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i64>,
    /// Custom block signature, when the opcode is a procedure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutation: Option<Value>,
}

impl Block {
    /// A stack block with the given opcode.
    #[must_use]
    pub fn new(opcode: impl Into<String>) -> Self {
        Self {
            opcode: opcode.into(),
            next: None,
            parent: None,
            inputs: BTreeMap::new(),
            fields: BTreeMap::new(),
            shadow: false,
            top_level: false,
            x: None,
            y: None,
            mutation: None,
        }
    }

    /// A hat block placed on the canvas.
    #[must_use]
    pub fn hat(opcode: impl Into<String>, x: i64, y: i64) -> Self {
        Self {
            top_level: true,
            x: Some(x),
            y: Some(y),
            ..Self::new(opcode)
        }
    }

    /// Attaches an input array.
    #[must_use]
    pub fn with_input(mut self, name: impl Into<String>, value: Value) -> Self {
        self.inputs.insert(name.into(), value);
        self
    }

    /// Attaches a field array.
    #[must_use]
    pub fn with_field(mut self, name: impl Into<String>, value: Value) -> Self {
        self.fields.insert(name.into(), value);
        self
    }
}

/// A costume reference. The bytes live beside `project.json` under `md5ext`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Costume {
    /// Content hash of the asset.
    pub asset_id: String,
    /// Display name.
    pub name: String,
    /// Asset file name: `{assetId}.{dataFormat}`.
    pub md5ext: String,
    /// `svg` or `png`.
    pub data_format: String,
    /// Rotation centre x, in costume pixels.
    pub rotation_center_x: f64,
    /// Rotation centre y, in costume pixels.
    pub rotation_center_y: f64,
    /// Pixels per unit for bitmap costumes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitmap_resolution: Option<u32>,
}
