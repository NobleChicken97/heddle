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
//! `let call_N = f(...)` (or is inlined into the expression that reads the temporary
//! once), so a returning call inside an expression survives a round trip.
//!
//! Struct-of-arrays collections are reconstructed too. A `list<Struct>` lowers to one
//! Scratch list per field (`bullets.x`, `bullets.y`); a group of empty, index-aligned
//! columns whose appends and clears line up becomes a `struct` plus a `list<Struct>`
//! declaration again, with `add_to(bullets, .{ ... })` and `bullets[i].x` in place of the
//! flattened columns. Nested struct fields (`base.field.subfield`) reconstruct nested
//! struct declarations by the same rules. Anything that does not line up stays a set of
//! scalar lists.
//!
//! Scalar struct variables lower to one Scratch variable per leaf (`query.x`, `query.y`).
//! A complete leaf set reconstructs its `struct` definition and variable declaration
//! (a `global` on the stage, `var` on a sprite); reads and writes become field access.
//! Incomplete, colliding, parameter-copy or otherwise ambiguous sets stay flat.
//!
//! Procedures with struct parameters or returns rebuild their typed signatures from the
//! prototype's flattened argument names and `{fn}$ret.<path>` slots; return-slot writes
//! fuse into one struct literal and a struct-returning call plus its `call$N` copies
//! becomes one assignment or a dotted field access on the call expression.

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

/// One column of a reconstructed struct-of-arrays collection.
#[derive(Debug, Clone)]
struct PackedColumn {
    /// Scratch list name, for example `bullets.x` or `bodies.pos.x`.
    scratch: String,
    /// Heddle field path, one identifier per struct level, for example `["pos", "x"]`.
    path: Vec<String>,
    /// Leaf type, `f64`, `str` or `bool`.
    ty: &'static str,
}

impl PackedColumn {
    /// The dotted field path used in Heddle expressions.
    fn field_path(&self) -> String {
        self.path.join(".")
    }
}

/// The literal shape and column temporaries needed to render a packed value-`if` branch.
struct PackedIfCtx<'a> {
    /// Fields of the struct literal.
    fields: &'a [StructField],
    /// Columns of the collection, in declaration order.
    columns: &'a [PackedColumn],
    /// Temporaries that carry the literal's values, in column order.
    raws: &'a [String],
}

/// A field of a reconstructed struct, scalar or a nested struct.
#[derive(Debug, Clone)]
struct StructField {
    /// Field identifier.
    name: String,
    /// Scalar type or nested struct definition.
    ty: StructTy,
}

/// The type of one reconstructed struct field.
#[derive(Debug, Clone)]
enum StructTy {
    Scalar(&'static str),
    Struct {
        /// Name of the nested struct definition.
        ident: String,
        /// Nested fields, in declaration order.
        fields: Vec<StructField>,
    },
}

/// A group of Scratch lists that codegen emitted for one `list<Struct>`.
#[derive(Debug, Clone)]
struct PackedGroup {
    /// Scratch base name, for example `bullets`.
    base: String,
    /// Reconstructed struct name, for example `BulletsRow`.
    struct_ident: String,
    /// Columns in the order the struct declares them.
    columns: Vec<PackedColumn>,
    /// Reconstructed row struct fields, including nested structs.
    fields: Vec<StructField>,
}

/// A scalarised struct variable reconstructed from one Scratch variable per leaf.
#[derive(Debug, Clone)]
struct StructVar {
    /// Scratch base name, for example `query` or `hero`.
    base: String,
    /// Reconstructed struct type name, for example `Query`.
    struct_ident: String,
    /// Reconstructed fields, in deterministic path order.
    fields: Vec<StructField>,
    /// Leaves in the same order as the fields.
    leaves: Vec<StructVarLeaf>,
}

/// One leaf of a reconstructed struct variable.
#[derive(Debug, Clone)]
struct StructVarLeaf {
    /// Scratch variable name, for example `hero.pos.x`.
    scratch: String,
    /// Sanitised field path, for example `["pos", "x"]`.
    path: Vec<String>,
    /// Leaf type, `f64`, `str` or `bool`.
    ty: &'static str,
}

/// A procedure whose parameters or return value are structs.
#[derive(Debug, Clone)]
struct StructFn {
    /// Scratch procedure name, the first token of its proccode.
    name: String,
    /// Full Scratch proccode.
    proccode: String,
    /// Source parameters in declaration order.
    params: Vec<FnParam>,
    /// Return shape, absent for a unit procedure.
    ret: Option<FnReturn>,
    /// Flattened argument names in declaration order.
    argumentnames: Vec<String>,
}

/// One source parameter of a reconstructed procedure.
#[derive(Debug, Clone)]
struct FnParam {
    /// Parameter identifier.
    name: String,
    /// Scalar type or struct shape.
    ty: FnParamTy,
}

/// A procedure parameter's type.
#[derive(Debug, Clone)]
enum FnParamTy {
    Scalar(&'static str),
    Struct {
        ident: String,
        fields: Vec<StructField>,
        /// Leaf Scratch argument names in flatten order.
        leaves: Vec<FnLeaf>,
    },
}

/// A procedure's return type.
#[derive(Debug, Clone)]
enum FnReturn {
    Scalar(&'static str),
    Struct {
        ident: String,
        fields: Vec<StructField>,
        /// Return-slot Scratch variable names.
        leaves: Vec<FnLeaf>,
    },
}

/// One flattened leaf of a struct procedure parameter or return.
#[derive(Debug, Clone)]
struct FnLeaf {
    /// Scratch variable or argument name for this leaf.
    scratch: String,
    /// Sanitised field path from the struct root.
    path: Vec<String>,
    /// Leaf type, `f64`, `str` or `bool`.
    ty: &'static str,
}

/// A lowered value-position `if` that matches codegen's exact shape: every branch stores
/// its result into the same compiler temporaries (one for a scalar, one per leaf for a
/// struct) and the following statement consumes them once.
#[derive(Debug, Clone)]
struct ValueIf {
    /// First block of the construct (the outer `control_if_else`).
    start: Id,
    /// Statement that follows the construct.
    after: Option<Id>,
    /// Scratch temporaries the branches write, in branch store order.
    temps: Vec<String>,
    /// Branch tree, ready to render as an inline `if ... else ...` expression.
    branch: ValueIfBranch,
}

/// One branch of a matched value-position `if`.
#[derive(Debug, Clone)]
enum ValueIfBranch {
    /// Expressions stored into the shared temporaries, in store order.
    Store(Vec<(String, Value)>),
    /// Ordinary statements followed by the shared temporary stores that tail the branch.
    Block {
        /// First block of the branch's leading statements.
        start: Id,
        /// First block of the trailing stores into the shared temporaries.
        tail: Id,
        /// Tail expressions stored into the shared temporaries, in store order.
        stores: Vec<(String, Value)>,
    },
    /// Conditional with an `else`; a nested `If` here is an `else if` arm.
    If {
        /// Condition input value.
        condition: Value,
        /// Taken branch.
        then_branch: Box<ValueIfBranch>,
        /// Else branch.
        else_branch: Box<ValueIfBranch>,
    },
}

/// The copy-then-field-store sequence `assign_struct_expr` emits for a struct-valued
/// expression assigned to a reconstructed struct variable.
#[derive(Debug, Clone)]
struct StructAssign {
    /// Index of the destination struct variable in the emitter's reconstructed set.
    var_index: usize,
    /// Destination leaf path, type, and the branch temporary that supplies it.
    entries: Vec<(Vec<String>, &'static str, String)>,
    /// Copy temporaries created between the expression and the destination leaves.
    hidden: Vec<String>,
    /// Statement following the last destination leaf store.
    after: Option<Id>,
}

/// A lowered `contains` row scan that matches codegen's exact shape.
#[derive(Debug, Clone)]
struct RowScan {
    /// First block of the scan sequence.
    start: Id,
    /// Statement that follows the repeat loop.
    after: Option<Id>,
    /// Temporary variable that holds the scan result.
    found: String,
    /// Temporary variable that holds the one-based row index.
    index: String,
    /// Packed group the scan walks.
    group: usize,
    /// Expected value for each column, in declaration order.
    values: Vec<Value>,
}

/// Decompiles `.sb3` bytes.
///
/// # Errors
///
/// Returns the underlying I/O or format error if the archive cannot be read.
pub fn decompile_bytes(bytes: &[u8]) -> io::Result<Decompiled> {
    let project = Sb3::project_from_bytes(bytes)?;
    Ok(decompile_project(&project))
}

/// Decompiles an already-parsed project.
#[must_use]
pub fn decompile_project(project: &Project) -> Decompiled {
    let mut warnings = Vec::new();

    // Reconstruct struct-of-arrays collections and scalarised struct variables before
    // emitting any target: a `struct` definition is module-level and shared by every
    // sprite that uses it.
    let mut per_target: Vec<Vec<PackedGroup>> = Vec::with_capacity(project.targets.len());
    let mut used = struct_name_taken(project);
    for target in &project.targets {
        let mut groups = detect_packed(target);
        assign_struct_names(&mut groups, &mut used);
        per_target.push(groups);
    }
    let mut per_target_vars: Vec<Vec<StructVar>> = Vec::with_capacity(project.targets.len());
    for target in &project.targets {
        let mut vars = detect_struct_vars(target);
        assign_struct_var_names(&mut vars, &mut used);
        per_target_vars.push(vars);
    }
    let mut types_by_shape: BTreeMap<String, (String, Vec<StructField>)> = BTreeMap::new();
    let mut type_fields: BTreeMap<String, Vec<StructField>> = BTreeMap::new();
    for group in per_target.iter().flatten() {
        insert_shape_type(
            &group.struct_ident,
            &group.fields,
            &mut types_by_shape,
            &mut type_fields,
        );
    }
    for vars in &per_target_vars {
        for var in vars {
            insert_shape_type(
                &var.struct_ident,
                &var.fields,
                &mut types_by_shape,
                &mut type_fields,
            );
        }
    }
    let mut per_target_fns: Vec<Vec<StructFn>> = Vec::with_capacity(project.targets.len());
    for (target, vars) in project.targets.iter().zip(&per_target_vars) {
        let mut fns = detect_struct_fns(target);
        let preferred = preferred_fn_return_types(target, &fns, vars);
        assign_struct_fn_names(
            &mut fns,
            &mut used,
            &mut types_by_shape,
            &mut type_fields,
            &preferred,
        );
        per_target_fns.push(fns);
    }
    let per_target_copies: Vec<BTreeMap<String, String>> = project
        .targets
        .iter()
        .zip(&per_target_fns)
        .map(|(target, fns)| fn_param_copy_names(target, fns))
        .collect();

    // The stage target's variables are project globals. Their struct leaves are visible
    // from every sprite, so sprite name maps inherit the stage's leaf expressions.
    let stage_index = project.targets.iter().position(|target| target.is_stage);
    let mut global_leaves: BTreeMap<String, String> = BTreeMap::new();
    let mut stage_names: Option<BTreeMap<String, String>> = None;
    if let Some(index) = stage_index {
        let mut names = build_names(&project.targets[index], &per_target_vars[index]);
        apply_fn_names(&mut names, &per_target_fns[index]);
        for (scratch, expression) in &per_target_copies[index] {
            names.insert(scratch.clone(), expression.clone());
        }
        for var in &per_target_vars[index] {
            for leaf in &var.leaves {
                if let Some(expression) = names.get(&leaf.scratch) {
                    global_leaves.insert(leaf.scratch.clone(), expression.clone());
                }
            }
        }
        stage_names = Some(names);
    }
    let mut name_maps: Vec<BTreeMap<String, String>> = Vec::with_capacity(project.targets.len());
    for (index, (target, vars)) in project.targets.iter().zip(&per_target_vars).enumerate() {
        if Some(index) == stage_index {
            name_maps.push(stage_names.clone().unwrap_or_default());
            continue;
        }
        let mut names = build_names(target, vars);
        for (scratch, expression) in &global_leaves {
            names
                .entry(scratch.clone())
                .or_insert_with(|| expression.clone());
        }
        apply_fn_names(&mut names, &per_target_fns[index]);
        for (scratch, expression) in &per_target_copies[index] {
            names.insert(scratch.clone(), expression.clone());
        }
        name_maps.push(names);
    }

    let mut target_source = String::new();
    let mut hidden_structs: BTreeSet<String> = BTreeSet::new();
    for (index, (((target, groups), struct_vars), struct_fns)) in project
        .targets
        .iter()
        .zip(&per_target)
        .zip(&per_target_vars)
        .zip(&per_target_fns)
        .enumerate()
    {
        let row_scans = detect_row_scans(target, groups);
        let scan_starts = row_scans
            .iter()
            .enumerate()
            .map(|(index, scan)| (scan.start.clone(), index))
            .collect();
        let value_ifs = detect_value_ifs(target);
        let hidden_temps: BTreeSet<String> = row_scans
            .iter()
            .flat_map(|scan| [scan.found.clone(), scan.index.clone()])
            .collect();
        let struct_leaves = struct_vars
            .iter()
            .flat_map(|var| var.leaves.iter().map(|leaf| leaf.scratch.clone()))
            .collect();
        let hidden_vars = per_target_copies[index].keys().cloned().collect();
        let mut emitter = Emitter {
            target,
            out: String::new(),
            indent: 0,
            warnings: Vec::new(),
            names: name_maps[index].clone(),
            bool_vars: collect_bool_vars(target),
            groups: groups.clone(),
            struct_vars: struct_vars.clone(),
            struct_leaves,
            struct_fns: struct_fns.clone(),
            hidden_vars,
            hidden_structs: BTreeSet::new(),
            row_scans,
            scan_starts,
            active_scans: BTreeMap::new(),
            value_ifs,
            inline_values: BTreeMap::new(),
            struct_value_ifs: Vec::new(),
            hidden_temps,
            hidden_lists: BTreeSet::new(),
            localized_struct_vars: BTreeSet::new(),
            ret_var: None,
            ret_struct: None,
            depth: 0,
            expr_depth: 0,
        };
        emitter.target();
        if target.is_stage {
            let globals = emitter.global_declarations();
            target_source.push_str(&globals);
        }
        hidden_structs.extend(emitter.hidden_structs);
        target_source.push_str(&emitter.out);
        target_source.push('\n');
        warnings.append(&mut emitter.warnings);
    }

    let mut source = String::new();
    {
        let mut ordered: Vec<(&str, &[StructField])> = Vec::new();
        for group in per_target.iter().flatten() {
            collect_struct_defs(&group.struct_ident, &group.fields, &mut ordered);
        }
        for vars in &per_target_vars {
            for var in vars {
                if hidden_structs.contains(&var.struct_ident) {
                    continue;
                }
                collect_struct_defs(&var.struct_ident, &var.fields, &mut ordered);
            }
        }
        for fns in &per_target_fns {
            for function in fns {
                for param in &function.params {
                    if let FnParamTy::Struct { ident, fields, .. } = &param.ty {
                        collect_struct_defs(ident, fields, &mut ordered);
                    }
                }
                if let Some(FnReturn::Struct { ident, fields, .. }) = &function.ret {
                    collect_struct_defs(ident, fields, &mut ordered);
                }
            }
        }
        ordered.sort_by(|left, right| left.0.cmp(right.0));
        let mut seen_defs: BTreeSet<&str> = BTreeSet::new();
        ordered.retain(|(ident, _)| seen_defs.insert(ident));
        for (ident, fields) in ordered {
            source.push_str(&format!("struct {ident} {{\n"));
            for field in fields {
                let ty = match &field.ty {
                    StructTy::Scalar(ty) => (*ty).to_owned(),
                    StructTy::Struct { ident, .. } => ident.clone(),
                };
                source.push_str(&format!("    {}: {ty}\n", field.name));
            }
            source.push_str("}\n\n");
        }
    }
    source.push_str(&target_source);

    Decompiled {
        source: format!("{}\n", source.trim_end()),
        warnings,
    }
}

/// Codegen's `for i in a..b` lowered shape, reconstructed back into a range loop.
struct RangeLoop {
    name: String,
    start: String,
    end: String,
    first: Id,
    last: Id,
}

/// Codegen's `for x in xs` lowered shape, reconstructed back into a list loop.
struct ListLoop {
    name: String,
    list: String,
    skip: Id,
    last: Id,
}

struct Emitter<'a> {
    target: &'a Target,
    out: String,
    indent: usize,
    warnings: Vec<String>,
    names: BTreeMap<String, String>,
    /// Scratch variables inferred to be boolean, by their Scratch names.
    bool_vars: BTreeSet<String>,
    /// Reconstructed struct-of-arrays collections in this target.
    groups: Vec<PackedGroup>,
    /// Reconstructed scalarised struct variables in this target.
    struct_vars: Vec<StructVar>,
    /// Scratch variable names that are leaves of a reconstructed struct variable.
    struct_leaves: BTreeSet<String>,
    /// Reconstructed procedures with struct parameters or returns.
    struct_fns: Vec<StructFn>,
    /// Scratch copies of struct parameters, hidden from variable declarations.
    hidden_vars: BTreeSet<String>,
    /// Struct type identifiers whose variable declaration was hidden (loop variables).
    hidden_structs: BTreeSet<String>,
    /// Lowered `contains` row scans that matched codegen's shape.
    row_scans: Vec<RowScan>,
    /// Start block of each reconstructed row scan.
    scan_starts: BTreeMap<Id, usize>,
    /// Row scans already executed in traversal order, by result variable.
    active_scans: BTreeMap<String, usize>,
    /// Value-position `if` constructs reconstructed from codegen's temporary shape.
    value_ifs: Vec<ValueIf>,
    /// Compiler temporaries whose reads render an inline `if` expression instead.
    inline_values: BTreeMap<String, String>,
    /// Struct-valued `if` constructs already consumed by a following struct literal.
    struct_value_ifs: Vec<ValueIf>,
    /// Compiler temporaries consumed by reconstructed row scans.
    hidden_temps: BTreeSet<String>,
    /// Lists reconstructed as a local `let` literal instead of a sprite declaration.
    hidden_lists: BTreeSet<String>,
    /// Struct variables reconstructed as a local `let` literal in one script.
    localized_struct_vars: BTreeSet<String>,
    ret_var: Option<String>,
    ret_struct: Option<FnReturn>,
    depth: usize,
    /// Reporter nesting depth, counted separately from statement nesting so a
    /// mutually-referencing pair of reporters cannot recurse without bound.
    expr_depth: usize,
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

        // Render the scripts first, so declarations can hide compiler temporaries that a
        // fused statement consumed; then splice the sprite declarations back in front.
        let prefix = std::mem::take(&mut self.out);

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

        let scripts = std::mem::take(&mut self.out);
        let mut combined = prefix;
        // The stage target's variables are module globals, emitted before the target
        // block; a sprite declares its own variables in place.
        if !self.target.is_stage {
            let declarations = self.declaration_lines("var");
            if !declarations.is_empty() {
                for declaration in declarations {
                    for _ in 0..self.indent {
                        combined.push_str("    ");
                    }
                    combined.push_str(&declaration);
                    combined.push('\n');
                }
                if !combined.ends_with("\n\n") {
                    combined.push('\n');
                }
            }
        }
        combined.push_str(&scripts);
        self.out = combined;

        self.indent = 0;
        self.line("}");
    }

    // ---- declarations ---------------------------------------------------------

    /// Module-level `global` declarations for the stage target's variables and lists.
    fn global_declarations(&mut self) -> String {
        let lines = self.declaration_lines("global");
        if lines.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
        out
    }

    fn declaration_lines(&mut self, keyword: &str) -> Vec<String> {
        let target = self.target;
        let mut declarations = Vec::new();
        for (name, value) in target.variables.values() {
            if hidden(name)
                || self.hidden_temps.contains(name)
                || self.struct_leaves.contains(name)
                || self.hidden_vars.contains(name)
            {
                continue;
            }
            let (ty, initial) = self.variable_parts(name, value);
            declarations.push(match initial {
                Some(initial) => format!("{keyword} {}: {ty} = {initial}", self.name(name)),
                None => format!("{keyword} {}: {ty}", self.name(name)),
            });
        }
        for index in 0..self.struct_vars.len() {
            if self.struct_vars[index]
                .leaves
                .iter()
                .all(|leaf| self.hidden_vars.contains(&leaf.scratch))
            {
                self.hidden_structs
                    .insert(self.struct_vars[index].struct_ident.clone());
                continue;
            }
            if self
                .localized_struct_vars
                .contains(&self.struct_vars[index].base)
            {
                continue;
            }
            declarations.push(self.struct_var_declaration(keyword, index));
        }
        for (name, items) in target.lists.values() {
            // A struct-of-arrays column is reconstructed as one field of its collection.
            if self.packed_lookup(name).is_some() || self.hidden_lists.contains(name) {
                continue;
            }
            let text = list_is_text(target, name) || items.iter().any(|value| !numeric(value));
            let elem = if text { "str" } else { "f64" };
            let body = items
                .iter()
                .map(|value| self.literal(value))
                .collect::<Vec<_>>()
                .join(", ");
            declarations.push(format!(
                "{keyword} {}: list<{elem}> = [{body}]",
                self.name(name)
            ));
        }
        for group in 0..self.groups.len() {
            let base = self.groups[group].base.clone();
            let base = self.name(&base);
            let struct_ident = self.groups[group].struct_ident.clone();
            declarations.push(format!("{keyword} {base}: list<{struct_ident}> = []"));
        }
        declarations
    }

    /// The declared type and rendered initial value of one scalar Scratch variable.
    ///
    /// A stored integer zero is a default (or hoisted-local) variable, so no initialiser
    /// is emitted: rebuilding keeps the default integer zero instead of folding `0.0` or
    /// `""`, which would change the stored project shape.
    fn variable_parts(&mut self, name: &str, value: &Value) -> (&'static str, Option<String>) {
        // Hoisted locals start at 0 whatever their type, so the initial value alone
        // is not enough: scan assignments for a text value. Boolean evidence wins
        // over text because a bool literal is stored as the text `true`/`false`.
        let boolean = self.bool_vars.contains(name);
        let text = !boolean && (variable_is_text(self.target, name) || !numeric(value));
        let ty = if boolean {
            "bool"
        } else if text {
            "str"
        } else {
            "f64"
        };
        if value.as_i64() == Some(0) {
            return (ty, None);
        }
        // A bool variable's stored literal is the text `true`/`false`; `0` is false.
        let initial = if boolean {
            match value {
                Value::Bool(flag) => flag.to_string(),
                Value::String(text) if text == "true" || text == "false" => text.clone(),
                _ => "false".to_owned(),
            }
        } else if text && numeric(value) {
            "\"\"".to_owned()
        } else {
            self.literal(value)
        };
        (ty, Some(initial))
    }

    fn struct_var_declaration(&mut self, keyword: &str, index: usize) -> String {
        let var = self.struct_vars[index].clone();
        let base = self.name(&var.base);
        let mut initial = BTreeMap::new();
        let mut all_default = true;
        for leaf in &var.leaves {
            let value = self
                .target
                .variables
                .values()
                .find(|(name, _)| name == &leaf.scratch)
                .map(|(_, value)| value.clone())
                .unwrap_or(Value::Null);
            if value.as_i64() != Some(0) {
                all_default = false;
            }
            let rendered = if leaf.ty == "bool" {
                match &value {
                    Value::Bool(flag) => flag.to_string(),
                    Value::String(text) if text == "true" || text == "false" => text.clone(),
                    _ => "false".to_owned(),
                }
            } else if leaf.ty == "str" && numeric(&value) {
                "\"\"".to_owned()
            } else {
                self.literal(&value)
            };
            initial.insert(leaf.path.clone(), rendered);
        }
        if all_default && !var.leaves.is_empty() {
            return format!("{keyword} {base}: {}", var.struct_ident);
        }
        let mut prefix = Vec::new();
        let literal = render_struct_var_literal(&var.fields, &initial, &mut prefix);
        format!("{keyword} {base}: {} = {literal}", var.struct_ident)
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
        let struct_fn = self
            .struct_fns
            .iter()
            .find(|function| function.proccode == proccode)
            .cloned();
        let (params, ret_signature, has_scalar_ret) = if let Some(function) = &struct_fn {
            let params: Vec<String> = function
                .params
                .iter()
                .map(|param| match &param.ty {
                    FnParamTy::Scalar(ty) => format!("{}: {ty}", ident(&param.name)),
                    FnParamTy::Struct {
                        ident: struct_ident,
                        ..
                    } => format!("{}: {struct_ident}", ident(&param.name)),
                })
                .collect();
            let ret_signature = match &function.ret {
                Some(FnReturn::Scalar(ty)) => format!(" -> {ty}"),
                Some(FnReturn::Struct { ident, .. }) => format!(" -> {ident}"),
                None => String::new(),
            };
            (
                params,
                ret_signature,
                matches!(function.ret, Some(FnReturn::Scalar(_))),
            )
        } else {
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
            (
                params,
                if has_ret {
                    " -> f64".to_owned()
                } else {
                    String::new()
                },
                has_ret,
            )
        };

        let signature = format!(
            "{}fn {name}({}){ret_signature} {{",
            if warp { "warp " } else { "" },
            params.join(", "),
        );
        self.line(&signature);
        self.indent += 1;
        let ret_name = format!("{scratch_name}$ret");
        self.ret_var = has_scalar_ret.then_some(ret_name);
        self.ret_struct = struct_fn
            .as_ref()
            .and_then(|function| function.ret.clone())
            .filter(|ret| matches!(ret, FnReturn::Struct { .. }));
        let mut start = block.next.clone();
        if let Some(function) = &struct_fn {
            let param_names: BTreeSet<&str> =
                function.argumentnames.iter().map(String::as_str).collect();
            let mut visited: BTreeSet<Id> = BTreeSet::new();
            while let Some(next_id) = &start {
                if !visited.insert(next_id.clone()) {
                    self.warn("cycle in block chain; stopped");
                    break;
                }
                let Some(copy) = self.target.blocks.get(next_id) else {
                    break;
                };
                if is_param_copy_block(self.target, copy, &param_names) {
                    start = copy.next.clone();
                } else {
                    break;
                }
            }
        }
        self.body(start, true);
        self.ret_var = None;
        self.ret_struct = None;
        self.indent = self.indent.saturating_sub(1);
        self.line("}");
    }

    // ---- statements -----------------------------------------------------------

    fn body(&mut self, start: Option<Id>, tail: bool) {
        self.body_until(start, tail, None);
    }

