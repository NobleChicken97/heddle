//! The IR's data model: a Scratch block graph with typed values.
//!
//! A [`ProjectIr`] is one `project.json`. Blocks are addressed by the id Scratch gave
//! them, and every input is a [`ValueRef`] — a literal or a reference to another block —
//! so a pass never sees an input *array*. Assets are not part of the IR; they travel
//! beside the project, keyed by `md5ext`.
//!
//! The shape stays close to the wire format on purpose (ADR-0003, ADR-0006). A pass can
//! rewrite the graph and write it back without renumbering anything, which is what keeps
//! block ids, and therefore the source map, stable. Two consequences are worth knowing:
//!
//! - `next` plus the input slots are the graph. [`Block::parent`] is Scratch's back-edge;
//!   it is carried because a round trip has to be exact, not because the IR reads it. A
//!   pass that rewrites an edge must update the `parent` of what it reattaches.
//! - A script is a root and a canvas position; the stack is the `next` chain from that
//!   root. Nesting a substack into its owner would need an opcode table to tell
//!   `SUBSTACK` from `CONDITION`, and a wrong guess silently restructures a program.

use std::collections::BTreeMap;

use crate::source::SourceMap;

/// A block, costume, variable, list or broadcast identifier.
pub type Id = String;

/// A whole `project.json`, in IR form.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectIr {
    /// Stage first, then sprites, in the order Scratch stores them.
    pub targets: Vec<TargetIr>,
    /// Variable monitors, as Scratch stores them: free-form and not part of the graph.
    pub monitors: Vec<Value>,
    /// Loaded extension ids.
    pub extensions: Vec<String>,
    /// Format and tool metadata.
    pub meta: Meta,
    /// Where each block came from, keyed by block id.
    ///
    /// A side table, not part of the project: the wire format has nowhere to store it, so
    /// [`ProjectIr::from_project`] leaves it empty and [`ProjectIr::to_project`] ignores it.
    /// It rides along so a pass can attach a span to a block it creates and the build can
    /// write one map for the graph it emitted. A block with no entry never came from source.
    pub source_map: SourceMap,
}

impl ProjectIr {
    /// The number of blocks across every target.
    #[must_use]
    pub fn block_count(&self) -> usize {
        self.targets.iter().map(TargetIr::block_count).sum()
    }
}

/// `meta` in `project.json`.
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, PartialEq)]
pub struct TargetIr {
    /// Display name. Not unique: two sprites may share one.
    pub name: String,
    /// Whether this target is the stage.
    pub is_stage: bool,
    /// Paint order; the stage is always 0.
    pub layer_order: i64,
    /// Variables defined on this target, keyed by id.
    pub variables: BTreeMap<Id, Variable>,
    /// Lists defined on this target, keyed by id.
    pub lists: BTreeMap<Id, ListDef>,
    /// Broadcast names, keyed by id. Always stage-owned.
    pub broadcasts: BTreeMap<Id, String>,
    /// Every block of this target, keyed by id.
    pub blocks: BTreeMap<Id, Block>,
    /// Script roots and their canvas position, top to bottom.
    pub scripts: Vec<Script>,
    /// Block comments, keyed by id.
    pub comments: BTreeMap<Id, Value>,
    /// Costumes in order.
    pub costumes: Vec<Costume>,
    /// Sounds, as Scratch stores them: free-form and not part of the graph.
    pub sounds: Vec<Value>,
    /// Index into `costumes`.
    pub current_costume: u32,
    /// Volume percentage.
    pub volume: f64,
    /// Stage-only and sprite-only properties.
    pub props: TargetProps,
}

impl TargetIr {
    /// A stage with no costume and no scripts.
    ///
    /// The values match [`heddle_sb3::Target::stage`] so an emitter that builds the IR
    /// directly writes the same `project.json` it did when it built `heddle_sb3` types.
    #[must_use]
    pub fn stage() -> Self {
        Self {
            name: "Stage".to_owned(),
            is_stage: true,
            layer_order: 0,
            variables: BTreeMap::new(),
            lists: BTreeMap::new(),
            broadcasts: BTreeMap::new(),
            blocks: BTreeMap::new(),
            scripts: Vec::new(),
            comments: BTreeMap::new(),
            costumes: Vec::new(),
            sounds: Vec::new(),
            current_costume: 0,
            volume: 100.0,
            props: TargetProps {
                tempo: Some(60.0),
                video_transparency: Some(50.0),
                video_state: Some("on".to_owned()),
                text_to_speech_language: None,
                ..TargetProps::default()
            },
        }
    }

