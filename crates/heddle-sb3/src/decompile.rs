//! Decompiler: a Scratch block graph back into Heddle source.
//!
//! This is the inverse of codegen for the constructs Heddle emits: variables, lists,
//! control flow, procedures, motion/looks/sound statements, and the reporter set. It is
//! deliberately conservative — anything it does not understand becomes a comment and a
//! warning, never a guess.
//!
//! Two pieces of compiler machinery are hidden in the block graph and are reconstructed
//! here: value-returning functions (a `{fn}$ret` variable plus `stop this script`) become
//! `return` statements, and the `procedures_call` + `call$N = {fn}$ret` pair becomes
//! `let call_N = f(...)`, so a returning call inside an expression survives a round trip.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::Value;

use crate::Sb3;
use crate::model::{Block, Id, Project, Target};

/// Decompiled source plus anything that could not be reconstructed.
#[derive(Debug, Clone)]
pub struct Decompiled {
    /// Heddle source.
    pub source: String,
    /// Non-fatal gaps, one line each.
    pub warnings: Vec<String>,
}

/// Decompiles `.sb3` bytes.
///
/// # Errors
///
/// Returns the underlying I/O or format error if the archive cannot be read.
pub fn decompile_bytes(bytes: &[u8]) -> io::Result<Decompiled> {
    let sb3 = Sb3::from_bytes(bytes)?;
    Ok(decompile_project(&sb3.project))
}

/// Decompiles an already-parsed project.
#[must_use]
pub fn decompile_project(project: &Project) -> Decompiled {
    let mut source = String::new();
    let mut warnings = Vec::new();

    for target in &project.targets {
        let mut emitter = Emitter {
            target,
            out: String::new(),
            indent: 0,
            warnings: Vec::new(),
            names: build_names(target),
            ret_var: None,
            depth: 0,
        };
        emitter.target();
        source.push_str(&emitter.out);
        source.push('\n');
        warnings.append(&mut emitter.warnings);
    }

    Decompiled {
        source: format!("{}\n", source.trim_end()),
        warnings,
    }
}

struct Emitter<'a> {
    target: &'a Target,
    out: String,
    indent: usize,
    warnings: Vec<String>,
    names: BTreeMap<String, String>,
    ret_var: Option<String>,
    depth: usize,
}