    fn body_until(&mut self, start: Option<Id>, tail: bool, stop: Option<&str>) {
        if self.depth > 64 {
            self.warn("nesting too deep; stopped");
            return;
        }

        let body_start = self.out.len();
        let mut cursor = start;
        // A crafted archive can point `next` backwards; a statement chain is
        // linear, so revisiting a block means the chain cycles.
        let mut visited: BTreeSet<Id> = BTreeSet::new();
        while let Some(id) = cursor {
            if stop == Some(id.as_str()) {
                break;
            }
            if !visited.insert(id.clone()) {
                self.warn("cycle in block chain; stopped");
                break;
            }
            let Some(block) = self.target.blocks.get(&id).cloned() else {
                break;
            };
            cursor = block.next.clone();

            // `for i in a..b` lowers to `set i to a`, then a `repeat (b - i)` whose body
            // ends in `change i by 1`; `for x in xs` lowers to `set temp to 0`, a
            // `repeat length(xs)` whose body starts by storing `xs[temp]` into x and ends
            // by incrementing temp. Fuse those exact shapes back into loop heads.
            if block.opcode == "data_setvariableto" {
                if let Some(repeat_id) = block.next.clone() {
                    let repeat = self.target.blocks.get(&repeat_id).cloned();
                    if let Some(repeat) = repeat {
                        if let Some(loop_shape) = self.range_loop(&id, &block, &repeat_id) {
                            self.line(&format!(
                                "for {} in {}..{} {{",
                                loop_shape.name, loop_shape.start, loop_shape.end
                            ));
                            self.indent += 1;
                            self.depth += 1;
                            self.body_until(Some(loop_shape.first), false, Some(&loop_shape.last));
                            self.depth -= 1;
                            self.indent = self.indent.saturating_sub(1);
                            self.line("}");
                            cursor = repeat.next.clone();
                            continue;
                        }
                        if let Some(loop_shape) = self.list_loop(&id, &block, &repeat_id) {
                            let body_start = self
                                .target
                                .blocks
                                .get(&loop_shape.skip)
                                .and_then(|block| block.next.clone());
                            self.line(&format!(
                                "for {} in {} {{",
                                loop_shape.name, loop_shape.list
                            ));
                            self.indent += 1;
                            self.depth += 1;
                            self.body_until(body_start, false, Some(&loop_shape.last));
                            self.depth -= 1;
                            self.indent = self.indent.saturating_sub(1);
                            self.line("}");
                            cursor = repeat.next.clone();
                            continue;
                        }
                        if let Some(loop_shape) = self.packed_loop(&id, &block, &repeat_id) {
                            let body_start = self
                                .target
                                .blocks
                                .get(&loop_shape.skip)
                                .and_then(|block| block.next.clone());
                            self.line(&format!(
                                "for {} in {} {{",
                                loop_shape.name, loop_shape.list
                            ));
                            self.indent += 1;
                            self.depth += 1;
                            self.body_until(body_start, false, Some(&loop_shape.last));
                            self.depth -= 1;
                            self.indent = self.indent.saturating_sub(1);
                            self.line("}");
                            cursor = repeat.next.clone();
                            continue;
                        }
                    }
                }
            }

            // A local struct literal lowers to one leaf assignment per field in declaration
            // order; fuse a complete first run back into `let name: T = .{ ... }` so the
            // rebuilt declaration allocates its leaves at the same point codegen did.
            if block.opcode == "data_setvariableto" {
                if let Some((line, after)) = self.fused_local_struct_literal(&id, &block) {
                    self.line(&line);
                    cursor = after;
                    continue;
                }
            }

            // A value-position `if` is a `control_if_else` writing one shared temporary
            // that the next statement consumes; render the expression inline at that read
            // and hide the temporary.
            if let Some(value_if) = self
                .value_ifs
                .iter()
                .find(|value_if| value_if.start == id)
                .cloned()
            {
                if value_if.temps.len() == 1 {
                    let temp = value_if.temps[0].clone();
                    let level = self.indent;
                    let expression = self.render_value_if_branch(&value_if.branch, &temp, level);
                    self.inline_values.insert(temp.clone(), expression);
                    self.hidden_temps.insert(temp);
                    cursor = value_if.after.clone();
                    continue;
                }
                if let Some(assign) = self.struct_assign_consumer(&value_if) {
                    for temp in &value_if.temps {
                        self.hidden_temps.insert(temp.clone());
                    }
                    for temp in &assign.hidden {
                        self.hidden_temps.insert(temp.clone());
                    }
                    let fields = self.struct_vars[assign.var_index].fields.clone();
                    let base = self.struct_vars[assign.var_index].base.clone();
                    let base = self.name(&base);
                    let level = self.indent;
                    let expression = self.render_struct_value_if_branch(
                        &value_if.branch,
                        &fields,
                        &assign.entries,
                        level,
                    );
                    self.line(&format!("{base} = {expression}"));
                    cursor = assign.after;
                    continue;
                }
                if self.struct_value_if_consumer_supported(&value_if) {
                    for temp in &value_if.temps {
                        self.hidden_temps.insert(temp.clone());
                    }
                    cursor = value_if.after.clone();
                    self.struct_value_ifs.push(value_if);
                    continue;
                }
            }

            // A lowered `contains` row scan is one init/loop sequence at statement
            // level; hide it and let the result read render `contains(base, .{ ... })`.
            if let Some(&scan_index) = self.scan_starts.get(&id) {
                let found = self.row_scans[scan_index].found.clone();
                let after = self.row_scans[scan_index].after.clone();
                self.active_scans.insert(found, scan_index);
                cursor = after;
                continue;
            }

            // A struct-of-arrays append is a run of one `add to list` per field, in
            // declaration order; fuse the whole run back into `add_to(base, .{ ... })`.
            if block.opcode == "data_addtolist" {
                if let Some(group) = self.packed_group(&block) {
                    if let Some((line, after)) = self.fused_add(group, &block) {
                        self.line(&line);
                        cursor = after;
                        continue;
                    }
                }
            }
            // Likewise a `clear_list` on a packed collection clears every column.
            if block.opcode == "data_deletealloflist" {
                if let Some(group) = self.packed_group(&block) {
                    if let Some(after) = self.fused_clear(group, &block) {
                        let base = self.groups[group].base.clone();
                        let base = self.name(&base);
                        self.line(&format!("clear_list({base})"));
                        cursor = after;
                        continue;
                    }
                }
                if let Some((line, after)) = self.fused_list_literal(&id, &block) {
                    self.line(&line);
                    cursor = after;
                    continue;
                }
            }
            // And a `delete_at` on a packed collection removes the same row from every
            // column at one shared index.
            if block.opcode == "data_deleteoflist" {
                if let Some(group) = self.packed_group(&block) {
                    if let Some((index, after)) = self.fused_delete(group, &block) {
                        let base = self.groups[group].base.clone();
                        let base = self.name(&base);
                        self.line(&format!("delete_at({base}, {index})"));
                        cursor = after;
                        continue;
                    }
                }
            }

            // A struct return writes every `{fn}$ret.<path>` leaf; fuse the run back into
            // one nested `.{ ... }` literal.
            if let Some(FnReturn::Struct { fields, leaves, .. }) = self.ret_struct.clone() {
                if block.opcode == "data_setvariableto" {
                    if let Some(raw) = self.field(&block, "VARIABLE") {
                        if leaves.iter().any(|leaf| leaf.scratch == raw) {
                            if let Some((literal, after)) =
                                self.fused_struct_return(&fields, &leaves, &id)
                            {
                                if tail && after.is_none() {
                                    self.tail_line(&literal, body_start);
                                } else {
                                    self.line(&format!("return {literal}"));
                                }
                                cursor = after;
                                continue;
                            }
                        }
                    }
                }
            }

            // `{fn}$ret = value` is the compiler's `return`. In tail position the value
            // is the block's tail expression instead, which is how Heddle source writes it,
            // but only when the compiler emitted no `control_stop`: an explicit `return`
            // at the end of a function keeps its stop, so keep the `return` keyword too.
            if let Some(ret) = self.ret_var.clone() {
                if block.opcode == "data_setvariableto"
                    && self.field(&block, "VARIABLE").as_deref() == Some(ret.as_str())
                {
                    let value = self.input(&block, "VALUE");
                    let mut after = cursor.clone();
                    let mut stopped = false;
                    if let Some(next) = cursor
                        .as_ref()
                        .and_then(|next| self.target.blocks.get(next))
                        .cloned()
                    {
                        if next.opcode == "control_stop" {
                            stopped = true;
                            after = next.next.clone();
                        }
                    }
                    if tail && after.is_none() && !stopped {
                        self.tail_line(&value, body_start);
                    } else {
                        self.line(&format!("return {value}"));
                    }
                    cursor = after;
                    continue;
                }
            }

            // `procedures_call` followed by `call$N = {fn}$ret` is an expression call.
            if block.opcode == "procedures_call" {
                let call_proccode = block
                    .mutation
                    .as_ref()
                    .and_then(|mutation| mutation.get("proccode"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if let Some(function) = self
                    .struct_fns
                    .iter()
                    .find(|function| function.proccode == call_proccode)
                    .cloned()
                {
                    if let Some(FnReturn::Struct { leaves, .. }) = function.ret.clone() {
                        if let Some((line, after)) =
                            self.fused_struct_call(&block, cursor.clone(), &function, &leaves)
                        {
                            if let Some(line) = line {
                                self.line(&line);
                            }
                            cursor = after;
                            continue;
                        }
                    }
                }
                let temp = cursor
                    .as_ref()
                    .and_then(|next| self.target.blocks.get(next))
                    .filter(|next| next.opcode == "data_setvariableto")
                    .and_then(|next| self.field(next, "VARIABLE"))
                    .filter(|name| name.starts_with("call$"));
                if let Some(temp) = temp {
                    if let Some(after) = self.try_inline_scalar_call_run(&id) {
                        cursor = Some(after);
                        continue;
                    }
                    if let Some(after) = self.try_inline_scalar_call_across_calls(&id) {
                        cursor = Some(after);
                        continue;
                    }
                    let call_proccode = block
                        .mutation
                        .as_ref()
                        .and_then(|mutation| mutation.get("proccode"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let ret_ty = self
                        .struct_fns
                        .iter()
                        .find(|function| function.proccode == call_proccode)
                        .and_then(|function| match &function.ret {
                            Some(FnReturn::Scalar(ty)) => Some(*ty),
                            _ => None,
                        })
                        .unwrap_or("f64");
                    let call = self.call_expression(&block);
                    let name = self.name(&temp);
                    self.line(&format!("let {name}: {ret_ty} = {call}"));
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
                let Some(raw) = self.field(block, "VARIABLE") else {
                    return;
                };
                let value = if self.bool_vars.contains(&raw) {
                    // A boolean variable's literal is stored as the text `true`/`false`;
                    // spell it back as a bool literal so the declaration typechecks.
                    block
                        .inputs
                        .get("VALUE")
                        .and_then(literal_bool)
                        .map_or_else(|| self.input(block, "VALUE"), |flag| flag.to_string())
                } else {
                    self.input(block, "VALUE")
                };
                let name = self.name(&raw);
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
                let raw = self.field(block, "LIST").unwrap_or_default();
                let index = self.zero_based(block, "INDEX");
                if let Some((group, column)) = self.packed_lookup(&raw) {
                    let base = self.groups[group].base.clone();
                    let base = self.name(&base);
                    let field = self.groups[group].columns[column].field_path();
                    let item = self.packed_column_item(group, column, block, "ITEM");
                    self.line(&format!("{base}[{index}].{field} = {item}"));
                } else {
                    let item = self.input(block, "ITEM");
                    let list = self.name(&raw);
                    self.line(&format!("{list}[{index}] = {item}"));
                }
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
            "control_wait_until" => {
                let condition = self.input(block, "CONDITION");
                self.line(&format!("wait_until({condition})"));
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
            "sound_play" => self.call_statement(block, "play_sound", "SOUND_MENU"),
            "sound_playuntildone" => {
                self.call_statement(block, "play_sound_and_wait", "SOUND_MENU")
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
            Some(1) => {
                if let Some(id) = parts.get(1).and_then(Value::as_str) {
                    self.block_expression(id)
                } else {
                    self.primitive(parts.get(1))
                }
            }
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
                if let Some(expression) = self.inline_values.get(name) {
                    expression.clone()
                } else if let Some(&scan_index) = self.active_scans.get(name) {
                    self.render_contains(scan_index)
                } else {
                    self.name(name)
                }
            }
            _ => "0.0".to_owned(),
        }
    }

    fn block_expression(&mut self, id: &str) -> String {
        // Reporters reference each other by id, so two blocks can name each
        // other as operands; the depth guard turns that cycle into a warning
        // and a placeholder instead of a stack overflow.
        if self.expr_depth > 64 {
            self.warn("expression nesting too deep; stopped");
            return "0.0".to_owned();
        }
        self.expr_depth += 1;
        let rendered = self.block_expression_inner(id);
        self.expr_depth -= 1;
        rendered
    }

    fn block_expression_inner(&mut self, id: &str) -> String {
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
                if let Some(expression) = self.inline_values.get(&name) {
                    expression.clone()
                } else if let Some(&scan_index) = self.active_scans.get(&name) {
                    self.render_contains(scan_index)
                } else {
                    self.name(&name)
                }
            }
            "argument_reporter_string_number" | "argument_reporter_boolean" => {
                let name = self.field(&block, "VALUE").unwrap_or_default();
                ident(&name)
            }
            "operator_round" => {
                let value = self.input(&block, "NUM");
                format!("round({value})")
            }
            "operator_mathop" => {
                let operator = self.field(&block, "OPERATOR").unwrap_or_default();
                let name = match operator.as_str() {
                    "abs" | "floor" | "sqrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan"
                    | "ln" | "log" => operator.as_str(),
                    "ceiling" => "ceil",
                    other => {
                        self.warn(format!("unsupported math operator `{other}`"));
                        return "0.0".to_owned();
                    }
                };
                let value = self.input(&block, "NUM");
                format!("{name}({value})")
            }
            "operator_add" | "operator_subtract" | "operator_multiply" | "operator_divide" => {
                let operator = match block.opcode.as_str() {
                    "operator_add" => "+",
                    "operator_subtract" => "-",
                    "operator_multiply" => "*",
                    _ => "/",
                };
                let left = self.input(&block, "NUM1");
                let right = self.input(&block, "NUM2");
                format!("({left} {operator} {right})")
            }
            "operator_mod" => {
                let left = self.input(&block, "NUM1");
                let right = self.input(&block, "NUM2");
                format!("intrinsic::modulo({left}, {right})")
            }
            "operator_equals" | "operator_lt" | "operator_gt" | "operator_not_equal"
            | "operator_le" | "operator_ge" => {
                let operator = match block.opcode.as_str() {
                    "operator_equals" => "==",
                    "operator_lt" => "<",
                    "operator_gt" => ">",
                    "operator_not_equal" => "!=",
                    "operator_le" => "<=",
                    _ => ">=",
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
                let inner = block
                    .inputs
                    .get("OPERAND")
                    .and_then(value_block_id)
                    .and_then(|id| self.target.blocks.get(&id).cloned());
                if let Some(inner) = inner {
                    if let Some(operator) = match inner.opcode.as_str() {
                        "operator_equals" => Some("!="),
                        "operator_gt" => Some("<="),
                        "operator_lt" => Some(">="),
                        "operator_not_equal" => Some("=="),
                        "operator_le" => Some(">"),
                        "operator_ge" => Some("<"),
                        _ => None,
                    } {
                        let left = self.input(&inner, "OPERAND1");
                        let right = self.input(&inner, "OPERAND2");
                        return format!("({left} {operator} {right})");
                    }
                }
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
                let raw = self.field(&block, "LIST").unwrap_or_default();
                let index = self.zero_based(&block, "INDEX");
                if let Some((group, column)) = self.packed_lookup(&raw) {
                    let base = self.groups[group].base.clone();
                    let base = self.name(&base);
                    let field = self.groups[group].columns[column].field_path();
                    format!("{base}[{index}].{field}")
                } else {
                    let list = self.name(&raw);
                    format!("{list}[{index}]")
                }
            }
            "data_lengthoflist" => {
                let raw = self.field(&block, "LIST").unwrap_or_default();
                if let Some((group, _)) = self.packed_lookup(&raw) {
                    let base = self.groups[group].base.clone();
                    let base = self.name(&base);
                    format!("length({base})")
                } else {
                    let list = self.name(&raw);
                    format!("length({list})")
                }
            }
            "data_listcontainsitem" => {
                let list = self.list_name(&block);
                let item = self.input(&block, "ITEM");
                format!("contains({list}, {item})")
            }
            "motion_xposition" => "x()".to_owned(),
            "motion_yposition" => "y()".to_owned(),
            "motion_direction" => "direction()".to_owned(),
            "looks_size" => "size()".to_owned(),
            "sensing_mousedown" => "mouse()".to_owned(),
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
            "sound_sounds_menu" => format!(
                "\"{}\"",
                escape(&self.field(&block, "SOUND_MENU").unwrap_or_default())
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

    /// Matches codegen's lowered range loop: `set i to a` followed by
    /// `repeat (b - i) { ...; change i by 1 }`, where `i` appears nowhere outside that
    /// construct and neither bound names it. Fusing is only faithful in that case because
    /// the rebuilt `for` introduces a loop-local variable.
    fn range_loop(&mut self, set_id: &str, set: &Block, repeat_id: &str) -> Option<RangeLoop> {
        let raw = self.field(set, "VARIABLE")?;
        let repeat = self.target.blocks.get(repeat_id).cloned()?;
        if repeat.opcode != "control_repeat" {
            return None;
        }
        let subtract_id = value_block_id(repeat.inputs.get("TIMES")?)?;
        let subtract = self.target.blocks.get(&subtract_id).cloned()?;
        if subtract.opcode != "operator_subtract" {
            return None;
        }
        let current_id = value_block_id(subtract.inputs.get("NUM2")?)?;
        let current = self.target.blocks.get(&current_id).cloned()?;
        if current.opcode != "data_variable"
            || self.field(&current, "VARIABLE").as_deref() != Some(raw.as_str())
        {
            return None;
        }
        let first = substack_start_id(&repeat)?;
        let last = last_in_chain(self.target, &first)?;
        let change = self.target.blocks.get(&last).cloned()?;
        if change.opcode != "data_changevariableby"
            || self.field(&change, "VARIABLE").as_deref() != Some(raw.as_str())
            || !is_literal_one(change.inputs.get("VALUE")?)
        {
            return None;
        }

        let mut construct = BTreeSet::new();
        construct.insert(set_id.to_owned());
        collect_reporters(self.target, set.inputs.get("VALUE"), &mut construct);
        construct.insert(repeat_id.to_owned());
        for (name, value) in &repeat.inputs {
            if matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2") {
                if let Some(first_id) = value_block_id(value) {
                    collect_chain(self.target, &first_id, &mut construct, 0);
                }
            } else {
                collect_reporters(self.target, Some(value), &mut construct);
            }
        }

        let mut bounds = BTreeSet::new();
        collect_reporters(self.target, set.inputs.get("VALUE"), &mut bounds);
        collect_reporters(self.target, subtract.inputs.get("NUM1"), &mut bounds);
        if bounds
            .iter()
            .filter_map(|id| self.target.blocks.get(id))
            .any(|block| block_references_variable(block, &raw))
        {
            return None;
        }
        if self
            .target
            .blocks
            .iter()
            .any(|(id, block)| !construct.contains(id) && block_references_variable(block, &raw))
        {
            return None;
        }

        let name = if let Some(name) = self.shadowed_loop_base_name(&raw) {
            name
        } else {
            self.name(&raw)
        };
        let start = self.input(set, "VALUE");
        let end = self.input(&subtract, "NUM1");
        self.hidden_vars.insert(raw);
        Some(RangeLoop {
            name,
            start,
            end,
            first,
            last,
        })
    }

    /// Fuses a scalar list's `clear_list(xs)` plus `add_to(xs, ...)` initialisation run into
    /// one local `let xs: list<T> = [ ... ]` when only this script references the list and
    /// nothing earlier in it reads the list. This restores the source declaration position,
    /// including codegen's local allocation order behind the `$N` variable names.
    fn fused_list_literal(
        &mut self,
        clear_id: &str,
        clear: &Block,
    ) -> Option<(String, Option<Id>)> {
        let raw = self.field(clear, "LIST")?;
        if self.packed_lookup(&raw).is_some() {
            return None;
        }
        let items = self
            .target
            .lists
            .values()
            .find(|(name, _)| name == &raw)
            .map(|(_, items)| items.clone())?;
        if !items.is_empty() {
            return None;
        }
        let root = script_root_of(self.target, clear_id)?;
        for (id, block) in &self.target.blocks {
            if id != &root && block.top_level && script_references_list(self.target, id, &raw) {
                return None;
            }
        }
        match script_list_used_before(self.target, &root, &raw, clear_id, 64) {
            Some(false) => {}
            _ => return None,
        }
        let mut adds = Vec::new();
        let mut cursor = clear.next.clone();
        let mut visited: BTreeSet<Id> = BTreeSet::new();
        while let Some(id) = cursor.clone() {
            if !visited.insert(id.clone()) {
                self.warn("cycle in block chain; stopped");
                break;
            }
            let Some(block) = self.target.blocks.get(&id).cloned() else {
                cursor = None;
                break;
            };
            if block.opcode != "data_addtolist"
                || self.field(&block, "LIST").as_deref() != Some(raw.as_str())
            {
                break;
            }
            let next = block.next.clone();
            adds.push(block);
            cursor = next;
        }
        let elem = if list_is_text(self.target, &raw) {
            "str"
        } else {
            "f64"
        };
        let values: Vec<String> = adds.iter().map(|block| self.input(block, "ITEM")).collect();
        let name = self.name(&raw);
        self.hidden_lists.insert(raw);
        let line = format!("let {name}: list<{elem}> = [{}]", values.join(", "));
        Some((line, cursor))
    }

    /// Fuses a complete first run of assignments to every leaf of a reconstructed struct
    /// variable into one local `let name: T = .{ ... }`. Only used when this script is the
    /// sole reader of the leaves and no earlier block there references them, so rebuilding
    /// redeclares the local at the run's position and recovers the same suffixed leaves.
    fn fused_local_struct_literal(
        &mut self,
        set_id: &str,
        set: &Block,
    ) -> Option<(String, Option<Id>)> {
        let raw = self.field(set, "VARIABLE")?;
        let index = self
            .struct_vars
            .iter()
            .position(|var| var.leaves.iter().any(|leaf| leaf.scratch == raw))?;
        let var = self.struct_vars[index].clone();
        if self.localized_struct_vars.contains(&var.base) {
            return None;
        }
        if var
            .leaves
            .iter()
            .any(|leaf| self.hidden_vars.contains(&leaf.scratch))
        {
            return None;
        }
        let raws: BTreeSet<String> = var.leaves.iter().map(|leaf| leaf.scratch.clone()).collect();
        let root = script_root_of(self.target, set_id)?;
        for (id, block) in &self.target.blocks {
            if id != &root
                && block.top_level
                && script_references_variable_names(self.target, id, &raws)
            {
                return None;
            }
        }
        match script_variable_names_used_before(self.target, &root, &raws, set_id, 64) {
            Some(false) => {}
            _ => return None,
        }
        let mut assigned: BTreeMap<String, Block> = BTreeMap::new();
        let mut cursor = Some(set_id.to_owned());
        while assigned.len() < var.leaves.len() {
            let id = cursor.clone()?;
            let block = self.target.blocks.get(&id)?.clone();
            if block.opcode != "data_setvariableto" {
                return None;
            }
            let name = self.field(&block, "VARIABLE")?;
            if !raws.contains(&name) || assigned.contains_key(&name) {
                return None;
            }
            let next = block.next.clone();
            assigned.insert(name, block);
            cursor = next;
        }
        let mut values: BTreeMap<Vec<String>, String> = BTreeMap::new();
        for leaf in &var.leaves {
            let block = assigned.get(&leaf.scratch)?;
            let value = if leaf.ty == "bool" {
                block
                    .inputs
                    .get("VALUE")
                    .and_then(literal_bool)
                    .map_or_else(|| self.input(block, "VALUE"), |flag| flag.to_string())
            } else {
                self.input(block, "VALUE")
            };
            values.insert(leaf.path.clone(), value);
        }
        let mut prefix = Vec::new();
        let literal = render_struct_var_literal(&var.fields, &values, &mut prefix);
        let base = self.name(&var.base);
        self.localized_struct_vars.insert(var.base);
        Some((
            format!("let {base}: {} = {literal}", var.struct_ident),
            cursor,
        ))
    }

    /// Recovers a nested loop's original variable name from codegen's `name$N` suffix when
    /// the base name belongs to another hidden loop variable. The rebuilt loop then shadows
    /// the outer loop the way the source did, and codegen allocates the same `name$N`
    /// variable again instead of a renamed `name_N`. A visible variable with the base name
    /// keeps the sanitised name so shadowing cannot change what the body reads.
    fn shadowed_loop_base_name(&mut self, raw: &str) -> Option<String> {
        copy_suffix_number(raw)?;
        let base = strip_copy_suffix(raw);
        let candidate = ident(base);
        let owner = self
            .names
            .iter()
            .find(|(scratch, name)| scratch.as_str() != raw && name.as_str() == candidate)
            .map(|(scratch, _)| scratch.clone())?;
        if !self.hidden_vars.contains(&owner) {
            return None;
        }
        self.names.insert(raw.to_owned(), candidate.clone());
        Some(candidate)
    }

    /// Matches codegen's lowered scalar list loop: `temp = 0`, `repeat length(xs)` whose
    /// body starts with `x = xs[temp]` and ends with `temp += 1`. Requires the list not
    /// to be a packed struct column and neither the loop variable nor the temporary to be
    /// referenced outside the construct.
    fn list_loop(&mut self, set_id: &str, set: &Block, repeat_id: &str) -> Option<ListLoop> {
        let temp = self.field(set, "VARIABLE")?;
        if !is_literal_value(set.inputs.get("VALUE")?, 0.0) {
            return None;
        }
        let repeat = self.target.blocks.get(repeat_id).cloned()?;
        if repeat.opcode != "control_repeat" {
            return None;
        }
        let length_id = value_block_id(repeat.inputs.get("TIMES")?)?;
        let length = self.target.blocks.get(&length_id).cloned()?;
        if length.opcode != "data_lengthoflist" {
            return None;
        }
        let list_field = length.fields.get("LIST")?.clone();
        let list_raw = self.field(&length, "LIST")?;
        if self.packed_lookup(&list_raw).is_some() {
            return None;
        }
        let first = substack_start_id(&repeat)?;
        let first_block = self.target.blocks.get(&first).cloned()?;
        if first_block.opcode != "data_setvariableto" {
            return None;
        }
        let loop_var = self.field(&first_block, "VARIABLE")?;
        let item_id = value_block_id(first_block.inputs.get("VALUE")?)?;
        let item = self.target.blocks.get(&item_id).cloned()?;
        if item.opcode != "data_itemoflist" || item.fields.get("LIST") != Some(&list_field) {
            return None;
        }
        let index_id = value_block_id(item.inputs.get("INDEX")?)?;
        let index = self.target.blocks.get(&index_id).cloned()?;
        if index.opcode != "operator_add"
            || !value_reads_variable(self.target, index.inputs.get("NUM1")?, &temp)
            || !is_literal_value(index.inputs.get("NUM2")?, 1.0)
        {
            return None;
        }
        let last = last_in_chain(self.target, &first)?;
        if last == first {
            return None;
        }
        let step = self.target.blocks.get(&last).cloned()?;
        if step.opcode != "data_changevariableby"
            || self.field(&step, "VARIABLE").as_deref() != Some(temp.as_str())
            || !is_literal_value(step.inputs.get("VALUE")?, 1.0)
        {
            return None;
        }

        let mut construct = BTreeSet::new();
        construct.insert(set_id.to_owned());
        collect_reporters(self.target, set.inputs.get("VALUE"), &mut construct);
        construct.insert(repeat_id.to_owned());
        for (name, value) in &repeat.inputs {
            if matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2") {
                if let Some(first_id) = value_block_id(value) {
                    collect_chain(self.target, &first_id, &mut construct, 0);
                }
            } else {
                collect_reporters(self.target, Some(value), &mut construct);
            }
        }
        for raw in [&temp, &loop_var] {
            if self
                .target
                .blocks
                .iter()
                .any(|(id, block)| !construct.contains(id) && block_references_variable(block, raw))
            {
                return None;
            }
        }

        let name = if let Some(name) = self.shadowed_loop_base_name(&loop_var) {
            name
        } else {
            self.name(&loop_var)
        };
        let list = self.name(&list_raw);
        self.hidden_vars.insert(loop_var);
        self.hidden_vars.insert(temp);
        Some(ListLoop {
            name,
            list,
            skip: first,
            last,
        })
    }

    /// Matches codegen's lowered packed struct list loop: `temp = 0`, a
    /// `repeat length(<first column>)` whose body starts with one row copy per column
    /// (`leaf = column[temp + 1]`) and ends with `temp += 1`. Requires every copy to
    /// target one leaf of a reconstructed struct variable whose field paths match the
    /// reconstructed packed group's columns in order, and neither the temporary nor any
    /// loop-variable leaf to be referenced outside the construct.
    fn packed_loop(&mut self, set_id: &str, set: &Block, repeat_id: &str) -> Option<ListLoop> {
        let temp = self.field(set, "VARIABLE")?;
        if !is_literal_value(set.inputs.get("VALUE")?, 0.0) {
            return None;
        }
        let repeat = self.target.blocks.get(repeat_id).cloned()?;
        if repeat.opcode != "control_repeat" {
            return None;
        }
        let length_id = value_block_id(repeat.inputs.get("TIMES")?)?;
        let length = self.target.blocks.get(&length_id).cloned()?;
        if length.opcode != "data_lengthoflist" {
            return None;
        }
        let list_raw = self.field(&length, "LIST")?;
        let (group, column) = self.packed_lookup(&list_raw)?;
        if column != 0 {
            return None;
        }
        let columns = self.groups[group].columns.clone();
        let width = columns.len();
        if width == 0 {
            return None;
        }

        let first = substack_start_id(&repeat)?;
        let mut cursor = first.clone();
        let mut last_copy = first.clone();
        let mut loop_vars = Vec::with_capacity(width);
        for column in &columns {
            let copy_id = cursor;
            let copy = self.target.blocks.get(&copy_id)?.clone();
            if copy.opcode != "data_setvariableto" {
                return None;
            }
            let leaf_var = self.field(&copy, "VARIABLE")?;
            let item_id = value_block_id(copy.inputs.get("VALUE")?)?;
            let item = self.target.blocks.get(&item_id)?.clone();
            if item.opcode != "data_itemoflist"
                || field_text(&item, "LIST").as_deref() != Some(column.scratch.as_str())
            {
                return None;
            }
            let index_id = value_block_id(item.inputs.get("INDEX")?)?;
            let index = self.target.blocks.get(&index_id)?.clone();
            if index.opcode != "operator_add"
                || !value_reads_variable(self.target, index.inputs.get("NUM1")?, &temp)
                || !is_literal_value(index.inputs.get("NUM2")?, 1.0)
            {
                return None;
            }
            loop_vars.push(leaf_var);
            last_copy = copy_id;
            cursor = copy.next.clone()?;
        }
        let skip = last_copy;

        let var_index = self.struct_vars.iter().position(|var| {
            var.leaves.len() == loop_vars.len()
                && var
                    .leaves
                    .iter()
                    .all(|leaf| loop_vars.contains(&leaf.scratch))
        })?;
        let struct_var = self.struct_vars[var_index].clone();
        let paths: BTreeMap<&str, &[String]> = struct_var
            .leaves
            .iter()
            .map(|leaf| (leaf.scratch.as_str(), leaf.path.as_slice()))
            .collect();
        for (raw, column) in loop_vars.iter().zip(&columns) {
            let path = paths.get(raw.as_str())?;
            if *path != column.path.as_slice() {
                return None;
            }
        }

        let last = last_in_chain(self.target, &first)?;
        if last == first {
            return None;
        }
        let step = self.target.blocks.get(&last).cloned()?;
        if step.opcode != "data_changevariableby"
            || self.field(&step, "VARIABLE").as_deref() != Some(temp.as_str())
            || !is_literal_value(step.inputs.get("VALUE")?, 1.0)
        {
            return None;
        }

        let mut construct = BTreeSet::new();
        construct.insert(set_id.to_owned());
        collect_reporters(self.target, set.inputs.get("VALUE"), &mut construct);
        construct.insert(repeat_id.to_owned());
        for (name, value) in &repeat.inputs {
            if matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2") {
                if let Some(first_id) = value_block_id(value) {
                    collect_chain(self.target, &first_id, &mut construct, 0);
                }
            } else {
                collect_reporters(self.target, Some(value), &mut construct);
            }
        }
        for raw in loop_vars.iter().chain(std::iter::once(&temp)) {
            if self
                .target
                .blocks
                .iter()
                .any(|(id, block)| !construct.contains(id) && block_references_variable(block, raw))
            {
                return None;
            }
        }

        let raw_base = struct_var
            .leaves
            .first()?
            .scratch
            .split_once('.')
            .map(|(base, _)| base.to_owned())?;
        if struct_var.leaves.iter().any(|leaf| {
            leaf.scratch
                .split_once('.')
                .map(|(base, _)| base)
                .is_none_or(|base| base != raw_base)
        }) {
            return None;
        }
        let name = ident(&raw_base);
        let list = self.name(&self.groups[group].base.clone());
        for leaf in &struct_var.leaves {
            self.names.insert(
                leaf.scratch.clone(),
                format!("{name}.{}", leaf.path.join(".")),
            );
        }
        for raw in &loop_vars {
            self.hidden_vars.insert(raw.clone());
        }
        self.hidden_vars.insert(temp);
        Some(ListLoop {
            name,
            list,
            skip,
            last,
        })
    }

    /// Renders a matched value-position `if` branch tree as one expression. A tree with
    /// only plain stores and `else if` arms stays on one line; once a branch runs
    /// statements before its tail, the expression becomes a block indented at `level`.
    fn render_value_if_branch(
        &mut self,
        branch: &ValueIfBranch,
        temp: &str,
        level: usize,
    ) -> String {
        if !branch_has_block(branch) {
            return self.render_value_if_inline(branch, temp);
        }
        match branch {
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => self.render_value_if_multiline(condition, then_branch, else_branch, temp, level),
            ValueIfBranch::Store(stores) => self.render_store_value(stores, temp),
            ValueIfBranch::Block {
                start,
                tail,
                stores,
            } => {
                let mut body = self.capture_branch_statements(start, tail, level);
                let tail_value = self.render_store_value(stores, temp);
                terminate_before_tail(&mut body, &tail_value);
                body.push_str(&pad(level));
                body.push_str(&tail_value);
                body
            }
        }
    }

    /// Renders a value-position `if` branch with no statement blocks on one line.
    fn render_value_if_inline(&mut self, branch: &ValueIfBranch, temp: &str) -> String {
        match branch {
            ValueIfBranch::Store(stores) => self.render_store_value(stores, temp),
            ValueIfBranch::Block { stores, .. } => self.render_store_value(stores, temp),
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.value(condition);
                let then_branch = self.render_value_if_inline(then_branch, temp);
                if matches!(else_branch.as_ref(), ValueIfBranch::If { .. }) {
                    let else_branch = self.render_value_if_inline(else_branch, temp);
                    format!("if {condition} {{ {then_branch} }} else {else_branch}")
                } else {
                    let else_branch = self.render_value_if_inline(else_branch, temp);
                    format!("if {condition} {{ {then_branch} }} else {{ {else_branch} }}")
                }
            }
        }
    }

    /// The single expression stored into one shared temporary by a plain branch.
    fn render_store_value(&mut self, stores: &[(String, Value)], temp: &str) -> String {
        let value = stores
            .iter()
            .find(|(name, _)| name == temp)
            .map_or(&Value::Null, |(_, value)| value);
        if self.bool_vars.contains(temp) {
            literal_bool(value).map_or_else(|| self.value(value), |flag| flag.to_string())
        } else {
            self.value(value)
        }
    }

    /// Renders a value-position `if` with statement blocks over multiple lines.
    fn render_value_if_multiline(
        &mut self,
        condition: &Value,
        then_branch: &ValueIfBranch,
        else_branch: &ValueIfBranch,
        temp: &str,
        level: usize,
    ) -> String {
        let condition = self.value(condition);
        let then_body = self.render_value_if_body(then_branch, temp, level + 1);
        let mut rendered = format!("if {condition} {{\n{then_body}\n{}}}", pad(level));
        match else_branch {
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let nested = self.render_value_if_multiline(
                    condition,
                    then_branch,
                    else_branch,
                    temp,
                    level,
                );
                rendered.push_str(" else ");
                rendered.push_str(&nested);
            }
            _ => {
                let else_body = self.render_value_if_body(else_branch, temp, level + 1);
                rendered.push_str(&format!(" else {{\n{else_body}\n{}}}", pad(level)));
            }
        }
        rendered
    }

    /// Renders one branch as the indented body lines of a block at `level`.
    fn render_value_if_body(&mut self, branch: &ValueIfBranch, temp: &str, level: usize) -> String {
        match branch {
            ValueIfBranch::Store(stores) => {
                let value = self.render_store_value(stores, temp);
                format!("{}{value}", pad(level))
            }
            ValueIfBranch::Block {
                start,
                tail,
                stores,
            } => {
                let mut body = self.capture_branch_statements(start, tail, level);
                let tail_value = self.render_store_value(stores, temp);
                terminate_before_tail(&mut body, &tail_value);
                body.push_str(&pad(level));
                body.push_str(&tail_value);
                body
            }
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let rendered = if branch_has_block(branch) {
                    self.render_value_if_multiline(condition, then_branch, else_branch, temp, level)
                } else {
                    self.render_value_if_inline(branch, temp)
                };
                format!("{}{rendered}", pad(level))
            }
        }
    }

    /// Renders the leading statements of a branch into their own buffer at `level`.
    fn capture_branch_statements(&mut self, start: &str, tail: &str, level: usize) -> String {
        let saved_out = std::mem::take(&mut self.out);
        let saved_indent = self.indent;
        self.indent = level;
        self.depth += 1;
        self.body_until(Some(start.to_owned()), false, Some(tail));
        self.depth -= 1;
        self.indent = saved_indent;
        std::mem::replace(&mut self.out, saved_out)
    }

    /// Matches the copy-then-field-store sequence a struct-valued `if` becomes when it is
    /// assigned to a reconstructed struct variable: `tmp_copy = leaf_temp` for every leaf,
    /// then `var.field = tmp_copy` for every destination leaf, in sorted path order.
    fn struct_assign_consumer(&self, value_if: &ValueIf) -> Option<StructAssign> {
        let count = value_if.temps.len();
        if count == 0 {
            return None;
        }
        let after = value_if.after.as_deref()?;
        let mut cursor = Some(after.to_owned());
        let mut copies: Vec<(String, String)> = Vec::with_capacity(count);
        for _ in 0..count {
            let id = cursor.clone()?;
            let block = self.target.blocks.get(&id)?;
            if block.opcode != "data_setvariableto" {
                return None;
            }
            let copy_var = field_text(block, "VARIABLE")?;
            if !copy_var.starts_with("__heddle_tmp_") || value_if.temps.contains(&copy_var) {
                return None;
            }
            let leaf_temp = value_variable_name(self.target, block.inputs.get("VALUE")?)?;
            if !value_if.temps.contains(&leaf_temp) || copies.iter().any(|(_, t)| *t == leaf_temp) {
                return None;
            }
            copies.push((copy_var, leaf_temp));
            cursor = block.next.clone();
        }
        let mut dests: Vec<(String, String)> = Vec::with_capacity(count);
        for _ in 0..count {
            let id = cursor.clone()?;
            let block = self.target.blocks.get(&id)?;
            if block.opcode != "data_setvariableto" {
                return None;
            }
            let dest = field_text(block, "VARIABLE")?;
            let copy_temp = value_variable_name(self.target, block.inputs.get("VALUE")?)?;
            if copies.iter().any(|(copy, _)| *copy == copy_temp)
                && !dests.iter().any(|(_, seen)| *seen == copy_temp)
            {
                dests.push((dest, copy_temp));
            } else {
                return None;
            }
            cursor = block.next.clone();
        }
        if copies.len() != count || dests.len() != count {
            return None;
        }
        let var_index = self.struct_vars.iter().position(|var| {
            var.leaves.len() == count
                && var
                    .leaves
                    .iter()
                    .all(|leaf| dests.iter().any(|(dest, _)| *dest == leaf.scratch))
        })?;
        let var = &self.struct_vars[var_index];
        let mut entries = Vec::with_capacity(count);
        for leaf in &var.leaves {
            let copy_temp = dests
                .iter()
                .find(|(dest, _)| *dest == leaf.scratch)
                .map(|(_, copy)| copy.clone())?;
            let leaf_temp = copies
                .iter()
                .find(|(copy, _)| *copy == copy_temp)
                .map(|(_, temp)| temp.clone())?;
            entries.push((leaf.path.clone(), leaf.ty, leaf_temp));
        }
        Some(StructAssign {
            var_index,
            entries,
            hidden: copies.into_iter().map(|(copy, _)| copy).collect(),
            after: cursor,
        })
    }

    /// Whether the statement after a struct-valued `if` consumes every leaf temporary in
    /// one struct literal we can render inline.
    fn struct_value_if_consumer_supported(&self, value_if: &ValueIf) -> bool {
        self.packed_value_if_consumer(value_if).is_some()
            || self.struct_call_value_if_consumer(value_if)
    }

    /// Matches a packed `add_to` run whose column items are exactly the leaf temporaries.
    fn packed_value_if_consumer(&self, value_if: &ValueIf) -> Option<(usize, Vec<String>)> {
        let after = value_if.after.as_deref()?;
        let first = self.target.blocks.get(after)?;
        if first.opcode != "data_addtolist" {
            return None;
        }
        let group = self.packed_group(first)?;
        let width = self.groups[group].columns.len();
        if width != value_if.temps.len() {
            return None;
        }
        let mut cursor = Some(after.to_owned());
        let mut raws = Vec::with_capacity(width);
        for _ in 0..width {
            let id = cursor?;
            let block = self.target.blocks.get(&id)?;
            if block.opcode != "data_addtolist" || self.packed_group(block) != Some(group) {
                return None;
            }
            raws.push(value_variable_name(self.target, block.inputs.get("ITEM")?)?);
            cursor = block.next.clone();
        }
        let seen: BTreeSet<&str> = raws.iter().map(String::as_str).collect();
        let expected: BTreeSet<&str> = value_if.temps.iter().map(String::as_str).collect();
        (seen.len() == raws.len() && seen == expected).then_some((group, raws))
    }

    /// Matches a struct-returning call argument whose leaf inputs are exactly the temporary
    /// set of one struct-valued `if`.
    fn struct_call_value_if_consumer(&self, value_if: &ValueIf) -> bool {
        let Some(after) = value_if.after.as_deref() else {
            return false;
        };
        let Some(block) = self.target.blocks.get(after) else {
            return false;
        };
        if block.opcode != "procedures_call" {
            return false;
        }
        let Some(function) = block
            .mutation
            .as_ref()
            .and_then(|mutation| mutation.get("proccode"))
            .and_then(Value::as_str)
            .and_then(|proccode| {
                self.struct_fns
                    .iter()
                    .find(|function| function.proccode == proccode)
            })
        else {
            return false;
        };
        let ids: Vec<String> = block
            .mutation
            .as_ref()
            .and_then(|mutation| mutation.get("argumentids"))
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let expected: BTreeSet<&str> = value_if.temps.iter().map(String::as_str).collect();
        let mut cursor = 0;
        let mut matched = 0;
        for param in &function.params {
            match &param.ty {
                FnParamTy::Scalar(_) => cursor += 1,
                FnParamTy::Struct { leaves, .. } => {
                    let mut raws = Vec::with_capacity(leaves.len());
                    let mut all_vars = true;
                    for _ in leaves {
                        let raw = ids
                            .get(cursor)
                            .and_then(|id| block.inputs.get(id))
                            .and_then(|value| value_variable_name(self.target, value));
                        match raw {
                            Some(raw) => raws.push(raw),
                            None => all_vars = false,
                        }
                        cursor += 1;
                    }
                    if all_vars {
                        let seen: BTreeSet<&str> = raws.iter().map(String::as_str).collect();
                        if raws.len() == value_if.temps.len() && seen == expected {
                            matched += 1;
                        }
                    }
                }
            }
        }
        matched == 1
    }

    /// The matched struct-valued `if` whose leaf temporaries are exactly `raws`.
    fn struct_value_if_for(&self, raws: &[String]) -> Option<ValueIf> {
        let set: BTreeSet<&str> = raws.iter().map(String::as_str).collect();
        if set.len() != raws.len() {
            return None;
        }
        self.struct_value_ifs
            .iter()
            .find(|value_if| {
                value_if.temps.len() == raws.len()
                    && value_if
                        .temps
                        .iter()
                        .all(|temp| set.contains(temp.as_str()))
            })
            .cloned()
    }

    fn render_struct_value_if_branch(
        &mut self,
        branch: &ValueIfBranch,
        fields: &[StructField],
        entries: &[(Vec<String>, &'static str, String)],
        level: usize,
    ) -> String {
        if !branch_has_block(branch) {
            return self.render_struct_value_if_inline(branch, fields, entries);
        }
        match branch {
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => self.render_struct_value_if_multiline(
                condition,
                then_branch,
                else_branch,
                fields,
                entries,
                level,
            ),
            ValueIfBranch::Store(stores) => self.render_struct_store(stores, fields, entries),
            ValueIfBranch::Block {
                start,
                tail,
                stores,
            } => {
                let mut body = self.capture_branch_statements(start, tail, level);
                let literal = self.render_struct_store(stores, fields, entries);
                terminate_before_tail(&mut body, &literal);
                body.push_str(&pad(level));
                body.push_str(&literal);
                body
            }
        }
    }

    fn render_struct_value_if_inline(
        &mut self,
        branch: &ValueIfBranch,
        fields: &[StructField],
        entries: &[(Vec<String>, &'static str, String)],
    ) -> String {
        match branch {
            ValueIfBranch::Store(stores) | ValueIfBranch::Block { stores, .. } => {
                self.render_struct_store(stores, fields, entries)
            }
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.value(condition);
                let then_branch = self.render_struct_value_if_inline(then_branch, fields, entries);
                let is_chain = matches!(else_branch.as_ref(), ValueIfBranch::If { .. });
                let else_branch = self.render_struct_value_if_inline(else_branch, fields, entries);
                if is_chain {
                    format!("if {condition} {{ {then_branch} }} else {else_branch}")
                } else {
                    format!("if {condition} {{ {then_branch} }} else {{ {else_branch} }}")
                }
            }
        }
    }

    fn render_struct_store(
        &mut self,
        stores: &[(String, Value)],
        fields: &[StructField],
        entries: &[(Vec<String>, &'static str, String)],
    ) -> String {
        let by_temp: BTreeMap<&str, &Value> = stores
            .iter()
            .map(|(temp, value)| (temp.as_str(), value))
            .collect();
        let mut values = BTreeMap::new();
        for (path, ty, temp) in entries {
            let Some(value) = by_temp.get(temp.as_str()) else {
                continue;
            };
            let rendered = if *ty == "bool" {
                literal_bool(value).map_or_else(|| self.value(value), |flag| flag.to_string())
            } else {
                self.value(value)
            };
            values.insert(path.clone(), rendered);
        }
        render_struct_var_literal(fields, &values, &mut Vec::new())
    }

    fn render_struct_value_if_multiline(
        &mut self,
        condition: &Value,
        then_branch: &ValueIfBranch,
        else_branch: &ValueIfBranch,
        fields: &[StructField],
        entries: &[(Vec<String>, &'static str, String)],
        level: usize,
    ) -> String {
        let condition = self.value(condition);
        let then_body = self.render_struct_value_if_body(then_branch, fields, entries, level + 1);
        let mut rendered = format!("if {condition} {{\n{then_body}\n{}}}", pad(level));
        match else_branch {
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let nested = self.render_struct_value_if_multiline(
                    condition,
                    then_branch,
                    else_branch,
                    fields,
                    entries,
                    level,
                );
                rendered.push_str(" else ");
                rendered.push_str(&nested);
            }
            _ => {
                let else_body =
                    self.render_struct_value_if_body(else_branch, fields, entries, level + 1);
                rendered.push_str(&format!(" else {{\n{else_body}\n{}}}", pad(level)));
            }
        }
        rendered
    }

    fn render_struct_value_if_body(
        &mut self,
        branch: &ValueIfBranch,
        fields: &[StructField],
        entries: &[(Vec<String>, &'static str, String)],
        level: usize,
    ) -> String {
        match branch {
            ValueIfBranch::Store(stores) => {
                let literal = self.render_struct_store(stores, fields, entries);
                format!("{}{literal}", pad(level))
            }
            ValueIfBranch::Block {
                start,
                tail,
                stores,
            } => {
                let mut body = self.capture_branch_statements(start, tail, level);
                let literal = self.render_struct_store(stores, fields, entries);
                terminate_before_tail(&mut body, &literal);
                body.push_str(&pad(level));
                body.push_str(&literal);
                body
            }
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let rendered = if branch_has_block(branch) {
                    self.render_struct_value_if_multiline(
                        condition,
                        then_branch,
                        else_branch,
                        fields,
                        entries,
                        level,
                    )
                } else {
                    self.render_struct_value_if_inline(branch, fields, entries)
                };
                format!("{}{rendered}", pad(level))
            }
        }
    }

    fn render_packed_value_if_branch(
        &mut self,
        branch: &ValueIfBranch,
        ctx: &PackedIfCtx<'_>,
        level: usize,
    ) -> String {
        if !branch_has_block(branch) {
            return self.render_packed_value_if_inline(branch, ctx);
        }
        match branch {
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => self.render_packed_value_if_multiline(
                condition,
                then_branch,
                else_branch,
                ctx,
                level,
            ),
            ValueIfBranch::Store(stores) => self.render_packed_store(stores, ctx),
            ValueIfBranch::Block {
                start,
                tail,
                stores,
            } => {
                let mut body = self.capture_branch_statements(start, tail, level);
                let literal = self.render_packed_store(stores, ctx);
                terminate_before_tail(&mut body, &literal);
                body.push_str(&pad(level));
                body.push_str(&literal);
                body
            }
        }
    }

    fn render_packed_value_if_inline(
        &mut self,
        branch: &ValueIfBranch,
        ctx: &PackedIfCtx<'_>,
    ) -> String {
        match branch {
            ValueIfBranch::Store(stores) | ValueIfBranch::Block { stores, .. } => {
                self.render_packed_store(stores, ctx)
            }
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.value(condition);
                let then_branch = self.render_packed_value_if_inline(then_branch, ctx);
                let is_chain = matches!(else_branch.as_ref(), ValueIfBranch::If { .. });
                let else_branch = self.render_packed_value_if_inline(else_branch, ctx);
                if is_chain {
                    format!("if {condition} {{ {then_branch} }} else {else_branch}")
                } else {
                    format!("if {condition} {{ {then_branch} }} else {{ {else_branch} }}")
                }
            }
        }
    }

    fn render_packed_store(&mut self, stores: &[(String, Value)], ctx: &PackedIfCtx<'_>) -> String {
        let by_temp: BTreeMap<&str, &Value> = stores
            .iter()
            .map(|(temp, value)| (temp.as_str(), value))
            .collect();
        let values: Vec<String> = ctx
            .raws
            .iter()
            .zip(ctx.columns)
            .map(|(raw, column)| {
                let Some(value) = by_temp.get(raw.as_str()) else {
                    return "0".to_owned();
                };
                if column.ty == "bool" {
                    literal_bool(value).map_or_else(|| self.value(value), |flag| flag.to_string())
                } else {
                    self.value(value)
                }
            })
            .collect();
        render_struct_literal(ctx.fields, ctx.columns, &values, &mut Vec::new())
    }

    fn render_packed_value_if_multiline(
        &mut self,
        condition: &Value,
        then_branch: &ValueIfBranch,
        else_branch: &ValueIfBranch,
        ctx: &PackedIfCtx<'_>,
        level: usize,
    ) -> String {
        let condition = self.value(condition);
        let then_body = self.render_packed_value_if_body(then_branch, ctx, level + 1);
        let mut rendered = format!("if {condition} {{\n{then_body}\n{}}}", pad(level));
        match else_branch {
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let nested = self.render_packed_value_if_multiline(
                    condition,
                    then_branch,
                    else_branch,
                    ctx,
                    level,
                );
                rendered.push_str(" else ");
                rendered.push_str(&nested);
            }
            _ => {
                let else_body = self.render_packed_value_if_body(else_branch, ctx, level + 1);
                rendered.push_str(&format!(" else {{\n{else_body}\n{}}}", pad(level)));
            }
        }
        rendered
    }

    fn render_packed_value_if_body(
        &mut self,
        branch: &ValueIfBranch,
        ctx: &PackedIfCtx<'_>,
        level: usize,
    ) -> String {
        match branch {
            ValueIfBranch::Store(stores) => {
                let literal = self.render_packed_store(stores, ctx);
                format!("{}{literal}", pad(level))
            }
            ValueIfBranch::Block {
                start,
                tail,
                stores,
            } => {
                let mut body = self.capture_branch_statements(start, tail, level);
                let literal = self.render_packed_store(stores, ctx);
                terminate_before_tail(&mut body, &literal);
                body.push_str(&pad(level));
                body.push_str(&literal);
                body
            }
            ValueIfBranch::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let rendered = if branch_has_block(branch) {
                    self.render_packed_value_if_multiline(
                        condition,
                        then_branch,
                        else_branch,
                        ctx,
                        level,
                    )
                } else {
                    self.render_packed_value_if_inline(branch, ctx)
                };
                format!("{}{rendered}", pad(level))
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

    /// Fuses the `{fn}$ret.<path> = value` run a struct return lowers to.
    fn fused_struct_return(
        &mut self,
        fields: &[StructField],
        leaves: &[FnLeaf],
        start: &Id,
    ) -> Option<(String, Option<Id>)> {
        let mut values: BTreeMap<Vec<String>, String> = BTreeMap::new();
        let mut cursor = Some(start.clone());
        while values.len() < leaves.len() {
            let id = cursor.clone()?;
            let block = self.target.blocks.get(&id)?.clone();
            if block.opcode != "data_setvariableto" {
                return None;
            }
            let raw = field_text(&block, "VARIABLE")?;
            let leaf = leaves.iter().find(|leaf| leaf.scratch == raw)?;
            if values.contains_key(&leaf.path) {
                return None;
            }
            let value = if leaf.ty == "bool" {
                block
                    .inputs
                    .get("VALUE")
                    .and_then(literal_bool)
                    .map_or_else(|| self.input(&block, "VALUE"), |flag| flag.to_string())
            } else {
                self.input(&block, "VALUE")
            };
            values.insert(leaf.path.clone(), value);
            cursor = block.next.clone();
        }
        if let Some(id) = cursor.clone() {
            if let Some(next) = self.target.blocks.get(&id) {
                if next.opcode == "control_stop"
                    && field_text(next, "STOP_OPTION").as_deref() == Some("this script")
                {
                    cursor = next.next.clone();
                }
            }
        }
        let literal = render_struct_var_literal(fields, &values, &mut Vec::new());
        Some((literal, cursor))
    }

    /// Fuses a struct-returning call and the `call$N = {fn}$ret.<path>` copies that follow
    /// it. Returns either a statement line (`dest = call(...)`) or registers each temporary
    /// as `call(...).field` for an expression use.
    fn fused_struct_call(
        &mut self,
        block: &Block,
        after_call: Option<Id>,
        function: &StructFn,
        leaves: &[FnLeaf],
    ) -> Option<(Option<String>, Option<Id>)> {
        let mut call_temps: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut cursor = after_call;
        while call_temps.len() < leaves.len() {
            let id = cursor.clone()?;
            let next = self.target.blocks.get(&id)?.clone();
            if next.opcode != "data_setvariableto" {
                return None;
            }
            let var = field_text(&next, "VARIABLE")?;
            if !var.starts_with("call$") {
                return None;
            }
            let value_id = next.inputs.get("VALUE").and_then(block_ref_id)?;
            let read = self.target.blocks.get(value_id)?.clone();
            if read.opcode != "data_variable" {
                return None;
            }
            let ret_name = field_text(&read, "VARIABLE")?;
            let leaf = leaves.iter().find(|leaf| leaf.scratch == ret_name)?;
            if call_temps.contains_key(&var) {
                return None;
            }
            call_temps.insert(var, leaf.path.clone());
            cursor = next.next.clone();
        }
        let mut paths: BTreeSet<Vec<String>> = BTreeSet::new();
        for path in call_temps.values() {
            if !paths.insert(path.clone()) {
                return None;
            }
        }
        if paths.len() != leaves.len() {
            return None;
        }
        let call = self.call_expression_for(block, function);
        if let Some((line, after)) =
            self.fused_struct_call_assignment(&call_temps, &call, cursor.clone())
        {
            return Some((Some(line), after));
        }
        for (temp, path) in &call_temps {
            self.names
                .insert(temp.clone(), format!("{call}.{}", path.join(".")));
        }
        Some((None, cursor))
    }

    fn fused_struct_call_assignment(
        &mut self,
        call_temps: &BTreeMap<String, Vec<String>>,
        call: &str,
        start: Option<Id>,
    ) -> Option<(String, Option<Id>)> {
        let mut temp_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut cursor = start;
        while temp_paths.len() < call_temps.len() {
            let id = cursor.clone()?;
            let block = self.target.blocks.get(&id)?.clone();
            if block.opcode != "data_setvariableto" {
                return None;
            }
            let var = field_text(&block, "VARIABLE")?;
            if !var.starts_with("__heddle_tmp_") {
                return None;
            }
            let value_id = block.inputs.get("VALUE").and_then(block_ref_id)?;
            let read = self.target.blocks.get(value_id)?.clone();
            if read.opcode != "data_variable" {
                return None;
            }
            let source = field_text(&read, "VARIABLE")?;
            let path = call_temps.get(&source)?.clone();
            if temp_paths.contains_key(&var) {
                return None;
            }
            temp_paths.insert(var, path);
            cursor = block.next.clone();
        }
        let mut dest_base: Option<String> = None;
        let mut dest_prefix: Option<Vec<String>> = None;
        let mut dest_paths: BTreeSet<Vec<String>> = BTreeSet::new();
        while dest_paths.len() < temp_paths.len() {
            let id = cursor.clone()?;
            let block = self.target.blocks.get(&id)?.clone();
            if block.opcode != "data_setvariableto" {
                return None;
            }
            let var = field_text(&block, "VARIABLE")?;
            let value_id = block.inputs.get("VALUE").and_then(block_ref_id)?;
            let read = self.target.blocks.get(value_id)?.clone();
            if read.opcode != "data_variable" {
                return None;
            }
            let source = field_text(&read, "VARIABLE")?;
            let path = temp_paths.get(&source)?.clone();
            let (base, owner_path) = self.struct_var_owner(&var)?;
            if owner_path.len() < path.len() || !owner_path.ends_with(path.as_slice()) {
                return None;
            }
            let prefix = owner_path[..owner_path.len() - path.len()].to_vec();
            if let Some(existing) = &dest_prefix {
                if existing != &prefix {
                    return None;
                }
            } else {
                dest_prefix = Some(prefix);
            }
            if let Some(existing) = &dest_base {
                if existing != &base {
                    return None;
                }
            } else {
                dest_base = Some(base);
            }
            if !dest_paths.insert(path) {
                return None;
            }
            cursor = block.next.clone();
        }
        let mut lhs = self.name(&dest_base?);
        if let Some(prefix) = &dest_prefix {
            if !prefix.is_empty() {
                lhs.push('.');
                lhs.push_str(&prefix.join("."));
            }
        }
        self.hidden_temps.extend(temp_paths.keys().cloned());
        Some((format!("{lhs} = {call}"), cursor))
    }

    fn struct_var_owner(&self, scratch: &str) -> Option<(String, Vec<String>)> {
        self.struct_vars.iter().find_map(|var| {
            var.leaves
                .iter()
                .find(|leaf| leaf.scratch == scratch)
                .map(|leaf| (var.base.clone(), leaf.path.clone()))
        })
    }

    fn call_expression_for(&mut self, block: &Block, function: &StructFn) -> String {
        let name = ident(&function.name);
        let ids: Vec<String> = block
            .mutation
            .as_ref()
            .and_then(|mutation| mutation.get("argumentids"))
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let mut cursor = 0;
        let mut args = Vec::new();
        for param in &function.params {
            match &param.ty {
                FnParamTy::Scalar(ty) => {
                    let value = ids.get(cursor).map_or_else(
                        || "0.0".to_owned(),
                        |id| {
                            if *ty == "bool" {
                                block
                                    .inputs
                                    .get(id)
                                    .and_then(literal_bool)
                                    .map_or_else(|| self.input(block, id), |flag| flag.to_string())
                            } else {
                                self.input(block, id)
                            }
                        },
                    );
                    cursor += 1;
                    args.push(value);
                }
                FnParamTy::Struct { fields, leaves, .. } => {
                    let mut leaf_inputs = Vec::with_capacity(leaves.len());
                    for leaf in leaves {
                        let input = ids.get(cursor).and_then(|id| block.inputs.get(id)).cloned();
                        leaf_inputs.push((leaf, cursor, input));
                        cursor += 1;
                    }
                    let raws: Option<Vec<String>> = leaf_inputs
                        .iter()
                        .map(|(_, _, input)| {
                            input
                                .as_ref()
                                .and_then(|value| value_variable_name(self.target, value))
                        })
                        .collect();
                    if let Some(raws) = raws {
                        if let Some(value_if) = self.struct_value_if_for(&raws) {
                            let entries: Vec<(Vec<String>, &'static str, String)> = leaves
                                .iter()
                                .zip(raws)
                                .map(|(leaf, raw)| (leaf.path.clone(), leaf.ty, raw))
                                .collect();
                            let level = self.indent;
                            args.push(self.render_struct_value_if_branch(
                                &value_if.branch,
                                fields,
                                &entries,
                                level,
                            ));
                            continue;
                        }
                    }
                    let mut values = BTreeMap::new();
                    for (leaf, index, _) in &leaf_inputs {
                        let value = ids.get(*index).map_or_else(
                            || "0.0".to_owned(),
                            |id| {
                                if leaf.ty == "bool" {
                                    block.inputs.get(id).and_then(literal_bool).map_or_else(
                                        || self.input(block, id),
                                        |flag| flag.to_string(),
                                    )
                                } else {
                                    self.input(block, id)
                                }
                            },
                        );
                        values.insert(leaf.path.clone(), value);
                    }
                    args.push(render_struct_var_literal(fields, &values, &mut Vec::new()));
                }
            }
        }
        format!("{name}({})", args.join(", "))
    }

    fn call_expression(&mut self, block: &Block) -> String {
        let proccode = block
            .mutation
            .as_ref()
            .and_then(|mutation| mutation.get("proccode"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(function) = self
            .struct_fns
            .iter()
            .find(|function| function.proccode == proccode)
            .cloned()
        {
            return self.call_expression_for(block, &function);
        }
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

    /// Renders a matched row scan as `contains(base, .{ ... })`.
    fn render_contains(&mut self, scan_index: usize) -> String {
        let scan = self.row_scans[scan_index].clone();
        let group = self.groups[scan.group].clone();
        let base = self.name(&group.base);
        let mut values = Vec::with_capacity(group.columns.len());
        for (index, value) in scan.values.iter().enumerate() {
            let ty = group.columns.get(index).map_or("f64", |column| column.ty);
            let rendered = if ty == "bool" {
                literal_bool(value).map_or_else(|| self.value(value), |flag| flag.to_string())
            } else {
                self.value(value)
            };
            values.push(rendered);
        }
        let mut prefix = Vec::new();
        let literal = render_struct_literal(&group.fields, &group.columns, &values, &mut prefix);
        format!("contains({base}, {literal})")
    }

    /// Renders a stored item, spelling a boolean column's `"true"`/`"false"` as a bool
    /// literal so the decompiled struct field typechecks.
    fn packed_column_item(
        &mut self,
        group: usize,
        column: usize,
        block: &Block,
        input: &str,
    ) -> String {
        if self.groups[group].columns[column].ty == "bool" {
            if let Some(value) = block.inputs.get(input).and_then(literal_bool) {
                return value.to_string();
            }
        }
        self.input(block, input)
    }

    fn field(&self, block: &Block, name: &str) -> Option<String> {
        field_text(block, name)
    }

    fn list_name(&mut self, block: &Block) -> String {
        let name = self.field(block, "LIST").unwrap_or_default();
        self.name(&name)
    }

    /// The packed group a Scratch list name belongs to, if it is a struct column.
    fn packed_lookup(&self, scratch: &str) -> Option<(usize, usize)> {
        self.groups.iter().enumerate().find_map(|(group, info)| {
            info.columns
                .iter()
                .position(|column| column.scratch == scratch)
                .map(|column| (group, column))
        })
    }

    /// The packed group referenced by a block's `LIST` field, if any.
    fn packed_group(&self, block: &Block) -> Option<usize> {
        let name = self.field(block, "LIST")?;
        self.packed_lookup(&name).map(|(group, _)| group)
    }

    /// Fuses one record's run of `data_addtolist` over a group into
    /// `add_to(base, .{ ... })`.
    ///
    /// Returns the source line and the block after the record, or `None` when the block
    /// does not start a complete record (group detection guarantees this cannot happen for
    /// a reconstructed collection).
    fn fused_add(&mut self, group: usize, first: &Block) -> Option<(String, Option<Id>)> {
        let columns = self.groups[group].columns.clone();
        let width = columns.len();
        let mut chain = vec![first.clone()];
        let mut next = first.next.clone();
        let mut visited: BTreeSet<Id> = BTreeSet::new();
        while chain.len() < width {
            let id = next.clone()?;
            if !visited.insert(id.clone()) {
                self.warn("cycle in block chain; stopped");
                return None;
            }
            let block = self.target.blocks.get(&id)?.clone();
            if block.opcode != "data_addtolist" || self.packed_group(&block) != Some(group) {
                return None;
            }
            next = block.next.clone();
            chain.push(block);
        }
        // Appends may arrive in any column order; align the run to declaration order.
        let mut ordered: Vec<&Block> = Vec::with_capacity(width);
        for column in &columns {
            let block = chain.iter().find(|block| {
                field_text(block, "LIST").as_deref() == Some(column.scratch.as_str())
            })?;
            ordered.push(block);
        }
        let fields = self.groups[group].fields.clone();
        let raws: Option<Vec<String>> = ordered
            .iter()
            .map(|block| {
                block
                    .inputs
                    .get("ITEM")
                    .and_then(|value| value_variable_name(self.target, value))
            })
            .collect();
        let value_if = raws
            .as_ref()
            .and_then(|raws| self.struct_value_if_for(raws));
        let literal = if let (Some(raws), Some(value_if)) = (raws.as_ref(), value_if) {
            let level = self.indent;
            let ctx = PackedIfCtx {
                fields: &fields,
                columns: &columns,
                raws,
            };
            self.render_packed_value_if_branch(&value_if.branch, &ctx, level)
        } else {
            let mut values = Vec::with_capacity(width);
            for (index, block) in ordered.iter().enumerate() {
                values.push(self.packed_column_item(group, index, block, "ITEM"));
            }
            render_struct_literal(&fields, &columns, &values, &mut Vec::new())
        };
        let base = self.groups[group].base.clone();
        let base = self.name(&base);
        Some((format!("add_to({base}, {literal})"), next))
    }

    /// Fuses one record's run of `data_deletealloflist` over a group into
    /// `clear_list(base)`.
    fn fused_clear(&mut self, group: usize, first: &Block) -> Option<Option<Id>> {
        let width = self.groups[group].columns.len();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut after = None;
        let mut current = Some(first.clone());
        while let Some(block) = current {
            if block.opcode != "data_deletealloflist" || self.packed_group(&block) != Some(group) {
                return None;
            }
            let name = field_text(&block, "LIST").unwrap_or_default();
            if !seen.insert(name) {
                return None;
            }
            after = block.next.clone();
            if seen.len() == width {
                break;
            }
            current = after
                .clone()
                .and_then(|id| self.target.blocks.get(&id).cloned());
        }
        (seen.len() == width).then_some(after)
    }

    /// Fuses one `delete_at` on a packed collection: one `delete of list` per column at
    /// the same index becomes `delete_at(base, index)`.
    fn fused_delete(&mut self, group: usize, first: &Block) -> Option<(String, Option<Id>)> {
        let columns = self.groups[group].columns.clone();
        let width = columns.len();
        let mut blocks = vec![first.clone()];
        let mut next = first.next.clone();
        while blocks.len() < width {
            let id = next.clone()?;
            let block = self.target.blocks.get(&id)?.clone();
            if block.opcode != "data_deleteoflist" || self.packed_group(&block) != Some(group) {
                return None;
            }
            blocks.push(block.clone());
            next = block.next.clone();
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for block in &blocks {
            let name = field_text(block, "LIST")?;
            if !columns.iter().any(|column| column.scratch == name) || !seen.insert(name) {
                return None;
            }
        }
        if seen.len() != width {
            return None;
        }
        let first_index = blocks.first()?.inputs.get("INDEX")?;
        if blocks.iter().skip(1).any(|block| {
            block
                .inputs
                .get("INDEX")
                .is_none_or(|value| !same_operand(self.target, first_index, value, 6))
        }) {
            return None;
        }
        let index = self.zero_based(&blocks[0], "INDEX");
        Some((index, next))
    }

    /// Writes a Scratch one-based index as a Heddle zero-based one. A literal index folds
    /// into a literal, so `xs[0]` decompiles to `xs[0]` instead of `xs[(1) - 1]`; anything
    /// else keeps the boundary subtraction, which is the only place it may exist.
    fn zero_based(&mut self, block: &Block, input: &str) -> String {
        if let Some(index) = block.inputs.get(input).and_then(literal_index) {
            return format!("{}", index - 1.0);
        }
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

    /// Emits a tail expression as the last line of a block, separating it from the
    /// statement before it when the two would otherwise parse as one expression.
    fn tail_line(&mut self, text: &str, body_start: usize) {
        if self.out.len() > body_start {
            terminate_before_tail(&mut self.out, text);
        }
        self.line(text);
    }

    /// Inlines a contiguous run of scalar call temporaries into the expressions that read
    /// them when each temporary is read exactly once in a later call in the run or in the
    /// consumer block that follows it. Returns the block after the run. Rejects runs whose
    /// temporaries are read elsewhere, twice, or inside a consumer substack so evaluation
    /// order is preserved and the existing `let` form stays for those.
    fn try_inline_scalar_call_run(&mut self, first_call: &str) -> Option<Id> {
        let mut calls: Vec<(String, String)> = Vec::new();
        let mut call_id = first_call.to_owned();
        let consumer;
        loop {
            if calls.len() >= 64 {
                return None;
            }
            let call = self.target.blocks.get(&call_id)?.clone();
            if call.opcode != "procedures_call" || self.call_returns_struct(&call) {
                return None;
            }
            let copy_id = call.next.clone()?;
            let copy = self.target.blocks.get(&copy_id)?;
            if copy.opcode != "data_setvariableto" {
                return None;
            }
            let temp = self.field(copy, "VARIABLE")?;
            if !temp.starts_with("call$") {
                return None;
            }
            let after = copy.next.clone()?;
            calls.push((call_id.clone(), temp));
            let next = self.target.blocks.get(&after)?;
            let pair = next.opcode == "procedures_call"
                && next
                    .next
                    .as_ref()
                    .and_then(|id| self.target.blocks.get(id))
                    .is_some_and(|copy| {
                        copy.opcode == "data_setvariableto"
                            && self
                                .field(copy, "VARIABLE")
                                .is_some_and(|name| name.starts_with("call$"))
                    });
            if pair {
                call_id = after;
                continue;
            }
            consumer = after;
            break;
        }
        let consumer_block = self.target.blocks.get(&consumer)?.clone();
        for (index, (_, temp)) in calls.iter().enumerate() {
            if count_variable_reads(self.target, temp) != 1 {
                return None;
            }
            let mut reads = block_expression_variable_reads(self.target, &consumer_block, temp, 16);
            for (later_id, _) in calls.iter().skip(index + 1) {
                let later = self.target.blocks.get(later_id)?;
                reads += block_expression_variable_reads(self.target, later, temp, 16);
            }
            if reads != 1 {
                return None;
            }
        }
        for (call_id, temp) in &calls {
            let call_block = self.target.blocks.get(call_id)?.clone();
            let expression = self.call_expression(&call_block);
            self.inline_values.insert(temp.clone(), expression);
        }
        Some(consumer)
    }

    /// Inlines one scalar call temporary when a contiguous run also contains calls that
    /// return structs (which the run helper above rejects), such as `total(v) + make(...).pos.y`.
    /// The read must occur exactly once in the expression of a block reached through only
    /// call and temporary-copy blocks, so call order and evaluation stay as emitted. The
    /// struct calls between the copy and the consumer are left for the main loop to fuse;
    /// this only hides the scalar `call$N` copy and registers its expression.
    fn try_inline_scalar_call_across_calls(&mut self, first_call: &str) -> Option<Id> {
        let call = self.target.blocks.get(first_call)?.clone();
        if call.opcode != "procedures_call" || self.call_returns_struct(&call) {
            return None;
        }
        let copy_id = call.next.clone()?;
        let copy = self.target.blocks.get(&copy_id)?.clone();
        if copy.opcode != "data_setvariableto" {
            return None;
        }
        let temp = self.field(&copy, "VARIABLE")?;
        if !temp.starts_with("call$") {
            return None;
        }
        if count_variable_reads(self.target, &temp) != 1 {
            return None;
        }
        let mut cursor = copy.next.clone()?;
        for _ in 0..64 {
            let block = self.target.blocks.get(&cursor)?.clone();
            let reads = block_expression_variable_reads(self.target, &block, &temp, 16);
            if reads > 1 {
                return None;
            }
            if reads == 1 {
                let expression = self.call_expression(&call);
                self.inline_values.insert(temp, expression);
                return copy.next.clone();
            }
            let temp_copy = block.opcode == "data_setvariableto"
                && self.field(&block, "VARIABLE").is_some_and(|name| {
                    name.starts_with("call$") || name.starts_with("__heddle_tmp_")
                });
            if block.opcode != "procedures_call" && !temp_copy {
                return None;
            }
            cursor = block.next.clone()?;
        }
        None
    }

    fn call_returns_struct(&self, block: &Block) -> bool {
        let proccode = block
            .mutation
            .as_ref()
            .and_then(|mutation| mutation.get("proccode"))
            .and_then(Value::as_str)
            .unwrap_or("");
        self.struct_fns.iter().any(|function| {
            function.proccode == proccode && matches!(function.ret, Some(FnReturn::Struct { .. }))
        })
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

/// Finds lowered scalar value-position `if` expressions that match codegen's exact shape.
fn detect_value_ifs(target: &Target) -> Vec<ValueIf> {
    let mut found = Vec::new();
    for id in target.blocks.keys() {
        if target
            .blocks
            .get(id)
            .is_some_and(|block| block.opcode == "control_if_else")
        {
            if let Some(value_if) = match_value_if(target, id) {
                found.push(value_if);
            }
        }
    }
    found.sort_by(|left, right| left.start.cmp(&right.start));
    found
}

/// Matches one `control_if_else` chain: every branch ends in stores into the same
/// temporaries, either directly, through an `else if` chain, or after leading statements,
/// and exactly one statement outside the construct reads each temporary.
fn match_value_if(target: &Target, start: &str) -> Option<ValueIf> {
    let block = target.blocks.get(start)?;
    if block.opcode != "control_if_else" {
        return None;
    }
    let mut construct = BTreeSet::new();
    let mut temps = None;
    let branch = match_value_if_chain(target, start, &mut temps, &mut construct, 0)?;
    let temps = temps?;
    let after = block.next.clone()?;
    for temp in &temps {
        let outside = target
            .blocks
            .iter()
            .filter(|(id, block)| {
                !construct.contains(*id) && block_references_variable(block, temp)
            })
            .count();
        if outside != 1 || !chain_reads_variable(target, &after, temp, 8) {
            return None;
        }
    }
    Some(ValueIf {
        start: start.to_owned(),
        after: Some(after),
        temps,
        branch,
    })
}

fn match_value_if_chain(
    target: &Target,
    id: &str,
    temps: &mut Option<Vec<String>>,
    construct: &mut BTreeSet<Id>,
    depth: usize,
) -> Option<ValueIfBranch> {
    if depth > 32 {
        return None;
    }
    let block = target.blocks.get(id)?.clone();
    if block.opcode != "control_if_else" || !construct.insert(id.to_owned()) {
        return None;
    }
    let condition = block.inputs.get("CONDITION")?.clone();
    collect_reporters(target, Some(&condition), construct);
    let then_branch = match_value_if_branch(
        target,
        block.inputs.get("SUBSTACK")?,
        temps,
        construct,
        depth,
    )?;
    let else_branch = match_value_if_branch(
        target,
        block.inputs.get("SUBSTACK2")?,
        temps,
        construct,
        depth,
    )?;
    Some(ValueIfBranch::If {
        condition,
        then_branch: Box::new(then_branch),
        else_branch: Box::new(else_branch),
    })
}

/// Matches one branch of a value-position `if`: either a plain store chain into the
/// shared temporaries (or a nested `else if` chain), or ordinary statements followed by
/// the shared stores. A branch without the trailing stores is not a value branch.
fn match_value_if_branch(
    target: &Target,
    input: &Value,
    temps: &mut Option<Vec<String>>,
    construct: &mut BTreeSet<Id>,
    depth: usize,
) -> Option<ValueIfBranch> {
    let first = value_block_id(input)?;
    let block = target.blocks.get(&first)?.clone();
    if block.opcode == "control_if_else" && block.next.is_none() {
        return match_value_if_chain(target, &first, temps, construct, depth + 1);
    }
    let mut chain: Vec<(Id, Block)> = Vec::new();
    let mut cursor = Some(first.clone());
    while let Some(id) = cursor {
        if chain.len() >= 4096 {
            return None;
        }
        let block = target.blocks.get(&id)?.clone();
        cursor = block.next.clone();
        chain.push((id, block));
    }
    // The branch tail is the trailing run of stores into compiler temporaries.
    let mut store_start = chain.len();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    while store_start > 0 {
        let (_, block) = &chain[store_start - 1];
        if block.opcode != "data_setvariableto" {
            break;
        }
        let Some(raw) = field_text(block, "VARIABLE") else {
            break;
        };
        if !raw.starts_with("__heddle_tmp_") || !seen.insert(raw) {
            break;
        }
        store_start -= 1;
    }
    if store_start == chain.len() {
        // A branch with no tail expression has no shared store; keep the statement form.
        return None;
    }
    for (_, block) in &chain[..store_start] {
        if block.opcode == "data_setvariableto" {
            if let Some(raw) = field_text(block, "VARIABLE") {
                if seen.contains(&raw) {
                    return None;
                }
            }
        }
    }
    let mut stores = Vec::with_capacity(chain.len() - store_start);
    for (_, block) in &chain[store_start..] {
        let raw = field_text(block, "VARIABLE")?;
        let value = block.inputs.get("VALUE")?.clone();
        stores.push((raw, value));
    }
    let names: Vec<String> = stores.iter().map(|(raw, _)| raw.clone()).collect();
    match temps {
        Some(expected) if *expected != names => return None,
        Some(_) => {}
        None => *temps = Some(names),
    }
    collect_chain(target, &first, construct, 0);
    if store_start == 0 {
        return Some(ValueIfBranch::Store(stores));
    }
    Some(ValueIfBranch::Block {
        start: first,
        tail: chain[store_start].0.clone(),
        stores,
    })
}

/// Whether a branch tree contains a statement block before its tail expression.
fn branch_has_block(branch: &ValueIfBranch) -> bool {
    match branch {
        ValueIfBranch::Store(_) => false,
        ValueIfBranch::Block { .. } => true,
        ValueIfBranch::If {
            then_branch,
            else_branch,
            ..
        } => branch_has_block(then_branch) || branch_has_block(else_branch),
    }
}

/// Leading spaces for indentation level `level`.
fn pad(level: usize) -> String {
    "    ".repeat(level)
}

/// Inserts a statement separator when a tail rendered on its own line starts with a
/// token that would otherwise continue the previous statement: a call or index
/// postfix, or a binary operator. Leaves the buffer unchanged when the previous
/// line cannot be continued by that token.
fn terminate_before_tail(buffer: &mut String, tail: &str) {
    let tail = tail.trim_start();
    let postfix = tail.starts_with('(') || tail.starts_with('[');
    if !postfix && !starts_with_continuation_operator(tail) {
        return;
    }
    let Some(last) = buffer.lines().last() else {
        return;
    };
    let last = last.trim_end();
    if last.is_empty() || last.ends_with(';') || last.ends_with('{') {
        return;
    }
    let Some(end) = last.chars().last() else {
        return;
    };
    let expression_end = end.is_alphanumeric() || matches!(end, '_' | ')' | ']' | '}' | '"');
    if !expression_end {
        return;
    }
    // A lone `}` closes a block expression, which accepts an operator but not a
    // call or index postfix.
    if postfix && last == "}" {
        return;
    }
    if buffer.ends_with('\n') {
        buffer.pop();
    }
    buffer.push(';');
    buffer.push('\n');
}

/// Whether an expression beginning with `tail` would continue a preceding binary or
/// type-cast expression if no separator stood between them.
fn starts_with_continuation_operator(tail: &str) -> bool {
    const OPERATORS: [&str; 14] = [
        "..", "||", "&&", "==", "!=", "<=", ">=", "<", ">", "+", "-", "*", "/", "%",
    ];
    if OPERATORS.iter().any(|operator| tail.starts_with(operator)) {
        return true;
    }
    tail.strip_prefix("as").is_some_and(|rest| {
        rest.chars()
            .next()
            .is_none_or(|character| !(character.is_alphanumeric() || character == '_'))
    })
}

/// Number of `data_variable` reporter blocks that read a Scratch variable.
fn count_variable_reads(target: &Target, raw: &str) -> usize {
    target
        .blocks
        .values()
        .filter(|block| {
            block.opcode == "data_variable" && field_text(block, "VARIABLE").as_deref() == Some(raw)
        })
        .count()
}

/// Number of expression inputs of `block` that read `raw`, skipping statement substacks.
fn block_expression_variable_reads(
    target: &Target,
    block: &Block,
    raw: &str,
    depth: usize,
) -> usize {
    if depth == 0 {
        return 0;
    }
    block
        .inputs
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2"))
        .map(|(_, value)| value_expression_variable_reads(target, value, raw, depth - 1))
        .sum()
}

fn value_expression_variable_reads(
    target: &Target,
    value: &Value,
    raw: &str,
    depth: usize,
) -> usize {
    let Some(parts) = value.as_array() else {
        return 0;
    };
    let mut reads = 0;
    if parts.first().and_then(Value::as_u64) == Some(12)
        && parts.get(1).and_then(Value::as_str) == Some(raw)
    {
        reads += 1;
    }
    if matches!(parts.first().and_then(Value::as_u64), Some(1..=3)) {
        if let Some(id) = parts.get(1).and_then(Value::as_str) {
            if let Some(block) = target.blocks.get(id) {
                if block.opcode == "data_variable"
                    && field_text(block, "VARIABLE").as_deref() == Some(raw)
                {
                    reads += 1;
                } else {
                    reads += block_expression_variable_reads(target, block, raw, depth);
                }
            }
        }
    }
    reads
}

/// Whether a block subtree (following reporter inputs) reads a Scratch variable.
fn block_reads_variable(target: &Target, block: &Block, raw: &str, depth: usize) -> bool {
    if field_text(block, "VARIABLE").as_deref() == Some(raw) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    block
        .inputs
        .values()
        .any(|value| value_reads_variable_deep(target, value, raw, depth - 1))
}

/// Whether a statement chain starting at `first` reads a Scratch variable.
fn chain_reads_variable(target: &Target, first: &str, raw: &str, depth: usize) -> bool {
    let mut cursor = Some(first.to_owned());
    for _ in 0..4096 {
        let Some(id) = cursor else {
            return false;
        };
        let Some(block) = target.blocks.get(&id) else {
            return false;
        };
        if block_reads_variable(target, block, raw, depth) {
            return true;
        }
        cursor = block.next.clone();
    }
    false
}

fn value_reads_variable_deep(target: &Target, value: &Value, raw: &str, depth: usize) -> bool {
    if value_references_variable(value, raw) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let Some(parts) = value.as_array() else {
        return false;
    };
    if !matches!(parts.first().and_then(Value::as_u64), Some(1..=3)) {
        return false;
    }
    parts
        .get(1)
        .and_then(Value::as_str)
        .and_then(|id| target.blocks.get(id))
        .is_some_and(|block| block_reads_variable(target, block, raw, depth - 1))
}

/// Finds lowered `contains` row scans that match codegen's exact shape.
fn detect_row_scans(target: &Target, groups: &[PackedGroup]) -> Vec<RowScan> {
    let mut scans = Vec::new();
    for (id, block) in &target.blocks {
        if let Some(scan) = match_row_scan(target, groups, id, block) {
            scans.push(scan);
        }
    }
    scans.sort_by(|left, right| left.start.cmp(&right.start));
    scans
}

/// Matches one init/found, init/index, repeat sequence against `lower_packed_contains`.
fn match_row_scan(
    target: &Target,
    groups: &[PackedGroup],
    start_id: &Id,
    start: &Block,
) -> Option<RowScan> {
    if start.opcode != "data_setvariableto" {
        return None;
    }
    let found = field_text(start, "VARIABLE")?;
    if !is_scan_temp(&found) {
        return None;
    }
    if start.inputs.get("VALUE").and_then(literal_bool) != Some(false) {
        return None;
    }

    let init_index_id = start.next.as_ref()?;
    let init_index = target.blocks.get(init_index_id)?;
    if init_index.opcode != "data_setvariableto" {
        return None;
    }
    let index = field_text(init_index, "VARIABLE")?;
    if !is_scan_temp(&index) || index == found {
        return None;
    }
    if init_index.inputs.get("VALUE").and_then(literal_index) != Some(1.0) {
        return None;
    }

    let repeat_id = init_index.next.as_ref()?;
    let repeat = target.blocks.get(repeat_id)?;
    if repeat.opcode != "control_repeat" {
        return None;
    }
    let length_id = block_ref_id(repeat.inputs.get("TIMES")?)?;
    let length = target.blocks.get(length_id)?;
    if length.opcode != "data_lengthoflist" {
        return None;
    }
    let first_column = field_text(length, "LIST")?;
    let group_index = groups.iter().position(|group| {
        group
            .columns
            .first()
            .is_some_and(|column| column.scratch == first_column)
    })?;
    let group = &groups[group_index];

    let if_id = block_ref_id(repeat.inputs.get("SUBSTACK")?)?;
    let if_block = target.blocks.get(if_id)?;
    if if_block.opcode != "control_if" {
        return None;
    }

    let change_id = if_block.next.as_ref()?;
    let change = target.blocks.get(change_id)?;
    if change.opcode != "data_changevariableby"
        || change.next.is_some()
        || field_text(change, "VARIABLE").as_deref() != Some(index.as_str())
        || change.inputs.get("VALUE").and_then(literal_index) != Some(1.0)
    {
        return None;
    }

    let then_id = block_ref_id(if_block.inputs.get("SUBSTACK")?)?;
    let then_block = target.blocks.get(then_id)?;
    if then_block.opcode != "data_setvariableto"
        || then_block.next.is_some()
        || field_text(then_block, "VARIABLE").as_deref() != Some(found.as_str())
        || then_block.inputs.get("VALUE").and_then(literal_bool) != Some(true)
    {
        return None;
    }

    let leaves = condition_leaves(target, if_block.inputs.get("CONDITION")?)?;
    if leaves.len() != group.columns.len() {
        return None;
    }
    let mut values = Vec::with_capacity(leaves.len());
    for (leaf, column) in leaves.iter().zip(&group.columns) {
        let item_id = block_ref_id(leaf.inputs.get("OPERAND1")?)?;
        let item = target.blocks.get(item_id)?;
        if item.opcode != "data_itemoflist"
            || field_text(item, "LIST").as_deref() != Some(column.scratch.as_str())
        {
            return None;
        }
        let index_read_id = block_ref_id(item.inputs.get("INDEX")?)?;
        let index_read = target.blocks.get(index_read_id)?;
        if index_read.opcode != "data_variable"
            || field_text(index_read, "VARIABLE").as_deref() != Some(index.as_str())
        {
            return None;
        }
        values.push(leaf.inputs.get("OPERAND2")?.clone());
    }

    Some(RowScan {
        start: start_id.clone(),
        after: repeat.next.clone(),
        found,
        index,
        group: group_index,
        values,
    })
}

/// Flattens a left-deep `and` chain of equalities into declaration order.
fn condition_leaves<'a>(target: &'a Target, value: &Value) -> Option<Vec<&'a Block>> {
    let mut leaves = Vec::new();
    collect_left_deep_equals(target, value, &mut leaves, 64)?;
    (!leaves.is_empty()).then_some(leaves)
}

fn collect_left_deep_equals<'a>(
    target: &'a Target,
    value: &Value,
    out: &mut Vec<&'a Block>,
    depth: usize,
) -> Option<()> {
    if depth == 0 {
        return None;
    }
    let id = block_ref_id(value)?;
    let block = target.blocks.get(id)?;
    match block.opcode.as_str() {
        "operator_and" => {
            collect_left_deep_equals(target, block.inputs.get("OPERAND1")?, out, depth - 1)?;
            let right_id = block_ref_id(block.inputs.get("OPERAND2")?)?;
            let right = target.blocks.get(right_id)?;
            if right.opcode != "operator_equals" {
                return None;
            }
            out.push(right);
            Some(())
        }
        "operator_equals" => {
            out.push(block);
            Some(())
        }
        _ => None,
    }
}

/// Whether a block copies a flattened struct parameter argument into its local copy.
fn is_param_copy_block(target: &Target, block: &Block, names: &BTreeSet<&str>) -> bool {
    if block.opcode != "data_setvariableto" {
        return false;
    }
    let Some(variable) = field_text(block, "VARIABLE") else {
        return false;
    };
    let Some(value_id) = block.inputs.get("VALUE").and_then(block_ref_id) else {
        return false;
    };
    let Some(value) = target.blocks.get(value_id) else {
        return false;
    };
    if !matches!(
        value.opcode.as_str(),
        "argument_reporter_string_number" | "argument_reporter_boolean"
    ) {
        return false;
    }
    let Some(argument) = field_text(value, "VALUE") else {
        return false;
    };
    names.contains(argument.as_str())
        && (variable == argument
            || variable
                .strip_prefix(&argument)
                .is_some_and(|rest| rest.starts_with('$')))
}

fn block_ref_id(value: &Value) -> Option<&str> {
    let parts = value.as_array()?;
    let kind = parts.first()?.as_u64()?;
    if kind != 2 && kind != 3 {
        return None;
    }
    parts.get(1)?.as_str()
}

fn is_scan_temp(name: &str) -> bool {
    name.strip_prefix("__heddle_tmp_").is_some_and(|rest| {
        !rest.is_empty() && rest.chars().all(|character| character.is_ascii_digit())
    })
}

/// Procedures with struct parameters or struct returns, reconstructed from their
/// prototype mutation and return-slot variables.
fn detect_struct_fns(target: &Target) -> Vec<StructFn> {
    let mut defined: BTreeSet<String> = BTreeSet::new();
    for block in target.blocks.values() {
        if block.opcode != "procedures_definition" {
            continue;
        }
        if let Some(proto_id) = block
            .inputs
            .get("custom_block")
            .and_then(Value::as_array)
            .and_then(|parts| parts.get(1))
            .and_then(Value::as_str)
        {
            defined.insert(proto_id.to_owned());
        }
    }

    let mut fns = Vec::new();
    for (id, block) in &target.blocks {
        if block.opcode != "procedures_prototype" || !defined.contains(id) {
            continue;
        }
        let Some(mutation) = &block.mutation else {
            continue;
        };
        let proccode = mutation
            .get("proccode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let name = proccode.split_whitespace().next().unwrap_or("").to_owned();
        if name.is_empty() {
            continue;
        }
        let argumentnames: Vec<String> = mutation
            .get("argumentnames")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let argumentids: Vec<String> = mutation
            .get("argumentids")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let specs: Vec<&str> = proccode.split_whitespace().skip(1).collect();

        let mut params: Vec<FnParam> = Vec::new();
        let mut param_error = false;
        let mut index = 0;
        let mut param_names: BTreeSet<String> = BTreeSet::new();
        while index < argumentnames.len() {
            let raw = &argumentnames[index];
            let is_bool = specs.get(index).copied() == Some("%b");
            if let Some((base, _)) = raw.split_once('.') {
                if !param_names.insert(base.to_owned()) {
                    param_error = true;
                    break;
                }
                let mut fields: Vec<StructField> = Vec::new();
                let mut leaves: Vec<FnLeaf> = Vec::new();
                let mut cursor = index;
                while cursor < argumentnames.len() {
                    let current = &argumentnames[cursor];
                    let Some((base_now, leaf_now)) = current.split_once('.') else {
                        break;
                    };
                    if base_now != base {
                        break;
                    }
                    if leaf_now.is_empty() || leaf_now.split('.').any(str::is_empty) {
                        param_error = true;
                        break;
                    }
                    let bool_leaf = specs.get(cursor).copied() == Some("%b");
                    let ty = fn_param_type(
                        target,
                        current,
                        bool_leaf,
                        &proccode,
                        argumentids.get(cursor).map(String::as_str),
                    );
                    let path: Vec<String> = leaf_now.split('.').map(ident).collect();
                    if insert_field(&mut fields, &path, ty).is_none() {
                        param_error = true;
                        break;
                    }
                    leaves.push(FnLeaf {
                        scratch: current.clone(),
                        path,
                        ty,
                    });
                    cursor += 1;
                }
                if param_error {
                    break;
                }
                params.push(FnParam {
                    name: base.to_owned(),
                    ty: FnParamTy::Struct {
                        ident: String::new(),
                        fields,
                        leaves,
                    },
                });
                index = cursor;
            } else {
                if !param_names.insert(raw.clone()) {
                    param_error = true;
                    break;
                }
                let ty = fn_scalar_param_type(
                    target,
                    raw,
                    is_bool,
                    &proccode,
                    argumentids.get(index).map(String::as_str),
                );
                params.push(FnParam {
                    name: raw.clone(),
                    ty: FnParamTy::Scalar(ty),
                });
                index += 1;
            }
        }
        if param_error {
            continue;
        }

        let known_text = known_param_text(target, &params);
        let ret_prefix = format!("{name}$ret.");
        let mut ret_columns: Vec<PackedColumn> = Vec::new();
        for (variable, _) in target.variables.values() {
            let Some(rest) = variable.strip_prefix(&ret_prefix) else {
                continue;
            };
            if rest.is_empty() || rest.split('.').any(str::is_empty) {
                continue;
            }
            ret_columns.push(PackedColumn {
                scratch: variable.clone(),
                path: rest.split('.').map(ident).collect(),
                ty: return_slot_type(target, variable, &known_text),
            });
        }
        ret_columns.sort_by(|left, right| left.path.cmp(&right.path));
        let mut ret_error = false;
        let mut seen_ret: BTreeSet<Vec<String>> = BTreeSet::new();
        for column in &ret_columns {
            if !seen_ret.insert(column.path.clone()) {
                ret_error = true;
            }
        }
        let ret_struct = if ret_columns.is_empty() || ret_error {
            None
        } else {
            struct_shape(&ret_columns).map(|fields| FnReturn::Struct {
                ident: String::new(),
                fields,
                leaves: ret_columns
                    .iter()
                    .map(|column| FnLeaf {
                        scratch: column.scratch.clone(),
                        path: column.path.clone(),
                        ty: column.ty,
                    })
                    .collect(),
            })
        };
        if !ret_columns.is_empty() && ret_struct.is_none() {
            continue; // return-slot leaves do not form a valid struct: leave flat
        }
        let has_scalar_ret = ret_struct.is_none()
            && target
                .variables
                .values()
                .any(|(variable, _)| variable == &format!("{name}$ret"));
        let ret = if let Some(ret) = ret_struct {
            Some(ret)
        } else if has_scalar_ret {
            let ret_var = format!("{name}$ret");
            Some(FnReturn::Scalar(return_slot_type(
                target,
                &ret_var,
                &known_text,
            )))
        } else {
            None
        };
        fns.push(StructFn {
            name,
            proccode,
            params,
            ret,
            argumentnames,
        });
    }
    fns.sort_by(|left, right| left.name.cmp(&right.name));
    fns
}

fn fn_param_type(
    target: &Target,
    name: &str,
    is_bool: bool,
    proccode: &str,
    arg_id: Option<&str>,
) -> &'static str {
    if is_bool {
        return "bool";
    }
    if variable_type(target, name) == "str"
        || variable_used_as_text(target, name)
        || variable_text_evidence(target, name, &BTreeSet::new(), 4)
    {
        return "str";
    }
    if arg_id.is_some_and(|arg_id| call_input_is_text(target, proccode, arg_id)) {
        return "str";
    }
    "f64"
}

fn fn_scalar_param_type(
    target: &Target,
    name: &str,
    is_bool: bool,
    proccode: &str,
    arg_id: Option<&str>,
) -> &'static str {
    if is_bool {
        return "bool";
    }
    if variable_type(target, name) == "str"
        || variable_used_as_text(target, name)
        || argument_reporter_used_as_text(target, name)
        || variable_text_evidence(target, name, &BTreeSet::new(), 4)
    {
        return "str";
    }
    if arg_id.is_some_and(|arg_id| call_input_is_text(target, proccode, arg_id)) {
        return "str";
    }
    "f64"
}

/// Whether any call to `proccode` passes a text expression for `arg_id`.
fn call_input_is_text(target: &Target, proccode: &str, arg_id: &str) -> bool {
    target.blocks.values().any(|block| {
        block.opcode == "procedures_call"
            && block
                .mutation
                .as_ref()
                .and_then(|mutation| mutation.get("proccode"))
                .and_then(Value::as_str)
                == Some(proccode)
            && block
                .inputs
                .get(arg_id)
                .is_some_and(|value| value_is_text_known(target, value, &BTreeSet::new(), 4))
    })
}

/// The text-typed names visible in a procedure from its inferred parameters.
fn known_param_text(target: &Target, params: &[FnParam]) -> BTreeSet<String> {
    let mut known = BTreeSet::new();
    for param in params {
        match &param.ty {
            FnParamTy::Scalar(ty) if *ty == "str" => {
                known.insert(param.name.clone());
            }
            FnParamTy::Struct { leaves, .. } => {
                for leaf in leaves.iter().filter(|leaf| leaf.ty == "str") {
                    known.insert(leaf.scratch.clone());
                    for (variable, _) in target.variables.values() {
                        if variable == &leaf.scratch
                            || variable
                                .strip_prefix(&leaf.scratch)
                                .is_some_and(|rest| rest.starts_with('$'))
                        {
                            known.insert(variable.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    known
}

fn return_slot_type(target: &Target, name: &str, known_text: &BTreeSet<String>) -> &'static str {
    if variable_is_boolean(target, name, 4) {
        return "bool";
    }
    if variable_is_text(target, name)
        || variable_used_as_text(target, name)
        || variable_text_evidence(target, name, known_text, 4)
    {
        return "str";
    }
    "f64"
}

fn variable_used_as_text(target: &Target, name: &str) -> bool {
    for block in target.blocks.values() {
        let inputs: &[&str] = match block.opcode.as_str() {
            "operator_join" => &["STRING1", "STRING2"],
            "operator_letter_of" | "operator_length" => &["STRING"],
            _ => continue,
        };
        for input in inputs {
            let Some(id) = block.inputs.get(*input).and_then(block_ref_id) else {
                continue;
            };
            if let Some(read) = target.blocks.get(id) {
                if read.opcode == "data_variable"
                    && field_text(read, "VARIABLE").as_deref() == Some(name)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn argument_reporter_used_as_text(target: &Target, name: &str) -> bool {
    for block in target.blocks.values() {
        let inputs: &[&str] = match block.opcode.as_str() {
            "operator_join" => &["STRING1", "STRING2"],
            "operator_letter_of" | "operator_length" => &["STRING"],
            _ => continue,
        };
        for input in inputs {
            let Some(id) = block.inputs.get(*input).and_then(block_ref_id) else {
                continue;
            };
            if let Some(read) = target.blocks.get(id) {
                if read.opcode == "argument_reporter_string_number"
                    && field_text(read, "VALUE").as_deref() == Some(name)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn value_is_text_known(
    target: &Target,
    value: &Value,
    known_text: &BTreeSet<String>,
    depth: usize,
) -> bool {
    if is_text_input(value) {
        return true;
    }
    block_ref_id(value).is_some_and(|id| block_is_text_known(target, id, known_text, depth))
}

fn block_is_text_known(
    target: &Target,
    id: &str,
    known_text: &BTreeSet<String>,
    depth: usize,
) -> bool {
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
            variable_text_evidence(target, &name, known_text, depth - 1)
        }
        "argument_reporter_string_number" => {
            let name = field_text(block, "VALUE").unwrap_or_default();
            known_text.contains(&name)
        }
        _ => false,
    }
}

fn variable_text_evidence(
    target: &Target,
    name: &str,
    known_text: &BTreeSet<String>,
    depth: usize,
) -> bool {
    if known_text.contains(name) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    if variable_used_as_text(target, name) {
        return true;
    }
    if target
        .variables
        .values()
        .any(|(variable, value)| variable == name && !numeric(value))
    {
        return true;
    }
    target.blocks.values().any(|block| {
        block.opcode == "data_setvariableto"
            && field_text(block, "VARIABLE").as_deref() == Some(name)
            && block
                .inputs
                .get("VALUE")
                .is_some_and(|value| value_is_text_known(target, value, known_text, depth - 1))
    })
}

fn assign_struct_fn_names(
    fns: &mut [StructFn],
    used: &mut BTreeSet<String>,
    types_by_shape: &mut BTreeMap<String, (String, Vec<StructField>)>,
    type_fields: &mut BTreeMap<String, Vec<StructField>>,
    preferred_returns: &BTreeMap<String, String>,
) {
    for function in fns.iter_mut() {
        let fn_prefix = pascal(&function.name);
        for param in &mut function.params {
            let param_name = param.name.clone();
            if let FnParamTy::Struct { ident, fields, .. } = &mut param.ty {
                let prefix = pascal(&param_name);
                assign_fn_struct_type(ident, fields, &prefix, used, types_by_shape, type_fields);
            }
        }
        if let Some(FnReturn::Struct { ident, fields, .. }) = &mut function.ret {
            canonicalize_struct_fields(fields);
            let key = struct_shape_key(fields);
            if let Some(preferred) = preferred_returns.get(&function.proccode) {
                if let Some(existing_fields) = type_fields.get(preferred) {
                    if struct_shape_key(existing_fields) == key {
                        *ident = preferred.clone();
                        *fields = existing_fields.clone();
                        continue;
                    }
                }
            }
            let prefix = format!("{fn_prefix}Ret");
            assign_fn_struct_type(ident, fields, &prefix, used, types_by_shape, type_fields);
        }
    }
}

/// Destination struct-variable type of each struct-returning procedure's call sites,
/// when every whole-struct destination agrees on one type.
fn preferred_fn_return_types(
    target: &Target,
    fns: &[StructFn],
    vars: &[StructVar],
) -> BTreeMap<String, String> {
    let mut owner: BTreeMap<String, String> = BTreeMap::new();
    for var in vars {
        for leaf in &var.leaves {
            owner.insert(leaf.scratch.clone(), var.struct_ident.clone());
        }
    }
    let mut preferred: BTreeMap<String, String> = BTreeMap::new();
    for function in fns {
        let Some(FnReturn::Struct { leaves, .. }) = &function.ret else {
            continue;
        };
        for (start_id, block) in &target.blocks {
            if block.opcode != "procedures_call" {
                continue;
            }
            let proccode = block
                .mutation
                .as_ref()
                .and_then(|mutation| mutation.get("proccode"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if proccode != function.proccode {
                continue;
            }
            let Some(destination) = call_destination_type(target, start_id, leaves, &owner) else {
                continue;
            };
            match preferred.get(&function.proccode) {
                Some(existing) if existing != &destination => {
                    preferred.remove(&function.proccode);
                    break;
                }
                Some(_) => {}
                None => {
                    preferred.insert(function.proccode.clone(), destination);
                }
            }
        }
    }
    preferred
}

/// The struct-variable type a struct-returning call writes into, if it is one whole-struct
/// assignment (`call$N` copies, `__heddle_tmp_N` copies, then destination leaf writes).
fn call_destination_type(
    target: &Target,
    call_id: &str,
    leaves: &[FnLeaf],
    owner: &BTreeMap<String, String>,
) -> Option<String> {
    let mut cursor = target.blocks.get(call_id)?.next.clone();
    let mut call_temps: BTreeMap<String, ()> = BTreeMap::new();
    for _ in 0..leaves.len() {
        let id = cursor?;
        let block = target.blocks.get(&id)?;
        if block.opcode != "data_setvariableto" {
            return None;
        }
        let var = field_text(block, "VARIABLE")?;
        if !var.starts_with("call$") {
            return None;
        }
        let value_id = block.inputs.get("VALUE").and_then(block_ref_id)?;
        let read = target.blocks.get(value_id)?;
        if read.opcode != "data_variable" {
            return None;
        }
        let ret_name = field_text(read, "VARIABLE")?;
        if !leaves.iter().any(|leaf| leaf.scratch == ret_name) {
            return None;
        }
        call_temps.insert(var, ());
        cursor = block.next.clone();
    }
    let mut temp_count = 0;
    while temp_count < call_temps.len() {
        let id = cursor.clone()?;
        let block = target.blocks.get(&id)?;
        if block.opcode != "data_setvariableto" {
            return None;
        }
        let var = field_text(block, "VARIABLE")?;
        if !var.starts_with("__heddle_tmp_") {
            return None;
        }
        let value_id = block.inputs.get("VALUE").and_then(block_ref_id)?;
        let read = target.blocks.get(value_id)?;
        if read.opcode != "data_variable" {
            return None;
        }
        let source = field_text(read, "VARIABLE")?;
        if !call_temps.contains_key(&source) {
            return None;
        }
        temp_count += 1;
        cursor = block.next.clone();
    }
    let mut destination: Option<String> = None;
    let mut dest_count = 0;
    while dest_count < call_temps.len() {
        let id = cursor.clone()?;
        let block = target.blocks.get(&id)?;
        if block.opcode != "data_setvariableto" {
            return None;
        }
        let var = field_text(block, "VARIABLE")?;
        let destination_type = owner.get(&var)?.clone();
        match &destination {
            Some(existing) if existing != &destination_type => return None,
            Some(_) => {}
            None => destination = Some(destination_type),
        }
        dest_count += 1;
        cursor = block.next.clone();
    }
    destination
}

fn assign_fn_struct_type(
    ident: &mut String,
    fields: &mut Vec<StructField>,
    prefix: &str,
    used: &mut BTreeSet<String>,
    types_by_shape: &mut BTreeMap<String, (String, Vec<StructField>)>,
    type_fields: &mut BTreeMap<String, Vec<StructField>>,
) {
    canonicalize_struct_fields(fields);
    let key = struct_shape_key(fields);
    if let Some((existing_ident, existing_fields)) = types_by_shape.get(&key) {
        *ident = existing_ident.clone();
        *fields = existing_fields.clone();
        return;
    }
    *ident = unique_struct_name(prefix, used);
    assign_nested_var_names(fields, prefix, used);
    insert_shape_type(ident, fields, types_by_shape, type_fields);
}

/// Records a type and its nested struct types for structural reuse by functions.
fn insert_shape_type(
    ident: &str,
    fields: &[StructField],
    types_by_shape: &mut BTreeMap<String, (String, Vec<StructField>)>,
    type_fields: &mut BTreeMap<String, Vec<StructField>>,
) {
    if !ident.is_empty() {
        type_fields.insert(ident.to_owned(), fields.to_vec());
        types_by_shape
            .entry(struct_shape_key(fields))
            .or_insert_with(|| (ident.to_owned(), fields.to_vec()));
    }
    for field in fields {
        if let StructTy::Struct { ident, fields } = &field.ty {
            insert_shape_type(ident, fields, types_by_shape, type_fields);
        }
    }
}

/// Canonical field order for a reconstructed struct type: sorted by field name.
fn canonicalize_struct_fields(fields: &mut [StructField]) {
    fields.sort_by(|left, right| left.name.cmp(&right.name));
    for field in fields.iter_mut() {
        if let StructTy::Struct {
            fields: children, ..
        } = &mut field.ty
        {
            canonicalize_struct_fields(children);
        }
    }
}

/// An order-insensitive structural signature of a struct type.
fn struct_shape_key(fields: &[StructField]) -> String {
    let mut parts: Vec<String> = fields
        .iter()
        .map(|field| match &field.ty {
            StructTy::Scalar(ty) => format!("{}:{ty}", field.name),
            StructTy::Struct {
                fields: children, ..
            } => {
                format!("{}:{{{}}}", field.name, struct_shape_key(children))
            }
        })
        .collect();
    parts.sort();
    parts.join(",")
}

/// Actual Scratch copy-variable names for flattened struct parameters, mapped to their
/// source field expression. Codegen renames duplicates with a `$N` suffix, so the copy is
/// found through the argument reporter it reads from.
fn fn_param_copy_names(target: &Target, fns: &[StructFn]) -> BTreeMap<String, String> {
    let mut by_arg: BTreeMap<String, String> = BTreeMap::new();
    for function in fns {
        for param in &function.params {
            if let FnParamTy::Struct { leaves, .. } = &param.ty {
                let base = ident(&param.name);
                for leaf in leaves {
                    by_arg.insert(
                        leaf.scratch.clone(),
                        format!("{base}.{}", leaf.path.join(".")),
                    );
                }
            }
        }
    }
    let mut copies = BTreeMap::new();
    for block in target.blocks.values() {
        if block.opcode != "data_setvariableto" {
            continue;
        }
        let Some(variable) = field_text(block, "VARIABLE") else {
            continue;
        };
        let Some(value_id) = block.inputs.get("VALUE").and_then(block_ref_id) else {
            continue;
        };
        let Some(value) = target.blocks.get(value_id) else {
            continue;
        };
        if !matches!(
            value.opcode.as_str(),
            "argument_reporter_string_number" | "argument_reporter_boolean"
        ) {
            continue;
        }
        let Some(argument) = field_text(value, "VALUE") else {
            continue;
        };
        let matches_variable = variable == argument
            || variable
                .strip_prefix(&argument)
                .is_some_and(|rest| rest.starts_with('$'));
        if matches_variable {
            if let Some(expression) = by_arg.get(&argument) {
                copies.insert(variable, expression.clone());
            }
        }
    }
    copies
}

fn apply_fn_names(names: &mut BTreeMap<String, String>, fns: &[StructFn]) {
    for function in fns {
        for param in &function.params {
            if let FnParamTy::Struct { leaves, .. } = &param.ty {
                let base = ident(&param.name);
                for leaf in leaves {
                    names.insert(
                        leaf.scratch.clone(),
                        format!("{base}.{}", leaf.path.join(".")),
                    );
                }
            }
        }
    }
}

/// Scalarised struct variables reconstructed from per-leaf Scratch variables.
///
/// A group is reconstructed only when the evidence is unambiguous: every variable
/// shares a `base.` prefix with a non-empty field path, no scalar variable already owns
/// the base name, two leaves do not collide after identifier sanitisation, and the leaf
/// set forms one valid struct tree. When every field path appears the same number of
/// times, codegen's `$N`-suffixed duplicates split into one struct variable per
/// occurrence in suffix order. Anything else stays a set of separate variables.
fn detect_struct_vars(target: &Target) -> Vec<StructVar> {
    // A struct parameter's leaves are Scratch procedure arguments and the compiler's
    // per-leaf copies. Those exact variables are not one source variable, so they stay
    // out of struct-variable reconstruction; a local that happens to share the base
    // (renamed by codegen with a `$N` suffix) still reconstructs.
    let mut argument_names: BTreeSet<String> = BTreeSet::new();
    for block in target.blocks.values() {
        if block.opcode != "procedures_prototype" {
            continue;
        }
        let Some(names) = block
            .mutation
            .as_ref()
            .and_then(|mutation| mutation.get("argumentnames"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Ok(names) = serde_json::from_str::<Vec<String>>(names) else {
            continue;
        };
        for name in names {
            argument_names.insert(name);
        }
    }
    let mut copy_vars: BTreeSet<String> = BTreeSet::new();
    for block in target.blocks.values() {
        if block.opcode != "data_setvariableto" {
            continue;
        }
        let Some(variable) = field_text(block, "VARIABLE") else {
            continue;
        };
        let Some(value_id) = block.inputs.get("VALUE").and_then(block_ref_id) else {
            continue;
        };
        let Some(value) = target.blocks.get(value_id) else {
            continue;
        };
        if !matches!(
            value.opcode.as_str(),
            "argument_reporter_string_number" | "argument_reporter_boolean"
        ) {
            continue;
        }
        let Some(argument) = field_text(value, "VALUE") else {
            continue;
        };
        if variable == argument
            || variable
                .strip_prefix(&argument)
                .is_some_and(|rest| rest.starts_with('$'))
        {
            copy_vars.insert(variable);
        }
    }
    let mut plain: BTreeSet<&str> = BTreeSet::new();
    for (name, _) in target.variables.values() {
        if !name.contains('.') {
            plain.insert(name.as_str());
        }
    }
    let mut by_base: BTreeMap<String, Vec<(String, String, u64)>> = BTreeMap::new();
    for (name, _) in target.variables.values() {
        if hidden(name) || argument_names.contains(name) || copy_vars.contains(name) {
            continue;
        }
        let Some((base, leaf)) = name.split_once('.') else {
            continue;
        };
        if base.is_empty() || leaf.is_empty() || base.contains('.') {
            continue;
        }
        if hidden(base) {
            continue;
        }
        let suffix = copy_suffix_number(leaf).unwrap_or(0);
        let leaf = strip_copy_suffix(leaf);
        if leaf.split('.').any(str::is_empty) {
            continue;
        }
        by_base
            .entry(base.to_owned())
            .or_default()
            .push((name.clone(), leaf.to_owned(), suffix));
    }

    let mut vars = Vec::new();
    for (base, columns) in by_base {
        if plain.contains(base.as_str()) {
            continue; // a scalar variable already owns the base name: ambiguous
        }

        let mut by_leaf: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
        for (scratch, leaf, suffix) in columns {
            by_leaf.entry(leaf).or_default().push((scratch, suffix));
        }
        let mut counts: BTreeSet<usize> = BTreeSet::new();
        let mut ordered_by_suffix = true;
        for items in by_leaf.values_mut() {
            items.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
            if items.windows(2).any(|pair| pair[0].1 == pair[1].1) {
                ordered_by_suffix = false;
                break;
            }
            counts.insert(items.len());
        }
        if !ordered_by_suffix || counts.len() != 1 {
            continue; // leaves disagree on occurrence count or suffix: ambiguous
        }
        let instances = counts.iter().next().copied().unwrap_or(0);
        if instances == 0 {
            continue;
        }
        let mut groups: Vec<Vec<(String, String)>> = vec![Vec::new(); instances];
        for (leaf, items) in by_leaf {
            for (ordinal, (scratch, _)) in items.into_iter().enumerate() {
                groups[ordinal].push((scratch, leaf.clone()));
            }
        }
        for (ordinal, group) in groups.into_iter().enumerate() {
            let mut parsed = Vec::with_capacity(group.len());
            for (scratch, leaf) in group {
                let path: Vec<String> = leaf.split('.').map(ident).collect();
                parsed.push(PackedColumn {
                    scratch: scratch.clone(),
                    path,
                    ty: variable_type(target, &scratch),
                });
            }
            parsed.sort_by(|left, right| left.path.cmp(&right.path));
            let Some(fields) = struct_shape(&parsed) else {
                continue;
            };
            let leaves = parsed
                .iter()
                .map(|column| StructVarLeaf {
                    scratch: column.scratch.clone(),
                    path: column.path.clone(),
                    ty: column.ty,
                })
                .collect();
            let base = if ordinal == 0 {
                base.clone()
            } else {
                format!("{base}${}", ordinal + 1)
            };
            vars.push(StructVar {
                base,
                struct_ident: String::new(),
                fields,
                leaves,
            });
        }
    }
    vars
}

/// The declared type of a Scratch variable, inferred from assignments and initial value.
fn variable_type(target: &Target, name: &str) -> &'static str {
    if variable_is_boolean(target, name, 8) {
        return "bool";
    }
    let value = target
        .variables
        .values()
        .find(|(variable, _)| variable == name)
        .map(|(_, value)| value);
    let text = variable_is_text(target, name) || value.is_some_and(|value| !numeric(value));
    if text { "str" } else { "f64" }
}

/// Gives each reconstructed struct variable and its nested structs unique type names.
fn assign_struct_var_names(vars: &mut [StructVar], used: &mut BTreeSet<String>) {
    for var in vars.iter_mut() {
        let prefix = pascal(&var.base);
        var.struct_ident = unique_struct_name(&prefix, used);
        assign_nested_var_names(&mut var.fields, &prefix, used);
    }
}

fn assign_nested_var_names(fields: &mut [StructField], prefix: &str, used: &mut BTreeSet<String>) {
    for field in fields {
        if let StructTy::Struct {
            ident,
            fields: children,
        } = &mut field.ty
        {
            let next_prefix = format!("{prefix}{}", pascal(&field.name));
            *ident = unique_struct_name(&next_prefix, used);
            assign_nested_var_names(children, &next_prefix, used);
        }
    }
}

/// Renders one `.{ ... }` literal for a struct variable declaration.
fn render_struct_var_literal(
    fields: &[StructField],
    initial: &BTreeMap<Vec<String>, String>,
    prefix: &mut Vec<String>,
) -> String {
    let mut parts = Vec::with_capacity(fields.len());
    for field in fields {
        prefix.push(field.name.clone());
        let rendered = match &field.ty {
            StructTy::Scalar(_) => initial
                .get(prefix)
                .cloned()
                .unwrap_or_else(|| "0".to_owned()),
            StructTy::Struct {
                fields: children, ..
            } => render_struct_var_literal(children, initial, prefix),
        };
        prefix.pop();
        parts.push(format!("{}: {rendered}", field.name));
    }
    format!(".{{ {} }}", parts.join(", "))
}

/// Scratch variables inferred to be boolean, by their Scratch names.
fn collect_bool_vars(target: &Target) -> BTreeSet<String> {
    let mut candidates: BTreeSet<String> = target
        .variables
        .values()
        .map(|(name, _)| name.clone())
        .collect();
    for block in target.blocks.values() {
        if let Some(name) = field_text(block, "VARIABLE") {
            candidates.insert(name);
        }
    }
    candidates
        .into_iter()
        .filter(|name| !hidden(name) && variable_is_boolean(target, name, 8))
        .collect()
}

/// Groups of Scratch lists that codegen emitted for one `list<Struct>`.
///
/// A group is only reconstructed when the evidence is unambiguous: at least two empty
/// lists share a `base.` prefix, every `add to list` over them appears as one complete
/// run that appends each field once, and every `delete all` clears the whole group.
/// Anything else stays a set of scalar lists, exactly as the decompiler treated it before.
fn detect_packed(target: &Target) -> Vec<PackedGroup> {
    let mut by_base: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (name, items) in target.lists.values() {
        if !items.is_empty() {
            continue;
        }
        let Some((base, leaf)) = name.split_once('.') else {
            continue;
        };
        if base.is_empty() || leaf.is_empty() || base.contains('.') {
            continue;
        }
        if leaf.split('.').any(str::is_empty) {
            continue;
        }
        by_base
            .entry(base.to_owned())
            .or_default()
            .push((name.clone(), leaf.to_owned()));
    }

    let mut groups = Vec::new();
    for (base, columns) in by_base {
        let mut leaves: Vec<&str> = columns.iter().map(|(_, leaf)| leaf.as_str()).collect();
        leaves.sort_unstable();
        leaves.dedup();
        if leaves.len() != columns.len() {
            continue; // two columns claim the same field path: ambiguous
        }
        let Some(order) = add_order(target, &columns) else {
            continue;
        };
        if !deletealls_complete(target, &columns) {
            continue;
        }
        if !deletes_complete(target, &columns) {
            continue;
        }
        let by_scratch: BTreeMap<&str, &str> = columns
            .iter()
            .map(|(scratch, leaf)| (scratch.as_str(), leaf.as_str()))
            .collect();
        let columns: Vec<PackedColumn> = order
            .iter()
            .map(|scratch| PackedColumn {
                scratch: scratch.clone(),
                path: by_scratch[scratch.as_str()].split('.').map(ident).collect(),
                ty: column_type(target, scratch),
            })
            .collect();
        let Some(fields) = struct_shape(&columns) else {
            continue; // duplicate sibling names or a field that is also a struct
        };
        groups.push(PackedGroup {
            base,
            struct_ident: String::new(),
            columns,
            fields,
        });
    }
    groups
}

/// Builds the nested field tree from leaf columns, preserving column order.
///
/// Returns `None` when a path is empty, two siblings sanitise to the same identifier,
/// or one field is both a leaf and a nested struct.
fn struct_shape(columns: &[PackedColumn]) -> Option<Vec<StructField>> {
    let mut fields = Vec::new();
    for column in columns {
        insert_field(&mut fields, &column.path, column.ty)?;
    }
    Some(fields)
}

fn insert_field(fields: &mut Vec<StructField>, path: &[String], ty: &'static str) -> Option<()> {
    let (first, rest) = path.split_first()?;
    if rest.is_empty() {
        if fields.iter().any(|field| field.name == *first) {
            return None;
        }
        fields.push(StructField {
            name: first.clone(),
            ty: StructTy::Scalar(ty),
        });
        return Some(());
    }
    if let Some(index) = fields.iter().position(|field| field.name == *first) {
        match &mut fields[index].ty {
            StructTy::Struct {
                fields: children, ..
            } => insert_field(children, rest, ty)?,
            StructTy::Scalar(_) => return None,
        }
    } else {
        let mut children = Vec::new();
        insert_field(&mut children, rest, ty)?;
        fields.push(StructField {
            name: first.clone(),
            ty: StructTy::Struct {
                ident: String::new(),
                fields: children,
            },
        });
    }
    Some(())
}

/// Renders one `.{ ... }` literal for a packed append, nesting fields as needed.
fn render_struct_literal(
    fields: &[StructField],
    columns: &[PackedColumn],
    values: &[String],
    prefix: &mut Vec<String>,
) -> String {
    let mut parts = Vec::with_capacity(fields.len());
    for field in fields {
        prefix.push(field.name.clone());
        let rendered = match &field.ty {
            StructTy::Scalar(_) => columns
                .iter()
                .position(|column| column.path.as_slice() == prefix.as_slice())
                .map_or_else(|| "0".to_owned(), |index| values[index].clone()),
            StructTy::Struct {
                fields: children, ..
            } => render_struct_literal(children, columns, values, prefix),
        };
        prefix.pop();
        parts.push(format!("{}: {rendered}", field.name));
    }
    format!(".{{ {} }}", parts.join(", "))
}

/// Collects each named struct definition, including nested ones, for emission.
fn collect_struct_defs<'a>(
    ident: &'a str,
    fields: &'a [StructField],
    out: &mut Vec<(&'a str, &'a [StructField])>,
) {
    out.push((ident, fields));
    for field in fields {
        if let StructTy::Struct { ident, fields } = &field.ty {
            collect_struct_defs(ident, fields, out);
        }
    }
}

/// The field order, as Scratch list names, inferred from the appends.
///
/// Every record may append its columns in any order; `fused_add` maps each back by list
/// name. Returns `None` when the appends do not form complete runs (a partial run or a
/// record that repeats a column), so that group is left flat rather than guessed at.
fn add_order(target: &Target, columns: &[(String, String)]) -> Option<Vec<String>> {
    let set: BTreeSet<&str> = columns
        .iter()
        .map(|(scratch, _)| scratch.as_str())
        .collect();
    let add_ids: Vec<&Id> = target
        .blocks
        .iter()
        .filter(|(_, block)| {
            block.opcode == "data_addtolist"
                && field_text(block, "LIST").is_some_and(|name| set.contains(name.as_str()))
        })
        .map(|(id, _)| id)
        .collect();

    if add_ids.is_empty() {
        // No append anywhere: fall back to name order, which is self-consistent with the
        // declaration we emit.
        let mut order: Vec<String> = columns.iter().map(|(scratch, _)| scratch.clone()).collect();
        order.sort();
        return Some(order);
    }

    let mut order: Option<Vec<String>> = None;
    let mut covered = 0usize;
    for id in &add_ids {
        let block = target.blocks.get(*id)?;
        if !is_run_start(target, block, &set) {
            continue;
        }
        let mut run = Vec::new();
        let mut cursor = Some((*id).clone());
        let mut visited: BTreeSet<Id> = BTreeSet::new();
        while let Some(current) = cursor {
            if !visited.insert(current.clone()) {
                break;
            }
            let Some(block) = target.blocks.get(&current) else {
                break;
            };
            if block.opcode != "data_addtolist" {
                break;
            }
            let Some(name) = field_text(block, "LIST") else {
                break;
            };
            if !set.contains(name.as_str()) {
                break;
            }
            run.push(name);
            cursor = block.next.clone();
        }
        // Back-to-back appends form one long chain; chunk it back into records.
        let width = columns.len();
        if run.len() % width != 0 {
            return None;
        }
        for chunk in run.chunks(width) {
            let unique: BTreeSet<&str> = chunk.iter().map(String::as_str).collect();
            if unique.len() != width {
                return None;
            }
            if order.is_none() {
                order = Some(chunk.to_vec());
            }
        }
        covered += run.len();
    }
    (order.is_some() && covered == add_ids.len()).then_some(order.unwrap())
}

/// Whether a block begins a run: its parent is not another block of the same opcode over
/// the same columns.
fn is_run_start(target: &Target, block: &Block, set: &BTreeSet<&str>) -> bool {
    match block
        .parent
        .as_ref()
        .and_then(|parent| target.blocks.get(parent))
    {
        None => true,
        Some(parent) => {
            parent.opcode != block.opcode
                || !field_text(parent, "LIST").is_some_and(|name| set.contains(name.as_str()))
        }
    }
}

/// Whether every `delete all` over the group clears the whole group, as a `clear_list` on
/// a packed collection does.
fn deletealls_complete(target: &Target, columns: &[(String, String)]) -> bool {
    let set: BTreeSet<&str> = columns
        .iter()
        .map(|(scratch, _)| scratch.as_str())
        .collect();
    let clear_ids: Vec<&Id> = target
        .blocks
        .iter()
        .filter(|(_, block)| {
            block.opcode == "data_deletealloflist"
                && field_text(block, "LIST").is_some_and(|name| set.contains(name.as_str()))
        })
        .map(|(id, _)| id)
        .collect();
    if clear_ids.is_empty() {
        return true;
    }
    let mut covered = 0usize;
    for id in &clear_ids {
        let Some(block) = target.blocks.get(*id) else {
            return false;
        };
        if !is_run_start(target, block, &set) {
            continue;
        }
        let mut run = Vec::new();
        let mut cursor = Some((*id).clone());
        let mut visited: BTreeSet<Id> = BTreeSet::new();
        while let Some(current) = cursor {
            if !visited.insert(current.clone()) {
                break;
            }
            let Some(block) = target.blocks.get(&current) else {
                break;
            };
            if block.opcode != "data_deletealloflist" {
                break;
            }
            let Some(name) = field_text(block, "LIST") else {
                break;
            };
            if !set.contains(name.as_str()) {
                break;
            }
            run.push(name);
            cursor = block.next.clone();
        }
        let width = columns.len();
        if run.len() % width != 0 {
            return false;
        }
        for chunk in run.chunks(width) {
            let unique: BTreeSet<&str> = chunk.iter().map(String::as_str).collect();
            if unique.len() != width {
                return false;
            }
        }
        covered += run.len();
    }
    covered == clear_ids.len()
}

/// Whether every `delete` over the group removes one row from every column at the same
/// index, as a `delete_at` on a packed collection does. A delete that touches only part
/// of the group or uses different indices per column leaves the group flat.
fn deletes_complete(target: &Target, columns: &[(String, String)]) -> bool {
    let set: BTreeSet<&str> = columns
        .iter()
        .map(|(scratch, _)| scratch.as_str())
        .collect();
    let delete_ids: Vec<&Id> = target
        .blocks
        .iter()
        .filter(|(_, block)| {
            block.opcode == "data_deleteoflist"
                && field_text(block, "LIST").is_some_and(|name| set.contains(name.as_str()))
        })
        .map(|(id, _)| id)
        .collect();
    if delete_ids.is_empty() {
        return true;
    }
    let mut covered = 0usize;
    for id in &delete_ids {
        let Some(block) = target.blocks.get(*id) else {
            return false;
        };
        if !is_run_start(target, block, &set) {
            continue;
        }
        let mut run: Vec<&Block> = Vec::new();
        let mut cursor = Some((*id).clone());
        let mut visited: BTreeSet<Id> = BTreeSet::new();
        while let Some(current) = cursor {
            if !visited.insert(current.clone()) {
                break;
            }
            let Some(block) = target.blocks.get(&current) else {
                break;
            };
            if block.opcode != "data_deleteoflist" {
                break;
            }
            let Some(name) = field_text(block, "LIST") else {
                break;
            };
            if !set.contains(name.as_str()) {
                break;
            }
            run.push(block);
            cursor = block.next.clone();
        }
        let width = columns.len();
        if run.len() % width != 0 {
            return false;
        }
        for chunk in run.chunks(width) {
            let unique: BTreeSet<String> = chunk
                .iter()
                .filter_map(|block| field_text(block, "LIST"))
                .collect();
            if unique.len() != width {
                return false;
            }
            let Some(first_index) = chunk.first().and_then(|block| block.inputs.get("INDEX"))
            else {
                return false;
            };
            if chunk
                .iter()
                .skip(1)
                .any(|block| match block.inputs.get("INDEX") {
                    Some(value) => !same_operand(target, first_index, value, 6),
                    None => true,
                })
            {
                return false;
            }
        }
        covered += run.len();
    }
    covered == delete_ids.len()
}

/// Whether two input values name the same expression, resolving block references so two
/// variable reads of the same variable compare equal even though their block ids differ.
fn same_operand(target: &Target, left: &Value, right: &Value, depth: usize) -> bool {
    if left == right {
        return true;
    }
    if depth == 0 {
        return false;
    }
    match (left, right) {
        (Value::String(a), Value::String(b)) => {
            match (target.blocks.get(a), target.blocks.get(b)) {
                (Some(block_a), Some(block_b)) => same_block(target, block_a, block_b, depth - 1),
                _ => false,
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| same_operand(target, x, y, depth))
        }
        _ => false,
    }
}

fn same_block(target: &Target, left: &Block, right: &Block, depth: usize) -> bool {
    if left.opcode != right.opcode || left.fields != right.fields {
        return false;
    }
    left.inputs.len() == right.inputs.len()
        && left.inputs.iter().all(|(key, value)| {
            right
                .inputs
                .get(key)
                .is_some_and(|other| same_operand(target, value, other, depth))
        })
}

/// The stored type of a packed column, inferred from the values written to it.
fn column_type(target: &Target, name: &str) -> &'static str {
    let mut saw_value = false;
    let mut all_bool = true;
    let mut any_text = false;
    for block in target.blocks.values() {
        if field_text(block, "LIST").as_deref() != Some(name) {
            continue;
        }
        let Some(item) = block.inputs.get("ITEM") else {
            continue;
        };
        saw_value = true;
        if value_is_boolean(target, item, 4) {
            continue;
        }
        all_bool = false;
        if value_is_text(target, item, 3) {
            any_text = true;
        }
    }
    if saw_value && all_bool {
        "bool"
    } else if any_text {
        "str"
    } else {
        "f64"
    }
}

/// The boolean a primitive spells, if it is the text `"true"` or `"false"`.
fn literal_bool(value: &Value) -> Option<bool> {
    let parts = value.as_array()?;
    if parts.first().and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let primitive = parts.get(1)?.as_array()?;
    if primitive.first().and_then(Value::as_u64) != Some(10) {
        return None;
    }
    match primitive.get(1)?.as_str()? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Whether a stored value can only be a boolean: a `"true"`/`"false"` literal or a
/// reporter that yields booleans.
fn value_is_boolean(target: &Target, value: &Value, depth: usize) -> bool {
    if literal_bool(value).is_some() {
        return true;
    }
    if depth == 0 {
        return false;
    }
    value
        .as_array()
        .filter(|parts| matches!(parts.first().and_then(Value::as_u64), Some(2 | 3)))
        .and_then(|parts| parts.get(1))
        .and_then(Value::as_str)
        .is_some_and(|id| block_is_boolean(target, id, depth))
}

fn block_is_boolean(target: &Target, id: &str, depth: usize) -> bool {
    let Some(block) = target.blocks.get(id) else {
        return false;
    };
    match block.opcode.as_str() {
        "operator_equals"
        | "operator_lt"
        | "operator_gt"
        | "operator_not_equal"
        | "operator_le"
        | "operator_ge"
        | "operator_not"
        | "operator_and"
        | "operator_or"
        | "data_listcontainsitem"
        | "sensing_touchingobject"
        | "sensing_touchingcolor"
        | "sensing_coloristouchingcolor"
        | "sensing_keypressed"
        | "sensing_mousedown"
        | "argument_reporter_boolean" => true,
        "data_variable" => {
            let name = field_text(block, "VARIABLE").unwrap_or_default();
            variable_is_boolean(target, &name, depth - 1)
        }
        _ => false,
    }
}

/// A variable is boolean when its assignments are all boolean with no numeric change, or
/// when it has no assignments and its stored initialiser or a boolean-context read says so.
fn variable_is_boolean(target: &Target, name: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let mut saw_assignment = false;
    for block in target.blocks.values() {
        match block.opcode.as_str() {
            "data_setvariableto" if field_text(block, "VARIABLE").as_deref() == Some(name) => {
                let Some(value) = block.inputs.get("VALUE") else {
                    continue;
                };
                if !value_is_boolean(target, value, depth - 1) {
                    return false;
                }
                saw_assignment = true;
            }
            "data_changevariableby" if field_text(block, "VARIABLE").as_deref() == Some(name) => {
                return false;
            }
            _ => {}
        }
    }
    if saw_assignment {
        return true;
    }
    variable_initial_is_boolean(target, name) || variable_used_in_boolean_context(target, name)
}

/// Whether a variable's stored initialiser is the literal `true` or `false`.
fn variable_initial_is_boolean(target: &Target, name: &str) -> bool {
    target
        .variables
        .values()
        .find(|(variable, _)| variable == name)
        .is_some_and(|(_, value)| match value {
            Value::Bool(_) => true,
            Value::String(text) => text == "true" || text == "false",
            _ => false,
        })
}

/// Whether a variable is read where only a boolean is valid: a condition, `!x`, `x && y`
/// or `x || y`.
fn variable_used_in_boolean_context(target: &Target, name: &str) -> bool {
    for block in target.blocks.values() {
        let inputs: &[&str] = match block.opcode.as_str() {
            "control_if" | "control_if_else" | "control_repeat_until" | "control_wait_until" => {
                &["CONDITION"]
            }
            "operator_not" => &["OPERAND"],
            "operator_and" | "operator_or" => &["OPERAND1", "OPERAND2"],
            _ => continue,
        };
        for input in inputs {
            let Some(value) = block.inputs.get(*input) else {
                continue;
            };
            let Some(id) = value
                .as_array()
                .filter(|parts| matches!(parts.first().and_then(Value::as_u64), Some(2 | 3)))
                .and_then(|parts| parts.get(1))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let Some(read) = target.blocks.get(id) else {
                continue;
            };
            if read.opcode == "data_variable"
                && field_text(read, "VARIABLE").as_deref() == Some(name)
            {
                return true;
            }
        }
    }
    false
}

/// Identifiers already taken in the generated source's type namespace.
fn struct_name_taken(project: &Project) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    used.insert("stage".to_owned());
    for target in &project.targets {
        used.insert(ident(&target.name));
        for (name, _) in target.variables.values() {
            used.insert(ident(name));
        }
        for (name, _) in target.lists.values() {
            used.insert(ident(name));
            if let Some((base, _)) = name.rsplit_once('.') {
                used.insert(ident(base));
            }
        }
    }
    used
}

/// Gives each group and its nested structs unique, deterministic names from the base list.
fn assign_struct_names(groups: &mut [PackedGroup], used: &mut BTreeSet<String>) {
    for group in groups.iter_mut() {
        let prefix = pascal(&group.base);
        let row = format!("{prefix}Row");
        group.struct_ident = unique_struct_name(&row, used);
        assign_nested_names(&mut group.fields, &prefix, used);
    }
}

fn assign_nested_names(fields: &mut [StructField], prefix: &str, used: &mut BTreeSet<String>) {
    for field in fields {
        let segment = pascal(&field.name);
        if let StructTy::Struct {
            ident,
            fields: children,
        } = &mut field.ty
        {
            let next_prefix = format!("{prefix}{segment}");
            *ident = unique_struct_name(&format!("{next_prefix}Row"), used);
            assign_nested_names(children, &next_prefix, used);
        }
    }
}

fn unique_struct_name(base: &str, used: &mut BTreeSet<String>) -> String {
    let mut candidate = base.to_owned();
    let mut suffix = 2;
    while used.contains(&candidate) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    used.insert(candidate.clone());
    candidate
}

/// A Scratch base name as a PascalCase type name.
fn pascal(name: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' {
            if upper && character.is_ascii_alphabetic() {
                out.push(character.to_ascii_uppercase());
            } else {
                out.push(character);
            }
            upper = false;
        } else {
            upper = true;
        }
    }
    if out.is_empty() {
        out.push_str("Row");
    } else if out.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

fn build_names(target: &Target, struct_vars: &[StructVar]) -> BTreeMap<String, String> {
    let struct_leaves: BTreeSet<&str> = struct_vars
        .iter()
        .flat_map(|var| var.leaves.iter().map(|leaf| leaf.scratch.as_str()))
        .collect();
    let mut names = BTreeMap::new();
    let mut used: BTreeSet<String> = BTreeSet::new();

    let candidates = target
        .variables
        .values()
        .map(|(name, _)| name.clone())
        .filter(|name| !struct_leaves.contains(name.as_str()))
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

    // A struct variable's base owns one top-level identifier and each leaf maps to its
    // dotted field path, so reads and writes stay field access.
    for var in struct_vars {
        let base = ident(&var.base);
        let mut candidate = base.clone();
        let mut suffix = 2;
        while used.contains(&candidate) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        used.insert(candidate.clone());
        names.insert(var.base.clone(), candidate.clone());
        for leaf in &var.leaves {
            names.insert(
                leaf.scratch.clone(),
                format!("{candidate}.{}", leaf.path.join(".")),
            );
        }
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

/// The value of a numeric literal input (`[1, [4, "2"]]`) when it is a whole number at
/// least one, which is exactly the set of Scratch indices that fold into a literal
/// zero-based index. A fractional or non-positive index keeps the boundary subtraction.
fn literal_index(value: &Value) -> Option<f64> {
    let parts = value.as_array()?;
    if parts.first().and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let primitive = parts.get(1)?.as_array()?;
    if !matches!(primitive.first().and_then(Value::as_u64), Some(4..=8)) {
        return None;
    }
    let index = match primitive.get(1)? {
        Value::String(text) => text.parse::<f64>().ok()?,
        Value::Number(number) => number.as_f64()?,
        _ => return None,
    };
    (index >= 1.0 && index.fract() == 0.0).then_some(index)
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

/// Reads the numeric `$N` uniqueness suffix from a duplicated struct leaf name.
fn copy_suffix_number(text: &str) -> Option<u64> {
    let (_, tail) = text.rsplit_once('$')?;
    if tail.is_empty() || !tail.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    tail.parse().ok()
}

/// Drops a codegen `$N` uniqueness suffix from a duplicated struct leaf name.
fn strip_copy_suffix(text: &str) -> &str {
    if let Some((head, tail)) = text.rsplit_once('$') {
        if !tail.is_empty() && tail.chars().all(|character| character.is_ascii_digit()) {
            return head;
        }
    }
    text
}

fn script_root_of(target: &Target, id: &str) -> Option<Id> {
    let mut cursor = id.to_owned();
    for _ in 0..4096 {
        let block = target.blocks.get(&cursor)?;
        if block.top_level {
            return Some(cursor);
        }
        cursor = block.parent.clone()?;
    }
    None
}

/// Whether a block's fields or reporter inputs name a Scratch list.
fn block_uses_list(target: &Target, block: &Block, raw: &str, depth: usize) -> bool {
    if field_text(block, "LIST").as_deref() == Some(raw) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    block
        .inputs
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2"))
        .any(|(_, value)| value_uses_list(target, value, raw, depth - 1))
}

fn value_uses_list(target: &Target, value: &Value, raw: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let Some(parts) = value.as_array() else {
        return false;
    };
    if parts.first().and_then(Value::as_u64) == Some(13)
        && parts.get(1).and_then(Value::as_str) == Some(raw)
    {
        return true;
    }
    if matches!(parts.first().and_then(Value::as_u64), Some(1..=3)) {
        if let Some(id) = parts.get(1).and_then(Value::as_str) {
            if let Some(block) = target.blocks.get(id) {
                if block_uses_list(target, block, raw, depth - 1) {
                    return true;
                }
            }
        }
    }
    parts
        .iter()
        .any(|part| part.is_array() && value_uses_list(target, part, raw, depth - 1))
}

/// Whether a top-level script references a Scratch list anywhere in its chains or inputs.
fn script_references_list(target: &Target, root: &str, raw: &str) -> bool {
    fn walk(target: &Target, start: Option<&str>, raw: &str, depth: usize) -> bool {
        if depth == 0 {
            return false;
        }
        let mut cursor = start.map(str::to_owned);
        for _ in 0..4096 {
            let Some(id) = cursor else {
                return false;
            };
            let Some(block) = target.blocks.get(&id) else {
                return false;
            };
            if block_uses_list(target, block, raw, 16) {
                return true;
            }
            for key in ["SUBSTACK", "SUBSTACK2"] {
                if let Some(child) = block.inputs.get(key).and_then(value_block_id) {
                    if walk(target, Some(&child), raw, depth - 1) {
                        return true;
                    }
                }
            }
            cursor = block.next.clone();
        }
        false
    }
    walk(target, Some(root), raw, 64)
}

/// Reports whether the script references `raw` before reaching `stop`.
/// `Some(true)` means a reference comes first, `Some(false)` means `stop` did, and `None`
/// means `stop` is not on this script.
fn script_list_used_before(
    target: &Target,
    start: &str,
    raw: &str,
    stop: &str,
    depth: usize,
) -> Option<bool> {
    if depth == 0 {
        return None;
    }
    let mut cursor = Some(start.to_owned());
    for _ in 0..4096 {
        let id = cursor?;
        if id == stop {
            return Some(false);
        }
        let block = target.blocks.get(&id)?;
        if block_uses_list(target, block, raw, 16) {
            return Some(true);
        }
        for key in ["SUBSTACK", "SUBSTACK2"] {
            if let Some(child) = block.inputs.get(key).and_then(value_block_id) {
                if let Some(result) = script_list_used_before(target, &child, raw, stop, depth - 1)
                {
                    return Some(result);
                }
            }
        }
        cursor = block.next.clone();
    }
    None
}

/// Whether a block's fields or reporter inputs name one of a set of Scratch variables.
fn block_uses_variable_names(
    target: &Target,
    block: &Block,
    names: &BTreeSet<String>,
    depth: usize,
) -> bool {
    if block
        .fields
        .get("VARIABLE")
        .and_then(Value::as_array)
        .and_then(|parts| parts.first())
        .and_then(Value::as_str)
        .is_some_and(|name| names.contains(name))
    {
        return true;
    }
    if depth == 0 {
        return false;
    }
    block
        .inputs
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2"))
        .any(|(_, value)| value_uses_variable_names(target, value, names, depth - 1))
}

fn value_uses_variable_names(
    target: &Target,
    value: &Value,
    names: &BTreeSet<String>,
    depth: usize,
) -> bool {
    if depth == 0 {
        return false;
    }
    let Some(parts) = value.as_array() else {
        return false;
    };
    if parts.first().and_then(Value::as_u64) == Some(12)
        && parts
            .get(1)
            .and_then(Value::as_str)
            .is_some_and(|name| names.contains(name))
    {
        return true;
    }
    if matches!(parts.first().and_then(Value::as_u64), Some(1..=3)) {
        if let Some(id) = parts.get(1).and_then(Value::as_str) {
            if let Some(block) = target.blocks.get(id) {
                if block_uses_variable_names(target, block, names, depth - 1) {
                    return true;
                }
            }
        }
    }
    parts
        .iter()
        .any(|part| part.is_array() && value_uses_variable_names(target, part, names, depth - 1))
}

/// Whether a top-level script references any of `names` in its chains or inputs.
fn script_references_variable_names(target: &Target, root: &str, names: &BTreeSet<String>) -> bool {
    fn walk(target: &Target, start: Option<&str>, names: &BTreeSet<String>, depth: usize) -> bool {
        if depth == 0 {
            return false;
        }
        let mut cursor = start.map(str::to_owned);
        for _ in 0..4096 {
            let Some(id) = cursor else {
                return false;
            };
            let Some(block) = target.blocks.get(&id) else {
                return false;
            };
            if block_uses_variable_names(target, block, names, 16) {
                return true;
            }
            for key in ["SUBSTACK", "SUBSTACK2"] {
                if let Some(child) = block.inputs.get(key).and_then(value_block_id) {
                    if walk(target, Some(&child), names, depth - 1) {
                        return true;
                    }
                }
            }
            cursor = block.next.clone();
        }
        false
    }
    walk(target, Some(root), names, 64)
}

/// Reports whether the script references any of `names` before reaching `stop`.
fn script_variable_names_used_before(
    target: &Target,
    start: &str,
    names: &BTreeSet<String>,
    stop: &str,
    depth: usize,
) -> Option<bool> {
    if depth == 0 {
        return None;
    }
    let mut cursor = Some(start.to_owned());
    for _ in 0..4096 {
        let id = cursor?;
        if id == stop {
            return Some(false);
        }
        let block = target.blocks.get(&id)?;
        if block_uses_variable_names(target, block, names, 16) {
            return Some(true);
        }
        for key in ["SUBSTACK", "SUBSTACK2"] {
            if let Some(child) = block.inputs.get(key).and_then(value_block_id) {
                if let Some(result) =
                    script_variable_names_used_before(target, &child, names, stop, depth - 1)
                {
                    return Some(result);
                }
            }
        }
        cursor = block.next.clone();
    }
    None
}

fn value_block_id(value: &Value) -> Option<Id> {
    let parts = value.as_array()?;
    match parts.first().and_then(Value::as_u64) {
        Some(1..=3) => parts.get(1).and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

fn substack_start_id(block: &Block) -> Option<Id> {
    value_block_id(block.inputs.get("SUBSTACK")?)
}

/// The Scratch variable name when an input is a plain variable reporter, else `None`.
fn value_variable_name(target: &Target, value: &Value) -> Option<String> {
    let id = value_block_id(value)?;
    let block = target.blocks.get(&id)?;
    if block.opcode != "data_variable" {
        return None;
    }
    field_text(block, "VARIABLE")
}

fn last_in_chain(target: &Target, first: &str) -> Option<Id> {
    let mut current = first.to_owned();
    for _ in 0..4096 {
        let next = target.blocks.get(&current)?.next.clone();
        match next {
            Some(next) => current = next,
            None => return Some(current),
        }
    }
    None
}

fn is_literal_one(value: &Value) -> bool {
    is_literal_value(value, 1.0)
}

fn is_literal_value(value: &Value, expected: f64) -> bool {
    let Some(parts) = value.as_array() else {
        return false;
    };
    if parts.first().and_then(Value::as_u64) != Some(1) {
        return false;
    }
    let Some(primitive) = parts.get(1).and_then(Value::as_array) else {
        return false;
    };
    if primitive.first().and_then(Value::as_u64) != Some(4) {
        return false;
    }
    primitive
        .get(1)
        .and_then(Value::as_str)
        .is_some_and(|text| text.parse::<f64>().is_ok_and(|number| number == expected))
}

fn value_reads_variable(target: &Target, value: &Value, raw: &str) -> bool {
    if value_references_variable(value, raw) {
        return true;
    }
    let Some(parts) = value.as_array() else {
        return false;
    };
    if !matches!(parts.first().and_then(Value::as_u64), Some(1..=3)) {
        return false;
    }
    let Some(id) = parts.get(1).and_then(Value::as_str) else {
        return false;
    };
    let Some(block) = target.blocks.get(id) else {
        return false;
    };
    block.opcode == "data_variable"
        && block
            .fields
            .get("VARIABLE")
            .and_then(Value::as_array)
            .and_then(|fields| fields.first())
            .and_then(Value::as_str)
            == Some(raw)
}

fn block_references_variable(block: &Block, raw: &str) -> bool {
    if block
        .fields
        .get("VARIABLE")
        .and_then(Value::as_array)
        .and_then(|parts| parts.first())
        .and_then(Value::as_str)
        == Some(raw)
    {
        return true;
    }
    block
        .inputs
        .values()
        .any(|value| value_references_variable(value, raw))
}

fn value_references_variable(value: &Value, raw: &str) -> bool {
    let Some(parts) = value.as_array() else {
        return false;
    };
    if parts.first().and_then(Value::as_u64) == Some(12)
        && parts.get(1).and_then(Value::as_str) == Some(raw)
    {
        return true;
    }
    parts
        .iter()
        .any(|part| value_references_variable(part, raw))
}

fn collect_reporters(target: &Target, value: Option<&Value>, out: &mut BTreeSet<Id>) {
    let Some(value) = value else {
        return;
    };
    let Some(parts) = value.as_array() else {
        return;
    };
    if matches!(parts.first().and_then(Value::as_u64), Some(1..=3)) {
        if let Some(id) = parts.get(1).and_then(Value::as_str) {
            if out.insert(id.to_owned()) {
                if let Some(block) = target.blocks.get(id) {
                    for inner in block.inputs.values() {
                        collect_reporters(target, Some(inner), out);
                    }
                }
            }
        }
    }
    for part in parts {
        collect_reporters(target, Some(part), out);
    }
}

fn collect_chain(target: &Target, first: &str, out: &mut BTreeSet<Id>, depth: usize) {
    // A crafted substack can point back at an ancestor; nesting depth (not the
    // capped chain walk below) is what bounds that recursion.
    if depth > 64 {
        return;
    }
    let mut cursor = Some(first.to_owned());
    for _ in 0..4096 {
        let Some(id) = cursor else {
            return;
        };
        out.insert(id.clone());
        let Some(block) = target.blocks.get(&id) else {
            return;
        };
        for (name, value) in &block.inputs {
            if matches!(name.as_str(), "SUBSTACK" | "SUBSTACK2") {
                if let Some(first_id) = value_block_id(value) {
                    collect_chain(target, &first_id, out, depth + 1);
                }
            } else {
                collect_reporters(target, Some(value), out);
            }
        }
        cursor = block.next.clone();
    }
}

fn hidden(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name);
    base.ends_with("$ret") || base.starts_with("call$")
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
            decompiled.source.contains("var n: f64\n"),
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
    fn a_call_temporary_read_twice_stays_a_let() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("call$1".to_owned(), Value::from(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut call = Block::new("procedures_call");
        call.mutation = Some(json!({
            "proccode": "f",
            "argumentids": "[]",
            "warp": "false"
        }));

        let mut copy = Block::new("data_setvariableto");
        copy.fields
            .insert("VARIABLE".to_owned(), json!(["call$1", "v1"]));

        let mut read_one = Block::new("data_variable");
        read_one
            .fields
            .insert("VARIABLE".to_owned(), json!(["call$1", "v1"]));
        let mut say_one = Block::new("looks_say");
        say_one
            .inputs
            .insert("MESSAGE".to_owned(), json!([3, "r1", [10, ""]]));

        let mut read_two = Block::new("data_variable");
        read_two
            .fields
            .insert("VARIABLE".to_owned(), json!(["call$1", "v1"]));
        let mut say_two = Block::new("looks_say");
        say_two
            .inputs
            .insert("MESSAGE".to_owned(), json!([3, "r2", [10, ""]]));

        hat.next = Some("c".to_owned());
        call.next = Some("cp".to_owned());
        copy.next = Some("s1".to_owned());
        say_one.next = Some("s2".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("c".to_owned(), call);
        sprite.blocks.insert("cp".to_owned(), copy);
        sprite.blocks.insert("r1".to_owned(), read_one);
        sprite.blocks.insert("s1".to_owned(), say_one);
        sprite.blocks.insert("r2".to_owned(), read_two);
        sprite.blocks.insert("s2".to_owned(), say_two);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(
            decompiled.source.contains("let call_1: f64 = f()"),
            "{}",
            decompiled.source
        );
        assert_eq!(
            decompiled.source.matches("say(call_1)").count(),
            2,
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn decompiles_the_size_reporter() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut say = Block::new("looks_say");
        say.inputs
            .insert("MESSAGE".to_owned(), json!([3, "sz", [10, ""]]));
        say.parent = Some("h".to_owned());

        let mut size = Block::new("looks_size");
        size.parent = Some("y".to_owned());

        hat.next = Some("y".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("y".to_owned(), say);
        sprite.blocks.insert("sz".to_owned(), size);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            decompiled.source.contains("say(size())"),
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn decompiles_the_mouse_reporter() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut say = Block::new("looks_say");
        say.inputs
            .insert("MESSAGE".to_owned(), json!([3, "md", [10, ""]]));
        say.parent = Some("h".to_owned());

        let mut mouse = Block::new("sensing_mousedown");
        mouse.parent = Some("y".to_owned());

        hat.next = Some("y".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("y".to_owned(), say);
        sprite.blocks.insert("md".to_owned(), mouse);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            decompiled.source.contains("say(mouse())"),
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn decompiles_play_sound_with_its_menu() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut play = Block::new("sound_play");
        play.inputs
            .insert("SOUND_MENU".to_owned(), json!([1, "menu"]));
        play.parent = Some("h".to_owned());

        let mut menu = Block::new("sound_sounds_menu");
        menu.shadow = true;
        menu.fields.insert("SOUND_MENU".to_owned(), json!(["pop"]));

        hat.next = Some("s".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), play);
        sprite.blocks.insert("menu".to_owned(), menu);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            decompiled.source.contains("play_sound(\"pop\")"),
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn decompiles_play_sound_and_wait() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut play = Block::new("sound_playuntildone");
        play.inputs
            .insert("SOUND_MENU".to_owned(), json!([1, "menu"]));
        play.parent = Some("h".to_owned());

        let mut menu = Block::new("sound_sounds_menu");
        menu.shadow = true;
        menu.fields.insert("SOUND_MENU".to_owned(), json!(["pop"]));

        hat.next = Some("s".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), play);
        sprite.blocks.insert("menu".to_owned(), menu);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            decompiled.source.contains("play_sound_and_wait(\"pop\")"),
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn decompiles_key_and_touching_menu_inputs() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("say_key".to_owned());

        let mut say_key = Block::new("looks_say");
        say_key
            .inputs
            .insert("MESSAGE".to_owned(), json!([3, "kp", [10, ""]]));
        say_key.parent = Some("h".to_owned());
        say_key.next = Some("say_touch".to_owned());

        let mut kp = Block::new("sensing_keypressed");
        kp.inputs.insert("KEY_OPTION".to_owned(), json!([1, "km"]));
        kp.parent = Some("say_key".to_owned());

        let mut km = Block::new("sensing_keyoptions");
        km.shadow = true;
        km.fields.insert("KEY_OPTION".to_owned(), json!(["space"]));

        let mut say_touch = Block::new("looks_say");
        say_touch
            .inputs
            .insert("MESSAGE".to_owned(), json!([3, "tp", [10, ""]]));
        say_touch.parent = Some("say_key".to_owned());

        let mut tp = Block::new("sensing_touchingobject");
        tp.inputs
            .insert("TOUCHINGOBJECTMENU".to_owned(), json!([1, "tm"]));
        tp.parent = Some("say_touch".to_owned());

        let mut tm = Block::new("sensing_touchingobjectmenu");
        tm.shadow = true;
        tm.fields
            .insert("TOUCHINGOBJECTMENU".to_owned(), json!(["_edge_"]));

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("say_key".to_owned(), say_key);
        sprite.blocks.insert("kp".to_owned(), kp);
        sprite.blocks.insert("km".to_owned(), km);
        sprite.blocks.insert("say_touch".to_owned(), say_touch);
        sprite.blocks.insert("tp".to_owned(), tp);
        sprite.blocks.insert("tm".to_owned(), tm);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            decompiled.source.contains("say(key_pressed(\"space\"))"),
            "{}",
            decompiled.source
        );
        assert!(
            decompiled.source.contains("say(touching(\"_edge_\"))"),
            "{}",
            decompiled.source
        );
    }

    #[test]
    fn boolean_variables_get_a_bool_declaration() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("ok".to_owned(), json!("false")));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut set_true = Block::new("data_setvariableto");
        set_true
            .fields
            .insert("VARIABLE".to_owned(), json!(["ok", "v1"]));
        set_true
            .inputs
            .insert("VALUE".to_owned(), json!([1, [10, "true"]]));
        set_true.parent = Some("h".to_owned());

        let mut read = Block::new("data_variable");
        read.fields
            .insert("VARIABLE".to_owned(), json!(["ok", "v1"]));

        let mut check = Block::new("control_if");
        check
            .inputs
            .insert("CONDITION".to_owned(), json!([2, "read"]));
        check.parent = Some("s".to_owned());

        hat.next = Some("s".to_owned());
        set_true.next = Some("i".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), set_true);
        sprite.blocks.insert("i".to_owned(), check);
        sprite.blocks.insert("read".to_owned(), read);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            source.contains("var ok: bool = false"),
            "a boolean variable must declare as bool: {source}"
        );
        assert!(
            source.contains("ok = true"),
            "a bool literal assignment must not be quoted: {source}"
        );
        assert!(source.contains("if ok {"), "{source}");

        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn boolean_variables_from_initialiser_or_context() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("ready".to_owned(), json!("false")));
        sprite
            .variables
            .insert("v2".to_owned(), ("label".to_owned(), json!("true")));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut set_label = Block::new("data_setvariableto");
        set_label
            .fields
            .insert("VARIABLE".to_owned(), json!(["label", "v2"]));
        set_label
            .inputs
            .insert("VALUE".to_owned(), json!([1, [10, "changed"]]));
        set_label.parent = Some("h".to_owned());

        let mut read = Block::new("data_variable");
        read.fields
            .insert("VARIABLE".to_owned(), json!(["ready", "v1"]));

        let mut check = Block::new("control_if");
        check
            .inputs
            .insert("CONDITION".to_owned(), json!([2, "read"]));
        check.parent = Some("s".to_owned());

        hat.next = Some("s".to_owned());
        set_label.next = Some("i".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), set_label);
        sprite.blocks.insert("i".to_owned(), check);
        sprite.blocks.insert("read".to_owned(), read);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            source.contains("var ready: bool = false"),
            "a stored bool initialiser must declare as bool: {source}"
        );
        assert!(
            source.contains("var label: str = \"true\""),
            "a text assignment must keep a genuine text variable as str: {source}"
        );
        assert!(source.contains("label = \"changed\""), "{source}");
        assert!(source.contains("if ready {"), "{source}");

        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn decompiles_wait_until_and_its_boolean_condition() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("ready".to_owned(), json!(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("w".to_owned());

        let mut wait = Block::new("control_wait_until");
        wait.inputs
            .insert("CONDITION".to_owned(), json!([2, "read"]));
        wait.parent = Some("h".to_owned());

        let mut read = Block::new("data_variable");
        read.fields
            .insert("VARIABLE".to_owned(), json!(["ready", "v1"]));
        read.parent = Some("w".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("w".to_owned(), wait);
        sprite.blocks.insert("read".to_owned(), read);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            source.contains("var ready: bool\n"),
            "a condition read must declare the variable bool: {source}"
        );
        assert!(source.contains("wait_until(ready)"), "{source}");

        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn decompiles_math_intrinsics() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("n".to_owned(), json!(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("s".to_owned());

        let mut set = Block::new("data_setvariableto");
        set.fields.insert("VARIABLE".to_owned(), json!(["n", "v1"]));
        set.inputs
            .insert("VALUE".to_owned(), json!([3, "sqrt", [4, "0"]]));
        set.parent = Some("h".to_owned());

        let mut sqrt = Block::new("operator_mathop");
        sqrt.fields.insert("OPERATOR".to_owned(), json!(["sqrt"]));
        sqrt.inputs.insert("NUM".to_owned(), json!([1, [4, "16"]]));
        sqrt.parent = Some("s".to_owned());

        let mut round_set = Block::new("data_setvariableto");
        round_set
            .fields
            .insert("VARIABLE".to_owned(), json!(["n", "v1"]));
        round_set
            .inputs
            .insert("VALUE".to_owned(), json!([3, "round", [4, "0"]]));
        round_set.parent = Some("s".to_owned());
        set.next = Some("rs".to_owned());

        let mut round = Block::new("operator_round");
        round
            .inputs
            .insert("NUM".to_owned(), json!([1, [4, "2.6"]]));
        round.parent = Some("rs".to_owned());
        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), set);
        sprite.blocks.insert("sqrt".to_owned(), sqrt);
        sprite.blocks.insert("rs".to_owned(), round_set);
        sprite.blocks.insert("round".to_owned(), round);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("sqrt(16)"), "{source}");
        assert!(source.contains("round(2.6)"), "{source}");

        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn decompiles_operator_mod_as_intrinsic_modulo() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("n".to_owned(), json!(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("s".to_owned());

        let mut set = Block::new("data_setvariableto");
        set.fields.insert("VARIABLE".to_owned(), json!(["n", "v1"]));
        set.inputs
            .insert("VALUE".to_owned(), json!([3, "mod", [4, "0"]]));
        set.parent = Some("h".to_owned());

        let mut modulo = Block::new("operator_mod");
        modulo.inputs.insert("NUM1".to_owned(), input::number(5.0));
        modulo.inputs.insert("NUM2".to_owned(), input::number(2.0));
        modulo.parent = Some("s".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), set);
        sprite.blocks.insert("mod".to_owned(), modulo);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(
            source.contains("intrinsic::modulo(5, 2)"),
            "operator_mod must decompile to the intrinsic call: {source}"
        );
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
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

    fn packed_project(complete: bool) -> Project {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .lists
            .insert("l1".to_owned(), ("bullets.x".to_owned(), Vec::new()));
        sprite
            .lists
            .insert("l2".to_owned(), ("bullets.y".to_owned(), Vec::new()));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut add_x = Block::new("data_addtolist");
        add_x
            .fields
            .insert("LIST".to_owned(), json!(["bullets.x", "l1"]));
        add_x.inputs.insert("ITEM".to_owned(), input::number(1.0));
        add_x.parent = Some("h".to_owned());

        let mut add_y = Block::new("data_addtolist");
        add_y
            .fields
            .insert("LIST".to_owned(), json!(["bullets.y", "l2"]));
        add_y.inputs.insert("ITEM".to_owned(), input::number(2.0));
        add_y.parent = Some("ax".to_owned());

        let mut add_x2 = Block::new("data_addtolist");
        add_x2
            .fields
            .insert("LIST".to_owned(), json!(["bullets.x", "l1"]));
        add_x2.inputs.insert("ITEM".to_owned(), input::number(3.0));
        add_x2.parent = Some("ay".to_owned());

        let mut add_y2 = Block::new("data_addtolist");
        add_y2
            .fields
            .insert("LIST".to_owned(), json!(["bullets.y", "l2"]));
        add_y2.inputs.insert("ITEM".to_owned(), input::number(4.0));
        add_y2.parent = Some("ax2".to_owned());

        let mut item = Block::new("data_itemoflist");
        item.fields
            .insert("LIST".to_owned(), json!(["bullets.x", "l1"]));
        item.inputs.insert("INDEX".to_owned(), input::number(1.0));

        let mut length = Block::new("data_lengthoflist");
        length
            .fields
            .insert("LIST".to_owned(), json!(["bullets.x", "l1"]));

        let mut say_item = Block::new("looks_say");
        say_item
            .inputs
            .insert("MESSAGE".to_owned(), json!([3, "read"]));
        let mut say_len = Block::new("looks_say");
        say_len
            .inputs
            .insert("MESSAGE".to_owned(), json!([3, "size"]));

        hat.next = Some("ax".to_owned());
        if complete {
            add_x.next = Some("ay".to_owned());
            add_y.next = Some("ax2".to_owned());
            add_x2.next = Some("ay2".to_owned());
            add_y2.next = Some("si".to_owned());
            say_item.parent = Some("ay2".to_owned());
        } else {
            add_x.next = Some("si".to_owned());
            say_item.parent = Some("ax".to_owned());
        }
        say_item.next = Some("sl".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("ax".to_owned(), add_x);
        sprite.blocks.insert("si".to_owned(), say_item);
        sprite.blocks.insert("sl".to_owned(), say_len);
        sprite.blocks.insert("read".to_owned(), item);
        sprite.blocks.insert("size".to_owned(), length);
        if complete {
            sprite.blocks.insert("ay".to_owned(), add_y);
            sprite.blocks.insert("ax2".to_owned(), add_x2);
            sprite.blocks.insert("ay2".to_owned(), add_y2);
        }

        Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        }
    }

    #[test]
    fn reconstructs_a_packed_struct_list() {
        let decompiled = decompile_project(&packed_project(true));
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("struct BulletsRow {"), "{source}");
        assert!(source.contains("    x: f64"), "{source}");
        assert!(source.contains("    y: f64"), "{source}");
        assert!(
            source.contains("var bullets: list<BulletsRow> = []"),
            "{source}"
        );
        assert!(
            source.contains("add_to(bullets, .{ x: 1, y: 2 })"),
            "{source}"
        );
        assert!(
            source.contains("add_to(bullets, .{ x: 3, y: 4 })"),
            "back-to-back appends must chunk into separate records: {source}"
        );
        assert!(source.contains("bullets[0].x"), "{source}");
        assert!(source.contains("length(bullets)"), "{source}");
        assert!(
            !source.contains("bullets_x"),
            "columns must not flatten: {source}"
        );

        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    fn nested_packed_project(complete: bool) -> Project {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .lists
            .insert("l1".to_owned(), ("items.inner.x".to_owned(), Vec::new()));
        sprite
            .lists
            .insert("l2".to_owned(), ("items.inner.y".to_owned(), Vec::new()));
        sprite
            .lists
            .insert("l3".to_owned(), ("items.tag".to_owned(), Vec::new()));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut add_x = Block::new("data_addtolist");
        add_x
            .fields
            .insert("LIST".to_owned(), json!(["items.inner.x", "l1"]));
        add_x.inputs.insert("ITEM".to_owned(), input::number(1.0));
        add_x.parent = Some("h".to_owned());

        let mut add_y = Block::new("data_addtolist");
        add_y
            .fields
            .insert("LIST".to_owned(), json!(["items.inner.y", "l2"]));
        add_y.inputs.insert("ITEM".to_owned(), input::number(2.0));
        add_y.parent = Some("ax".to_owned());

        let mut add_tag = Block::new("data_addtolist");
        add_tag
            .fields
            .insert("LIST".to_owned(), json!(["items.tag", "l3"]));
        add_tag
            .inputs
            .insert("ITEM".to_owned(), json!([1, [10, "a"]]));
        add_tag.parent = Some("ay".to_owned());

        hat.next = Some("ax".to_owned());
        if complete {
            add_x.next = Some("ay".to_owned());
            add_y.next = Some("az".to_owned());
        }

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("ax".to_owned(), add_x);
        if complete {
            sprite.blocks.insert("ay".to_owned(), add_y);
            sprite.blocks.insert("az".to_owned(), add_tag);
        }

        Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        }
    }

    #[test]
    fn reconstructs_a_nested_packed_struct_list() {
        let decompiled = decompile_project(&nested_packed_project(true));
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("struct ItemsInnerRow {"), "{source}");
        assert!(source.contains("    inner: ItemsInnerRow"), "{source}");
        assert!(source.contains("    tag: str"), "{source}");
        assert!(
            source.contains("var items: list<ItemsRow> = []"),
            "{source}"
        );
        assert!(
            source.contains("add_to(items, .{ inner: .{ x: 1, y: 2 }, tag: \"a\" })"),
            "{source}"
        );
        assert!(
            !source.contains("items_inner_x"),
            "nested columns must not flatten: {source}"
        );
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn a_partial_nested_append_stays_flat() {
        let decompiled = decompile_project(&nested_packed_project(false));
        let source = &decompiled.source;
        assert!(!source.contains("struct "), "{source}");
        assert!(
            source.contains("var items_inner_x: list<f64> = []"),
            "{source}"
        );
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    fn list_index_project(scratch_index: serde_json::Value) -> Project {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .lists
            .insert("l1".to_owned(), ("xs".to_owned(), Vec::new()));
        sprite
            .variables
            .insert("v1".to_owned(), ("n".to_owned(), Value::from(0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut read = Block::new("data_itemoflist");
        read.fields.insert("LIST".to_owned(), json!(["xs", "l1"]));
        read.inputs
            .insert("INDEX".to_owned(), scratch_index.clone());

        let mut set = Block::new("data_setvariableto");
        set.fields.insert("VARIABLE".to_owned(), json!(["n", "v1"]));
        set.inputs.insert("VALUE".to_owned(), json!([3, "read"]));

        let mut delete = Block::new("data_deleteoflist");
        delete.fields.insert("LIST".to_owned(), json!(["xs", "l1"]));
        delete.inputs.insert("INDEX".to_owned(), json!([3, "idx"]));

        let mut index = Block::new("data_variable");
        index
            .fields
            .insert("VARIABLE".to_owned(), json!(["n", "v1"]));

        let mut say = Block::new("looks_say");
        say.inputs
            .insert("MESSAGE".to_owned(), json!([3, "letter"]));

        let mut letter = Block::new("operator_letter_of");
        letter
            .inputs
            .insert("STRING".to_owned(), input::text("abc"));
        letter.inputs.insert("LETTER".to_owned(), scratch_index);

        hat.next = Some("s".to_owned());
        set.next = Some("d".to_owned());
        delete.next = Some("y".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("read".to_owned(), read);
        sprite.blocks.insert("s".to_owned(), set);
        sprite.blocks.insert("d".to_owned(), delete);
        sprite.blocks.insert("idx".to_owned(), index);
        sprite.blocks.insert("y".to_owned(), say);
        sprite.blocks.insert("letter".to_owned(), letter);

        Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        }
    }

    #[test]
    fn literal_indices_fold_to_zero_based_literals() {
        let decompiled = decompile_project(&list_index_project(input::number(2.0)));
        let source = &decompiled.source;
        assert!(
            source.contains("n = xs[1]"),
            "a literal Scratch index must fold, not re-add: {source}"
        );
        assert!(
            source.contains("letter_at(\"abc\", 1)"),
            "the letter index is zero-based too: {source}"
        );
        assert!(
            !source.contains("(2) - 1"),
            "a literal index must not keep the boundary subtraction: {source}"
        );
        assert!(
            source.contains("delete_at(xs, (n) - 1)"),
            "a computed index still needs the subtraction: {source}"
        );
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn a_partial_append_stays_a_scalar_list() {
        let decompiled = decompile_project(&packed_project(false));
        let source = &decompiled.source;
        assert!(!source.contains("struct"), "{source}");
        assert!(source.contains("var bullets_x: list<f64> = []"), "{source}");
        assert!(source.contains("var bullets_y: list<f64> = []"), "{source}");
        assert!(source.contains("add_to(bullets_x, 1)"), "{source}");
    }

    fn struct_var_project() -> Project {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("query.x".to_owned(), Value::from(1)));
        sprite
            .variables
            .insert("v2".to_owned(), ("query.y".to_owned(), Value::from(2)));
        sprite
            .variables
            .insert("v3".to_owned(), ("body.ok".to_owned(), json!("true")));
        sprite
            .variables
            .insert("v4".to_owned(), ("body.pos.x".to_owned(), Value::from(3)));
        sprite
            .variables
            .insert("v5".to_owned(), ("body.pos.y".to_owned(), Value::from(4)));
        sprite
            .variables
            .insert("v6".to_owned(), ("body.tag".to_owned(), json!("hi")));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;

        let mut set_x = Block::new("data_setvariableto");
        set_x
            .fields
            .insert("VARIABLE".to_owned(), json!(["query.x", "v1"]));
        set_x.inputs.insert("VALUE".to_owned(), input::number(5.0));
        set_x.parent = Some("h".to_owned());

        let mut set_ok = Block::new("data_setvariableto");
        set_ok
            .fields
            .insert("VARIABLE".to_owned(), json!(["body.ok", "v3"]));
        set_ok
            .inputs
            .insert("VALUE".to_owned(), json!([1, [10, "false"]]));
        set_ok.parent = Some("sx".to_owned());

        let mut read = Block::new("data_variable");
        read.fields
            .insert("VARIABLE".to_owned(), json!(["body.pos.x", "v4"]));

        let mut say = Block::new("looks_say");
        say.inputs.insert("MESSAGE".to_owned(), json!([3, "read"]));
        say.parent = Some("ok".to_owned());

        hat.next = Some("sx".to_owned());
        set_x.next = Some("ok".to_owned());
        set_ok.next = Some("y".to_owned());
        say.next = None;

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("sx".to_owned(), set_x);
        sprite.blocks.insert("ok".to_owned(), set_ok);
        sprite.blocks.insert("y".to_owned(), say);
        sprite.blocks.insert("read".to_owned(), read);

        Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        }
    }

    #[test]
    fn reconstructs_scalarised_struct_variables() {
        let decompiled = decompile_project(&struct_var_project());
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("struct Query {"), "{source}");
        assert!(source.contains("    x: f64"), "{source}");
        assert!(source.contains("    y: f64"), "{source}");
        assert!(
            source.contains("var query: Query = .{ x: 1, y: 2 }"),
            "{source}"
        );
        assert!(source.contains("struct BodyPos {"), "{source}");
        assert!(source.contains("    pos: BodyPos"), "{source}");
        assert!(source.contains("    ok: bool"), "{source}");
        assert!(source.contains("    tag: str"), "{source}");
        assert!(
            source.contains("var body: Body = .{ ok: true, pos: .{ x: 3, y: 4 }, tag: \"hi\" }"),
            "{source}"
        );
        assert!(source.contains("query.x = 5"), "{source}");
        assert!(source.contains("body.ok = false"), "{source}");
        assert!(source.contains("say(body.pos.x)"), "{source}");
        assert!(!source.contains("query_x"), "{source}");
        assert!(!source.contains("body_pos_x"), "{source}");
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn all_default_struct_variables_omit_their_initialiser() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("step.x".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v2".to_owned(), ("step.y".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v3".to_owned(), ("other.x".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v4".to_owned(), ("other.y".to_owned(), Value::from(2)));
        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("var step: Step\n"), "{source}");
        assert!(!source.contains("var step: Step ="), "{source}");
        assert!(
            source.contains("var other: Other = .{ x: 0, y: 2 }"),
            "{source}"
        );
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn default_scalar_variables_omit_their_initialiser() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("n".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v2".to_owned(), ("label".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v3".to_owned(), ("ready".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v4".to_owned(), ("radius".to_owned(), Value::from(2.0)));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        let mut set = Block::new("data_setvariableto");
        set.fields
            .insert("VARIABLE".to_owned(), json!(["label", "v2"]));
        set.inputs.insert("VALUE".to_owned(), input::text("stub"));
        set.parent = Some("h".to_owned());
        let mut check = Block::new("control_if");
        check
            .inputs
            .insert("CONDITION".to_owned(), json!([2, "read"]));
        check.parent = Some("s".to_owned());
        let mut read = Block::new("data_variable");
        read.fields
            .insert("VARIABLE".to_owned(), json!(["ready", "v3"]));
        read.parent = Some("i".to_owned());
        hat.next = Some("s".to_owned());
        set.next = Some("i".to_owned());
        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), set);
        sprite.blocks.insert("i".to_owned(), check);
        sprite.blocks.insert("read".to_owned(), read);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("var n: f64\n"), "{source}");
        assert!(source.contains("var label: str\n"), "{source}");
        assert!(source.contains("var ready: bool\n"), "{source}");
        assert!(source.contains("var radius: f64 = 2.0"), "{source}");
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn reconstructs_a_stage_struct_variable_as_global() {
        let mut stage = Target::stage();
        stage
            .variables
            .insert("v1".to_owned(), ("score.x".to_owned(), Value::from(5)));
        stage
            .variables
            .insert("v2".to_owned(), ("score.y".to_owned(), Value::from(6)));
        let project = Project {
            targets: vec![stage, Target::sprite("Cat", 1)],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("struct Score {"), "{source}");
        assert!(
            source.contains("global score: Score = .{ x: 5, y: 6 }"),
            "{source}"
        );
        assert!(!source.contains("score_x"), "{source}");
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn ambiguous_struct_variables_stay_flat() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("query.x".to_owned(), Value::from(1)));
        sprite
            .variables
            .insert("v2".to_owned(), ("query.x.y".to_owned(), Value::from(2)));
        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(!source.contains("struct Query"), "{source}");
        assert!(source.contains("var query_x: f64 = 1"), "{source}");
        assert!(source.contains("var query_x_y: f64 = 2"), "{source}");
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn raw_comparison_reporters_decompile_to_operators() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("flag".to_owned(), json!("false")));

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("s1".to_owned());

        let cases = [
            ("s1", "s2", "c1", "operator_not_equal", 1.0, 2.0, false),
            ("s2", "s3", "c2", "operator_le", 1.0, 2.0, false),
            ("s3", "s4", "c3", "operator_ge", 3.0, 2.0, false),
            ("s4", "s5", "c4", "operator_not_equal", 1.0, 2.0, true),
            ("s5", "s6", "c5", "operator_le", 1.0, 2.0, true),
            ("s6", "y", "c6", "operator_ge", 3.0, 2.0, true),
        ];
        for (id, next, cond_id, opcode, left, right, negated) in cases {
            let value_id = if negated {
                format!("{cond_id}_not")
            } else {
                cond_id.to_owned()
            };
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), json!(["flag", "v1"]));
            set.inputs
                .insert("VALUE".to_owned(), json!([3, value_id, [10, "false"]]));
            set.parent = Some("h".to_owned());
            set.next = Some(next.to_owned());

            let mut cond = Block::new(opcode);
            cond.inputs
                .insert("OPERAND1".to_owned(), input::number(left));
            cond.inputs
                .insert("OPERAND2".to_owned(), input::number(right));
            cond.parent = Some(if negated {
                format!("{cond_id}_not")
            } else {
                id.to_owned()
            });

            sprite.blocks.insert(id.to_owned(), set);
            sprite.blocks.insert(cond_id.to_owned(), cond);

            if negated {
                let mut not = Block::new("operator_not");
                not.inputs
                    .insert("OPERAND".to_owned(), input::block(cond_id));
                not.parent = Some(id.to_owned());
                sprite.blocks.insert(format!("{cond_id}_not"), not);
            }
        }

        let mut say = Block::new("looks_say");
        say.inputs
            .insert("MESSAGE".to_owned(), input::over_text("read"));
        say.parent = Some("s6".to_owned());
        let mut read = Block::new("data_variable");
        read.fields
            .insert("VARIABLE".to_owned(), json!(["flag", "v1"]));
        read.parent = Some("y".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("y".to_owned(), say);
        sprite.blocks.insert("read".to_owned(), read);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(decompiled.warnings.is_empty(), "{:?}", decompiled.warnings);
        assert!(source.contains("flag = (1 != 2)"), "{source}");
        assert!(source.contains("flag = (1 <= 2)"), "{source}");
        assert!(source.contains("flag = (3 >= 2)"), "{source}");
        assert!(source.contains("flag = (1 == 2)"), "{source}");
        assert!(source.contains("flag = (1 > 2)"), "{source}");
        assert!(source.contains("flag = (3 < 2)"), "{source}");
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn a_struct_parameter_copy_stays_flat() {
        let mut sprite = Target::sprite("Cat", 1);
        sprite
            .variables
            .insert("v1".to_owned(), ("a.x".to_owned(), Value::from(0)));
        sprite
            .variables
            .insert("v2".to_owned(), ("a.y".to_owned(), Value::from(0)));
        let mut proto = Block::new("procedures_prototype");
        proto.mutation = Some(json!({
            "argumentnames": "[\"a.x\",\"a.y\"]"
        }));
        sprite.blocks.insert("p".to_owned(), proto);
        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        let source = &decompiled.source;
        assert!(!source.contains("struct A"), "{source}");
        assert!(source.contains("var a_x: f64\n"), "{source}");
        assert!(source.contains("var a_y: f64\n"), "{source}");
        let parsed = heddle_syntax::parse(source);
        assert!(parsed.ok(), "{:?}\n{source}", parsed.errors());
    }

    #[test]
    fn cyclic_next_chain_stops_with_a_warning() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("a".to_owned());

        let mut a = Block::new("looks_say");
        a.inputs
            .insert("MESSAGE".to_owned(), json!([1, [10, "hello"]]));
        a.parent = Some("h".to_owned());
        a.next = Some("b".to_owned());

        let mut b = Block::new("looks_say");
        b.inputs
            .insert("MESSAGE".to_owned(), json!([1, [10, "hello"]]));
        b.parent = Some("a".to_owned());
        b.next = Some("a".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("a".to_owned(), a);
        sprite.blocks.insert("b".to_owned(), b);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(
            decompiled.source.contains("say(\"hello\")"),
            "{}",
            decompiled.source
        );
        assert!(
            decompiled.warnings.iter().any(|w| w.contains("cycle")),
            "{:?}",
            decompiled.warnings
        );
    }

    #[test]
    fn mutually_referencing_reporters_stop_with_a_warning() {
        let mut sprite = Target::sprite("Cat", 1);

        let mut hat = Block::hat("event_whenflagclicked", 0, 0);
        hat.top_level = true;
        hat.next = Some("s".to_owned());

        let mut say = Block::new("looks_say");
        say.inputs
            .insert("MESSAGE".to_owned(), json!([3, "ra", [10, ""]]));
        say.parent = Some("h".to_owned());

        let mut a = Block::new("operator_add");
        a.inputs.insert("NUM1".to_owned(), json!([2, "rb"]));
        a.inputs.insert("NUM2".to_owned(), input::number(1.0));
        a.parent = Some("s".to_owned());

        let mut b = Block::new("operator_add");
        b.inputs.insert("NUM1".to_owned(), json!([2, "ra"]));
        b.inputs.insert("NUM2".to_owned(), input::number(1.0));
        b.parent = Some("ra".to_owned());

        sprite.blocks.insert("h".to_owned(), hat);
        sprite.blocks.insert("s".to_owned(), say);
        sprite.blocks.insert("ra".to_owned(), a);
        sprite.blocks.insert("rb".to_owned(), b);

        let project = Project {
            targets: vec![Target::stage(), sprite],
            ..Project::default()
        };
        let decompiled = decompile_project(&project);
        assert!(decompiled.source.contains("say("), "{}", decompiled.source);
        assert!(
            decompiled.warnings.iter().any(|w| w.contains("too deep")),
            "{:?}",
            decompiled.warnings
        );
    }
}
