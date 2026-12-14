//! Conversion between the Scratch project model and [`ProjectIr`].
//!
//! This is the only module in the crate that names `serde_json`: the IR's types are typed,
//! so everything above it — a pass, the cost model, the decompiler — is written against
//! [`ValueRef`] and [`Field`] rather than the shape of an input array.
//!
//! Decoding is fallible on purpose. An input shape the IR cannot represent is reported with
//! its target, block and slot instead of being dropped or approximated, because a project
//! that is silently half-converted compiles to something the source never said.

use std::collections::BTreeMap;

use heddle_sb3::{
    Block as Sb3Block, Costume as Sb3Costume, Meta as Sb3Meta, Project as Sb3Project,
    Target as Sb3Target,
};
use serde_json::{Value as JsonValue, json};

use crate::model::{
    Block, Costume, Field, Id, ListDef, Literal, Meta, NumberKind, ProjectIr, Script, TargetIr,
    TargetProps, Value, ValueRef, Variable,
};
use crate::source::SourceMap;
use crate::validate::IrDiagnostic;

impl ProjectIr {
    /// Reads one `project.json` into the IR.
    ///
    /// # Errors
    ///
    /// Returns one diagnostic per input or field whose encoding the IR cannot represent.
    /// Nothing is dropped: a project that cannot be modelled is reported whole rather than
    /// converted in part.
    pub fn from_project(project: &Sb3Project) -> Result<Self, Vec<IrDiagnostic>> {
        let mut targets = Vec::with_capacity(project.targets.len());
        let mut diagnostics = Vec::new();

        for target in &project.targets {
            match read_target(target) {
                Ok(converted) => targets.push(converted),
                Err(mut errors) => diagnostics.append(&mut errors),
            }
        }
        if !diagnostics.is_empty() {
            return Err(diagnostics);
        }

        Ok(Self {
            targets,
            monitors: project.monitors.iter().map(value_from_json).collect(),
            extensions: project.extensions.clone(),
            meta: Meta {
                semver: project.meta.semver.clone(),
                vm: project.meta.vm.clone(),
                agent: project.meta.agent.clone(),
            },
            source_map: SourceMap::new(),
        })
    }

    /// Writes the IR back as one `project.json`.
    ///
    /// Blocks keep their ids, their order, and their bytes: a project read and written
    /// unchanged compares equal to the original.
    #[must_use]
    pub fn to_project(&self) -> Sb3Project {
        Sb3Project {
            targets: self.targets.iter().map(TargetIr::to_target).collect(),
            monitors: self.monitors.iter().map(Value::to_json).collect(),
            extensions: self.extensions.clone(),
            meta: Sb3Meta {
                semver: self.meta.semver.clone(),
                vm: self.meta.vm.clone(),
                agent: self.meta.agent.clone(),
            },
        }
    }
}

impl TargetIr {
    /// Writes this target back as Scratch stores it.
    #[must_use]
    pub fn to_target(&self) -> Sb3Target {
        let roots: BTreeMap<&Id, &Script> = self
            .scripts
            .iter()
            .map(|script| (&script.root, script))
            .collect();

        let mut blocks = BTreeMap::new();
        for (id, block) in &self.blocks {
            let mut converted = block.to_sb3();
            if let Some(script) = roots.get(id) {
                converted.top_level = true;
                converted.x = script.x;
                converted.y = script.y;
            }
            blocks.insert(id.clone(), converted);
        }

        Sb3Target {
            is_stage: self.is_stage,
            name: self.name.clone(),
            variables: self
                .variables
                .iter()
                .map(|(id, variable)| {
                    (
                        id.clone(),
                        (variable.name.clone(), variable.value.to_json()),
                    )
                })
                .collect(),
            lists: self
                .lists
                .iter()
                .map(|(id, list)| {
                    (
                        id.clone(),
                        (
                            list.name.clone(),
                            list.contents.iter().map(Value::to_json).collect(),
                        ),
                    )
                })
                .collect(),
            broadcasts: self.broadcasts.clone(),
            blocks,
            comments: self
                .comments
                .iter()
                .map(|(id, comment)| (id.clone(), comment.to_json()))
                .collect(),
            current_costume: self.current_costume,
            costumes: self.costumes.iter().map(Costume::to_sb3).collect(),
            sounds: self.sounds.iter().map(Value::to_json).collect(),
            volume: self.volume,
            layer_order: self.layer_order,
            tempo: self.props.tempo,
            video_transparency: self.props.video_transparency,
            video_state: self.props.video_state.clone(),
            text_to_speech_language: self.props.text_to_speech_language.clone(),
            visible: self.props.visible,
            x: self.props.x,
            y: self.props.y,
            size: self.props.size,
            direction: self.props.direction,
            draggable: self.props.draggable,
            rotation_style: self.props.rotation_style.clone(),
        }
    }
}