    /// A sprite at the origin, matching [`heddle_sb3::Target::sprite`].
    #[must_use]
    pub fn sprite(name: impl Into<String>, layer_order: i64) -> Self {
        Self {
            name: name.into(),
            is_stage: false,
            layer_order,
            variables: BTreeMap::new(),
            lists: BTreeMap::new(),
            broadcasts: BTreeMap::new(),
            blocks: BTreeMap::new(),
            scripts: Vec::new(),
            comments: BTreeMap::new(),
            costumes: Vec::new(),
            sounds: Vec::new(),
            current_costume: 0,
            volume: 100.0,
            props: TargetProps {
                visible: Some(true),
                x: Some(0.0),
                y: Some(0.0),
                size: Some(100.0),
                direction: Some(90.0),
                draggable: Some(false),
                rotation_style: Some("all around".to_owned()),
                ..TargetProps::default()
            },
        }
    }

    /// The number of blocks in this target.
    #[must_use]
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }
}

/// The properties Scratch writes for one kind of target and omits for the other.
///
/// Every field stays optional so a stage keeps exactly the keys it had and never gains a
/// sprite key, and the reverse. The converter copies them through untouched.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TargetProps {
    /// Beats per minute. Stage only.
    pub tempo: Option<f64>,
    /// Video transparency percentage. Stage only.
    pub video_transparency: Option<f64>,
    /// `on`, `off`, or `on-flipped`. Stage only.
    pub video_state: Option<String>,
    /// Text-to-speech language, or none. Stage only.
    pub text_to_speech_language: Option<String>,
    /// Whether the sprite is shown.
    pub visible: Option<bool>,
    /// Stage x position.
    pub x: Option<f64>,
    /// Stage y position.
    pub y: Option<f64>,
    /// Size percentage.
    pub size: Option<f64>,
    /// Direction in degrees.
    pub direction: Option<f64>,
    /// Whether the sprite can be dragged in the player.
    pub draggable: Option<bool>,
    /// `all around`, `left-right`, or `don't rotate`.
    pub rotation_style: Option<String>,
}

/// A variable definition and its initial value.
#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    /// Name as source wrote it.
    pub name: String,
    /// Initial contents.
    pub value: Value,
}

/// A list definition and its initial contents.
#[derive(Debug, Clone, PartialEq)]
pub struct ListDef {
    /// Name as source wrote it.
    pub name: String,
    /// Initial items.
    pub contents: Vec<Value>,
}

/// One block of the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Scratch opcode, for example `motion_movesteps`.
    pub opcode: String,
    /// The block this one is attached to, as Scratch stores it.
    ///
    /// This is a cached back-edge, not an edge the IR translates. It is kept verbatim so
    /// a round trip is byte-exact; a pass that moves a block must set it to match the
    /// `next` chain or the input slot that now names the block.
    pub parent: Option<Id>,
    /// The next block in this stack, if any.
    pub next: Option<Id>,
    /// Named inputs.
    pub inputs: BTreeMap<String, ValueRef>,
    /// Named fields, for example `VARIABLE`.
    pub fields: BTreeMap<String, Field>,
    /// Whether this block is a shadow rather than a statement.
    pub shadow: bool,
    /// Custom-block signature or stop target, as Scratch stores it.
    pub mutation: Option<Value>,
}

impl Block {
    /// A statement block with the given opcode and nothing else set.
    #[must_use]
    pub fn new(opcode: impl Into<String>) -> Self {
        Self {
            opcode: opcode.into(),
            parent: None,
            next: None,
            inputs: BTreeMap::new(),
            fields: BTreeMap::new(),
            shadow: false,
            mutation: None,
        }
    }
}

/// The start of one script, and where it sits on the canvas.
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /// The id of the root block, which is a hat or a loose reporter.
    pub root: Id,
    /// Canvas x, as Scratch stores it.
    pub x: Option<i64>,
    /// Canvas y, as Scratch stores it.
    pub y: Option<i64>,
}

/// What an input slot holds.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueRef {
    /// An inline literal: `[1, [type, value]]`.
    Literal(Literal),
    /// A block written as a bare id: `[1, id]`, which is how a menu shadow is stored.
    Menu(Id),
    /// A reporter or boolean with no shadow underneath: `[2, id]`.
    Block(Id),
    /// A reporter over the shadow it obscures: `[3, id, [type, value]]`.
    Shadowed {
        /// The reporter.
        block: Id,
        /// The shadow the reporter covers.
        shadow: Literal,
    },
}