impl Emitter<'_> {
    fn target(&mut self) {
        let header = if self.target.is_stage {
            "stage {".to_owned()
        } else {
            format!("sprite {} {{", ident(&self.target.name))
        };
        self.line(&header);
        self.indent += 1;

        for costume in &self.target.costumes {
            self.line(&format!("costume \"{}\"", escape(&costume.name)));
        }
        if !self.target.costumes.is_empty() {
            self.blank();
        }

        let mut declarations = Vec::new();
        for (name, value) in self.target.variables.values() {
            if hidden(name) {
                continue;
            }
            // Hoisted locals start at 0 whatever their type, so the initial value alone
            // is not enough: scan assignments for a text value.
            let text = variable_is_text(self.target, name) || !numeric(value);
            let ty = if text { "str" } else { "f64" };
            // A hoisted string local starts at 0; `0` is not a valid `str` initialiser.
            let initial = if text && numeric(value) {
                "\"\"".to_owned()
            } else {
                self.literal(value)
            };
            declarations.push(format!("var {}: {ty} = {initial}", self.name(name)));
        }
        for (name, items) in self.target.lists.values() {
            let text = list_is_text(self.target, name) || items.iter().any(|value| !numeric(value));
            let elem = if text { "str" } else { "f64" };
            let body = items
                .iter()
                .map(|value| self.literal(value))
                .collect::<Vec<_>>()
                .join(", ");
            declarations.push(format!("var {}: list<{elem}> = [{body}]", self.name(name)));
        }
        let had_declarations = !declarations.is_empty();
        for declaration in declarations {
            self.line(&declaration);
        }
        if had_declarations {
            self.blank();
        }

        let mut tops: Vec<(i64, i64, Id, String)> = self
            .target
            .blocks
            .iter()
            .filter(|(_, block)| block.top_level)
            .map(|(id, block)| {
                (
                    block.y.unwrap_or(0),
                    block.x.unwrap_or(0),
                    id.clone(),
                    block.opcode.clone(),
                )
            })
            .collect();
        tops.sort();

        let procedures: Vec<&(i64, i64, Id, String)> = tops
            .iter()
            .filter(|(_, _, _, opcode)| opcode == "procedures_definition")
            .collect();
        let handlers: Vec<&(i64, i64, Id, String)> = tops
            .iter()
            .filter(|(_, _, _, opcode)| opcode != "procedures_definition")
            .collect();

        for (_, _, id, _) in procedures {
            self.procedure(id);
            self.blank();
        }
        for (_, _, id, _) in handlers {
            self.handler(id);
            self.blank();
        }

        self.indent = 0;
        self.line("}");
    }

    // ---- hats -----------------------------------------------------------------

    fn handler(&mut self, id: &str) {
        let Some(block) = self.target.blocks.get(id).cloned() else {
            return;
        };
        match block.opcode.as_str() {
            "event_whenflagclicked" => {
                self.line("when flag {");
                self.block_body(&block);
            }
            "event_whenkeypressed" => {
                let key = self.field(&block, "KEY_OPTION").unwrap_or_default();
                self.line(&format!("when key(\"{}\") {{", escape(&key)));
                self.block_body(&block);
            }
            "event_whenthisspriteclicked" => {
                self.line("when clicked {");
                self.block_body(&block);
            }
            "control_start_as_clone" => {
                self.line("when clone {");
                self.block_body(&block);
            }
            "event_whenbroadcastreceived" => {
                let name = self.field(&block, "BROADCAST_OPTION").unwrap_or_default();
                let name = self.name(&name);
                self.line(&format!("when broadcast({name}) {{"));
                self.block_body(&block);
            }
            other => {
                self.warn(format!("unsupported hat `{other}`"));
            }
        }
    }

    fn block_body(&mut self, block: &Block) {
        self.indent += 1;
        self.body(block.next.clone(), false);
        self.indent = self.indent.saturating_sub(1);
        self.line("}");
    }

    fn procedure(&mut self, id: &str) {
        let Some(block) = self.target.blocks.get(id).cloned() else {
            return;
        };
        let Some(proto_id) = block
            .inputs
            .get("custom_block")
            .and_then(|value| value.as_array())
            .and_then(|parts| parts.get(1))
            .and_then(Value::as_str)
        else {
            self.warn("procedure without a prototype");
            return;
        };
        let Some(proto) = self.target.blocks.get(proto_id).cloned() else {
            return;
        };
        let mutation = proto.mutation.clone().unwrap_or(Value::Null);

        let proccode = mutation
            .get("proccode")
            .and_then(Value::as_str)
            .unwrap_or("procedure")
            .to_owned();
        let scratch_name = proccode
            .split_whitespace()
            .next()
            .unwrap_or("procedure")
            .to_owned();
        let name = ident(&scratch_name);
        let warp = mutation.get("warp").and_then(Value::as_str) == Some("true");

        let names: Vec<String> = mutation
            .get("argumentnames")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let specs: Vec<&str> = proccode.split_whitespace().skip(1).collect();
        let params: Vec<String> = names
            .iter()
            .enumerate()
            .map(|(index, param)| {
                // Scratch arguments are untyped; the proccode records which are boolean.
                let ty = match specs.get(index).copied() {
                    Some("%b") => "bool",
                    _ => "f64",
                };
                format!("{}: {ty}", ident(param))
            })
            .collect();

        let ret_name = format!("{scratch_name}$ret");
        let has_ret = self
            .target
            .variables
            .values()
            .any(|(variable, _)| variable == &ret_name);

        let signature = format!(
            "{}fn {name}({}){} {{",
            if warp { "warp " } else { "" },
            params.join(", "),
            if has_ret { " -> f64" } else { "" }
        );
        self.line(&signature);
        self.indent += 1;
        self.ret_var = has_ret.then_some(ret_name);
        self.body(block.next.clone(), true);
        self.ret_var = None;
        self.indent = self.indent.saturating_sub(1);
        self.line("}");
    }

    // ---- statements -----------------------------------------------------------

    fn body(&mut self, start: Option<Id>, tail: bool) {
        if self.depth > 64 {
            self.warn("nesting too deep; stopped");
            return;
        }

        let mut cursor = start;
        while let Some(id) = cursor {
            let Some(block) = self.target.blocks.get(&id).cloned() else {
                break;
            };
            cursor = block.next.clone();

            // `{fn}$ret = value` is the compiler's `return`. In tail position the value
            // is the block's tail expression instead, which is how Heddle source writes it.
            if let Some(ret) = self.ret_var.clone() {
                if block.opcode == "data_setvariableto"
                    && self.field(&block, "VARIABLE").as_deref() == Some(ret.as_str())
                {
                    let value = self.input(&block, "VALUE");
                    let mut after = cursor.clone();
                    if let Some(next) = cursor
                        .as_ref()
                        .and_then(|next| self.target.blocks.get(next))
                        .cloned()
                    {
                        if next.opcode == "control_stop" {
                            after = next.next.clone();
                        }
                    }
                    if tail && after.is_none() {
                        self.line(&value);
                    } else {
                        self.line(&format!("return {value}"));
                    }
                    cursor = after;
                    continue;
                }
            }

            // `procedures_call` followed by `call$N = {fn}$ret` is an expression call.
            if block.opcode == "procedures_call" {
                let temp = cursor
                    .as_ref()
                    .and_then(|next| self.target.blocks.get(next))
                    .filter(|next| next.opcode == "data_setvariableto")
                    .and_then(|next| self.field(next, "VARIABLE"))
                    .filter(|name| name.starts_with("call$"));
                if let Some(temp) = temp {
                    let call = self.call_expression(&block);
                    let name = self.name(&temp);
                    self.line(&format!("let {name}: f64 = {call}"));
                    cursor = cursor
                        .as_ref()
                        .and_then(|next| self.target.blocks.get(next))
                        .and_then(|next| next.next.clone());
                    continue;
                }
            }

            self.statement(&block);
        }
    }

    fn statement(&mut self, block: &Block) {
        match block.opcode.as_str() {
            "data_setvariableto" => {
                let Some(name) = self.field(block, "VARIABLE") else {
                    return;
                };
                let name = self.name(&name);
                let value = self.input(block, "VALUE");
                self.line(&format!("{name} = {value}"));
            }
            "data_changevariableby" => {
                let Some(name) = self.field(block, "VARIABLE") else {
                    return;
                };
                let name = self.name(&name);
                let value = self.input(block, "VALUE");
                self.line(&format!("{name} += {value}"));
            }
            "data_addtolist" => {
                let list = self.list_name(block);
                let item = self.input(block, "ITEM");
                self.line(&format!("add_to({list}, {item})"));
            }
            "data_deleteoflist" => {
                let list = self.list_name(block);
                let index = self.zero_based(block, "INDEX");
                self.line(&format!("delete_at({list}, {index})"));
            }
            "data_deletealloflist" => {
                let list = self.list_name(block);
                self.line(&format!("clear_list({list})"));
            }
            "data_replaceitemoflist" => {
                let list = self.list_name(block);
                let index = self.zero_based(block, "INDEX");
                let item = self.input(block, "ITEM");
                self.line(&format!("{list}[{index}] = {item}"));
            }
            "control_if" => {
                let condition = self.input(block, "CONDITION");
                self.line(&format!("if {condition} {{"));
                self.substack(block, "SUBSTACK");
                self.line("}");
            }
            "control_if_else" => {
                let condition = self.input(block, "CONDITION");
                self.line(&format!("if {condition} {{"));
                self.substack(block, "SUBSTACK");
                self.line("} else {");
                self.substack(block, "SUBSTACK2");
                self.line("}");
            }
            "control_repeat" => {
                let times = self.input(block, "TIMES");
                self.line(&format!("repeat {times} {{"));
                self.substack(block, "SUBSTACK");
                self.line("}");
            }
            "control_forever" => {
                self.line("forever {");
                self.substack(block, "SUBSTACK");
                self.line("}");
            }
            "control_repeat_until" => {
                let condition = self.while_condition(block);
                self.line(&format!("while {condition} {{"));
                self.substack(block, "SUBSTACK");
                self.line("}");
            }
            "control_wait" => {
                let duration = self.input(block, "DURATION");
                self.line(&format!("wait({duration})"));
            }
            "control_stop" => self.stop(block),
            "control_create_clone_of" => {
                let option = self.input(block, "CLONE_OPTION");
                self.line(&format!("create_clone({option})"));
            }
            "control_delete_this_clone" => self.line("delete_clone()"),
            "event_broadcast" => {
                let target = self.input(block, "BROADCAST_INPUT");
                self.line(&format!("broadcast({target})"));
            }
            "event_broadcastandwait" => {
                let target = self.input(block, "BROADCAST_INPUT");
                self.line(&format!("broadcast_and_wait({target})"));
            }
            "procedures_call" => {
                let call = self.call_expression(block);
                self.line(&call);
            }
            "motion_movesteps" => self.call_statement(block, "move", "STEPS"),
            "motion_turnright" => self.call_statement(block, "turn", "DEGREES"),
            "motion_turnleft" => self.call_statement(block, "turn_left", "DEGREES"),
            "motion_changexby" => self.call_statement(block, "change_x", "DX"),
            "motion_changeyby" => self.call_statement(block, "change_y", "DY"),
            "motion_setx" => self.call_statement(block, "set_x", "X"),
            "motion_sety" => self.call_statement(block, "set_y", "Y"),
            "motion_pointindirection" => self.call_statement(block, "set_direction", "DIRECTION"),
            "motion_gotoxy" => {
                let x = self.input(block, "X");
                let y = self.input(block, "Y");
                self.line(&format!("goto({x}, {y})"));
            }
            "looks_say" => self.call_statement(block, "say", "MESSAGE"),
            "looks_think" => self.call_statement(block, "think", "MESSAGE"),
            "looks_show" => self.line("show()"),
            "looks_hide" => self.line("hide()"),
            "looks_nextcostume" => self.line("next_costume()"),
            "looks_switchcostumeto" => {
                let costume = self.input(block, "COSTUME");
                self.line(&format!("switch_costume({costume})"));
            }
            "sound_play" | "sound_playuntildone" => {
                self.call_statement(block, "play_sound", "SOUND_MENU")
            }
            other => {
                self.warn(format!("unsupported statement `{other}`"));
                self.line(&format!("// unsupported: {other}"));
            }
        }
    }

    fn stop(&mut self, block: &Block) {
        match self.field(block, "STOP_OPTION").as_deref() {
            Some("all") => self.line("stop_all()"),
            Some("this script") => {
                if self.ret_var.is_some() {
                    self.line("return");
                } else {
                    self.line("// stop this script");
                }
            }
            Some("other scripts") => self.line("// stop other scripts"),
            Some(other) => self.warn(format!("unknown stop option `{other}`")),
            None => self.warn("stop without an option"),
        }
    }

    fn call_statement(&mut self, block: &Block, name: &str, input: &str) {
        let value = self.input(block, input);
        self.line(&format!("{name}({value})"));
    }

    fn substack(&mut self, block: &Block, input: &str) {
        self.indent += 1;
        self.depth += 1;
        if let Some(id) = block
            .inputs
            .get(input)
            .and_then(|value| value.as_array())
            .and_then(|parts| parts.get(1))
            .and_then(Value::as_str)
        {
            self.body(Some(id.to_owned()), false);
        }
        self.depth -= 1;
        self.indent = self.indent.saturating_sub(1);
    }

    // ---- expressions ----------------------------------------------------------

    fn input(&mut self, block: &Block, name: &str) -> String {
        block
            .inputs
            .get(name)
            .cloned()
            .map_or_else(|| "0.0".to_owned(), |value| self.value(&value))
    }

    fn value(&mut self, value: &Value) -> String {
        let Some(parts) = value.as_array() else {
            return "0.0".to_owned();
        };
        match parts.first().and_then(Value::as_u64) {
            Some(1) => self.primitive(parts.get(1)),
            Some(2 | 3) => parts
                .get(1)
                .and_then(Value::as_str)
                .map_or_else(|| "0.0".to_owned(), |id| self.block_expression(id)),
            _ => "0.0".to_owned(),
        }
    }

    fn primitive(&mut self, primitive: Option<&Value>) -> String {
        let Some(parts) = primitive.and_then(Value::as_array) else {
            return "0.0".to_owned();
        };
        match parts.first().and_then(Value::as_u64) {
            Some(4..=8) => parts
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or("0")
                .to_owned(),
            Some(10) => format!(
                "\"{}\"",
                escape(parts.get(1).and_then(Value::as_str).unwrap_or(""))
            ),
            Some(11) => {
                let name = parts.get(1).and_then(Value::as_str).unwrap_or("");
                self.name(name)
            }
            _ => "0.0".to_owned(),
        }
    }

    fn block_expression(&mut self, id: &str) -> String {
        let Some(block) = self.target.blocks.get(id).cloned() else {
            return "0.0".to_owned();
        };

        match block.opcode.as_str() {
            "math_number"
            | "math_whole_number"
            | "math_integer"
            | "math_positive_number"
            | "math_angle" => self.field(&block, "NUM").unwrap_or_else(|| "0".to_owned()),
            "text" => format!(
                "\"{}\"",
                escape(&self.field(&block, "TEXT").unwrap_or_default())
            ),
            "data_variable" => {
                let name = self.field(&block, "VARIABLE").unwrap_or_default();
                self.name(&name)
            }
            "argument_reporter_string_number" | "argument_reporter_boolean" => {
                let name = self.field(&block, "VALUE").unwrap_or_default();
                ident(&name)
            }
            "operator_add" | "operator_subtract" | "operator_multiply" | "operator_divide"
            | "operator_mod" => {
                let operator = match block.opcode.as_str() {
                    "operator_add" => "+",
                    "operator_subtract" => "-",
                    "operator_multiply" => "*",
                    "operator_divide" => "/",
                    _ => "%",
                };
                let left = self.input(&block, "NUM1");
                let right = self.input(&block, "NUM2");
                format!("({left} {operator} {right})")
            }
            "operator_equals" | "operator_lt" | "operator_gt" => {
                let operator = match block.opcode.as_str() {
                    "operator_equals" => "==",
                    "operator_lt" => "<",
                    _ => ">",
                };
                let left = self.input(&block, "OPERAND1");
                let right = self.input(&block, "OPERAND2");
                format!("({left} {operator} {right})")
            }
            "operator_and" | "operator_or" => {
                let operator = if block.opcode == "operator_and" {
                    "&&"
                } else {
                    "||"
                };
                let left = self.input(&block, "OPERAND1");
                let right = self.input(&block, "OPERAND2");
                format!("({left} {operator} {right})")
            }
            "operator_not" => {
                let operand = self.input(&block, "OPERAND");
                format!("!({operand})")
            }
            "operator_join" => {
                let left = self.input(&block, "STRING1");
                let right = self.input(&block, "STRING2");
                format!("join({left}, {right})")
            }
            "operator_letter_of" => {
                let letter = self.zero_based(&block, "LETTER");
                let text = self.input(&block, "STRING");
                format!("letter_at({text}, {letter})")
            }
            "operator_length" => {
                let text = self.input(&block, "STRING");
                format!("length({text})")
            }
            "operator_random" => {
                let from = self.input(&block, "FROM");
                let to = self.input(&block, "TO");
                format!("random({from}, {to})")
            }
            "data_itemoflist" => {
                let list = self.list_name(&block);
                let index = self.zero_based(&block, "INDEX");
                format!("{list}[{index}]")
            }
            "data_lengthoflist" => {
                let list = self.list_name(&block);
                format!("length({list})")
            }
            "data_listcontainsitem" => {
                let list = self.list_name(&block);
                let item = self.input(&block, "ITEM");
                format!("contains({list}, {item})")
            }
            "motion_xposition" => "x()".to_owned(),
            "motion_yposition" => "y()".to_owned(),
            "motion_direction" => "direction()".to_owned(),
            "sensing_mousex" => "mouse_x()".to_owned(),
            "sensing_mousey" => "mouse_y()".to_owned(),
            "sensing_timer" => "timer()".to_owned(),
            "sensing_answer" => "answer()".to_owned(),
            "sensing_loudness" => "loudness()".to_owned(),
            "sensing_dayssince2000" => "days_since_2000()".to_owned(),
            "sensing_keypressed" => {
                let key = self.input(&block, "KEY_OPTION");
                format!("key_pressed({key})")
            }
            "sensing_touchingobject" => {
                let object = self.input(&block, "TOUCHINGOBJECTMENU");
                format!("touching({object})")
            }
            "looks_costumenumbername" => {
                if self.field(&block, "NUMBER_NAME").as_deref() == Some("name") {
                    "costume_name()".to_owned()
                } else {
                    "costume_number()".to_owned()
                }
            }
            "looks_costume" => format!(
                "\"{}\"",
                escape(&self.field(&block, "COSTUME").unwrap_or_default())
            ),
            "sensing_keyoptions" => format!(
                "\"{}\"",
                escape(&self.field(&block, "KEY_OPTION").unwrap_or_default())
            ),
            "sensing_touchingobjectmenu" => format!(
                "\"{}\"",
                escape(&self.field(&block, "TOUCHINGOBJECTMENU").unwrap_or_default())
            ),
            "control_create_clone_of_menu" => format!(
                "\"{}\"",
                escape(&self.field(&block, "CLONE_OPTION").unwrap_or_default())
            ),
            other => {
                self.warn(format!("unsupported expression `{other}`"));
                "0.0".to_owned()
            }
        }
    }

    fn while_condition(&mut self, block: &Block) -> String {
        // `while c` is lowered as `repeat until (not c)`; undo that here.
        let condition = block.inputs.get("CONDITION").cloned();
        if let Some(value) = condition {
            if let Some(id) = value
                .as_array()
                .and_then(|parts| parts.get(1))
                .and_then(Value::as_str)
            {
                if let Some(inner) = self.target.blocks.get(id).cloned() {
                    if inner.opcode == "operator_not" {
                        return self.input(&inner, "OPERAND");
                    }
                }
            }
        }
        self.input(block, "CONDITION")
    }

    fn call_expression(&mut self, block: &Block) -> String {
        let (name, args) = self.call_parts(block);
        format!("{name}({})", args.join(", "))
    }

    fn call_parts(&mut self, block: &Block) -> (String, Vec<String>) {
        let mutation = block.mutation.clone().unwrap_or(Value::Null);
        let proccode = mutation
            .get("proccode")
            .and_then(Value::as_str)
            .unwrap_or("call");
        let name = ident(proccode.split_whitespace().next().unwrap_or("call"));
        let ids: Vec<String> = mutation
            .get("argumentids")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let args = ids.iter().map(|id| self.input(block, id)).collect();
        (name, args)
    }

    // ---- helpers --------------------------------------------------------------

    fn field(&self, block: &Block, name: &str) -> Option<String> {
        field_text(block, name)
    }

    fn list_name(&mut self, block: &Block) -> String {
        let name = self.field(block, "LIST").unwrap_or_default();
        self.name(&name)
    }

    fn zero_based(&mut self, block: &Block, input: &str) -> String {
        let index = self.input(block, input);
        format!("({index}) - 1")
    }

    fn name(&mut self, scratch: &str) -> String {
        if let Some(name) = self.names.get(scratch) {
            return name.clone();
        }
        let mut candidate = ident(scratch);
        let mut suffix = 2;
        while self.names.values().any(|used| used == &candidate) {
            candidate = format!("{}_{suffix}", ident(scratch));
            suffix += 1;
        }
        self.names.insert(scratch.to_owned(), candidate.clone());
        candidate
    }

    fn literal(&mut self, value: &Value) -> String {
        match value {
            Value::String(text) if numeric(value) => text.clone(),
            Value::String(text) => format!("\"{}\"", escape(text)),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            Value::Array(parts) if parts.first().and_then(Value::as_u64) == Some(11) => {
                let name = parts.get(1).and_then(Value::as_str).unwrap_or("");
                self.name(name)
            }
            _ => "0.0".to_owned(),
        }
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn blank(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn warn(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }
}

fn build_names(target: &Target) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    let mut used: BTreeSet<String> = BTreeSet::new();

    let candidates = target
        .variables
        .values()
        .map(|(name, _)| name.clone())
        .chain(target.lists.values().map(|(name, _)| name.clone()))
        .chain(target.broadcasts.values().cloned());

    for scratch in candidates {
        if names.contains_key(&scratch) {
            continue;
        }
        let base = ident(&scratch);
        let mut candidate = base.clone();
        let mut suffix = 2;
        while used.contains(&candidate) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        used.insert(candidate.clone());
        names.insert(scratch, candidate);
    }

    names
}