// ---- reading ------------------------------------------------------------------

fn read_target(target: &Sb3Target) -> Result<TargetIr, Vec<IrDiagnostic>> {
    let mut diagnostics = Vec::new();
    let mut blocks = BTreeMap::new();

    for (id, block) in &target.blocks {
        let mut inputs = BTreeMap::new();
        for (slot, value) in &block.inputs {
            match read_value_ref(value) {
                Ok(decoded) => {
                    inputs.insert(slot.clone(), decoded);
                }
                Err(message) => diagnostics.push(IrDiagnostic::new(
                    &target.name,
                    Some(id.clone()),
                    format!("input {slot}: {message}"),
                )),
            }
        }

        let mut fields = BTreeMap::new();
        for (slot, value) in &block.fields {
            match read_field(value) {
                Ok(decoded) => {
                    fields.insert(slot.clone(), decoded);
                }
                Err(message) => diagnostics.push(IrDiagnostic::new(
                    &target.name,
                    Some(id.clone()),
                    format!("field {slot}: {message}"),
                )),
            }
        }

        blocks.insert(
            id.clone(),
            Block {
                opcode: block.opcode.clone(),
                parent: block.parent.clone(),
                next: block.next.clone(),
                inputs,
                fields,
                shadow: block.shadow,
                mutation: block.mutation.as_ref().map(value_from_json),
            },
        );
    }

    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    let mut scripts: Vec<Script> = target
        .blocks
        .iter()
        .filter(|(_, block)| block.top_level)
        .map(|(id, block)| Script {
            root: id.clone(),
            x: block.x,
            y: block.y,
        })
        .collect();
    // A JSON object has no order, so the canvas position decides: top to bottom, then left
    // to right, then id, which keeps the order stable across reads of the same file.
    scripts
        .sort_by(|left, right| (left.y, left.x, &left.root).cmp(&(right.y, right.x, &right.root)));

    Ok(TargetIr {
        name: target.name.clone(),
        is_stage: target.is_stage,
        layer_order: target.layer_order,
        variables: target
            .variables
            .iter()
            .map(|(id, (name, value))| {
                (
                    id.clone(),
                    Variable {
                        name: name.clone(),
                        value: value_from_json(value),
                    },
                )
            })
            .collect(),
        lists: target
            .lists
            .iter()
            .map(|(id, (name, contents))| {
                (
                    id.clone(),
                    ListDef {
                        name: name.clone(),
                        contents: contents.iter().map(value_from_json).collect(),
                    },
                )
            })
            .collect(),
        broadcasts: target.broadcasts.clone(),
        blocks,
        scripts,
        comments: target
            .comments
            .iter()
            .map(|(id, comment)| (id.clone(), value_from_json(comment)))
            .collect(),
        costumes: target.costumes.iter().map(Costume::from_sb3).collect(),
        sounds: target.sounds.iter().map(value_from_json).collect(),
        current_costume: target.current_costume,
        volume: target.volume,
        props: TargetProps {
            tempo: target.tempo,
            video_transparency: target.video_transparency,
            video_state: target.video_state.clone(),
            text_to_speech_language: target.text_to_speech_language.clone(),
            visible: target.visible,
            x: target.x,
            y: target.y,
            size: target.size,
            direction: target.direction,
            draggable: target.draggable,
            rotation_style: target.rotation_style.clone(),
        },
    })
}