impl ValueRef {
    /// The block this slot refers to, if any.
    #[must_use]
    pub fn block(&self) -> Option<&Id> {
        match self {
            Self::Literal(_) => None,
            Self::Menu(id) | Self::Block(id) => Some(id),
            Self::Shadowed { block, .. } => Some(block),
        }
    }
}

/// A literal input, which Scratch encodes as a primitive array.
///
/// Numbers are typed: the kind keeps the primitive code (`4`…`8`) so a positive number
/// stays a positive number on the way back. The text is written the way the emitter writes
/// it (`format!("{value}")`), so a build round-trips unchanged; a foreign project whose
/// number text is not in that form (`"1.50"`) is normalised, which changes the bytes but
/// not the value the VM reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    /// A number primitive: `[4, "0"]` through `[8, "90"]`.
    Number {
        /// The value, as `scratch-vm` would coerce it.
        value: f64,
        /// The primitive code it arrived with.
        kind: NumberKind,
    },
    /// A string primitive: `[10, "hi"]`.
    Text(String),
    /// A colour primitive: `[9, "#ff0000"]`.
    Color(String),
    /// A broadcast reference: `[11, name, id]`.
    Broadcast {
        /// Broadcast name.
        name: String,
        /// Broadcast id.
        id: Id,
    },
    /// A variable reporter primitive: `[12, name, id]`.
    Variable {
        /// Variable name.
        name: String,
        /// Variable id.
        id: Id,
    },
    /// The standalone list-contents reporter: `[13, name, id]`.
    ListContents {
        /// List name.
        name: String,
        /// List id.
        id: Id,
    },
}

/// The numeric primitive codes Scratch uses, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberKind {
    /// `4`: a number.
    Plain,
    /// `5`: a positive number.
    Positive,
    /// `6`: a positive integer.
    PositiveInteger,
    /// `7`: an integer.
    Integer,
    /// `8`: an angle.
    Angle,
}

impl NumberKind {
    /// The primitive code Scratch writes for this kind.
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Plain => 4,
            Self::Positive => 5,
            Self::PositiveInteger => 6,
            Self::Integer => 7,
            Self::Angle => 8,
        }
    }

    /// The kind for a primitive code, or `None` for a code that is not numeric.
    #[must_use]
    pub fn from_code(code: u64) -> Option<Self> {
        match code {
            4 => Some(Self::Plain),
            5 => Some(Self::Positive),
            6 => Some(Self::PositiveInteger),
            7 => Some(Self::Integer),
            8 => Some(Self::Angle),
            _ => None,
        }
    }
}

/// One field slot.
///
/// Scratch writes three shapes, and the distinction matters for a byte-exact round trip,
/// so all three survive: `["abs"]` from the emitter, `["abs", null]` from a menu written by
/// scratch-blocks, and `["x", "v…"]` for a variable, list or broadcast.
#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    /// `["abs"]`: a value with no id slot.
    Value(String),
    /// `["abs", null]`: a value whose id slot is explicitly null.
    NullValue(String),
    /// `["x", "v…"]`: a value bound to a variable, list or broadcast id.
    Bound {
        /// The field's text, which for `VARIABLE` is the variable's name.
        value: String,
        /// The id the field points at.
        id: Id,
    },
}

impl Field {
    /// The field's text, whichever shape it arrived in.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Value(text) | Self::NullValue(text) | Self::Bound { value: text, .. } => text,
        }
    }
}

/// A costume reference. The bytes live beside `project.json` under `md5ext`.
#[derive(Debug, Clone, PartialEq)]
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
    pub bitmap_resolution: Option<u32>,
}

/// The IR's own data type, for the places Scratch stores free-form JSON.
///
/// Mutations, monitors, sounds, comments and variable contents have no block-graph shape,
/// so they are carried as data. Having a type of our own is the point: the IR's signatures
/// name [`Value`], never `serde_json::Value`, so a pass cannot start depending on the shape
/// of an input array.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// An integer that fits `i64`.
    Int(i64),
    /// An integer above `i64::MAX`.
    UInt(u64),
    /// Anything else numeric.
    Float(f64),
    /// A string.
    Text(String),
    /// An array, in order.
    Array(Vec<Value>),
    /// An object, in key order.
    Object(BTreeMap<String, Value>),
}