fn field_text(block: &Block, name: &str) -> Option<String> {
    match block.fields.get(name)? {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => parts.first().and_then(Value::as_str).map(str::to_owned),
        other => other.as_str().map(str::to_owned),
    }
}

fn numeric(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(text) => text.parse::<f64>().is_ok(),
        _ => false,
    }
}

/// Whether an input is the text primitive `[1, [10, "..."]]`.
fn is_text_input(value: &Value) -> bool {
    value
        .as_array()
        .filter(|parts| parts.first().and_then(Value::as_u64) == Some(1))
        .and_then(|parts| parts.get(1))
        .and_then(Value::as_array)
        .and_then(|primitive| primitive.first())
        .and_then(Value::as_u64)
        == Some(10)
}

fn variable_is_text(target: &Target, name: &str) -> bool {
    target.blocks.values().any(|block| {
        field_text(block, "VARIABLE").as_deref() == Some(name)
            && block
                .inputs
                .get("VALUE")
                .is_some_and(|value| value_is_text(target, value, 3))
    })
}

fn value_is_text(target: &Target, value: &Value, depth: usize) -> bool {
    if is_text_input(value) {
        return true;
    }
    value
        .as_array()
        .filter(|parts| matches!(parts.first().and_then(Value::as_u64), Some(2 | 3)))
        .and_then(|parts| parts.get(1))
        .and_then(Value::as_str)
        .is_some_and(|id| block_is_text(target, id, depth))
}