fn read_value_ref(value: &JsonValue) -> Result<ValueRef, String> {
    let parts = value
        .as_array()
        .ok_or_else(|| format!("expected an input array, found {}", kind(value)))?;
    let shape = parts
        .first()
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "the input shape is not a number".to_owned())?;

    match shape {
        1 => {
            expect_arity(parts, 2, shape)?;
            match parts.get(1) {
                Some(JsonValue::Array(primitive)) => {
                    Ok(ValueRef::Literal(read_literal(primitive)?))
                }
                Some(JsonValue::String(id)) => Ok(ValueRef::Menu(id.clone())),
                Some(other) => Err(format!(
                    "shape 1 holds {}, expected a literal or a block id",
                    kind(other)
                )),
                None => Err("shape 1 has no value".to_owned()),
            }
        }
        2 => {
            expect_arity(parts, 2, shape)?;
            Ok(ValueRef::Block(read_id(parts.get(1), shape)?))
        }
        3 => {
            expect_arity(parts, 3, shape)?;
            let block = read_id(parts.get(1), shape)?;
            let shadow = parts
                .get(2)
                .and_then(JsonValue::as_array)
                .ok_or_else(|| "shape 3 has no shadow".to_owned())?;
            Ok(ValueRef::Shadowed {
                block,
                shadow: read_literal(shadow)?,
            })
        }
        other => Err(format!("unsupported input shape {other}")),
    }
}

fn read_literal(parts: &[JsonValue]) -> Result<Literal, String> {
    let code = parts
        .first()
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "the primitive type is not a number".to_owned())?;

    match code {
        4..=8 => {
            let text = text_at(parts, 1)?;
            let value = text
                .parse::<f64>()
                .map_err(|_| format!("the number primitive `{text}` is not a number"))?;
            let kind = NumberKind::from_code(code)
                .ok_or_else(|| format!("unsupported primitive type {code}"))?;
            Ok(Literal::Number { value, kind })
        }
        9 => Ok(Literal::Color(text_at(parts, 1)?)),
        10 => Ok(Literal::Text(text_at(parts, 1)?)),
        11 => Ok(Literal::Broadcast {
            name: text_at(parts, 1)?,
            id: text_at(parts, 2)?,
        }),
        12 => Ok(Literal::Variable {
            name: text_at(parts, 1)?,
            id: text_at(parts, 2)?,
        }),
        13 => Ok(Literal::ListContents {
            name: text_at(parts, 1)?,
            id: text_at(parts, 2)?,
        }),
        other => Err(format!("unsupported primitive type {other}")),
    }
}

fn read_field(value: &JsonValue) -> Result<Field, String> {
    let parts = value
        .as_array()
        .ok_or_else(|| format!("expected a field array, found {}", kind(value)))?;
    let text = parts
        .first()
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "the field value is not text".to_owned())?
        .to_owned();

    match parts.len() {
        1 => Ok(Field::Value(text)),
        2 => match parts.get(1) {
            Some(JsonValue::Null) => Ok(Field::NullValue(text)),
            Some(JsonValue::String(id)) => Ok(Field::Bound {
                value: text,
                id: id.clone(),
            }),
            Some(other) => Err(format!(
                "the field id is {}, expected text or null",
                kind(other)
            )),
            None => Err("the field has no id slot".to_owned()),
        },
        len => Err(format!("a field has {len} elements, expected 1 or 2")),
    }
}

fn read_id(value: Option<&JsonValue>, shape: u64) -> Result<Id, String> {
    value
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("shape {shape} has no block id"))
}

fn expect_arity(parts: &[JsonValue], expected: usize, shape: u64) -> Result<(), String> {
    if parts.len() == expected {
        return Ok(());
    }
    Err(format!(
        "shape {shape} has {} elements, expected {expected}",
        parts.len()
    ))
}

fn text_at(parts: &[JsonValue], index: usize) -> Result<String, String> {
    parts
        .get(index)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("element {index} is not text"))
}

fn kind(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "a boolean",
        JsonValue::Number(_) => "a number",
        JsonValue::String(_) => "text",
        JsonValue::Array(_) => "an array",
        JsonValue::Object(_) => "an object",
    }
}

// ---- writing ------------------------------------------------------------------