fn block_is_text(target: &Target, id: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let Some(block) = target.blocks.get(id) else {
        return false;
    };
    match block.opcode.as_str() {
        "text" | "operator_join" | "operator_letter_of" | "sensing_answer"
        | "looks_costumename" => true,
        "data_variable" => {
            let name = field_text(block, "VARIABLE").unwrap_or_default();
            target.blocks.values().any(|candidate| {
                field_text(candidate, "VARIABLE").as_deref() == Some(name.as_str())
                    && candidate
                        .inputs
                        .get("VALUE")
                        .is_some_and(|value| value_is_text(target, value, depth - 1))
            })
        }
        _ => false,
    }
}

fn list_is_text(target: &Target, name: &str) -> bool {
    target.blocks.values().any(|block| {
        field_text(block, "LIST").as_deref() == Some(name)
            && block.inputs.get("ITEM").is_some_and(is_text_input)
    })
}

fn hidden(name: &str) -> bool {
    name.ends_with("$ret") || name.starts_with("call$")
}

/// A Scratch name as a Heddle identifier.
fn ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_alphanumeric() || character == '_' {
            if index == 0 && character.is_ascii_digit() {
                out.push('_');
            }
            out.push(character);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    if is_keyword(&out) {
        out.push('_');
    }
    out
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "module"
            | "use"
            | "sprite"
            | "stage"
            | "struct"
            | "enum"
            | "fn"
            | "warp"
            | "let"
            | "var"
            | "global"
            | "when"
            | "if"
            | "else"
            | "while"
            | "forever"
            | "repeat"
            | "for"
            | "in"
            | "return"
            | "true"
            | "false"
            | "mut"
            | "pub"
            | "as"
            | "costume"
    )
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{decompile_project, ident};
    use crate::input;
    use crate::model::{Block, Project, Target};
    use serde_json::Value;

    fn script() -> Project {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("n".to_owned(), Value::from(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut set = Block::new("data_setvariableto");
        set.fields.insert("VARIABLE".to_owned(), json!(["n", "v1"]));
        set.inputs.insert("VALUE".to_owned(), input::number(2.0));
        set.parent = Some("h".to_owned());

        let mut say = Block::new("looks_say");
        say.inputs
            .insert("MESSAGE".to_owned(), json!([1, [10, "hello"]]));
        say.parent = Some("s".to_owned());

        hat.next = Some("s".to_owned());
        set.next = Some("y".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), set);
        sprite.blocks.insert("y".to_owned(), say);

        Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        }
    }

    #[test]
    fn decompiles_a_handler_and_statements() {
        let decompiled = decompile_project(&script());
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            decompiled.source.contains("sprite Cat {"),
            "{}",
            decompiled.source
        );
        assert!(
            decompiled.source.contains("var n: f64 = 0"),
            "{}",
            decompiled.source
        );
        assert!(
            decompiled.source.contains("when flag {"),
            "{}",
            decompiled.source
        );
        assert!(decompiled.source.contains("n = 2"), "{}", decompiled.source);
        assert!(
            decompiled.source.contains("say(\"hello\")"),
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn output_parses_as_heddle() {
        let decompiled = decompile_project(&script());
        let parsed = heddle_syntax::parse(&decompiled.source);
        assert!(parsed.ok(), "{:?}\n{}", parsed.errors(), decompiled.source);
    }

    #[test]
    fn identifiers_are_sanitised() {
        assert_eq!(ident("step.x"), "step_x");
        assert_eq!(ident("2fast"), "_2fast");
        assert_eq!(ident("if"), "if_");
        assert_eq!(ident("name with spaces"), "name_with_spaces");
    }
}