impl Block {
    fn to_sb3(&self) -> Sb3Block {
        Sb3Block {
            opcode: self.opcode.clone(),
            next: self.next.clone(),
            parent: self.parent.clone(),
            inputs: self
                .inputs
                .iter()
                .map(|(slot, value)| (slot.clone(), value.to_json()))
                .collect(),
            fields: self
                .fields
                .iter()
                .map(|(slot, field)| (slot.clone(), field.to_json()))
                .collect(),
            shadow: self.shadow,
            // The target sets these from its script list, which is where the IR keeps them.
            top_level: false,
            x: None,
            y: None,
            mutation: self.mutation.as_ref().map(Value::to_json),
        }
    }
}

impl ValueRef {
    pub(crate) fn to_json(&self) -> JsonValue {
        match self {
            Self::Literal(literal) => json!([1, literal.to_json()]),
            Self::Menu(id) => json!([1, id]),
            Self::Block(id) => json!([2, id]),
            Self::Shadowed { block, shadow } => json!([3, block, shadow.to_json()]),
        }
    }
}

impl Literal {
    pub(crate) fn to_json(&self) -> JsonValue {
        match self {
            Self::Number { value, kind } => json!([kind.code(), format!("{value}")]),
            Self::Text(text) => json!([10, text]),
            Self::Color(color) => json!([9, color]),
            Self::Broadcast { name, id } => json!([11, name, id]),
            Self::Variable { name, id } => json!([12, name, id]),
            Self::ListContents { name, id } => json!([13, name, id]),
        }
    }
}

impl Field {
    pub(crate) fn to_json(&self) -> JsonValue {
        match self {
            Self::Value(text) => json!([text]),
            Self::NullValue(text) => json!([text, JsonValue::Null]),
            Self::Bound { value, id } => json!([value, id]),
        }
    }
}

impl Costume {
    fn from_sb3(costume: &Sb3Costume) -> Self {
        Self {
            asset_id: costume.asset_id.clone(),
            name: costume.name.clone(),
            md5ext: costume.md5ext.clone(),
            data_format: costume.data_format.clone(),
            rotation_center_x: costume.rotation_center_x,
            rotation_center_y: costume.rotation_center_y,
            bitmap_resolution: costume.bitmap_resolution,
        }
    }

    fn to_sb3(&self) -> Sb3Costume {
        Sb3Costume {
            asset_id: self.asset_id.clone(),
            name: self.name.clone(),
            md5ext: self.md5ext.clone(),
            data_format: self.data_format.clone(),
            rotation_center_x: self.rotation_center_x,
            rotation_center_y: self.rotation_center_y,
            bitmap_resolution: self.bitmap_resolution,
        }
    }
}

impl From<&Sb3Costume> for Costume {
    fn from(costume: &Sb3Costume) -> Self {
        Self::from_sb3(costume)
    }
}

impl Value {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Null => JsonValue::Null,
            Self::Bool(flag) => JsonValue::Bool(*flag),
            Self::Int(number) => JsonValue::from(*number),
            Self::UInt(number) => JsonValue::from(*number),
            Self::Float(number) => {
                serde_json::Number::from_f64(*number).map_or(JsonValue::Null, JsonValue::Number)
            }
            Self::Text(text) => JsonValue::String(text.clone()),
            Self::Array(items) => JsonValue::Array(items.iter().map(Self::to_json).collect()),
            Self::Object(fields) => JsonValue::Object(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_json()))
                    .collect(),
            ),
        }
    }
}

fn value_from_json(value: &JsonValue) -> Value {
    match value {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(flag) => Value::Bool(*flag),
        JsonValue::Number(number) => {
            if let Some(signed) = number.as_i64() {
                Value::Int(signed)
            } else if let Some(unsigned) = number.as_u64() {
                Value::UInt(unsigned)
            } else {
                number.as_f64().map_or(Value::Null, Value::Float)
            }
        }
        JsonValue::String(text) => Value::Text(text.clone()),
        JsonValue::Array(items) => Value::Array(items.iter().map(value_from_json).collect()),
        JsonValue::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), value_from_json(value)))
                .collect(),
        ),
    }
}
