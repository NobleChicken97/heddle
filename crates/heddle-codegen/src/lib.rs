//! Lowering from checked Heddle source to Scratch 3 blocks.
//!
//! This is a direct walk of the typed syntax tree into the block graph. The emitter builds
//! [`heddle_ir::ProjectIr`] blocks, so a pass rewrites the graph codegen made rather than
//! one reconstructed from `heddle_sb3` (ADR-0006, ADR-0010). Only the write boundary — the
//! zip, and the map that describes the file — turns the IR back into `heddle_sb3` values.
//!
//! Coverage is deliberately explicit. Anything not yet lowered produces a diagnostic with
//! a span instead of silently emitting nothing, because a project that loads but does the
//! wrong thing is worse than one that refuses to build.

use std::collections::{BTreeMap, BTreeSet};

use heddle_hir::{Def, FnDef, INTRINSICS, Project as HirProject, Ty};
use heddle_ir::{
    Block, Field, Id, ListDef, Literal, NumberKind, ProjectIr, Script, TargetIr, Value as IrValue,
    ValueRef, Variable,
};
use heddle_sb3::{Sb3, assets::default_costume};
use heddle_syntax::{Span, SyntaxKind, SyntaxNode};

/// One problem found while lowering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenDiagnostic {
    /// Index into the source list.
    pub file: usize,
    /// Where in that file.
    pub span: Span,
    /// What is unsupported or wrong.
    pub message: String,
}

/// Where a block came from, and the table the build writes.
///
/// The map is a side table on [`heddle_ir::ProjectIr`], not a type this crate owns: it
/// travels with the graph through the pass pipeline so a pass can attach a span and the
/// build writes one map for the project it emitted.
pub use heddle_ir::{SourceMap, SourceSpan};

/// What compilation produced.
#[derive(Debug)]
pub struct Output {
    /// The project as an IR graph, before any pass. The emitter builds these blocks, so a
    /// build no longer converts an `Sb3` into an IR merely to run the pipeline.
    pub project: ProjectIr,
    /// Asset bytes, keyed by `md5ext`. They travel beside the graph, as in [`Sb3`].
    pub assets: BTreeMap<String, Vec<u8>>,
    /// Constructs that were not lowered.
    pub diagnostics: Vec<CodegenDiagnostic>,
    /// Number of blocks emitted.
    pub blocks: usize,
    /// What the optimizer did.
    pub stats: Stats,
}

/// Compilation options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Fold constants, apply algebraic identities, and drop constant branches.
    pub optimize: bool,
    /// Emit the `test` blocks (with the assertion harness) and nothing else.
    ///
    /// A normal build ignores `test` blocks; `heddle test` uses this to run only the tests.
    pub test_mode: bool,
    /// Run only the tests whose name contains this substring.
    ///
    /// Filtering happens here, not in the caller, because the test chain is numbered by
    /// position in the analyser's list: keeping the list intact and selecting positions is
    /// what lets the chain stay contiguous (`heddle_test_0`, `heddle_test_1`, ...) while the
    /// tests that do not match are never emitted.
    pub test_filter: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            optimize: true,
            test_mode: false,
            test_filter: None,
        }
    }
}

/// Whether a test is part of this run: no filter, or its name contains the filter.
///
/// `heddle test` uses the same predicate to build the step budget and the expected names,
/// so the project and the report can never disagree about which tests ran.
#[must_use]
pub fn test_matches_filter(name: &str, filter: Option<&str>) -> bool {
    filter.is_none_or(|filter| name.contains(filter))
}

/// Counts of what the optimizer changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Expressions replaced by a literal.
    pub folded: u64,
    /// Blocks removed by an identity or a constant branch.
    pub simplified: u64,
    /// Calls replaced by the callee's body.
    pub inlined: u64,
}

impl Output {
    /// Whether lowering completed with no diagnostics.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.diagnostics.is_empty()
    }

    /// The project as an `Sb3`, borrowing the graph.
    ///
    /// The conversion lives at the write boundary on purpose: a caller that only writes the
    /// project pays it once, and tests that assert on the wire shape can still do so.
    #[must_use]
    pub fn sb3(&self) -> Sb3 {
        Sb3 {
            project: self.project.to_project(),
            assets: self.assets.clone(),
        }
    }

    /// The project as an `Sb3`, taking the assets.
    #[must_use]
    pub fn into_sb3(self) -> Sb3 {
        Sb3 {
            project: self.project.to_project(),
            assets: self.assets,
        }
    }
}

/// Compiles checked HIR plus its syntax trees into a Scratch project.
#[must_use]
pub fn compile(project: &HirProject, files: &[heddle_syntax::Parse]) -> Output {
    compile_with(project, files, Options::default())
}

/// Compiles with explicit options.
#[must_use]
pub fn compile_with(
    project: &HirProject,
    files: &[heddle_syntax::Parse],
    options: Options,
) -> Output {
    let mut compiler = Compiler {
        project,
        files,
        diagnostics: Vec::new(),
        targets: Vec::new(),
        globals: BTreeMap::new(),
        global_structs: BTreeMap::new(),
        global_lists: BTreeMap::new(),
        target_lists: BTreeMap::new(),
        broadcasts: BTreeMap::new(),
        assets: BTreeMap::new(),
        scopes: Vec::new(),
        fns: BTreeMap::new(),
        local_counter: 0,
        span: Span::new(0, 0),
        active_file: 0,
        map: BTreeMap::new(),
        counter: 0,
        active: 0,
        pending: Vec::new(),
        return_slot: None,
        call_counter: 0,
        temp_counter: 0,
        in_function: false,
        optimize: options.optimize,
        stats: Stats::default(),
        sprite_targets: Vec::new(),
        fn_defs: BTreeMap::new(),
        inlining: Vec::new(),
        test_mode: options.test_mode,
        test_run: None,
        test_log: None,
        test_current: None,
        test_order: if options.test_mode {
            project
                .tests
                .iter()
                .enumerate()
                .filter(|(_, test)| test_matches_filter(&test.name, options.test_filter.as_deref()))
                .map(|(index, _)| index)
                .collect()
        } else {
            Vec::new()
        },
    };
    compiler.run();

    let blocks = compiler.targets.iter().map(|t| t.blocks.len()).sum();
    let project = ProjectIr {
        targets: compiler.targets,
        source_map: SourceMap {
            blocks: compiler.map,
        },
        ..ProjectIr::default()
    };

    Output {
        project,
        assets: compiler.assets,
        diagnostics: compiler.diagnostics,
        blocks,
        stats: compiler.stats,
    }
}

/// A value ready to sit in a Scratch input, plus what it means.
#[derive(Debug, Clone)]
struct Lowered {
    input: ValueRef,
    ty: ValTy,
}

enum LoweredValue {
    Scalar(Lowered),
    Struct(BTreeMap<String, Lowered>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValTy {
    Num,
    Text,
    Bool,
}

impl ValTy {
    fn wrap(self, block: &Id) -> ValueRef {
        match self {
            Self::Num => over_num(block.clone()),
            Self::Text => over_text(block.clone()),
            Self::Bool => as_block(block.clone()),
        }
    }
}

fn ty_of(ty: &Ty) -> Option<ValTy> {
    match ty {
        Ty::F64 | Ty::I64 => Some(ValTy::Num),
        Ty::Str => Some(ValTy::Text),
        Ty::Bool => Some(ValTy::Bool),
        _ => None,
    }
}

fn infer_scalar_shape(expression: &SyntaxNode) -> Shape {
    let token = expression
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia());
    match token.map(|token| token.kind()) {
        Some(SyntaxKind::Str) => Shape::Scalar(ValTy::Text),
        Some(SyntaxKind::True | SyntaxKind::False) => Shape::Scalar(ValTy::Bool),
        _ => Shape::Scalar(ValTy::Num),
    }
}

/// The type name written in a `TypeRef`, as in `f64`, `Vec2` or `list`.
fn type_ref_name(type_ref: &SyntaxNode) -> Option<String> {
    direct_ident(type_ref)
}

/// The type name of a declaration or parameter node, if it has a `TypeRef`.
fn declared_type_name(node: &SyntaxNode) -> Option<String> {
    node.children()
        .find(|child| child.kind() == SyntaxKind::TypeRef)
        .and_then(|type_ref| type_ref_name(&type_ref))
}

/// A numeric literal input: `[1, [4, "0"]]`.
fn num_input(value: f64) -> ValueRef {
    ValueRef::Literal(Literal::Number {
        value,
        kind: NumberKind::Plain,
    })
}

/// A text literal input: `[1, [10, "hi"]]`.
fn text_input(value: impl Into<String>) -> ValueRef {
    ValueRef::Literal(Literal::Text(value.into()))
}

/// A boolean literal input, which Scratch encodes as text `true` or `false`.
fn bool_input(value: bool) -> ValueRef {
    text_input(if value { "true" } else { "false" })
}

/// A reporter over a numeric shadow: `[3, id, [4, "0"]]`.
fn over_num(block: Id) -> ValueRef {
    ValueRef::Shadowed {
        block,
        shadow: Literal::Number {
            value: 0.0,
            kind: NumberKind::Plain,
        },
    }
}

/// A reporter over a text shadow: `[3, id, [10, ""]]`.
fn over_text(block: Id) -> ValueRef {
    ValueRef::Shadowed {
        block,
        shadow: Literal::Text(String::new()),
    }
}

/// A reporter or substack with no shadow: `[2, id]`.
fn as_block(block: Id) -> ValueRef {
    ValueRef::Block(block)
}

/// A menu shadow written as a bare id: `[1, id]`.
fn as_menu(block: Id) -> ValueRef {
    ValueRef::Menu(block)
}

/// A broadcast reference as a shadowed literal: `[1, [11, name, id]]`.
fn broadcast_input(name: impl Into<String>, id: impl Into<String>) -> ValueRef {
    ValueRef::Literal(Literal::Broadcast {
        name: name.into(),
        id: id.into(),
    })
}

/// A field bound to a variable, list or broadcast id: `["x", "v…"]`.
fn bound_field(value: impl Into<String>, id: impl Into<String>) -> Field {
    Field::Bound {
        value: value.into(),
        id: id.into(),
    }
}

/// A field with no id slot: `["abs"]`.
fn plain_field(value: impl Into<String>) -> Field {
    Field::Value(value.into())
}

/// A free-form text value, for a mutation or a variable initialiser.
fn ir_text(value: impl Into<String>) -> IrValue {
    IrValue::Text(value.into())
}

/// A free-form object, for a mutation. Keys sort in the IR, as `serde_json` sorts them.
fn ir_object(pairs: impl IntoIterator<Item = (&'static str, IrValue)>) -> IrValue {
    IrValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

/// The value of an object key, for reading a mutation the emitter built.
fn value_get<'a>(value: &'a IrValue, key: &str) -> Option<&'a IrValue> {
    match value {
        IrValue::Object(map) => map.get(key),
        _ => None,
    }
}

/// The text of a value, for reading a mutation the emitter built.
fn value_str(value: &IrValue) -> Option<&str> {
    match value {
        IrValue::Text(text) => Some(text),
        _ => None,
    }
}

fn primitive_number(input: &ValueRef) -> Option<f64> {
    match input {
        ValueRef::Literal(Literal::Number { value, .. }) => Some(*value),
        _ => None,
    }
}

fn primitive_text(input: &ValueRef) -> Option<&str> {
    match input {
        ValueRef::Literal(Literal::Text(text)) => Some(text),
        _ => None,
    }
}

fn default_scalar_input(ty: ValTy) -> ValueRef {
    match ty {
        ValTy::Num => num_input(0.0),
        ValTy::Text => text_input(""),
        ValTy::Bool => bool_input(false),
    }
}

fn primitive_bool(input: &ValueRef) -> Option<bool> {
    match primitive_text(input)? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn number_literal(value: f64) -> Lowered {
    Lowered {
        input: num_input(value),
        ty: ValTy::Num,
    }
}

fn text_literal(value: String) -> Lowered {
    Lowered {
        input: text_input(value),
        ty: ValTy::Text,
    }
}

fn bool_literal(value: bool) -> Lowered {
    Lowered {
        input: bool_input(value),
        ty: ValTy::Bool,
    }
}

/// Replaces an operator whose operands are both literals with the literal result.
///
/// Division and modulo by zero are skipped: Scratch yields infinity, and reproducing
/// that in a fixed literal is not worth the divergence.
fn fold(opcode: &str, left: &Lowered, right: &Lowered) -> Option<Lowered> {
    if let (Some(a), Some(b)) = (
        primitive_number(&left.input),
        primitive_number(&right.input),
    ) {
        return match opcode {
            "operator_add" => Some(number_literal(a + b)),
            "operator_subtract" => Some(number_literal(a - b)),
            "operator_multiply" => Some(number_literal(a * b)),
            "operator_divide" if b != 0.0 => Some(number_literal(a / b)),
            "operator_mod" if b != 0.0 => Some(number_literal(a - (a / b).floor() * b)),
            "operator_lt" => Some(bool_literal(a < b)),
            "operator_gt" => Some(bool_literal(a > b)),
            "operator_equals" => Some(bool_literal(a == b)),
            "operator_not_equal" => Some(bool_literal(a != b)),
            "operator_le" => Some(bool_literal(a <= b)),
            "operator_ge" => Some(bool_literal(a >= b)),
            _ => None,
        };
    }

    if matches!(opcode, "operator_and" | "operator_or") {
        if let (Some(a), Some(b)) = (primitive_bool(&left.input), primitive_bool(&right.input)) {
            let value = if opcode == "operator_and" {
                a && b
            } else {
                a || b
            };
            return Some(bool_literal(value));
        }
    }

    if opcode == "operator_join" {
        if let (Some(a), Some(b)) = (primitive_text(&left.input), primitive_text(&right.input)) {
            let mut joined = String::with_capacity(a.len() + b.len());
            joined.push_str(a);
            joined.push_str(b);
            return Some(text_literal(joined));
        }
    }

    None
}

/// Drops an operation that provably changes nothing, keeping the surviving operand.
///
/// The dropped operand has already been lowered, so any hoisted effects in it have
/// already been emitted; only the value is discarded.
fn identity(opcode: &str, left: &Lowered, right: &Lowered) -> Option<Lowered> {
    fn is(value: &Lowered, expected: f64) -> bool {
        primitive_number(&value.input) == Some(expected)
    }

    match opcode {
        "operator_add" if is(left, 0.0) => Some(right.clone()),
        "operator_add" if is(right, 0.0) => Some(left.clone()),
        "operator_subtract" if is(right, 0.0) => Some(left.clone()),
        "operator_multiply" if is(left, 1.0) => Some(right.clone()),
        "operator_multiply" if is(right, 1.0) => Some(left.clone()),
        "operator_divide" if is(right, 1.0) => Some(left.clone()),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct VarInfo {
    name: String,
    id: Id,
    ty: ValTy,
}

/// The shape of a scalarised value: a Scratch scalar, or a struct of shapes.
///
/// Struct lowering is recursive: a nested struct field is flattened into a variable per
/// leaf (`a.b.c`), so this is the declaration-side counterpart of the binding tree.
#[derive(Debug, Clone)]
enum Shape {
    Scalar(ValTy),
    Struct(Vec<(String, Shape)>),
}

impl Shape {
    fn leaves(&self) -> Vec<(Vec<String>, ValTy)> {
        let mut out = Vec::new();
        collect_shape_leaves(self, &mut Vec::new(), &mut out);
        out
    }
}

fn shape_from_packed(fields: &[PackedField]) -> Shape {
    fn build(fields: &[PackedField], prefix: &[String]) -> Shape {
        let mut names: Vec<&str> = fields
            .iter()
            .filter_map(|field| field.path.get(prefix.len()).map(String::as_str))
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut out = Vec::new();
        for name in names {
            let leaf = fields.iter().find(|field| {
                field.path.len() == prefix.len() + 1 && field.path[prefix.len()] == name
            });
            let shape = match leaf {
                Some(field) => Shape::Scalar(field.ty),
                None => {
                    let mut next = prefix.to_vec();
                    next.push(name.to_owned());
                    build(fields, &next)
                }
            };
            out.push((name.to_owned(), shape));
        }
        Shape::Struct(out)
    }
    build(fields, &[])
}

fn collect_shape_leaves(
    shape: &Shape,
    path: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, ValTy)>,
) {
    match shape {
        Shape::Scalar(ty) => out.push((path.clone(), *ty)),
        Shape::Struct(fields) => {
            for (name, field) in fields {
                path.push(name.clone());
                collect_shape_leaves(field, path, out);
                path.pop();
            }
        }
    }
}

#[derive(Debug, Clone)]
struct ListInfo {
    name: String,
    id: Id,
    elem: ValTy,
    /// `Some` when the element is a struct, lowered struct-of-arrays: one Scratch list
    /// per field instead of a list of lists.
    packed: Option<Vec<PackedField>>,
}

impl ListInfo {
    fn scalar(name: String, id: Id, elem: ValTy) -> Self {
        Self {
            name,
            id,
            elem,
            packed: None,
        }
    }

    fn is_packed(&self) -> bool {
        self.packed.is_some()
    }

    /// The list that stands in for the whole collection: the only list when scalarised,
    /// the first field when packed. Used by `length` and by emptiness checks.
    fn primary(&self) -> (&str, &Id) {
        match self.packed.as_ref().and_then(|fields| fields.first()) {
            Some(field) => (&field.name, &field.id),
            None => (&self.name, &self.id),
        }
    }

    fn field_at(&self, path: &[String]) -> Option<&PackedField> {
        self.packed
            .as_ref()?
            .iter()
            .find(|field| field.path == path)
    }
}

/// The scalar leaf columns of a struct element, in declaration order.
type PackedLeaves = Vec<(Vec<String>, ValTy)>;

/// One column of a struct-of-arrays collection.
#[derive(Debug, Clone)]
struct PackedField {
    /// The field path from the struct root, for example `["inner", "x"]`.
    path: Vec<String>,
    name: String,
    id: Id,
    ty: ValTy,
}

#[derive(Debug, Clone)]
enum Binding {
    Var(VarInfo),
    Arg { name: String, ty: ValTy },
    Struct { fields: BTreeMap<String, Binding> },
    List(ListInfo),
}

fn binding_var_at<'a>(binding: &'a Binding, path: &[String]) -> Option<&'a VarInfo> {
    let Some((first, rest)) = path.split_first() else {
        return match binding {
            Binding::Var(info) => Some(info),
            _ => None,
        };
    };
    match binding {
        Binding::Struct { fields } => fields
            .get(first)
            .and_then(|next| binding_var_at(next, rest)),
        _ => None,
    }
}

fn collect_var_leaves(
    fields: &BTreeMap<String, Binding>,
    path: &mut Vec<String>,
    out: &mut Vec<(String, VarInfo)>,
) {
    for (name, binding) in fields {
        path.push(name.clone());
        match binding {
            Binding::Struct { fields: nested } => collect_var_leaves(nested, path, out),
            Binding::Var(info) => out.push((path.join("."), info.clone())),
            Binding::Arg { .. } | Binding::List(_) => {}
        }
        path.pop();
    }
}

#[derive(Debug, Clone)]
struct ArgSig {
    id: String,
    name: String,
    ty: ValTy,
    /// Index of the source parameter this Scratch argument belongs to.
    param: usize,
    /// Field path inside that parameter (empty for a scalar parameter).
    path: Vec<String>,
}

#[derive(Debug, Clone)]
struct SourceParam {
    name: String,
    shape: Shape,
}

#[derive(Debug, Clone)]
struct FnSig {
    proccode: String,
    /// Scratch arguments after struct parameters are flattened to one per leaf.
    args: Vec<ArgSig>,
    /// Source parameters in declaration order.
    params: Vec<SourceParam>,
    warp: bool,
    ret: Option<Binding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssignOp {
    Set,
    Add,
    Sub,
}

#[derive(Debug, Default)]
struct Chain {
    first: Option<Id>,
    last: Option<Id>,
}

/// Where a value-position `if` writes its result: one temporary per scalar, or one
/// temporary per struct field path.
#[derive(Debug, Clone)]
enum ValueIfResult {
    Scalar(Option<VarInfo>),
    Struct(Option<BTreeMap<String, VarInfo>>),
}

type HatParts = (
    &'static str,
    BTreeMap<String, ValueRef>,
    BTreeMap<String, Field>,
);

struct Compiler<'a> {
    project: &'a HirProject,
    files: &'a [heddle_syntax::Parse],
    diagnostics: Vec<CodegenDiagnostic>,
    targets: Vec<TargetIr>,
    globals: BTreeMap<String, VarInfo>,
    global_structs: BTreeMap<String, Binding>,
    global_lists: BTreeMap<String, ListInfo>,
    target_lists: BTreeMap<String, ListInfo>,
    broadcasts: BTreeMap<String, Id>,
    assets: BTreeMap<String, Vec<u8>>,
    scopes: Vec<BTreeMap<String, Binding>>,
    fns: BTreeMap<u32, FnSig>,
    local_counter: u64,
    span: Span,
    active_file: usize,
    map: BTreeMap<Id, SourceSpan>,
    counter: u64,
    active: usize,
    pending: Vec<Id>,
    return_slot: Option<Binding>,
    call_counter: u64,
    temp_counter: u64,
    in_function: bool,
    optimize: bool,
    stats: Stats,
    sprite_targets: Vec<usize>,
    fn_defs: BTreeMap<u32, (usize, SyntaxNode)>,
    inlining: Vec<u32>,
    test_mode: bool,
    test_run: Option<ListInfo>,
    test_log: Option<ListInfo>,
    test_current: Option<VarInfo>,
    /// Indices into `project.tests` of the tests this run emits, in declared order.
    ///
    /// The chain is numbered by position in this list, so a filter leaves a contiguous run
    /// (`heddle_test_0`, `heddle_test_1`, ...) instead of gaps at the skipped tests.
    test_order: Vec<usize>,
}

impl Compiler<'_> {
    // ---- struct shapes --------------------------------------------------------

    /// Converts a checked HIR type into a scalarisation shape.
    fn shape_from_ty(&self, ty: &Ty) -> Option<Shape> {
        self.shape_from_ty_seen(ty, &mut Vec::new())
    }

    fn shape_from_ty_seen(&self, ty: &Ty, seen: &mut Vec<heddle_hir::StructId>) -> Option<Shape> {
        match ty {
            Ty::F64 | Ty::I64 => Some(Shape::Scalar(ValTy::Num)),
            Ty::Str => Some(Shape::Scalar(ValTy::Text)),
            Ty::Bool => Some(Shape::Scalar(ValTy::Bool)),
            Ty::Struct(id) => {
                if seen.contains(id) {
                    return None;
                }
                let definition = self.project.structs.get(id.0 as usize)?;
                seen.push(*id);
                let fields = definition
                    .fields
                    .iter()
                    .map(|field| {
                        let shape = self
                            .shape_from_ty_seen(&field.ty, seen)
                            .unwrap_or(Shape::Scalar(ValTy::Num));
                        (field.name.clone(), shape)
                    })
                    .collect();
                seen.pop();
                Some(Shape::Struct(fields))
            }
            _ => None,
        }
    }

    /// Resolves a declared type name from source syntax into a shape.
    fn shape_from_type_name(&self, name: &str) -> Option<Shape> {
        match name {
            "f64" | "i64" => Some(Shape::Scalar(ValTy::Num)),
            "str" => Some(Shape::Scalar(ValTy::Text)),
            "bool" => Some(Shape::Scalar(ValTy::Bool)),
            _ => {
                let index = self
                    .project
                    .structs
                    .iter()
                    .position(|structure| structure.name == name)?;
                let id = heddle_hir::StructId(u32::try_from(index).ok()?);
                self.shape_from_ty(&Ty::Struct(id))
            }
        }
    }

    /// The shape of a `var`/`let` declaration, or `None` for lists.
    fn declared_shape(&self, node: &SyntaxNode) -> Option<Shape> {
        let name = declared_type_name(node)?;
        if name == "list" {
            return None;
        }
        Some(
            self.shape_from_type_name(&name)
                .unwrap_or(Shape::Scalar(ValTy::Num)),
        )
    }

    /// Infers a shape from a struct literal when the declaration has no type annotation.
    fn literal_shape(&self, literal: &SyntaxNode) -> Option<Shape> {
        if literal.kind() != SyntaxKind::StructLitExpr {
            return None;
        }
        let list = literal
            .children()
            .find(|child| child.kind() == SyntaxKind::FieldInitList)?;
        let mut fields = Vec::new();
        for init in list
            .children()
            .filter(|child| child.kind() == SyntaxKind::FieldInit)
        {
            let Some(name) = direct_ident(&init) else {
                continue;
            };
            let shape = match init.children().next() {
                Some(expression) if expression.kind() == SyntaxKind::StructLitExpr => self
                    .literal_shape(&expression)
                    .unwrap_or(Shape::Scalar(ValTy::Num)),
                Some(expression) => infer_scalar_shape(&expression),
                None => Shape::Scalar(ValTy::Num),
            };
            fields.push((name, shape));
        }
        Some(Shape::Struct(fields))
    }

    fn allocate_var(&mut self, preferred: &str, ty: ValTy) -> VarInfo {
        let unique = self.unique_var_name(preferred);
        let id = self.local_var_id(&unique);
        if let Some(target) = self.targets.get_mut(self.active) {
            target.variables.insert(
                id.clone(),
                Variable {
                    name: unique.clone(),
                    value: IrValue::Int(0),
                },
            );
        }
        VarInfo {
            name: unique,
            id,
            ty,
        }
    }

    /// Allocates fresh Scratch variables for every leaf of a struct shape on the active
    /// target, named `base.field` (and `base.field.subfield` for nested structs).
    fn allocate_struct_binding(&mut self, base: &str, shape: &Shape) -> Binding {
        let Shape::Struct(fields) = shape else {
            return Binding::Struct {
                fields: BTreeMap::new(),
            };
        };
        let mut map = BTreeMap::new();
        for (name, field_shape) in fields {
            let path = format!("{base}.{name}");
            let binding = match field_shape {
                Shape::Scalar(ty) => Binding::Var(self.allocate_var(&path, *ty)),
                Shape::Struct(_) => self.allocate_struct_binding(&path, field_shape),
            };
            map.insert(name.clone(), binding);
        }
        Binding::Struct { fields: map }
    }

    /// A binding tree for target-level struct variables, whose names and ids were already
    /// allocated by [`Self::collect_variables`] as `base.field`.
    fn existing_struct_binding(&self, base: &str, shape: &Shape, target_name: &str) -> Binding {
        let Shape::Struct(fields) = shape else {
            return Binding::Struct {
                fields: BTreeMap::new(),
            };
        };
        let mut map = BTreeMap::new();
        for (name, field_shape) in fields {
            let path = format!("{base}.{name}");
            let binding = match field_shape {
                Shape::Scalar(ty) => {
                    let id = heddle_ir::ids::variable_id(target_name, &path);
                    Binding::Var(VarInfo {
                        name: path,
                        id,
                        ty: *ty,
                    })
                }
                Shape::Struct(_) => self.existing_struct_binding(&path, field_shape, target_name),
            };
            map.insert(name.clone(), binding);
        }
        Binding::Struct { fields: map }
    }

    fn run(&mut self) {
        self.create_targets();
        self.collect_variables();
        self.apply_global_initialisers();
        self.collect_global_lists();
        if self.test_mode {
            self.install_test_harness();
        }
        self.emit_scripts();
        if self.test_mode {
            self.emit_test_sequencer();
        }
        if self.optimize {
            self.prune_uncalled_procedures();
        }
    }

    // ---- project shape --------------------------------------------------------

    fn create_targets(&mut self) {
        let has_stage = self.project.sprites.iter().any(|sprite| sprite.is_stage);

        if has_stage {
            // A stage with no costume is not a valid sb3; start with a placeholder and
            // let `costume` declarations rename it.
            let mut stage = TargetIr::stage();
            self.attach_costume(&mut stage, "backdrop1");
            self.targets.push(stage);
        } else {
            let mut stage = TargetIr::stage();
            self.attach_costume(&mut stage, "backdrop1");
            self.targets.push(stage);
        }

        let mut layer = 1_i64;
        for (index, sprite) in self
            .project
            .sprites
            .iter()
            .filter(|sprite| !sprite.is_stage)
            .enumerate()
        {
            layer = i64::try_from(index).unwrap_or(0) + 1;
            let mut target = TargetIr::sprite(sprite.name.clone(), layer);
            self.attach_costume(&mut target, "costume1");
            self.targets.push(target);
            self.sprite_targets.push(self.targets.len() - 1);
        }
        let _ = layer;
    }

    fn attach_costume(&mut self, target: &mut TargetIr, name: &str) {
        let (costume, bytes) = default_costume(name);
        let md5ext = costume.md5ext.clone();
        target.costumes.push(heddle_ir::Costume::from(&costume));
        self.assets.insert(md5ext, bytes);
    }

    fn collect_variables(&mut self) {
        for global in &self.project.globals {
            if matches!(global.ty, Ty::List(_)) {
                continue;
            }
            if matches!(global.ty, Ty::Struct(_)) {
                if let Some(shape @ Shape::Struct(_)) = self.shape_from_ty(&global.ty) {
                    for (path, _) in shape.leaves() {
                        let name = format!("{}.{}", global.name, path.join("."));
                        let id = heddle_ir::ids::variable_id("Stage", &name);
                        if let Some(stage) = self.targets.first_mut() {
                            stage.variables.insert(
                                id,
                                Variable {
                                    name,
                                    value: IrValue::Int(0),
                                },
                            );
                        }
                    }
                    let binding = self.existing_struct_binding(&global.name, &shape, "Stage");
                    self.global_structs.insert(global.name.clone(), binding);
                    continue;
                }
            }
            let ty = ty_of(&global.ty).unwrap_or(ValTy::Num);
            let id = self.variable_id("Stage", &global.name);
            self.globals.insert(
                global.name.clone(),
                VarInfo {
                    name: global.name.clone(),
                    id: id.clone(),
                    ty,
                },
            );
            if let Some(stage) = self.targets.first_mut() {
                stage.variables.insert(
                    id,
                    Variable {
                        name: global.name.clone(),
                        value: IrValue::Int(0),
                    },
                );
            }
        }

        let mut cursor = 0_usize;
        for sprite in &self.project.sprites {
            if sprite.is_stage {
                continue;
            }
            // Pair by position: duplicate sprite names are distinct targets.
            let Some(&index) = self.sprite_targets.get(cursor) else {
                continue;
            };
            cursor += 1;
            let shapes: Vec<Option<Shape>> = sprite
                .vars
                .iter()
                .map(|var| match var.ty {
                    Ty::Struct(_) => self.shape_from_ty(&var.ty),
                    _ => None,
                })
                .collect();
            let Some(target) = self.targets.get_mut(index) else {
                continue;
            };
            for (var, shape) in sprite.vars.iter().zip(shapes) {
                if matches!(var.ty, Ty::List(_)) {
                    continue;
                }
                if let Some(Shape::Struct(_)) = shape {
                    let shape = shape.expect("matched a struct shape");
                    for (path, _) in shape.leaves() {
                        let name = format!("{}.{}", var.name, path.join("."));
                        let id = heddle_ir::ids::variable_id(&target.name, &name);
                        target.variables.insert(
                            id,
                            Variable {
                                name,
                                value: IrValue::Int(0),
                            },
                        );
                    }
                    continue;
                }
                let id = heddle_ir::ids::variable_id(&target.name, &var.name);
                target.variables.insert(
                    id,
                    Variable {
                        name: var.name.clone(),
                        value: IrValue::Int(0),
                    },
                );
            }
        }
    }

    /// Bakes literal `global` initialisers into the Stage's stored variables.
    ///
    /// Globals are project-wide, so their values belong in `project.json` before any
    /// sprite runs, exactly as sprite-level `var` initialisers do.
    fn apply_global_initialisers(&mut self) {
        let mut updates: Vec<(String, IrValue)> = Vec::new();
        for parsed in self.files {
            for node in parsed
                .syntax()
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::GlobalDecl)
            {
                let Some(name) = direct_ident(&node) else {
                    continue;
                };
                let Some(expression) = node
                    .children()
                    .find(|child| child.kind() != SyntaxKind::TypeRef)
                else {
                    continue;
                };
                if let Some(Shape::Struct(fields)) = self.declared_shape(&node) {
                    if expression.kind() == SyntaxKind::StructLitExpr {
                        self.collect_struct_initialiser_updates(
                            &name,
                            &fields,
                            &expression,
                            &mut updates,
                        );
                    }
                    continue;
                }
                if let Some(value) = constant_ir_value(&expression) {
                    updates.push((name, value));
                }
            }
        }

        let Some(stage) = self.targets.first_mut() else {
            return;
        };
        for (name, value) in updates {
            if let Some(variable) = stage
                .variables
                .values_mut()
                .find(|variable| variable.name == name)
            {
                variable.value = value;
            }
        }
    }

    fn emit_scripts(&mut self) {
        // Sprites are paired with targets by position, not by name: two files may both
        // declare `sprite Cat`, and each must keep its own scripts.
        let mut pending: std::collections::VecDeque<usize> =
            self.sprite_targets.iter().copied().collect();

        for (file_index, parsed) in self.files.iter().enumerate() {
            let root = parsed.syntax();
            for node in root.descendants() {
                match node.kind() {
                    SyntaxKind::StageDef => {
                        self.emit_body(file_index, &node, 0);
                    }
                    SyntaxKind::SpriteDef => {
                        if let Some(target) = pending.pop_front() {
                            self.emit_body(file_index, &node, target);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // ---- scripts --------------------------------------------------------------

    /// Applies literal initialisers to the target's stored variable values.
    ///
    /// Scratch initialises variables from `project.json`, not from a script, so the value
    /// belongs in the variable map rather than in an emitted block. Constant expressions
    /// are folded; non-constant initialisers are left at zero.
    fn apply_variable_initialisers(&mut self, node: &SyntaxNode) {
        let mut updates: Vec<(String, IrValue)> = Vec::new();
        for declaration in node
            .children()
            .filter(|child| child.kind() == SyntaxKind::VarDecl)
        {
            let Some(name) = direct_ident(&declaration) else {
                continue;
            };
            let Some(expression) = declaration
                .children()
                .find(|child| child.kind() != SyntaxKind::TypeRef)
            else {
                continue;
            };
            if let Some(Shape::Struct(fields)) = self.declared_shape(&declaration) {
                if expression.kind() == SyntaxKind::StructLitExpr {
                    self.collect_struct_initialiser_updates(
                        &name,
                        &fields,
                        &expression,
                        &mut updates,
                    );
                }
                continue;
            }
            if let Some(value) = constant_ir_value(&expression) {
                updates.push((name, value));
            }
        }

        let Some(target) = self.targets.get_mut(self.active) else {
            return;
        };
        for (name, value) in updates {
            if let Some(variable) = target
                .variables
                .values_mut()
                .find(|variable| variable.name == name)
            {
                variable.value = value;
            }
        }
    }

    fn collect_struct_initialiser_updates(
        &self,
        base: &str,
        fields: &[(String, Shape)],
        literal: &SyntaxNode,
        out: &mut Vec<(String, IrValue)>,
    ) {
        let Some(list) = literal
            .children()
            .find(|child| child.kind() == SyntaxKind::FieldInitList)
        else {
            return;
        };
        for init in list
            .children()
            .filter(|child| child.kind() == SyntaxKind::FieldInit)
        {
            let Some(name) = direct_ident(&init) else {
                continue;
            };
            let Some(field_shape) = fields
                .iter()
                .find(|(field, _)| field == &name)
                .map(|(_, shape)| shape)
            else {
                continue;
            };
            let Some(expression) = init.children().next() else {
                continue;
            };
            let path = format!("{base}.{name}");
            match field_shape {
                Shape::Scalar(_) => {
                    if let Some(value) = constant_ir_value(&expression) {
                        out.push((path, value));
                    }
                }
                Shape::Struct(nested) => {
                    if expression.kind() == SyntaxKind::StructLitExpr {
                        self.collect_struct_initialiser_updates(&path, nested, &expression, out);
                    }
                }
            }
        }
    }

    /// Collects module-level functions imported into this file, following calls inside them.
    fn imported_functions(
        &self,
        file: usize,
        taken: &mut BTreeSet<u32>,
    ) -> Vec<(usize, SyntaxNode, u32)> {
        let Some(module) = self
            .project
            .modules
            .iter()
            .find(|module| module.file == file)
        else {
            return Vec::new();
        };
        let mut queue: Vec<u32> = module
            .imports
            .values()
            .filter_map(|def| match def {
                Def::Fn(id) => Some(id.0),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        let mut cursor = 0;
        while cursor < queue.len() {
            let index = queue[cursor];
            cursor += 1;
            let Some(func) = self.project.fns.get(index as usize) else {
                continue;
            };
            if !taken.insert(index) {
                continue;
            }
            let Some(owner) = self.project.module(&func.module.key()) else {
                continue;
            };
            let Some(parsed) = self.files.get(owner.file) else {
                continue;
            };
            let Some(def) = parsed.syntax().descendants().find(|item| {
                item.kind() == SyntaxKind::FnDef
                    && direct_ident_span(item).is_some_and(|(_, span)| span == func.span)
            }) else {
                continue;
            };
            for call in def
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::CallExpr)
            {
                let Some(name) = callee_name(&call) else {
                    continue;
                };
                if let Some(Def::Fn(id)) = owner.lookup(&name) {
                    queue.push(id.0);
                }
            }
            out.push((owner.file, def, index));
        }
        out
    }

    fn emit_body(&mut self, file: usize, node: &SyntaxNode, target: usize) {
        self.active = target;
        self.active_file = file;
        self.fns.clear();
        self.fn_defs.clear();
        self.inlining.clear();
        self.scopes.clear();
        self.target_lists.clear();
        self.declare_target_lists(file, node);
        self.apply_variable_initialisers(node);

        // Globals and sprite variables are in scope for every handler and procedure here.
        let mut variables: BTreeMap<String, Binding> = self
            .globals
            .iter()
            .map(|(name, info)| (name.clone(), Binding::Var(info.clone())))
            .collect();
        for (name, binding) in &self.global_structs {
            variables.insert(name.clone(), binding.clone());
        }
        if let Some(target_name) = self.targets.get(target).map(|target| target.name.clone()) {
            for declaration in node
                .children()
                .filter(|child| child.kind() == SyntaxKind::VarDecl)
            {
                let Some(name) = direct_ident(&declaration) else {
                    continue;
                };
                let Some(shape) = self.declared_shape(&declaration) else {
                    continue;
                };
                match shape {
                    Shape::Scalar(ty) => {
                        let id = heddle_ir::ids::variable_id(&target_name, &name);
                        variables.insert(name.clone(), Binding::Var(VarInfo { name, id, ty }));
                    }
                    Shape::Struct(_) => {
                        let binding = self.existing_struct_binding(&name, &shape, &target_name);
                        variables.insert(name, binding);
                    }
                }
            }
        }
        self.scopes.push(variables);

        let mut y = 0_i64;
        for item in node.children() {
            if item.kind() == SyntaxKind::CostumeDecl {
                self.apply_costume(target, &item);
            }
        }

        let mut functions: Vec<(usize, SyntaxNode, u32)> = Vec::new();
        let mut taken: BTreeSet<u32> = BTreeSet::new();
        let mut add_local = |this: &Self, item: SyntaxNode| {
            if item.kind() == SyntaxKind::FnDef {
                if let Some(key) = this.fn_id_for_def(file, &item) {
                    taken.insert(key);
                    functions.push((file, item, key));
                }
            }
        };
        if let Some(parsed) = self.files.get(file) {
            for item in parsed.syntax().children() {
                add_local(self, item);
            }
        }
        for item in node.children() {
            add_local(self, item);
        }
        functions.extend(self.imported_functions(file, &mut taken));

        let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
        for (_, function, _) in &functions {
            if let Some(name) = direct_ident(function) {
                *name_counts.entry(name).or_default() += 1;
            }
        }
        let mut used: BTreeMap<String, usize> = BTreeMap::new();
        let mut bases: BTreeMap<u32, String> = BTreeMap::new();
        for (def_file, function, key) in &functions {
            let Some(name) = direct_ident(function) else {
                continue;
            };
            let base = if name_counts.get(&name).copied().unwrap_or(0) > 1 {
                let module = self
                    .module_key_for_file(*def_file)
                    .unwrap_or_default()
                    .replace(['/', '.'], "_");
                let candidate = format!("{name}__{module}");
                let count = used.entry(candidate.clone()).or_insert(0);
                *count += 1;
                if *count == 1 {
                    candidate
                } else {
                    format!("{candidate}_{}", *count)
                }
            } else {
                name.clone()
            };
            bases.insert(*key, base);
        }
        for (def_file, function, key) in &functions {
            let base = bases.get(key).cloned().unwrap_or_default();
            self.register_fn(*def_file, function, *key, &base);
        }
        for (def_file, function, key) in &functions {
            self.emit_function(*def_file, function, *key, &mut y);
        }

        if self.test_mode {
            for item in node.children() {
                if item.kind() == SyntaxKind::TestDef {
                    self.emit_test_script(file, &item, &mut y);
                }
            }
        }

        for item in node.children() {
            if self.test_mode || item.kind() != SyntaxKind::HandlerDef {
                continue;
            }
            let Some((opcode, inputs, fields)) = self.hat_for(file, &item) else {
                continue;
            };
            self.set_span(&item);
            let mut hat = Block::new(opcode);
            hat.inputs = inputs;
            hat.fields = fields;
            let hat_id = self.push_script(hat, 0, y);
            y += 200;

            let mut chain = Chain {
                first: Some(hat_id.clone()),
                last: Some(hat_id.clone()),
            };
            if let Some(body) = item
                .children()
                .find(|child| child.kind() == SyntaxKind::Block)
            {
                self.emit_statements(file, &body, &mut chain, None);
            }
        }
    }

    fn module_key_for_file(&self, file: usize) -> Option<String> {
        self.project
            .modules
            .iter()
            .find(|module| module.file == file)
            .map(|module| module.path.key())
    }

    fn fn_id_for_def(&self, file: usize, def: &SyntaxNode) -> Option<u32> {
        let (name, span) = direct_ident_span(def)?;
        let module = self.module_key_for_file(file)?;
        let index = self.project.fns.iter().position(|function| {
            function.module.key() == module && function.span == span && function.name == name
        })?;
        u32::try_from(index).ok()
    }

    fn resolve_fn(&self, file: usize, name: &str) -> Option<u32> {
        let module = self
            .project
            .modules
            .iter()
            .find(|module| module.file == file)?;
        match module.lookup(name)? {
            Def::Fn(id) => Some(id.0),
            _ => None,
        }
    }

    fn signature_params(&self, def: &SyntaxNode, hir: Option<&FnDef>) -> Vec<SourceParam> {
        let Some(list) = def
            .children()
            .find(|child| child.kind() == SyntaxKind::ParamList)
        else {
            return Vec::new();
        };
        list.children()
            .filter(|child| child.kind() == SyntaxKind::Param)
            .enumerate()
            .filter_map(|(index, param)| {
                let param_name = direct_ident(&param)?;
                let shape = hir
                    .and_then(|function| function.params.get(index))
                    .and_then(|param| self.shape_from_ty(&param.ty))
                    .or_else(|| {
                        let type_name = declared_type_name(&param)?;
                        if type_name == "list" {
                            Some(Shape::Scalar(ValTy::Num))
                        } else {
                            Some(
                                self.shape_from_type_name(&type_name)
                                    .unwrap_or(Shape::Scalar(ValTy::Num)),
                            )
                        }
                    })
                    .unwrap_or(Shape::Scalar(ValTy::Num));
                Some(SourceParam {
                    name: param_name,
                    shape,
                })
            })
            .collect()
    }

    fn flatten_args(params: &[SourceParam]) -> Vec<ArgSig> {
        let mut args = Vec::new();
        for (index, param) in params.iter().enumerate() {
            match &param.shape {
                Shape::Scalar(ty) => args.push(ArgSig {
                    id: format!(
                        "a{}",
                        heddle_ir::ids::hash(&format!("{}:{index}", param.name))
                    ),
                    name: param.name.clone(),
                    ty: *ty,
                    param: index,
                    path: Vec::new(),
                }),
                Shape::Struct(_) => {
                    for (path, ty) in param.shape.leaves() {
                        let scan_name = format!("{}.{}", param.name, path.join("."));
                        args.push(ArgSig {
                            id: format!(
                                "a{}",
                                heddle_ir::ids::hash(&format!("{scan_name}:{index}"))
                            ),
                            name: scan_name,
                            ty,
                            param: index,
                            path,
                        });
                    }
                }
            }
        }
        args
    }

    fn register_fn(&mut self, file: usize, def: &SyntaxNode, key: u32, base: &str) {
        if direct_ident(def).is_none() {
            return;
        }

        let hir = self.project.fns.get(key as usize);
        let params = self.signature_params(def, hir);
        let args = Self::flatten_args(&params);
        let warp = direct_token(def, SyntaxKind::Warp).is_some();
        let mut proccode = base.to_owned();
        for arg in &args {
            proccode.push_str(if arg.ty == ValTy::Bool { " %b" } else { " %s" });
        }

        let ret_ty = hir.map(|function| function.ret.clone());
        let ret_shape = match ret_ty {
            Some(Ty::Unit) => None,
            Some(Ty::Error | Ty::Unknown) | None => match return_type(def).as_deref() {
                None | Some("unit") => None,
                Some(text) => Some(Shape::Scalar(match text {
                    "str" => ValTy::Text,
                    "bool" => ValTy::Bool,
                    _ => ValTy::Num,
                })),
            },
            Some(ty) => Some(self.shape_from_ty(&ty).unwrap_or(Shape::Scalar(ValTy::Num))),
        };

        // Scratch procedures cannot return a value, so a returning function gets a
        // dedicated variable per scalar result (or per struct leaf) that its body assigns
        // and its call sites read.
        let ret = match ret_shape {
            None => None,
            Some(Shape::Scalar(ty)) => {
                Some(Binding::Var(self.allocate_var(&format!("{base}$ret"), ty)))
            }
            Some(shape @ Shape::Struct(_)) => {
                Some(self.allocate_struct_binding(&format!("{base}$ret"), &shape))
            }
        };

        self.fn_defs.insert(key, (file, def.clone()));
        self.fns.insert(
            key,
            FnSig {
                proccode,
                args,
                params,
                warp,
                ret,
            },
        );
    }

    fn emit_function(&mut self, file: usize, def: &SyntaxNode, key: u32, y: &mut i64) {
        self.set_span(def);
        let Some(sig) = self.fns.get(&key).cloned() else {
            return;
        };
        let Some(body) = def
            .children()
            .find(|child| child.kind() == SyntaxKind::Block)
        else {
            return;
        };

        let ids: Vec<&str> = sig.args.iter().map(|arg| arg.id.as_str()).collect();
        let names: Vec<&str> = sig.args.iter().map(|arg| arg.name.as_str()).collect();
        let defaults: Vec<&str> = sig
            .args
            .iter()
            .map(|arg| if arg.ty == ValTy::Bool { "false" } else { "" })
            .collect();

        let mutation = ir_object([
            ("tagName", ir_text("mutation")),
            ("children", IrValue::Array(Vec::new())),
            ("proccode", ir_text(sig.proccode.clone())),
            (
                "argumentids",
                ir_text(serde_json::to_string(&ids).unwrap_or_default()),
            ),
            (
                "argumentnames",
                ir_text(serde_json::to_string(&names).unwrap_or_default()),
            ),
            (
                "argumentdefaults",
                ir_text(serde_json::to_string(&defaults).unwrap_or_default()),
            ),
            ("warp", ir_text(if sig.warp { "true" } else { "false" })),
        ]);

        let mut prototype = Block::new("procedures_prototype");
        prototype.shadow = true;
        prototype.mutation = Some(mutation);
        let prototype_id = self.push_block(prototype);

        let definition_y = *y;
        *y += 200;
        let mut definition = Block::new("procedures_definition");
        definition
            .inputs
            .insert("custom_block".to_owned(), as_menu(prototype_id.clone()));
        let definition_id = self.push_script(definition, 0, definition_y);

        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(block) = target.blocks.get_mut(&prototype_id) {
                block.parent = Some(definition_id.clone());
            }
        }

        let mut scope = BTreeMap::new();
        let mut param_copies: Vec<(String, ValTy, VarInfo)> = Vec::new();
        for (index, param) in sig.params.iter().enumerate() {
            match &param.shape {
                Shape::Scalar(_) => {
                    if let Some(arg) = sig
                        .args
                        .iter()
                        .find(|arg| arg.param == index && arg.path.is_empty())
                    {
                        scope.insert(
                            param.name.clone(),
                            Binding::Arg {
                                name: arg.name.clone(),
                                ty: arg.ty,
                            },
                        );
                    }
                }
                Shape::Struct(_) => {
                    let binding = self.allocate_struct_binding(&param.name, &param.shape);
                    for (path, _) in param.shape.leaves() {
                        let Some(arg) = sig
                            .args
                            .iter()
                            .find(|arg| arg.param == index && arg.path == path)
                        else {
                            continue;
                        };
                        if let Some(var) = binding_var_at(&binding, &path) {
                            param_copies.push((arg.name.clone(), arg.ty, var.clone()));
                        }
                    }
                    scope.insert(param.name.clone(), binding);
                }
            }
        }
        self.scopes.push(scope);
        self.return_slot = sig.ret.clone();
        self.in_function = true;

        let mut chain = Chain {
            first: Some(definition_id.clone()),
            last: Some(definition_id.clone()),
        };
        for (arg_name, ty, var) in param_copies {
            let mut reporter = Block::new(if ty == ValTy::Bool {
                "argument_reporter_boolean"
            } else {
                "argument_reporter_string_number"
            });
            reporter
                .fields
                .insert("VALUE".to_owned(), plain_field(arg_name));
            let reporter_id = self.push_block(reporter);
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), bound_field(&var.name, &var.id));
            set.inputs.insert("VALUE".to_owned(), ty.wrap(&reporter_id));
            self.push(&mut chain, set);
        }
        self.emit_statements(file, &body, &mut chain, sig.ret.as_ref());
        self.in_function = false;
        self.return_slot = None;
        self.scopes.pop();
    }

    fn apply_costume(&mut self, target: usize, decl: &SyntaxNode) {
        let names: Vec<String> = decl
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == SyntaxKind::Str)
            .map(|token| unquote(token.text()))
            .collect();

        let Some(name) = names.first() else {
            return;
        };
        let Some(slot) = self.targets.get_mut(target) else {
            return;
        };
        if let Some(costume) = slot.costumes.first_mut() {
            costume.name.clone_from(name);
        }
    }

    fn hat_for(&mut self, file: usize, handler: &SyntaxNode) -> Option<HatParts> {
        let event = direct_ident(handler)?;
        let inputs = BTreeMap::new();
        let mut fields = BTreeMap::new();

        let opcode = match event.as_str() {
            "flag" => "event_whenflagclicked",
            "clicked" => "event_whenthisspriteclicked",
            "clone" => "control_start_as_clone",
            "key" => {
                let key = handler
                    .children()
                    .find(|child| child.kind() == SyntaxKind::ArgList)
                    .and_then(|args| args.children().next())
                    .map(|arg| unquote(arg.text().to_string().as_str()).to_uppercase())
                    .unwrap_or_else(|| "SPACE".to_owned());
                fields.insert("KEY_OPTION".to_owned(), plain_field(key));
                "event_whenkeypressed"
            }
            "broadcast" => {
                let name = handler
                    .children()
                    .find(|child| child.kind() == SyntaxKind::ArgList)
                    .and_then(|args| args.children().next())
                    .map(|arg| arg.text().to_string())
                    .unwrap_or_else(|| "message1".to_owned());
                let id = self.broadcast_id(&name);
                fields.insert("BROADCAST_OPTION".to_owned(), bound_field(&name, &id));
                "event_whenbroadcastreceived"
            }
            other => {
                self.report(file, handler, format!("unsupported handler `when {other}`"));
                return None;
            }
        };

        Some((opcode, inputs, fields))
    }

    // ---- statements -----------------------------------------------------------

    fn emit_statements(
        &mut self,
        file: usize,
        block: &SyntaxNode,
        chain: &mut Chain,
        tail: Option<&Binding>,
    ) {
        self.scopes.push(BTreeMap::new());
        self.hoist_locals(block);

        let statements: Vec<SyntaxNode> = block.children().collect();
        let last = statements.len().checked_sub(1);

        for (index, statement) in statements.iter().enumerate() {
            if Some(index) == last {
                if let (Some(slot), SyntaxKind::ExprStmt) = (tail, statement.kind()) {
                    if let Some(expression) = statement.children().next() {
                        match slot.clone() {
                            Binding::Var(info) => {
                                let value = self.lower_value(file, &expression);
                                let mut store = Block::new("data_setvariableto");
                                store.fields.insert(
                                    "VARIABLE".to_owned(),
                                    bound_field(&info.name, &info.id),
                                );
                                store.inputs.insert("VALUE".to_owned(), value.input);
                                self.push(chain, store);
                            }
                            Binding::Struct { fields } => {
                                self.assign_struct_expr(file, &expression, &fields, chain, true);
                            }
                            Binding::Arg { .. } | Binding::List(_) => {}
                        }
                    }
                    continue;
                }
            }
            self.emit_statement(file, statement, chain);
        }

        self.scopes.pop();
    }

    fn hoist_locals(&mut self, block: &SyntaxNode) {
        for statement in block.children() {
            if !matches!(statement.kind(), SyntaxKind::LetStmt | SyntaxKind::VarDecl) {
                continue;
            }
            let Some(name) = direct_ident(&statement) else {
                continue;
            };

            if let Some(fields) = self.list_struct_leaves(&statement) {
                let unique = self.unique_list_name(&name);
                let scope = self.active_name();
                let info = self.add_packed_lists(&unique, &scope, false, &fields);
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name, Binding::List(info));
                }
                continue;
            }

            if let Some(elem) = declared_or_inferred_list_elem(&statement) {
                let unique = self.unique_list_name(&name);
                let id = self.local_list_id(&unique);
                if let Some(target) = self.targets.get_mut(self.active) {
                    target.lists.insert(
                        id.clone(),
                        ListDef {
                            name: unique.clone(),
                            contents: Vec::new(),
                        },
                    );
                }
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name, Binding::List(ListInfo::scalar(unique, id, elem)));
                }
                continue;
            }

            let literal = statement
                .children()
                .find(|child| child.kind() == SyntaxKind::StructLitExpr);
            let shape = match self.declared_shape(&statement) {
                Some(shape @ Shape::Struct(_)) => Some(shape),
                Some(_) => None,
                None => literal
                    .as_ref()
                    .and_then(|literal| self.literal_shape(literal)),
            };
            if let Some(shape @ Shape::Struct(_)) = shape {
                let binding = self.allocate_struct_binding(&name, &shape);
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name, binding);
                }
                continue;
            }

            let unique = self.unique_var_name(&name);
            let id = self.local_var_id(&unique);

            if let Some(target) = self.targets.get_mut(self.active) {
                target.variables.insert(
                    id.clone(),
                    Variable {
                        name: unique.clone(),
                        value: IrValue::Int(0),
                    },
                );
            }
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(
                    name,
                    Binding::Var(VarInfo {
                        name: unique,
                        id,
                        ty: ValTy::Num,
                    }),
                );
            }
        }
    }

    fn unique_var_name(&mut self, preferred: &str) -> String {
        self.local_counter += 1;
        let taken = self.targets.get(self.active).is_some_and(|target| {
            target
                .variables
                .values()
                .any(|variable| variable.name == preferred)
        });
        if taken {
            format!("{preferred}${}", self.local_counter)
        } else {
            preferred.to_owned()
        }
    }

    fn local_var_id(&self, unique: &str) -> Id {
        let target_name = self
            .targets
            .get(self.active)
            .map_or_else(String::new, |target| target.name.clone());
        heddle_ir::ids::variable_id(&target_name, unique)
    }

    fn lookup_binding(&self, name: &str) -> Option<Binding> {
        for scope in self.scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return Some(binding.clone());
            }
        }
        None
    }

    fn emit_let(&mut self, file: usize, statement: &SyntaxNode, chain: &mut Chain) {
        let Some(name) = direct_ident(statement) else {
            return;
        };

        if let Some(Binding::Struct { fields }) = self.lookup_binding(&name) {
            if let Some(expression) = statement
                .children()
                .find(|child| child.kind() != SyntaxKind::TypeRef)
            {
                self.assign_struct_expr(file, &expression, &fields, chain, true);
            }
            return;
        }

        if let Some(Binding::List(info)) = self.lookup_binding(&name) {
            self.emit_list_init(file, statement, &info, chain);
            return;
        }

        let Some(Binding::Var(info)) = self.lookup_binding(&name) else {
            return;
        };
        let Some(value) = statement
            .children()
            .find(|child| child.kind() != SyntaxKind::TypeRef)
        else {
            return;
        };

        self.store(chain, &info, &value, file, false, false);
    }

    /// Copies a struct-valued expression into the scalar variables of `dest`.
    ///
    /// Literal initialisers assign field by field (the common fresh-variable case). Any
    /// other source is first evaluated into temporaries so an assignment like
    /// `v = .{ x: v.y, y: v.x }` or `a = b` cannot overwrite a value it still needs.
    fn assign_struct_expr(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
        dest: &BTreeMap<String, Binding>,
        chain: &mut Chain,
        allow_direct_literal: bool,
    ) {
        let mut dest_leaves: Vec<(String, VarInfo)> = Vec::new();
        collect_var_leaves(dest, &mut Vec::new(), &mut dest_leaves);
        let Some(values) = self.lower_struct_expr(file, expr) else {
            self.report(file, expr, "expected a struct value");
            return;
        };

        if allow_direct_literal && expr.kind() == SyntaxKind::StructLitExpr {
            for (path, info) in dest_leaves {
                if let Some(value) = values.get(&path) {
                    let mut block = Block::new("data_setvariableto");
                    block
                        .fields
                        .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
                    block.inputs.insert("VALUE".to_owned(), value.input.clone());
                    self.push(chain, block);
                }
            }
            return;
        }

        let mut temps: Vec<(String, VarInfo)> = Vec::new();
        for (path, value) in &values {
            let temp = self.temp_var(value.ty);
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), bound_field(&temp.name, &temp.id));
            set.inputs.insert("VALUE".to_owned(), value.input.clone());
            self.push(chain, set);
            temps.push((path.clone(), temp));
        }

        for (path, temp) in &temps {
            let Some((_, info)) = dest_leaves.iter().find(|(leaf, _)| leaf == path) else {
                continue;
            };
            let read = self.variable_block(temp);
            let mut block = Block::new("data_setvariableto");
            block
                .fields
                .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
            block.inputs.insert("VALUE".to_owned(), temp.ty.wrap(&read));
            self.push(chain, block);
        }
    }

    fn temp_var(&mut self, ty: ValTy) -> VarInfo {
        self.temp_counter += 1;
        let name = format!("__heddle_tmp_{}", self.temp_counter);
        self.allocate_var(&name, ty)
    }

    /// Lowers a struct-valued expression into a flat map of field paths -> scalar values.
    fn lower_struct_expr(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
    ) -> Option<BTreeMap<String, Lowered>> {
        let previous = self.set_span(expr);
        let lowered = self.lower_struct_expr_inner(file, expr);
        self.span = previous;
        lowered
    }

    fn lower_struct_expr_inner(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
    ) -> Option<BTreeMap<String, Lowered>> {
        match expr.kind() {
            SyntaxKind::ParenExpr => {
                let inner = expr.children().next()?;
                self.lower_struct_expr_inner(file, &inner)
            }
            SyntaxKind::StructLitExpr => self.lower_struct_literal(file, expr),
            SyntaxKind::IfExpr => self.lower_struct_if(file, expr),
            SyntaxKind::PathExpr | SyntaxKind::FieldExpr | SyntaxKind::CallExpr => {
                match self.try_resolve_place_binding(file, expr)? {
                    Binding::Struct { fields } => Some(self.lower_binding_struct(&fields)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn lower_struct_literal(
        &mut self,
        file: usize,
        literal: &SyntaxNode,
    ) -> Option<BTreeMap<String, Lowered>> {
        let list = literal
            .children()
            .find(|child| child.kind() == SyntaxKind::FieldInitList);
        let mut out = BTreeMap::new();
        let Some(list) = list else {
            return Some(out);
        };
        for init in list
            .children()
            .filter(|child| child.kind() == SyntaxKind::FieldInit)
        {
            let Some(name) = direct_ident(&init) else {
                continue;
            };
            match init.children().next() {
                Some(value_expr) => match self.lower_struct_or_scalar(file, &value_expr) {
                    LoweredValue::Scalar(value) => {
                        out.insert(name, value);
                    }
                    LoweredValue::Struct(nested) => {
                        for (path, value) in nested {
                            out.insert(format!("{name}.{path}"), value);
                        }
                    }
                },
                None => match self.lookup_binding(&name) {
                    Some(Binding::Struct { fields }) => {
                        for (path, value) in self.lower_binding_struct(&fields) {
                            out.insert(format!("{name}.{path}"), value);
                        }
                    }
                    _ => {
                        let value = self.lower_name(file, &init, &name);
                        out.insert(name, value);
                    }
                },
            }
        }
        Some(out)
    }

    fn lower_struct_or_scalar(&mut self, file: usize, expr: &SyntaxNode) -> LoweredValue {
        match expr.kind() {
            SyntaxKind::ParenExpr => match expr.children().next() {
                Some(inner) => self.lower_struct_or_scalar(file, &inner),
                None => LoweredValue::Scalar(self.error_value()),
            },
            SyntaxKind::StructLitExpr => {
                LoweredValue::Struct(self.lower_struct_literal(file, expr).unwrap_or_default())
            }
            SyntaxKind::PathExpr | SyntaxKind::FieldExpr | SyntaxKind::CallExpr => {
                match self.try_resolve_place_binding(file, expr) {
                    Some(Binding::Struct { fields }) => {
                        LoweredValue::Struct(self.lower_binding_struct(&fields))
                    }
                    Some(binding @ (Binding::Var(_) | Binding::Arg { .. })) => {
                        match self.lower_scalar_binding(&binding) {
                            Some(value) => LoweredValue::Scalar(value),
                            None => LoweredValue::Scalar(self.error_value()),
                        }
                    }
                    _ => LoweredValue::Scalar(self.lower_value(file, expr)),
                }
            }
            _ => LoweredValue::Scalar(self.lower_value(file, expr)),
        }
    }

    fn lower_binding_struct(
        &mut self,
        fields: &BTreeMap<String, Binding>,
    ) -> BTreeMap<String, Lowered> {
        let mut out = BTreeMap::new();
        for (name, binding) in fields {
            match binding {
                Binding::Struct { fields: nested } => {
                    for (path, value) in self.lower_binding_struct(nested) {
                        out.insert(format!("{name}.{path}"), value);
                    }
                }
                Binding::Var(_) | Binding::Arg { .. } => {
                    if let Some(value) = self.lower_scalar_binding(binding) {
                        out.insert(name.clone(), value);
                    }
                }
                Binding::List(_) => {}
            }
        }
        out
    }

    fn lower_scalar_binding(&mut self, binding: &Binding) -> Option<Lowered> {
        match binding {
            Binding::Var(info) => {
                let id = self.variable_block(info);
                Some(Lowered {
                    input: info.ty.wrap(&id),
                    ty: info.ty,
                })
            }
            Binding::Arg { name, ty } => {
                let opcode = if *ty == ValTy::Bool {
                    "argument_reporter_boolean"
                } else {
                    "argument_reporter_string_number"
                };
                let mut block = Block::new(opcode);
                block.fields.insert("VALUE".to_owned(), plain_field(name));
                let id = self.push_block(block);
                Some(Lowered {
                    input: ty.wrap(&id),
                    ty: *ty,
                })
            }
            _ => None,
        }
    }

    /// Resolves a path/field/call expression to its binding without reporting diagnostics.
    fn try_resolve_place_binding(&mut self, file: usize, expr: &SyntaxNode) -> Option<Binding> {
        match expr.kind() {
            SyntaxKind::ParenExpr => {
                let inner = expr.children().next()?;
                self.try_resolve_place_binding(file, &inner)
            }
            SyntaxKind::PathExpr => {
                let name = single_ident(expr)?;
                self.lookup_binding(&name)
            }
            SyntaxKind::FieldExpr => {
                let base = expr.children().next()?;
                if base.kind() == SyntaxKind::IndexExpr {
                    return None;
                }
                let field = direct_ident(expr)?;
                let binding = self.try_resolve_place_binding(file, &base)?;
                match binding {
                    Binding::Struct { fields } => fields.get(&field).cloned(),
                    _ => None,
                }
            }
            SyntaxKind::CallExpr => {
                let callee = callee_name(expr)?;
                let key = self.resolve_fn(file, &callee)?;
                let sig = self.fns.get(&key).cloned()?;
                if !matches!(sig.ret, Some(Binding::Struct { .. })) {
                    return None;
                }
                Some(self.emit_struct_returning_call(file, expr, &sig))
            }
            _ => None,
        }
    }

    /// Emits a call to a struct-returning function once and copies each result leaf into a
    /// per-call-site temporary, so reading multiple fields does not call the function twice.
    fn emit_struct_returning_call(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        sig: &FnSig,
    ) -> Binding {
        let block = self.build_procedure_call(file, call, sig);
        let call_id = self.push_block(block);
        self.pending.push(call_id);

        let Some(Binding::Struct { fields: template }) = sig.ret.clone() else {
            return Binding::Struct {
                fields: BTreeMap::new(),
            };
        };
        let (temp_fields, copies) = self.struct_temporaries(&template, &template);
        for (dest, source) in copies {
            let read = self.variable_block(&source);
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), bound_field(&dest.name, &dest.id));
            set.inputs.insert("VALUE".to_owned(), source.ty.wrap(&read));
            let set_id = self.push_block(set);
            self.pending.push(set_id);
        }
        Binding::Struct {
            fields: temp_fields,
        }
    }

    fn struct_temporaries(
        &mut self,
        template: &BTreeMap<String, Binding>,
        source: &BTreeMap<String, Binding>,
    ) -> (BTreeMap<String, Binding>, Vec<(VarInfo, VarInfo)>) {
        let mut temp_fields = BTreeMap::new();
        let mut copies = Vec::new();
        for (name, binding) in template {
            match binding {
                Binding::Struct { fields: nested } => {
                    let sub_source = match source.get(name) {
                        Some(Binding::Struct { fields }) => fields.clone(),
                        _ => BTreeMap::new(),
                    };
                    let (sub_temps, sub_copies) = self.struct_temporaries(nested, &sub_source);
                    temp_fields.insert(name.clone(), Binding::Struct { fields: sub_temps });
                    copies.extend(sub_copies);
                }
                Binding::Var(info) => {
                    let temp = self.call_temp(info.ty);
                    if let Some(Binding::Var(source_info)) = source.get(name) {
                        copies.push((temp.clone(), source_info.clone()));
                    }
                    temp_fields.insert(name.clone(), Binding::Var(temp));
                }
                _ => {}
            }
        }
        (temp_fields, copies)
    }

    /// Emits `set`, `change by`, or `change by -value` into one variable.
    fn store(
        &mut self,
        chain: &mut Chain,
        info: &VarInfo,
        value: &SyntaxNode,
        file: usize,
        change: bool,
        negate: bool,
    ) {
        let mut lowered = self.lower_value(file, value);
        if negate {
            let mut neg = Block::new("operator_subtract");
            neg.inputs.insert("NUM1".to_owned(), num_input(0.0));
            neg.inputs.insert("NUM2".to_owned(), lowered.input);
            let id = self.push_block(neg);
            lowered.input = over_num(id.clone());
        }

        let mut block = Block::new(if change {
            "data_changevariableby"
        } else {
            "data_setvariableto"
        });
        block
            .fields
            .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
        block.inputs.insert("VALUE".to_owned(), lowered.input);
        self.push(chain, block);
    }

    fn emit_statement(&mut self, file: usize, statement: &SyntaxNode, chain: &mut Chain) {
        let previous = self.set_span(statement);
        match statement.kind() {
            SyntaxKind::ExprStmt => {
                if let Some(expr) = statement.children().next() {
                    self.emit_expression_statement(file, &expr, chain);
                }
            }
            SyntaxKind::AssignStmt => self.emit_assignment(file, statement, chain),
            SyntaxKind::ReturnStmt => self.emit_return(file, statement, chain),
            SyntaxKind::LetStmt | SyntaxKind::VarDecl => self.emit_let(file, statement, chain),
            _ => self.report(file, statement, "unsupported statement"),
        }
        self.span = previous;
        self.pending.clear();
    }

    fn emit_return(&mut self, file: usize, statement: &SyntaxNode, chain: &mut Chain) {
        if !self.in_function {
            self.report(file, statement, "`return` outside a function");
            return;
        }

        if let Some(slot) = self.return_slot.clone() {
            if let Some(expression) = statement.children().next() {
                match slot {
                    Binding::Var(info) => {
                        let value = self.lower_value(file, &expression);
                        let mut store = Block::new("data_setvariableto");
                        store
                            .fields
                            .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
                        store.inputs.insert("VALUE".to_owned(), value.input);
                        self.push(chain, store);
                    }
                    Binding::Struct { fields } => {
                        self.assign_struct_expr(file, &expression, &fields, chain, true);
                    }
                    Binding::Arg { .. } | Binding::List(_) => {}
                }
            }
        }

        // `stop this script` inside a custom block returns to the caller.
        let mut stop = Block::new("control_stop");
        stop.fields
            .insert("STOP_OPTION".to_owned(), plain_field("this script"));
        stop.mutation = Some(ir_object([
            ("tagName", ir_text("mutation")),
            ("children", IrValue::Array(Vec::new())),
            ("hasnext", ir_text("false")),
        ]));
        self.push(chain, stop);
    }

    fn emit_expression_statement(&mut self, file: usize, expr: &SyntaxNode, chain: &mut Chain) {
        match expr.kind() {
            SyntaxKind::CallExpr => {
                let Some(callee) = callee_name(expr) else {
                    self.report(file, expr, "only named calls are lowered");
                    return;
                };
                self.emit_call_statement(file, expr, &callee, chain);
            }
            SyntaxKind::IfExpr => self.emit_if(file, expr, chain),
            SyntaxKind::RepeatExpr => self.emit_loop(file, expr, chain, "control_repeat"),
            SyntaxKind::ForeverExpr => self.emit_loop(file, expr, chain, "control_forever"),
            SyntaxKind::WhileExpr => self.emit_loop(file, expr, chain, "control_repeat_until"),
            SyntaxKind::ForExpr => self.emit_for(file, expr, chain),
            SyntaxKind::BlockExpr => {
                if let Some(body) = expr.children().find(|c| c.kind() == SyntaxKind::Block) {
                    self.emit_statements(file, &body, chain, None);
                }
            }
            _ => self.report(file, expr, "expression has no effect"),
        }
    }

    fn emit_assignment(&mut self, file: usize, statement: &SyntaxNode, chain: &mut Chain) {
        let Some(lhs) = statement.children().next() else {
            return;
        };
        let Some(value) = statement.children().nth(1) else {
            return;
        };

        let change = direct_token(statement, SyntaxKind::PlusEq).is_some()
            || direct_token(statement, SyntaxKind::MinusEq).is_some();
        let negate = direct_token(statement, SyntaxKind::MinusEq).is_some();

        if let Some(name) = single_ident(&lhs) {
            if let Some(Binding::Struct { fields }) = self.lookup_binding(&name) {
                if change {
                    self.report(
                        file,
                        &lhs,
                        format!("`{name}` is a struct; assign one of its fields"),
                    );
                } else {
                    self.assign_struct_expr(file, &value, &fields, chain, false);
                }
                return;
            }
            let info = match self.lookup_binding(&name) {
                Some(Binding::Var(info)) => Some(info),
                Some(Binding::Arg { .. }) => {
                    self.report(file, &lhs, "cannot assign to a procedure argument");
                    return;
                }
                _ => self.lookup_var(&name),
            };
            let Some(info) = info else {
                self.report(file, &lhs, format!("unknown variable `{name}`"));
                return;
            };
            self.store(chain, &info, &value, file, change, negate);
            return;
        }

        if lhs.kind() == SyntaxKind::FieldExpr {
            if let Some(access) = indexed_field_chain(&lhs) {
                let op = if negate {
                    AssignOp::Sub
                } else if change {
                    AssignOp::Add
                } else {
                    AssignOp::Set
                };
                self.assign_packed_field(file, &lhs, &access, &value, chain, op);
                return;
            }
            let Some(base_node) = lhs.children().next() else {
                return;
            };
            let Some(field) = direct_ident(&lhs) else {
                self.report(file, &lhs, "field name is missing");
                return;
            };
            let Some(base_binding) = self.try_resolve_place_binding(file, &base_node) else {
                let label = single_ident(&base_node).unwrap_or_else(|| "expression".to_owned());
                self.report(
                    file,
                    &lhs,
                    format!("`{label}` is not a struct, so it has no field `{field}`"),
                );
                return;
            };
            match base_binding {
                Binding::Struct { fields } => match fields.get(&field).cloned() {
                    Some(Binding::Var(info)) => {
                        self.store(chain, &info, &value, file, change, negate);
                    }
                    Some(Binding::Struct { fields: nested }) => {
                        if change {
                            self.report(
                                file,
                                &lhs,
                                format!("`{field}` is a struct; assign one of its fields"),
                            );
                        } else {
                            self.assign_struct_expr(file, &value, &nested, chain, false);
                        }
                    }
                    Some(Binding::Arg { .. }) => {
                        self.report(file, &lhs, "cannot assign to a procedure argument");
                    }
                    Some(Binding::List(_)) => {
                        self.report(file, &lhs, format!("`{field}` is a list, not a field"));
                    }
                    None => {
                        self.report(file, &lhs, format!("struct has no field `{field}`"));
                    }
                },
                Binding::Var(_) | Binding::Arg { .. } | Binding::List(_) => {
                    let label = single_ident(&base_node).unwrap_or_else(|| "expression".to_owned());
                    self.report(
                        file,
                        &lhs,
                        format!("`{label}` is not a struct, so it has no field `{field}`"),
                    );
                }
            }
            return;
        }

        if lhs.kind() == SyntaxKind::IndexExpr {
            let mut parts = lhs.children();
            let (Some(base), Some(index_node)) = (parts.next(), parts.next()) else {
                return;
            };
            let Some(info) = self.list_ref(&base) else {
                self.report(file, &base, "only a whole list variable can be indexed");
                return;
            };
            if info.is_packed() {
                self.report(
                    file,
                    &lhs,
                    "index into a struct list, then assign one of its fields",
                );
                return;
            }
            let index = self.list_index_input(file, &index_node);
            let value = self.lower_value(file, &value);
            let item = if change {
                let mut get = Block::new("data_itemoflist");
                get.fields
                    .insert("LIST".to_owned(), bound_field(&info.name, &info.id));
                get.inputs.insert("INDEX".to_owned(), index.clone());
                let get_id = self.push_block(get);
                let mut operation = Block::new(if negate {
                    "operator_subtract"
                } else {
                    "operator_add"
                });
                operation
                    .inputs
                    .insert("NUM1".to_owned(), ValTy::Num.wrap(&get_id));
                operation.inputs.insert("NUM2".to_owned(), value.input);
                let operation_id = self.push_block(operation);
                ValTy::Num.wrap(&operation_id)
            } else {
                value.input
            };

            let mut block = Block::new("data_replaceitemoflist");
            block
                .fields
                .insert("LIST".to_owned(), bound_field(&info.name, &info.id));
            block.inputs.insert("INDEX".to_owned(), index);
            block.inputs.insert("ITEM".to_owned(), item);
            self.push(chain, block);
            return;
        }

        self.report(file, &lhs, "only variable and field assignment is lowered");
    }

    fn emit_if(&mut self, file: usize, expr: &SyntaxNode, chain: &mut Chain) {
        let children: Vec<SyntaxNode> = expr.children().collect();
        let Some(condition_node) = children.first() else {
            return;
        };
        let then_index = children
            .iter()
            .position(|child| child.kind() == SyntaxKind::Block);
        let then_branch = then_index.and_then(|index| children.get(index));
        let otherwise = then_index.and_then(|index| {
            children[index + 1..]
                .iter()
                .find(|child| matches!(child.kind(), SyntaxKind::Block | SyntaxKind::IfExpr))
        });

        let condition = self.lower_value(file, condition_node);

        if self.optimize {
            if let Some(value) = primitive_bool(&condition.input) {
                self.stats.simplified += 1;
                let taken = if value { then_branch } else { otherwise };
                if let Some(taken) = taken {
                    if taken.kind() == SyntaxKind::IfExpr {
                        self.emit_if(file, taken, chain);
                    } else {
                        self.emit_statements(file, taken, chain, None);
                    }
                }
                return;
            }
        }

        let has_else = otherwise.is_some();
        let mut block = Block::new(if has_else {
            "control_if_else"
        } else {
            "control_if"
        });
        block.inputs.insert("CONDITION".to_owned(), condition.input);
        let id = self.push(chain, block);

        if let Some(first) = then_branch.and_then(|branch| self.nested(file, branch, &id)) {
            self.set_input(&id, "SUBSTACK", as_block(first));
        }
        if let Some(first) = otherwise.and_then(|branch| self.nested(file, branch, &id)) {
            self.set_input(&id, "SUBSTACK2", as_block(first));
        }
    }

    /// Lowers an `if` expression that stands in a value position: each branch stores its
    /// tail expression into a shared temporary, and the expression reads that temporary.
    ///
    /// The control blocks are high-level statements, so they are queued in `pending` for
    /// the enclosing statement to chain before it reads the result.
    fn lower_if_value(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        let mut results = ValueIfResult::Scalar(None);
        let mut chain = Chain::default();
        self.emit_if_value_chain(file, expr, &mut results, &mut chain);
        self.flush_pending(&mut chain);
        self.pending = self.collect_chain_ids(&chain);
        match results {
            ValueIfResult::Scalar(Some(temp)) => {
                let read = self.variable_block(&temp);
                Lowered {
                    input: temp.ty.wrap(&read),
                    ty: temp.ty,
                }
            }
            _ => {
                self.report(file, expr, "`if` expression has no value");
                self.error_value()
            }
        }
    }

    /// Lowers a struct-valued `if` expression into temporaries, one per scalar leaf.
    fn lower_struct_if(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
    ) -> Option<BTreeMap<String, Lowered>> {
        let mut results = ValueIfResult::Struct(None);
        let mut chain = Chain::default();
        self.emit_if_value_chain(file, expr, &mut results, &mut chain);
        self.flush_pending(&mut chain);
        self.pending = self.collect_chain_ids(&chain);
        match results {
            ValueIfResult::Struct(Some(temps)) => {
                let mut out = BTreeMap::new();
                for (path, temp) in &temps {
                    let read = self.variable_block(temp);
                    out.insert(
                        path.clone(),
                        Lowered {
                            input: temp.ty.wrap(&read),
                            ty: temp.ty,
                        },
                    );
                }
                Some(out)
            }
            _ => {
                self.report(file, expr, "`if` expression has no value");
                None
            }
        }
    }

    fn emit_if_value_chain(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
        results: &mut ValueIfResult,
        chain: &mut Chain,
    ) {
        let children: Vec<SyntaxNode> = expr.children().collect();
        let Some(condition_node) = children.first() else {
            return;
        };
        let then_index = children
            .iter()
            .position(|child| child.kind() == SyntaxKind::Block);
        let then_branch = then_index.and_then(|index| children.get(index));
        let otherwise = then_index.and_then(|index| {
            children[index + 1..]
                .iter()
                .find(|child| matches!(child.kind(), SyntaxKind::Block | SyntaxKind::IfExpr))
        });

        let condition = self.lower_value(file, condition_node);
        let mut block = Block::new("control_if_else");
        block.inputs.insert("CONDITION".to_owned(), condition.input);
        let id = self.push(chain, block);

        if let Some(branch) = then_branch {
            let mut branch_chain = Chain::default();
            self.emit_if_value_branch(file, branch, results, &mut branch_chain);
            self.attach_substack(&id, "SUBSTACK", branch_chain);
        }

        let mut else_chain = Chain::default();
        if let Some(branch) = otherwise {
            self.emit_if_value_branch(file, branch, results, &mut else_chain);
        } else {
            // A missing `else` yields the type's empty value, not the previous result.
            self.store_default_results(results, &mut else_chain);
        }
        self.attach_substack(&id, "SUBSTACK2", else_chain);
    }

    fn emit_if_value_branch(
        &mut self,
        file: usize,
        branch: &SyntaxNode,
        results: &mut ValueIfResult,
        chain: &mut Chain,
    ) {
        match branch.kind() {
            SyntaxKind::Block => self.emit_if_value_block(file, branch, results, chain),
            SyntaxKind::IfExpr => self.emit_if_value_chain(file, branch, results, chain),
            _ => self.assign_result(file, branch, results, chain),
        }
    }

    fn emit_if_value_block(
        &mut self,
        file: usize,
        block: &SyntaxNode,
        results: &mut ValueIfResult,
        chain: &mut Chain,
    ) {
        self.scopes.push(BTreeMap::new());
        self.hoist_locals(block);
        let statements: Vec<SyntaxNode> = block.children().collect();
        let tail_index = value_tail_index(block, &statements);
        if tail_index.is_none() {
            self.report(file, block, "`if` branch has no value");
        }
        for (index, statement) in statements.iter().enumerate() {
            if Some(index) == tail_index {
                if let Some(expression) = statement.children().next() {
                    self.assign_result(file, &expression, results, chain);
                }
            } else {
                self.emit_statement(file, statement, chain);
            }
        }
        self.scopes.pop();
    }

    fn assign_result(
        &mut self,
        file: usize,
        expression: &SyntaxNode,
        results: &mut ValueIfResult,
        chain: &mut Chain,
    ) {
        match results {
            ValueIfResult::Scalar(slot) => {
                let mut value = self.lower_value(file, expression);
                let temp = if let Some(temp) = slot.clone() {
                    temp
                } else {
                    let temp = self.temp_var(value.ty);
                    *slot = Some(temp.clone());
                    temp
                };
                if value.ty != temp.ty {
                    value = self.coerce(value, temp.ty);
                }
                let mut set = Block::new("data_setvariableto");
                set.fields
                    .insert("VARIABLE".to_owned(), bound_field(&temp.name, &temp.id));
                set.inputs.insert("VALUE".to_owned(), value.input);
                self.push(chain, set);
            }
            ValueIfResult::Struct(slot) => {
                let Some(values) = self.lower_struct_expr(file, expression) else {
                    self.report(file, expression, "expected a struct value");
                    return;
                };
                let temps = if let Some(temps) = slot.clone() {
                    temps
                } else {
                    let mut temps = BTreeMap::new();
                    for (path, value) in &values {
                        let temp = self.temp_var(value.ty);
                        temps.insert(path.clone(), temp);
                    }
                    *slot = Some(temps.clone());
                    temps
                };
                for (path, temp) in &temps {
                    let value = match values.get(path) {
                        Some(value) if value.ty == temp.ty => value.clone(),
                        Some(value) => self.coerce(value.clone(), temp.ty),
                        None => {
                            self.report(
                                file,
                                expression,
                                format!("`if` branch is missing field `{path}`"),
                            );
                            Lowered {
                                input: default_scalar_input(temp.ty),
                                ty: temp.ty,
                            }
                        }
                    };
                    let mut set = Block::new("data_setvariableto");
                    set.fields
                        .insert("VARIABLE".to_owned(), bound_field(&temp.name, &temp.id));
                    set.inputs.insert("VALUE".to_owned(), value.input);
                    self.push(chain, set);
                }
            }
        }
    }

    fn store_default_results(&mut self, results: &ValueIfResult, chain: &mut Chain) {
        let temps: Vec<VarInfo> = match results {
            ValueIfResult::Scalar(Some(temp)) => vec![temp.clone()],
            ValueIfResult::Struct(Some(temps)) => temps.values().cloned().collect(),
            _ => Vec::new(),
        };
        for temp in temps {
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), bound_field(&temp.name, &temp.id));
            set.inputs
                .insert("VALUE".to_owned(), default_scalar_input(temp.ty));
            self.push(chain, set);
        }
    }

    fn attach_substack(&mut self, parent: &Id, input: &str, chain: Chain) {
        let Some(first) = chain.first else {
            return;
        };
        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(entry) = target.blocks.get_mut(&first) {
                entry.parent = Some(parent.clone());
            }
        }
        self.set_input(parent, input, as_block(first));
    }

    fn collect_chain_ids(&self, chain: &Chain) -> Vec<Id> {
        let mut ids = Vec::new();
        let mut cursor = chain.first.clone();
        while let Some(id) = cursor {
            let next = self
                .targets
                .get(self.active)
                .and_then(|target| target.blocks.get(&id))
                .and_then(|block| block.next.clone());
            ids.push(id);
            cursor = next;
        }
        ids
    }

    fn emit_loop(&mut self, file: usize, expr: &SyntaxNode, chain: &mut Chain, opcode: &str) {
        let body = expr
            .children()
            .find(|child| child.kind() == SyntaxKind::Block);

        let mut block = Block::new(opcode);
        match opcode {
            "control_repeat" | "control_repeat_until" => {
                if let Some(header) = expr.children().find(|c| c.kind() != SyntaxKind::Block) {
                    let lowered = self.lower_value(file, &header);
                    if opcode == "control_repeat" {
                        block.inputs.insert("TIMES".to_owned(), lowered.input);
                    } else {
                        let mut negate = Block::new("operator_not");
                        negate.inputs.insert("OPERAND".to_owned(), lowered.input);
                        let id = self.push_block(negate);
                        block
                            .inputs
                            .insert("CONDITION".to_owned(), as_block(id.clone()));
                    }
                }
            }
            _ => {}
        }

        let id = self.push(chain, block);
        if let Some(body) = body {
            if let Some(first) = self.nested(file, &body, &id) {
                self.set_input(&id, "SUBSTACK", as_block(first.clone()));
            }
        }
    }

    fn emit_for(&mut self, file: usize, expr: &SyntaxNode, chain: &mut Chain) {
        let Some(var_name) = direct_ident(expr) else {
            self.report(file, expr, "`for` needs a loop variable");
            return;
        };
        let Some(iterable) = expr
            .children()
            .find(|child| !matches!(child.kind(), SyntaxKind::Block | SyntaxKind::TypeRef))
        else {
            self.report(file, expr, "`for` needs a range or a list to iterate");
            return;
        };
        if iterable.kind() != SyntaxKind::BinaryExpr {
            self.emit_for_list(file, expr, &var_name, &iterable, chain);
            return;
        }
        let range = iterable;
        if direct_token(&range, SyntaxKind::DotDot).is_none() {
            self.report(file, expr, "`for` needs a range like `0..10`");
            return;
        }

        let mut parts = range.children();
        let (Some(start), Some(end)) = (parts.next(), parts.next()) else {
            return;
        };

        let info = self.allocate_var(&var_name, ValTy::Num);

        let start_value = self.lower_value(file, &start);
        let mut set = Block::new("data_setvariableto");
        set.fields
            .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
        set.inputs.insert("VALUE".to_owned(), start_value.input);
        self.push(chain, set);

        let end_value = self.lower_value(file, &end);
        let current = {
            let mut block = Block::new("data_variable");
            block
                .fields
                .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
            let id = self.push_block(block);
            over_num(id.clone())
        };
        let mut difference = Block::new("operator_subtract");
        difference.inputs.insert("NUM1".to_owned(), end_value.input);
        difference.inputs.insert("NUM2".to_owned(), current);
        let difference_id = self.push_block(difference);

        let mut repeat = Block::new("control_repeat");
        repeat
            .inputs
            .insert("TIMES".to_owned(), over_num(difference_id.clone()));
        let repeat_id = self.push(chain, repeat);

        // The loop variable is loop-local: push a fresh scope, bind the freshly allocated
        // variable in it, and pop it after the body and step so an outer name survives.
        self.scopes.push(BTreeMap::new());
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(var_name.clone(), Binding::Var(info.clone()));
        }

        let mut body_chain = Chain {
            first: None,
            last: None,
        };
        if let Some(body) = expr
            .children()
            .find(|child| child.kind() == SyntaxKind::Block)
        {
            self.emit_statements(file, &body, &mut body_chain, None);
        }

        let mut step = Block::new("data_changevariableby");
        step.fields
            .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
        step.inputs.insert("VALUE".to_owned(), num_input(1.0));
        self.push(&mut body_chain, step);
        self.scopes.pop();

        if let Some(first) = body_chain.first.clone() {
            if let Some(target) = self.targets.get_mut(self.active) {
                if let Some(block) = target.blocks.get_mut(&first) {
                    block.parent = Some(repeat_id.clone());
                }
            }
            self.set_input(&repeat_id, "SUBSTACK", as_block(first.clone()));
        }
    }

    /// Lowers `for name in list`: count the list length, read each element at a
    /// zero-based temporary index, and bind the loop variable in a loop-local scope.
    fn emit_for_list(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
        var_name: &str,
        iterable: &SyntaxNode,
        chain: &mut Chain,
    ) {
        let Some(list) = self.list_ref(iterable) else {
            self.report(
                file,
                iterable,
                "`for` over anything but a range or a list variable is not lowered yet",
            );
            return;
        };

        let index = self.temp_var(ValTy::Num);
        let mut set_index = Block::new("data_setvariableto");
        set_index
            .fields
            .insert("VARIABLE".to_owned(), bound_field(&index.name, &index.id));
        set_index.inputs.insert("VALUE".to_owned(), num_input(0.0));
        self.push(chain, set_index);

        let (length_name, length_id) = {
            let (name, id) = list.primary();
            (name.to_owned(), id.clone())
        };
        let mut length = Block::new("data_lengthoflist");
        length
            .fields
            .insert("LIST".to_owned(), bound_field(&length_name, &length_id));
        let length_id = self.push_block(length);

        let mut repeat = Block::new("control_repeat");
        repeat
            .inputs
            .insert("TIMES".to_owned(), ValTy::Num.wrap(&length_id));
        let repeat_id = self.push(chain, repeat);

        self.scopes.push(BTreeMap::new());
        let mut body_chain = Chain::default();

        if let Some(fields) = list.packed.clone() {
            let shape = shape_from_packed(&fields);
            let binding = self.allocate_struct_binding(var_name, &shape);
            for field in &fields {
                let Some(var) = binding_var_at(&binding, &field.path) else {
                    continue;
                };
                let index_input = self.index_value_input(&index);
                let item_id = self.item_block(&field.name, &field.id, index_input);
                let mut set = Block::new("data_setvariableto");
                set.fields
                    .insert("VARIABLE".to_owned(), bound_field(&var.name, &var.id));
                set.inputs
                    .insert("VALUE".to_owned(), field.ty.wrap(&item_id));
                self.push(&mut body_chain, set);
            }
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(var_name.to_owned(), binding);
            }
        } else {
            let info = self.allocate_var(var_name, list.elem);
            let index_input = self.index_value_input(&index);
            let item_id = self.item_block(&list.name, &list.id, index_input);
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
            set.inputs
                .insert("VALUE".to_owned(), list.elem.wrap(&item_id));
            self.push(&mut body_chain, set);
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(var_name.to_owned(), Binding::Var(info));
            }
        }

        if let Some(body) = expr
            .children()
            .find(|child| child.kind() == SyntaxKind::Block)
        {
            self.emit_statements(file, &body, &mut body_chain, None);
        }

        let mut step = Block::new("data_changevariableby");
        step.fields
            .insert("VARIABLE".to_owned(), bound_field(&index.name, &index.id));
        step.inputs.insert("VALUE".to_owned(), num_input(1.0));
        self.push(&mut body_chain, step);
        self.scopes.pop();

        if let Some(first) = body_chain.first.clone() {
            if let Some(target) = self.targets.get_mut(self.active) {
                if let Some(block) = target.blocks.get_mut(&first) {
                    block.parent = Some(repeat_id.clone());
                }
            }
            self.set_input(&repeat_id, "SUBSTACK", as_block(first));
        }
    }

    fn index_value_input(&mut self, index: &VarInfo) -> ValueRef {
        let read_id = self.variable_block(index);
        self.index_input(Lowered {
            input: ValTy::Num.wrap(&read_id),
            ty: ValTy::Num,
        })
    }

    fn item_block(&mut self, name: &str, id: &Id, index: ValueRef) -> Id {
        let mut block = Block::new("data_itemoflist");
        block
            .fields
            .insert("LIST".to_owned(), bound_field(name, id));
        block.inputs.insert("INDEX".to_owned(), index);
        self.push_block(block)
    }

    fn lower_call_inputs(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        sig: &FnSig,
    ) -> Vec<(String, ValueRef)> {
        let args = call_args(call);
        let mut inputs = Vec::new();
        for (index, param) in sig.params.iter().enumerate() {
            let Some(arg_node) = args.get(index) else {
                continue;
            };
            let param_args: Vec<&ArgSig> =
                sig.args.iter().filter(|arg| arg.param == index).collect();
            match &param.shape {
                Shape::Scalar(_) => {
                    if let Some(arg_sig) = param_args.first() {
                        let lowered = self.lower_value(file, arg_node);
                        inputs.push((arg_sig.id.clone(), lowered.input));
                    }
                }
                Shape::Struct(_) => {
                    let Some(values) = self.lower_struct_expr(file, arg_node) else {
                        self.report(file, arg_node, "expected a struct argument");
                        for arg_sig in &param_args {
                            inputs.push((arg_sig.id.clone(), default_scalar_input(arg_sig.ty)));
                        }
                        continue;
                    };
                    for arg_sig in &param_args {
                        let key = arg_sig.path.join(".");
                        let input = values
                            .get(&key)
                            .map(|value| value.input.clone())
                            .unwrap_or_else(|| default_scalar_input(arg_sig.ty));
                        inputs.push((arg_sig.id.clone(), input));
                    }
                }
            }
        }
        inputs
    }

    fn build_procedure_call(&mut self, file: usize, call: &SyntaxNode, sig: &FnSig) -> Block {
        let ids: Vec<&str> = sig.args.iter().map(|arg| arg.id.as_str()).collect();
        let mut block = Block::new("procedures_call");
        block.mutation = Some(ir_object([
            ("tagName", ir_text("mutation")),
            ("children", IrValue::Array(Vec::new())),
            ("proccode", ir_text(sig.proccode.clone())),
            (
                "argumentids",
                ir_text(serde_json::to_string(&ids).unwrap_or_default()),
            ),
            ("warp", ir_text(if sig.warp { "true" } else { "false" })),
        ]));

        for (id, input) in self.lower_call_inputs(file, call, sig) {
            block.inputs.insert(id, input);
        }
        block
    }

    fn variable_block(&mut self, info: &VarInfo) -> Id {
        let mut block = Block::new("data_variable");
        block
            .fields
            .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
        self.push_block(block)
    }

    fn call_temp(&mut self, ty: ValTy) -> VarInfo {
        self.call_counter += 1;
        let name = self.unique_var_name(&format!("call${}", self.call_counter));
        let id = self.local_var_id(&name);
        if let Some(target) = self.targets.get_mut(self.active) {
            target.variables.insert(
                id.clone(),
                Variable {
                    name: name.clone(),
                    value: IrValue::Int(0),
                },
            );
        }
        VarInfo { name, id, ty }
    }

    /// Replaces a statement call with the callee's body, when that cannot change meaning.
    ///
    /// Only unit, non-warp, non-recursive functions with no `return` are inlined. Arguments
    /// are evaluated once into fresh variables, so duplicating a parameter read is safe.
    fn try_inline(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        key: u32,
        sig: &FnSig,
        chain: &mut Chain,
    ) -> bool {
        if !self.optimize {
            return false;
        }
        if sig.ret.is_some() || sig.warp {
            return false;
        }
        if self.inlining.contains(&key) {
            return false;
        }
        let Some((def_file, def)) = self.fn_defs.get(&key).cloned() else {
            return false;
        };
        if def
            .descendants()
            .any(|node| node.kind() == SyntaxKind::ReturnStmt)
        {
            return false;
        }
        let Some(body) = def
            .children()
            .find(|child| child.kind() == SyntaxKind::Block)
        else {
            return false;
        };

        let args = call_args(call);
        if args.len() != sig.params.len() {
            return false;
        }

        let mut scope = BTreeMap::new();
        for (index, param) in sig.params.iter().enumerate() {
            let Some(arg_node) = args.get(index) else {
                return false;
            };
            match &param.shape {
                Shape::Scalar(_) => {
                    let Some(arg_sig) = sig
                        .args
                        .iter()
                        .find(|arg| arg.param == index && arg.path.is_empty())
                    else {
                        return false;
                    };
                    let value = self.lower_value(file, arg_node);
                    let info =
                        self.allocate_var(&format!("__heddle_arg_{}", arg_sig.name), arg_sig.ty);
                    let mut set = Block::new("data_setvariableto");
                    set.fields
                        .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
                    set.inputs.insert("VALUE".to_owned(), value.input);
                    self.push(chain, set);
                    scope.insert(param.name.clone(), Binding::Var(info));
                }
                Shape::Struct(_) => {
                    let binding = self.allocate_struct_binding(
                        &format!("__heddle_arg_{}", param.name),
                        &param.shape,
                    );
                    if let Binding::Struct { fields } = binding.clone() {
                        self.assign_struct_expr(file, arg_node, &fields, chain, true);
                    }
                    scope.insert(param.name.clone(), binding);
                }
            }
        }

        let previous_file = self.active_file;
        self.active_file = def_file;
        self.scopes.push(scope);
        self.inlining.push(key);
        self.emit_statements(def_file, &body, chain, None);
        self.inlining.pop();
        self.scopes.pop();
        self.active_file = previous_file;
        self.stats.inlined += 1;
        true
    }

    /// Drops procedure definitions that nothing calls any more.
    ///
    /// This runs after inlining, so a function whose every call was replaced disappears
    /// together with its prototype and body. Uncalled helpers are removed too.
    fn prune_uncalled_procedures(&mut self) {
        for index in 0..self.targets.len() {
            let called: std::collections::BTreeSet<String> = self.targets[index]
                .blocks
                .values()
                .filter(|block| block.opcode == "procedures_call")
                .filter_map(|block| block.mutation.as_ref())
                .filter_map(|mutation| value_get(mutation, "proccode").and_then(value_str))
                .filter_map(|code| code.split_whitespace().next().map(str::to_owned))
                .collect();

            let definitions: Vec<(Id, String)> = self.targets[index]
                .blocks
                .iter()
                .filter(|(_, block)| block.opcode == "procedures_definition")
                .filter_map(|(id, block)| {
                    let proto = block.inputs.get("custom_block")?.block()?;
                    let proto = self.targets[index].blocks.get(proto)?;
                    let code = value_get(proto.mutation.as_ref()?, "proccode")?;
                    let code = value_str(code)?;
                    Some((id.clone(), code.split_whitespace().next()?.to_owned()))
                })
                .collect();

            for (id, name) in definitions {
                if called.contains(&name) {
                    continue;
                }
                for block_id in script_blocks(&self.targets[index], &id) {
                    self.targets[index].blocks.remove(&block_id);
                    self.map.remove(&block_id);
                }
            }
        }
    }

    fn emit_call_statement(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        callee: &str,
        chain: &mut Chain,
    ) {
        let args = call_args(call);
        let mut inputs = BTreeMap::new();
        let mut fields = BTreeMap::new();

        if matches!(callee, "assert" | "assert_eq" | "assert_ne") {
            self.emit_assertion(file, call, callee, chain);
            return;
        }

        if let Some(key) = self.resolve_fn(file, callee) {
            if let Some(sig) = self.fns.get(&key).cloned() {
                if self.try_inline(file, call, key, &sig, chain) {
                    return;
                }
                let block = self.build_procedure_call(file, call, &sig);
                self.push(chain, block);
                return;
            }
        }

        let opcode = match callee {
            "say" | "think" => {
                let message = args
                    .first()
                    .map(|arg| self.lower_value(file, arg))
                    .map_or_else(|| text_input(""), |lowered| lowered.input);
                inputs.insert("MESSAGE".to_owned(), message);
                if callee == "say" {
                    "looks_say"
                } else {
                    "looks_think"
                }
            }
            "wait" => {
                inputs.insert("DURATION".to_owned(), self.arg(file, args.first(), 1.0));
                "control_wait"
            }
            "wait_until" => {
                let Some(condition) = args.first() else {
                    self.report(file, call, "`wait_until` needs a condition");
                    return;
                };
                inputs.insert(
                    "CONDITION".to_owned(),
                    self.lower_value(file, condition).input,
                );
                "control_wait_until"
            }
            "move" => {
                inputs.insert("STEPS".to_owned(), self.arg(file, args.first(), 10.0));
                "motion_movesteps"
            }
            "turn" => {
                inputs.insert("DEGREES".to_owned(), self.arg(file, args.first(), 15.0));
                "motion_turnright"
            }
            "goto" => {
                inputs.insert("X".to_owned(), self.arg(file, args.first(), 0.0));
                inputs.insert("Y".to_owned(), self.arg(file, args.get(1), 0.0));
                "motion_gotoxy"
            }
            "set_x" => {
                inputs.insert("X".to_owned(), self.arg(file, args.first(), 0.0));
                "motion_setx"
            }
            "set_y" => {
                inputs.insert("Y".to_owned(), self.arg(file, args.first(), 0.0));
                "motion_sety"
            }
            "change_x" => {
                inputs.insert("DX".to_owned(), self.arg(file, args.first(), 10.0));
                "motion_changexby"
            }
            "change_y" => {
                inputs.insert("DY".to_owned(), self.arg(file, args.first(), 10.0));
                "motion_changeyby"
            }
            "show" => "looks_show",
            "hide" => "looks_hide",
            "next_costume" => "looks_nextcostume",
            "set_direction" => {
                inputs.insert("DIRECTION".to_owned(), self.arg(file, args.first(), 90.0));
                "motion_pointindirection"
            }
            "turn_left" => {
                inputs.insert("DEGREES".to_owned(), self.arg(file, args.first(), 15.0));
                "motion_turnleft"
            }
            "delete_clone" => "control_delete_this_clone",
            "stop_all" | "stop_this_script" => "control_stop",
            "broadcast" | "broadcast_and_wait" => {
                let name = args
                    .first()
                    .map(|arg| unquote(arg.text().to_string().as_str()))
                    .unwrap_or_else(|| "message1".to_owned());
                let id = self.broadcast_id(&name);
                inputs.insert(
                    "BROADCAST_INPUT".to_owned(),
                    broadcast_input(name.clone(), id.clone()),
                );
                if callee == "broadcast" {
                    "event_broadcast"
                } else {
                    "event_broadcastandwait"
                }
            }
            "switch_costume" => {
                let name = args
                    .first()
                    .map(|arg| unquote(arg.text().to_string().as_str()))
                    .unwrap_or_else(|| "costume1".to_owned());
                let menu = self.menu("looks_costume", "COSTUME", &name);
                inputs.insert("COSTUME".to_owned(), as_menu(menu.clone()));
                "looks_switchcostumeto"
            }
            "create_clone" => {
                let menu = self.menu("control_create_clone_of_menu", "CLONE_OPTION", "_myself_");
                inputs.insert("CLONE_OPTION".to_owned(), as_menu(menu.clone()));
                "control_create_clone_of"
            }
            "play_sound" | "play_sound_and_wait" => {
                let name = args
                    .first()
                    .map(|arg| unquote(arg.text().to_string().as_str()))
                    .unwrap_or_else(|| "pop".to_owned());
                let menu = self.menu("sound_sounds_menu", "SOUND_MENU", &name);
                inputs.insert("SOUND_MENU".to_owned(), as_menu(menu.clone()));
                if callee == "play_sound" {
                    "sound_play"
                } else {
                    "sound_playuntildone"
                }
            }
            "add_to" => {
                let Some(list) = args.first().and_then(|arg| self.list_ref(arg)) else {
                    self.report(file, call, "`add_to` needs a list as its first argument");
                    return;
                };
                if list.is_packed() {
                    self.emit_packed_add(file, call, args.get(1), &list, chain);
                    return;
                }
                fields.insert("LIST".to_owned(), bound_field(&list.name, &list.id));
                inputs.insert("ITEM".to_owned(), self.arg(file, args.get(1), 0.0));
                "data_addtolist"
            }
            "delete_at" => {
                let Some(list) = args.first().and_then(|arg| self.list_ref(arg)) else {
                    self.report(file, call, "`delete_at` needs a list as its first argument");
                    return;
                };
                if list.is_packed() {
                    self.emit_packed_delete(file, args.get(1), &list, chain);
                    return;
                }
                fields.insert("LIST".to_owned(), bound_field(&list.name, &list.id));
                let index = match args.get(1) {
                    Some(node) => self.list_index_input(file, node),
                    None => num_input(1.0),
                };
                inputs.insert("INDEX".to_owned(), index);
                "data_deleteoflist"
            }
            "clear_list" => {
                let Some(list) = args.first().and_then(|arg| self.list_ref(arg)) else {
                    self.report(file, call, "`clear_list` needs a list argument");
                    return;
                };
                if let Some(packed) = list.packed.clone() {
                    for field in &packed {
                        let mut clear = Block::new("data_deletealloflist");
                        clear
                            .fields
                            .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
                        self.push(chain, clear);
                    }
                    return;
                }
                fields.insert("LIST".to_owned(), bound_field(&list.name, &list.id));
                "data_deletealloflist"
            }
            other => {
                self.report(file, call, format!("call to `{other}` is not lowered yet"));
                return;
            }
        };

        let mut block = Block::new(opcode);
        block.inputs = inputs;
        block.fields = fields;
        if opcode == "control_stop" {
            let option = if callee == "stop_this_script" {
                "this script"
            } else {
                "all"
            };
            block
                .fields
                .insert("STOP_OPTION".to_owned(), plain_field(option));
            block.mutation = Some(ir_object([
                ("tagName", ir_text("mutation")),
                ("children", IrValue::Array(Vec::new())),
                ("hasnext", ir_text("false")),
            ]));
        }
        self.push(chain, block);
    }

    // ---- expressions ----------------------------------------------------------

    fn lower_value(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        let previous = self.set_span(expr);
        let lowered = match expr.kind() {
            SyntaxKind::LiteralExpr => self.lower_literal(expr),
            SyntaxKind::ParenExpr => match expr.children().next() {
                Some(inner) => self.lower_value(file, &inner),
                None => self.error_value(),
            },
            SyntaxKind::PathExpr => self.lower_path(file, expr),
            SyntaxKind::FieldExpr => self.lower_field(file, expr),
            SyntaxKind::PrefixExpr => self.lower_prefix(file, expr),
            SyntaxKind::BinaryExpr => self.lower_binary(file, expr),
            SyntaxKind::CallExpr => self.lower_call(file, expr),
            SyntaxKind::IndexExpr => self.lower_index(file, expr),
            SyntaxKind::IfExpr => self.lower_if_value(file, expr),
            _ => {
                self.report(file, expr, "expression is not lowered yet");
                self.error_value()
            }
        };
        self.span = previous;
        lowered
    }

    fn lower_literal(&mut self, expr: &SyntaxNode) -> Lowered {
        let Some(token) = expr
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| !token.kind().is_trivia())
        else {
            return self.error_value();
        };

        match token.kind() {
            SyntaxKind::Int | SyntaxKind::Float => Lowered {
                input: num_input(token.text().parse().unwrap_or(0.0)),
                ty: ValTy::Num,
            },
            SyntaxKind::Str => Lowered {
                input: text_input(unquote(token.text())),
                ty: ValTy::Text,
            },
            SyntaxKind::True => Lowered {
                input: bool_input(true),
                ty: ValTy::Bool,
            },
            SyntaxKind::False => Lowered {
                input: bool_input(false),
                ty: ValTy::Bool,
            },
            _ => self.error_value(),
        }
    }

    fn lower_path(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        let segments: Vec<String> = expr
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == SyntaxKind::Ident)
            .map(|token| token.text().to_owned())
            .collect();

        if segments.len() == 1 {
            return self.lower_name(file, expr, &segments[0]);
        }

        self.report(file, expr, "qualified names are not lowered yet");
        self.error_value()
    }

    fn lower_name(&mut self, file: usize, node: &SyntaxNode, name: &str) -> Lowered {
        if let Some(binding) = self.lookup_binding(name) {
            return match binding {
                Binding::Var(info) => {
                    let mut block = Block::new("data_variable");
                    block
                        .fields
                        .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
                    let id = self.push_block(block);
                    Lowered {
                        input: info.ty.wrap(&id),
                        ty: info.ty,
                    }
                }
                Binding::Arg { name, ty } => {
                    let opcode = if ty == ValTy::Bool {
                        "argument_reporter_boolean"
                    } else {
                        "argument_reporter_string_number"
                    };
                    let mut block = Block::new(opcode);
                    block.fields.insert("VALUE".to_owned(), plain_field(name));
                    let id = self.push_block(block);
                    Lowered {
                        input: ty.wrap(&id),
                        ty,
                    }
                }
                Binding::Struct { .. } => {
                    self.report(
                        file,
                        node,
                        format!("`{name}` is a struct; access one of its fields"),
                    );
                    self.error_value()
                }
                Binding::List(_) => {
                    self.report(
                        file,
                        node,
                        format!("`{name}` is a list; index it or use `length`"),
                    );
                    self.error_value()
                }
            };
        }

        if let Some(info) = self.lookup_var(name) {
            let mut block = Block::new("data_variable");
            block
                .fields
                .insert("VARIABLE".to_owned(), bound_field(&info.name, &info.id));
            let id = self.push_block(block);
            return Lowered {
                input: info.ty.wrap(&id),
                ty: info.ty,
            };
        }

        self.report(file, node, format!("unknown variable `{name}`"));
        self.error_value()
    }

    fn lower_field(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        if let Some(access) = indexed_field_chain(expr) {
            return self.lower_packed_field(file, expr, &access);
        }
        let Some(base_node) = expr.children().next() else {
            self.report(file, expr, "field access needs a base expression");
            return self.error_value();
        };
        let Some(field) = direct_ident(expr) else {
            self.report(file, expr, "field name is missing");
            return self.error_value();
        };
        let Some(binding) = self.try_resolve_place_binding(file, &base_node) else {
            let label = single_ident(&base_node).unwrap_or_else(|| "expression".to_owned());
            self.report(
                file,
                expr,
                format!("`{label}` is not a struct, so it has no field `{field}`"),
            );
            return self.error_value();
        };

        match binding {
            Binding::Struct { fields } => match fields.get(&field) {
                Some(binding @ (Binding::Var(_) | Binding::Arg { .. })) => {
                    match self.lower_scalar_binding(binding) {
                        Some(value) => value,
                        None => self.error_value(),
                    }
                }
                Some(Binding::Struct { .. }) => {
                    self.report(
                        file,
                        expr,
                        format!("`{field}` is a struct; access one of its fields"),
                    );
                    self.error_value()
                }
                Some(Binding::List(_)) => {
                    self.report(file, expr, format!("`{field}` is a list, not a field"));
                    self.error_value()
                }
                None => {
                    self.report(file, expr, format!("struct has no field `{field}`"));
                    self.error_value()
                }
            },
            Binding::Var(_) | Binding::Arg { .. } | Binding::List(_) => {
                let label = single_ident(&base_node).unwrap_or_else(|| "expression".to_owned());
                self.report(
                    file,
                    expr,
                    format!("`{label}` is not a struct, so it has no field `{field}`"),
                );
                self.error_value()
            }
        }
    }

    /// Appends one record to a struct-of-arrays collection: one `add to list` per leaf
    /// column, in field order, so the columns stay aligned.
    fn emit_packed_add(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        value: Option<&SyntaxNode>,
        info: &ListInfo,
        chain: &mut Chain,
    ) {
        let Some(packed) = info.packed.clone() else {
            return;
        };
        let Some(expression) = value else {
            self.report(
                file,
                call,
                "add_to on a struct list needs a struct literal or a struct value",
            );
            return;
        };
        let Some(values) = self.lower_struct_expr(file, expression) else {
            self.report(
                file,
                call,
                "add_to on a struct list needs a struct literal or a struct value",
            );
            return;
        };

        for field in &packed {
            let key = field.path.join(".");
            let item = values.get(&key).map_or_else(
                || default_scalar_input(field.ty),
                |lowered| lowered.input.clone(),
            );
            let mut add = Block::new("data_addtolist");
            add.fields
                .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
            add.inputs.insert("ITEM".to_owned(), item);
            self.push(chain, add);
        }
    }

    /// Removes one row from a struct-of-arrays collection: one `delete of list` per leaf
    /// column at the same index, so every column drops the same row.
    fn emit_packed_delete(
        &mut self,
        file: usize,
        index_node: Option<&SyntaxNode>,
        info: &ListInfo,
        chain: &mut Chain,
    ) {
        let Some(packed) = info.packed.clone() else {
            return;
        };
        let index = match index_node {
            Some(node) => self.list_index_input(file, node),
            None => num_input(1.0),
        };
        // A literal index can be shared; a computed index is evaluated once into a
        // temporary so every column deletes the same row and no expression repeats.
        let temp = if primitive_number(&index).is_some() {
            None
        } else {
            let temp = self.temp_var(ValTy::Num);
            let mut set = Block::new("data_setvariableto");
            set.fields
                .insert("VARIABLE".to_owned(), bound_field(&temp.name, &temp.id));
            set.inputs.insert("VALUE".to_owned(), index.clone());
            self.push(chain, set);
            Some(temp)
        };

        for field in &packed {
            let input = if let Some(temp) = &temp {
                let read = self.variable_block(temp);
                ValTy::Num.wrap(&read)
            } else {
                index.clone()
            };
            let mut block = Block::new("data_deleteoflist");
            block
                .fields
                .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
            block.inputs.insert("INDEX".to_owned(), input);
            self.push(chain, block);
        }
    }

    /// Reads one column of a struct-of-arrays collection at a shared index.
    fn lower_packed_field(
        &mut self,
        file: usize,
        expr: &SyntaxNode,
        access: &IndexedField,
    ) -> Lowered {
        let mut parts = access.index.children();
        let (Some(base), Some(index_node)) = (parts.next(), parts.next()) else {
            return self.error_value();
        };
        let Some(info) = self.list_ref(&base) else {
            self.report(file, &base, "only a list variable can be indexed");
            return self.error_value();
        };
        let Some(field) = info.field_at(&access.path).cloned() else {
            self.report(
                file,
                expr,
                format!(
                    "`{}` is not a field of this struct list",
                    access.path.join(".")
                ),
            );
            return self.error_value();
        };

        let index = self.list_index_input(file, &index_node);
        let mut block = Block::new("data_itemoflist");
        block
            .fields
            .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
        block.inputs.insert("INDEX".to_owned(), index);
        let id = self.push_block(block);
        Lowered {
            input: field.ty.wrap(&id),
            ty: field.ty,
        }
    }

    /// Writes one column of a struct-of-arrays collection at a shared index.
    fn assign_packed_field(
        &mut self,
        file: usize,
        lhs: &SyntaxNode,
        access: &IndexedField,
        value: &SyntaxNode,
        chain: &mut Chain,
        op: AssignOp,
    ) {
        let mut parts = access.index.children();
        let (Some(base), Some(index_node)) = (parts.next(), parts.next()) else {
            return;
        };
        let Some(info) = self.list_ref(&base) else {
            self.report(file, &base, "only a list variable can be indexed");
            return;
        };
        let Some(field) = info.field_at(&access.path).cloned() else {
            self.report(
                file,
                lhs,
                format!(
                    "`{}` is not a field of this struct list",
                    access.path.join(".")
                ),
            );
            return;
        };

        let index = self.list_index_input(file, &index_node);
        let value = self.lower_value(file, value);
        let item = if op == AssignOp::Set {
            value.input
        } else {
            let mut get = Block::new("data_itemoflist");
            get.fields
                .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
            get.inputs.insert("INDEX".to_owned(), index.clone());
            let get_id = self.push_block(get);
            let mut operation = Block::new(if op == AssignOp::Sub {
                "operator_subtract"
            } else {
                "operator_add"
            });
            operation
                .inputs
                .insert("NUM1".to_owned(), ValTy::Num.wrap(&get_id));
            operation.inputs.insert("NUM2".to_owned(), value.input);
            let operation_id = self.push_block(operation);
            ValTy::Num.wrap(&operation_id)
        };

        let mut block = Block::new("data_replaceitemoflist");
        block
            .fields
            .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
        block.inputs.insert("INDEX".to_owned(), index);
        block.inputs.insert("ITEM".to_owned(), item);
        self.push(chain, block);
    }

    fn lower_prefix(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        let Some(inner) = expr.children().next() else {
            return self.error_value();
        };
        let inner = self.lower_value(file, &inner);

        let opcode = if direct_token(expr, SyntaxKind::Bang).is_some() {
            "operator_not"
        } else {
            "operator_subtract"
        };

        if self.optimize {
            if opcode == "operator_not" {
                if let Some(value) = primitive_bool(&inner.input) {
                    self.stats.folded += 1;
                    return bool_literal(!value);
                }
            } else if let Some(value) = primitive_number(&inner.input) {
                self.stats.folded += 1;
                return number_literal(-value);
            }
        }

        let mut block = Block::new(opcode);
        if opcode == "operator_not" {
            block.inputs.insert("OPERAND".to_owned(), inner.input);
        } else {
            block.inputs.insert("NUM1".to_owned(), num_input(0.0));
            block.inputs.insert("NUM2".to_owned(), inner.input);
        }
        let id = self.push_block(block);
        if opcode == "operator_not" {
            Lowered {
                input: ValTy::Bool.wrap(&id),
                ty: ValTy::Bool,
            }
        } else {
            Lowered {
                input: ValTy::Num.wrap(&id),
                ty: ValTy::Num,
            }
        }
    }

    fn lower_binary(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        // `value as Type` has an expression and a type, not two expressions.
        if direct_token(expr, SyntaxKind::As).is_some() {
            let mut children = expr.children();
            let Some(value) = children.next() else {
                return self.error_value();
            };
            let lowered = self.lower_value(file, &value);
            let ty = children
                .find(|child| child.kind() == SyntaxKind::TypeRef)
                .as_ref()
                .and_then(direct_ident)
                .map_or(ValTy::Num, |name| match name.as_str() {
                    "str" => ValTy::Text,
                    "bool" => ValTy::Bool,
                    _ => ValTy::Num,
                });
            return self.coerce(lowered, ty);
        }

        let mut operands = expr.children();
        let (Some(left), Some(right)) = (operands.next(), operands.next()) else {
            return self.error_value();
        };
        let left = self.lower_value(file, &left);
        let right = self.lower_value(file, &right);

        let mut opcode = if direct_token(expr, SyntaxKind::Plus).is_some() {
            "operator_add"
        } else if direct_token(expr, SyntaxKind::Minus).is_some() {
            "operator_subtract"
        } else if direct_token(expr, SyntaxKind::Star).is_some() {
            "operator_multiply"
        } else if direct_token(expr, SyntaxKind::Slash).is_some() {
            "operator_divide"
        } else if direct_token(expr, SyntaxKind::Percent).is_some() {
            "operator_mod"
        } else if direct_token(expr, SyntaxKind::EqEq).is_some() {
            "operator_equals"
        } else if direct_token(expr, SyntaxKind::Lt).is_some() {
            "operator_lt"
        } else if direct_token(expr, SyntaxKind::Gt).is_some() {
            "operator_gt"
        } else if direct_token(expr, SyntaxKind::NotEq).is_some() {
            "operator_not_equal"
        } else if direct_token(expr, SyntaxKind::Le).is_some() {
            "operator_le"
        } else if direct_token(expr, SyntaxKind::Ge).is_some() {
            "operator_ge"
        } else if direct_token(expr, SyntaxKind::AmpAmp).is_some() {
            "operator_and"
        } else if direct_token(expr, SyntaxKind::PipePipe).is_some() {
            "operator_or"
        } else {
            self.report(file, expr, "operator is not lowered yet");
            return self.error_value();
        };

        // In Heddle `str + str` is concatenation. Scratch's `operator_add` coerces its
        // operands to numbers, so the text case lowers to the join reporter instead.
        if opcode == "operator_add" && left.ty == ValTy::Text && right.ty == ValTy::Text {
            opcode = "operator_join";
        }

        let ty = if matches!(
            opcode,
            "operator_and"
                | "operator_or"
                | "operator_equals"
                | "operator_lt"
                | "operator_gt"
                | "operator_not_equal"
                | "operator_le"
                | "operator_ge"
        ) {
            ValTy::Bool
        } else if opcode == "operator_join" {
            ValTy::Text
        } else {
            ValTy::Num
        };

        if matches!(opcode, "operator_and" | "operator_or") {
            if left.ty != ValTy::Bool {
                self.report(
                    file,
                    expr,
                    "left operand of a logical operator must be a boolean",
                );
            }
            if right.ty != ValTy::Bool {
                self.report(
                    file,
                    expr,
                    "right operand of a logical operator must be a boolean",
                );
            }
        }

        if self.optimize {
            if let Some(folded) = fold(opcode, &left, &right) {
                self.stats.folded += 1;
                return folded;
            }
            if let Some(simplified) = identity(opcode, &left, &right) {
                self.stats.simplified += 1;
                return simplified;
            }
        }

        // Scratch has no `!=`, `<=` or `>=` reporters; compose them from the primitives.
        if matches!(opcode, "operator_not_equal" | "operator_le" | "operator_ge") {
            let inner_opcode = match opcode {
                "operator_not_equal" => "operator_equals",
                "operator_le" => "operator_gt",
                _ => "operator_lt",
            };
            let mut inner = Block::new(inner_opcode);
            inner.inputs.insert("OPERAND1".to_owned(), left.input);
            inner.inputs.insert("OPERAND2".to_owned(), right.input);
            let inner_id = self.push_block(inner);

            let mut not = Block::new("operator_not");
            not.inputs
                .insert("OPERAND".to_owned(), ValTy::Bool.wrap(&inner_id));
            let id = self.push_block(not);
            return Lowered {
                input: ValTy::Bool.wrap(&id),
                ty: ValTy::Bool,
            };
        }

        let (left_name, right_name) = if opcode == "operator_join" {
            ("STRING1", "STRING2")
        } else if matches!(
            opcode,
            "operator_and"
                | "operator_or"
                | "operator_equals"
                | "operator_lt"
                | "operator_gt"
                | "operator_not_equal"
                | "operator_le"
                | "operator_ge"
        ) {
            ("OPERAND1", "OPERAND2")
        } else {
            ("NUM1", "NUM2")
        };

        let mut block = Block::new(opcode);
        block.inputs.insert(left_name.to_owned(), left.input);
        block.inputs.insert(right_name.to_owned(), right.input);
        let id = self.push_block(block);
        Lowered {
            input: ty.wrap(&id),
            ty,
        }
    }

    fn coerce(&mut self, value: Lowered, ty: ValTy) -> Lowered {
        if value.ty == ty {
            return value;
        }
        match ty {
            ValTy::Text => {
                let mut join = Block::new("operator_join");
                join.inputs.insert("STRING1".to_owned(), value.input);
                join.inputs.insert("STRING2".to_owned(), text_input(""));
                let id = self.push_block(join);
                Lowered {
                    input: ValTy::Text.wrap(&id),
                    ty,
                }
            }
            ValTy::Num => {
                let mut add = Block::new("operator_add");
                add.inputs.insert("NUM1".to_owned(), value.input);
                add.inputs.insert("NUM2".to_owned(), num_input(0.0));
                let id = self.push_block(add);
                Lowered {
                    input: ValTy::Num.wrap(&id),
                    ty,
                }
            }
            ValTy::Bool => {
                // There is no boolean value in Scratch: truth is "not equal to empty/zero".
                let zero = if value.ty == ValTy::Text {
                    text_input("")
                } else {
                    num_input(0.0)
                };
                let mut equals = Block::new("operator_equals");
                equals.inputs.insert("OPERAND1".to_owned(), value.input);
                equals.inputs.insert("OPERAND2".to_owned(), zero);
                let equals_id = self.push_block(equals);
                let mut not = Block::new("operator_not");
                not.inputs
                    .insert("OPERAND".to_owned(), ValTy::Bool.wrap(&equals_id));
                let id = self.push_block(not);
                Lowered {
                    input: ValTy::Bool.wrap(&id),
                    ty,
                }
            }
        }
    }

    fn lower_call(&mut self, file: usize, call: &SyntaxNode) -> Lowered {
        let args = call_args(call);
        if let Some(name) = intrinsic_callee(call) {
            return self.lower_intrinsic_call(file, call, &name, &args);
        }
        let Some(callee) = callee_name(call) else {
            self.report(file, call, "only named calls are lowered");
            return self.error_value();
        };

        let sig = self
            .resolve_fn(file, &callee)
            .and_then(|key| self.fns.get(&key).cloned());
        if let Some(sig) = sig {
            let Some(ret) = sig.ret.clone() else {
                self.report(file, call, format!("`{callee}` does not return a value"));
                return self.error_value();
            };
            let Binding::Var(ret) = ret else {
                self.report(
                    file,
                    call,
                    format!("`{callee}` returns a struct; access one of its fields"),
                );
                return self.error_value();
            };

            let block = self.build_procedure_call(file, call, &sig);
            let call_id = self.push_block(block);
            self.pending.push(call_id);

            // Copy the return slot into a per-call-site temporary: two calls in one
            // expression must not overwrite each other's results.
            let temp = self.call_temp(ret.ty);
            let ret_read = self.variable_block(&ret);
            let mut copy = Block::new("data_setvariableto");
            copy.fields
                .insert("VARIABLE".to_owned(), bound_field(&temp.name, &temp.id));
            copy.inputs
                .insert("VALUE".to_owned(), ret.ty.wrap(&ret_read));
            let copy_id = self.push_block(copy);
            self.pending.push(copy_id);

            let temp_read = self.variable_block(&temp);
            return Lowered {
                input: temp.ty.wrap(&temp_read),
                ty: temp.ty,
            };
        }

        match callee.as_str() {
            "length" => {
                if let Some(list) = args.first().and_then(|arg| self.list_ref(arg)) {
                    let (name, id) = {
                        let (name, id) = list.primary();
                        (name.to_owned(), id.clone())
                    };
                    let mut block = Block::new("data_lengthoflist");
                    block
                        .fields
                        .insert("LIST".to_owned(), bound_field(&name, &id));
                    let id = self.push_block(block);
                    return Lowered {
                        input: ValTy::Num.wrap(&id),
                        ty: ValTy::Num,
                    };
                }
                let value = self.arg(file, args.first(), 0.0);
                let mut block = Block::new("operator_length");
                block.inputs.insert("STRING".to_owned(), value);
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Num.wrap(&id),
                    ty: ValTy::Num,
                }
            }
            "contains" => {
                let Some(list) = args.first().and_then(|arg| self.list_ref(arg)) else {
                    self.report(file, call, "`contains` needs a list as its first argument");
                    return self.error_value();
                };
                if list.is_packed() {
                    return self.lower_packed_contains(file, call, &list, args.get(1));
                }
                let item = self.arg(file, args.get(1), 0.0);
                let mut block = Block::new("data_listcontainsitem");
                block
                    .fields
                    .insert("LIST".to_owned(), bound_field(&list.name, &list.id));
                block.inputs.insert("ITEM".to_owned(), item);
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Bool.wrap(&id),
                    ty: ValTy::Bool,
                }
            }
            "join" => {
                let left = args
                    .first()
                    .map_or_else(|| text_input(""), |node| self.lower_value(file, node).input);
                let right = args
                    .get(1)
                    .map_or_else(|| text_input(""), |node| self.lower_value(file, node).input);
                if self.optimize {
                    if let (Some(a), Some(b)) = (primitive_text(&left), primitive_text(&right)) {
                        let mut joined = String::with_capacity(a.len() + b.len());
                        joined.push_str(a);
                        joined.push_str(b);
                        self.stats.folded += 1;
                        return text_literal(joined);
                    }
                }
                let mut block = Block::new("operator_join");
                block.inputs.insert("STRING1".to_owned(), left);
                block.inputs.insert("STRING2".to_owned(), right);
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Text.wrap(&id),
                    ty: ValTy::Text,
                }
            }
            "letter_at" => {
                let text = args
                    .first()
                    .map_or_else(|| text_input(""), |node| self.lower_value(file, node).input);
                let letter = match args.get(1) {
                    Some(node) => self.list_index_input(file, node),
                    None => num_input(1.0),
                };
                let mut block = Block::new("operator_letter_of");
                block.inputs.insert("LETTER".to_owned(), letter);
                block.inputs.insert("STRING".to_owned(), text);
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Text.wrap(&id),
                    ty: ValTy::Text,
                }
            }
            "to_number" => {
                let value = args
                    .first()
                    .map_or_else(|| num_input(0.0), |node| self.lower_value(file, node).input);
                let mut block = Block::new("operator_add");
                block.inputs.insert("NUM1".to_owned(), value);
                block.inputs.insert("NUM2".to_owned(), num_input(0.0));
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Num.wrap(&id),
                    ty: ValTy::Num,
                }
            }
            "to_string" => {
                let value = args
                    .first()
                    .map_or_else(|| text_input(""), |node| self.lower_value(file, node).input);
                let mut block = Block::new("operator_join");
                block.inputs.insert("STRING1".to_owned(), value);
                block.inputs.insert("STRING2".to_owned(), text_input(""));
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Text.wrap(&id),
                    ty: ValTy::Text,
                }
            }
            "x" => self.reporter("motion_xposition"),
            "y" => self.reporter("motion_yposition"),
            "direction" => self.reporter("motion_direction"),
            "size" => self.reporter("looks_size"),
            "mouse" => {
                let id = self.push_block(Block::new("sensing_mousedown"));
                Lowered {
                    input: ValTy::Bool.wrap(&id),
                    ty: ValTy::Bool,
                }
            }
            "mouse_x" => self.reporter("sensing_mousex"),
            "mouse_y" => self.reporter("sensing_mousey"),
            "timer" => self.reporter("sensing_timer"),
            "answer" => self.reporter("sensing_answer"),
            "loudness" => self.reporter("sensing_loudness"),
            "days_since_2000" => self.reporter("sensing_dayssince2000"),
            "costume_number" => {
                let mut block = Block::new("looks_costumenumbername");
                block
                    .fields
                    .insert("NUMBER_NAME".to_owned(), plain_field("number"));
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Num.wrap(&id),
                    ty: ValTy::Num,
                }
            }
            "costume_name" => {
                let mut block = Block::new("looks_costumenumbername");
                block
                    .fields
                    .insert("NUMBER_NAME".to_owned(), plain_field("name"));
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Text.wrap(&id),
                    ty: ValTy::Text,
                }
            }
            "random" => {
                let from = self.arg(file, args.first(), 1.0);
                let to = self.arg(file, args.get(1), 10.0);
                let mut block = Block::new("operator_random");
                block.inputs.insert("FROM".to_owned(), from);
                block.inputs.insert("TO".to_owned(), to);
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Num.wrap(&id),
                    ty: ValTy::Num,
                }
            }
            "key_pressed" => {
                let key = args
                    .first()
                    .map(|arg| unquote(arg.text().to_string().as_str()))
                    .unwrap_or_else(|| "space".to_owned());
                let menu = self.menu("sensing_keyoptions", "KEY_OPTION", &normalise_key(&key));
                let mut block = Block::new("sensing_keypressed");
                block
                    .inputs
                    .insert("KEY_OPTION".to_owned(), as_menu(menu.clone()));
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Bool.wrap(&id),
                    ty: ValTy::Bool,
                }
            }
            "touching" => {
                let target = args
                    .first()
                    .map(|arg| unquote(arg.text().to_string().as_str()))
                    .unwrap_or_else(|| "_edge_".to_owned());
                let option = match target.as_str() {
                    "edge" => "_edge_",
                    "mouse" => "_mouse_",
                    other => other,
                };
                let menu = self.menu("sensing_touchingobjectmenu", "TOUCHINGOBJECTMENU", option);
                let mut block = Block::new("sensing_touchingobject");
                block
                    .inputs
                    .insert("TOUCHINGOBJECTMENU".to_owned(), as_menu(menu.clone()));
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Bool.wrap(&id),
                    ty: ValTy::Bool,
                }
            }
            "sqrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "ln" | "log" | "floor"
            | "ceil" | "abs" | "round" => self.lower_mathop(file, &callee, &args),
            other => {
                self.report(file, call, format!("call to `{other}` is not lowered yet"));
                self.error_value()
            }
        }
    }

    fn lower_intrinsic_call(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        name: &str,
        args: &[SyntaxNode],
    ) -> Lowered {
        if !INTRINSICS.contains(&name) {
            self.report(file, call, format!("unknown intrinsic `{name}`"));
            return self.error_value();
        }
        if name == "modulo" {
            if args.len() < 2 {
                self.report(file, call, "`intrinsic::modulo` needs two arguments");
                return self.error_value();
            }
            let left = self.lower_value(file, &args[0]);
            let right = self.lower_value(file, &args[1]);
            let mut block = Block::new("operator_mod");
            block.inputs.insert("NUM1".to_owned(), left.input);
            block.inputs.insert("NUM2".to_owned(), right.input);
            let id = self.push_block(block);
            return Lowered {
                input: ValTy::Num.wrap(&id),
                ty: ValTy::Num,
            };
        }
        self.lower_mathop(file, name, args)
    }

    fn lower_mathop(&mut self, file: usize, operator: &str, args: &[SyntaxNode]) -> Lowered {
        let value = match args.first() {
            Some(arg) => self.lower_value(file, arg),
            None => self.error_value(),
        };
        let block = if operator == "round" {
            // Scratch has a dedicated `operator_round`; `operator_mathop` has no `round` case.
            let mut block = Block::new("operator_round");
            block.inputs.insert("NUM".to_owned(), value.input);
            block
        } else {
            let mut block = Block::new("operator_mathop");
            // Scratch's `operator_mathop` menu names this `ceiling`, not `ceil`.
            let field = if operator == "ceil" {
                "ceiling"
            } else {
                operator
            };
            block
                .fields
                .insert("OPERATOR".to_owned(), plain_field(field));
            block.inputs.insert("NUM".to_owned(), value.input);
            block
        };
        let id = self.push_block(block);
        Lowered {
            input: ValTy::Num.wrap(&id),
            ty: ValTy::Num,
        }
    }

    fn reporter(&mut self, opcode: &str) -> Lowered {
        let id = self.push_block(Block::new(opcode));
        Lowered {
            input: ValTy::Num.wrap(&id),
            ty: ValTy::Num,
        }
    }

    /// Whether any row of a struct-of-arrays collection equals a struct value.
    ///
    /// A row matches when every column equals the corresponding field of `value`. That is
    /// not the same as each column containing its field somewhere: those matches could be
    /// on different rows, so this lowers to a counted scan over the first column that
    /// records whether any row matches in a temporary.
    fn lower_packed_contains(
        &mut self,
        file: usize,
        call: &SyntaxNode,
        info: &ListInfo,
        value: Option<&SyntaxNode>,
    ) -> Lowered {
        let Some(packed) = info.packed.clone() else {
            return self.error_value();
        };
        let Some(value) = value else {
            self.report(file, call, "`contains` needs a value to look for");
            return self.error_value();
        };
        let Some(values) = self.lower_struct_expr(file, value) else {
            self.report(
                file,
                call,
                "`contains` on a struct list needs a struct value",
            );
            return self.error_value();
        };

        let found = self.temp_var(ValTy::Bool);
        let index = self.temp_var(ValTy::Num);

        let mut local = Chain::default();
        let mut init_found = Block::new("data_setvariableto");
        init_found
            .fields
            .insert("VARIABLE".to_owned(), bound_field(&found.name, &found.id));
        init_found
            .inputs
            .insert("VALUE".to_owned(), bool_input(false));
        self.push(&mut local, init_found);

        let mut init_index = Block::new("data_setvariableto");
        init_index
            .fields
            .insert("VARIABLE".to_owned(), bound_field(&index.name, &index.id));
        init_index.inputs.insert("VALUE".to_owned(), num_input(1.0));
        self.push(&mut local, init_index);

        let Some(first_column) = packed.first().cloned() else {
            return self.error_value();
        };
        let mut length = Block::new("data_lengthoflist");
        length.fields.insert(
            "LIST".to_owned(),
            bound_field(&first_column.name, &first_column.id),
        );
        let length_id = self.push_block(length);
        let mut repeat = Block::new("control_repeat");
        repeat
            .inputs
            .insert("TIMES".to_owned(), ValTy::Num.wrap(&length_id));
        let repeat_id = self.push(&mut local, repeat);

        let mut body = Chain::default();
        let mut condition: Option<ValueRef> = None;
        for field in &packed {
            let index_read = self.variable_block(&index);
            let mut item = Block::new("data_itemoflist");
            item.fields
                .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
            item.inputs
                .insert("INDEX".to_owned(), ValTy::Num.wrap(&index_read));
            let item_id = self.push_block(item);
            let key = field.path.join(".");
            let expected = values.get(&key).map_or_else(
                || default_scalar_input(field.ty),
                |lowered| lowered.input.clone(),
            );
            let mut equals = Block::new("operator_equals");
            equals
                .inputs
                .insert("OPERAND1".to_owned(), field.ty.wrap(&item_id));
            equals.inputs.insert("OPERAND2".to_owned(), expected);
            let equals_id = self.push_block(equals);
            let operand = ValTy::Bool.wrap(&equals_id);
            condition = Some(match condition {
                None => operand,
                Some(left) => {
                    let mut and = Block::new("operator_and");
                    and.inputs.insert("OPERAND1".to_owned(), left);
                    and.inputs.insert("OPERAND2".to_owned(), operand);
                    let and_id = self.push_block(and);
                    ValTy::Bool.wrap(&and_id)
                }
            });
        }
        let condition = condition.unwrap_or_else(|| bool_input(false));

        let mut check = Block::new("control_if");
        check.inputs.insert("CONDITION".to_owned(), condition);
        let check_id = self.push(&mut body, check);
        let mut then_chain = Chain::default();
        let mut mark = Block::new("data_setvariableto");
        mark.fields
            .insert("VARIABLE".to_owned(), bound_field(&found.name, &found.id));
        mark.inputs.insert("VALUE".to_owned(), bool_input(true));
        self.push(&mut then_chain, mark);
        if let Some(first_then) = then_chain.first.clone() {
            if let Some(target) = self.targets.get_mut(self.active) {
                if let Some(entry) = target.blocks.get_mut(&first_then) {
                    entry.parent = Some(check_id.clone());
                }
            }
            self.set_input(&check_id, "SUBSTACK", as_block(first_then));
        }

        let mut step = Block::new("data_changevariableby");
        step.fields
            .insert("VARIABLE".to_owned(), bound_field(&index.name, &index.id));
        step.inputs.insert("VALUE".to_owned(), num_input(1.0));
        self.push(&mut body, step);

        if let Some(first_body) = body.first.clone() {
            if let Some(target) = self.targets.get_mut(self.active) {
                if let Some(entry) = target.blocks.get_mut(&first_body) {
                    entry.parent = Some(repeat_id.clone());
                }
            }
            self.set_input(&repeat_id, "SUBSTACK", as_block(first_body));
        }

        // The scan is a statement sequence that must run before the expression's consumer;
        // queue its top-level blocks as pending so the next statement push chains them.
        let mut ids = Vec::new();
        let mut cursor = local.first.clone();
        while let Some(id) = cursor {
            let next = self
                .targets
                .get(self.active)
                .and_then(|target| target.blocks.get(&id))
                .and_then(|block| block.next.clone());
            ids.push(id);
            cursor = next;
        }
        self.pending = ids;

        let read = self.variable_block(&found);
        Lowered {
            input: ValTy::Bool.wrap(&read),
            ty: ValTy::Bool,
        }
    }

    fn arg(&mut self, file: usize, arg: Option<&SyntaxNode>, default: f64) -> ValueRef {
        arg.map_or_else(
            || num_input(default),
            |arg| self.lower_value(file, arg).input,
        )
    }

    // ---- plumbing -------------------------------------------------------------

    fn lookup_list(&self, name: &str) -> Option<ListInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(Binding::List(info)) = scope.get(name) {
                return Some(info.clone());
            }
        }
        self.target_lists
            .get(name)
            .or_else(|| self.global_lists.get(name))
            .cloned()
    }

    fn list_ref(&self, expr: &SyntaxNode) -> Option<ListInfo> {
        let name = single_ident(expr)?;
        self.lookup_list(&name)
    }

    fn unique_list_name(&mut self, preferred: &str) -> String {
        self.local_counter += 1;
        let taken = self
            .targets
            .get(self.active)
            .is_some_and(|target| target.lists.values().any(|list| list.name == preferred));
        if taken {
            format!("{preferred}${}", self.local_counter)
        } else {
            preferred.to_owned()
        }
    }

    fn local_list_id(&self, unique: &str) -> Id {
        heddle_ir::ids::list_id(&self.active_name(), unique)
    }

    fn active_name(&self) -> String {
        self.targets
            .get(self.active)
            .map_or_else(String::new, |target| target.name.clone())
    }

    fn declare_target_lists(&mut self, file: usize, node: &SyntaxNode) {
        let declarations: Vec<SyntaxNode> = node
            .children()
            .filter(|child| child.kind() == SyntaxKind::VarDecl)
            .collect();

        for declaration in declarations {
            let Some(name) = direct_ident(&declaration) else {
                continue;
            };
            if let Some(fields) = self.list_struct_leaves(&declaration) {
                let scope = self.active_name();
                let info = self.add_packed_lists(&name, &scope, false, &fields);
                self.target_lists.insert(name, info);
                let non_empty = declaration
                    .children()
                    .find(|child| child.kind() == SyntaxKind::ArrayExpr)
                    .is_some_and(|array| array.children().next().is_some());
                if non_empty {
                    self.report(
                        file,
                        &declaration,
                        "a packed struct list starts empty; append with add_to",
                    );
                }
                continue;
            }
            let Some(elem) = list_decl_elem(&declaration) else {
                continue;
            };
            let elements = bake_elements(&declaration);
            let id = heddle_ir::ids::list_id(&self.active_name(), &name);
            if let Some(target) = self.targets.get_mut(self.active) {
                target.lists.insert(
                    id.clone(),
                    ListDef {
                        name: name.clone(),
                        contents: elements,
                    },
                );
            }
            self.target_lists
                .insert(name.clone(), ListInfo::scalar(name, id, elem));
        }
    }

    fn collect_global_lists(&mut self) {
        let files = self.files;
        let mut packed_found: Vec<(String, PackedLeaves)> = Vec::new();
        let mut scalar_found: Vec<(String, ValTy, Vec<IrValue>)> = Vec::new();

        for parsed in files {
            for node in parsed.syntax().descendants() {
                if node.kind() != SyntaxKind::GlobalDecl {
                    continue;
                }
                let Some(name) = direct_ident(&node) else {
                    continue;
                };
                if let Some(fields) = self.list_struct_leaves(&node) {
                    packed_found.push((name, fields));
                    continue;
                }
                let Some(elem) = list_decl_elem(&node) else {
                    continue;
                };
                scalar_found.push((name, elem, bake_elements(&node)));
            }
        }

        for (name, fields) in packed_found {
            let info = self.add_packed_lists(&name, "Stage", true, &fields);
            self.global_lists.insert(name, info);
        }

        for (name, elem, elements) in scalar_found {
            let id = heddle_ir::ids::list_id("Stage", &name);
            if let Some(stage) = self.targets.first_mut() {
                stage.lists.insert(
                    id.clone(),
                    ListDef {
                        name: name.clone(),
                        contents: elements,
                    },
                );
            }
            self.global_lists
                .insert(name.clone(), ListInfo::scalar(name, id, elem));
        }
    }

    // ---- tests ----------------------------------------------------------------

    /// Creates the stage lists and variable a test run writes to.
    ///
    /// `heddle_tests_run` records which tests started; `heddle_tests_failed` records each
    /// failed assertion; `heddle_test_current` holds the name of the test that is running,
    /// so an assertion inside a function the test calls can name itself without the name
    /// being baked into the function body. They are globals on the stage so any sprite's
    /// test can write to them. The names avoid the `__heddle_` temporary prefix on purpose:
    /// the headless trace filters that prefix, and the runner has to read these back.
    fn install_test_harness(&mut self) {
        let run_id = heddle_ir::ids::list_id("Stage", "heddle_tests_run");
        let failed_id = heddle_ir::ids::list_id("Stage", "heddle_tests_failed");
        let current_id = self.variable_id("Stage", "heddle_test_current");
        if let Some(stage) = self.targets.first_mut() {
            stage.lists.insert(
                run_id.clone(),
                ListDef {
                    name: "heddle_tests_run".to_owned(),
                    contents: Vec::new(),
                },
            );
            stage.lists.insert(
                failed_id.clone(),
                ListDef {
                    name: "heddle_tests_failed".to_owned(),
                    contents: Vec::new(),
                },
            );
            stage.variables.insert(
                current_id.clone(),
                Variable {
                    name: "heddle_test_current".to_owned(),
                    value: IrValue::Text(String::new()),
                },
            );
        }
        self.test_run = Some(ListInfo::scalar(
            "heddle_tests_run".to_owned(),
            run_id,
            ValTy::Text,
        ));
        self.test_log = Some(ListInfo::scalar(
            "heddle_tests_failed".to_owned(),
            failed_id,
            ValTy::Text,
        ));
        self.test_current = Some(VarInfo {
            name: "heddle_test_current".to_owned(),
            id: current_id,
            ty: ValTy::Text,
        });
    }

    /// Emits one `test` block as a broadcast receiver in the test chain.
    ///
    /// The stage's flag hat broadcasts the first test; each test broadcasts the next when
    /// its body is done. One hat per test would start every test in the same step, so a
    /// test that yields could interleave with the next one.
    fn emit_test_script(&mut self, file: usize, node: &SyntaxNode, y: &mut i64) {
        let Some(name) = test_name(node) else {
            self.report(file, node, "a test block needs a name string");
            return;
        };
        self.set_span(node);

        let Some(index) = self.test_index(file, node) else {
            // The analyser and the emitter disagree about which tests exist; say so rather
            // than silently emitting a test the chain never starts.
            self.report(file, node, "internal: test block is not registered");
            return;
        };

        // A filtered run never emits the tests that do not match, so its chain has no gap.
        let Some(position) = self
            .test_order
            .iter()
            .position(|candidate| *candidate == index)
        else {
            return;
        };

        let message = Self::test_broadcast(position);
        let broadcast = self.broadcast_id(&message);
        let hat_y = *y;
        let mut hat = Block::new("event_whenbroadcastreceived");
        hat.fields.insert(
            "BROADCAST_OPTION".to_owned(),
            bound_field(message, broadcast),
        );
        let hat_id = self.push_script(hat, 0, hat_y);
        *y += 200;

        let mut chain = Chain {
            first: Some(hat_id.clone()),
            last: Some(hat_id),
        };

        // Name the running test before anything else, so an assertion inside a function this
        // test calls can attribute its failure without the name being baked into the callee.
        if let Some(current) = self.test_current.clone() {
            let mut set = Block::new("data_setvariableto");
            set.fields.insert(
                "VARIABLE".to_owned(),
                bound_field(&current.name, &current.id),
            );
            set.inputs
                .insert("VALUE".to_owned(), text_input(name.clone()));
            self.push(&mut chain, set);
        }

        // Record that the test started, so one that never finishes is still visible.
        if let Some(run) = self.test_run.clone() {
            let mut add = Block::new("data_addtolist");
            add.fields
                .insert("LIST".to_owned(), bound_field(&run.name, &run.id));
            add.inputs
                .insert("ITEM".to_owned(), text_input(name.clone()));
            self.push(&mut chain, add);
        }

        if let Some(body) = node
            .children()
            .find(|child| child.kind() == SyntaxKind::Block)
        {
            self.emit_statements(file, &body, &mut chain, None);
        }

        // Hand over to the next test in declared order. A test that never reaches this
        // point stops the chain, so the tests behind it are reported as missed, not passed.
        if let Some(next) = position
            .checked_add(1)
            .filter(|next| *next < self.test_order.len())
        {
            let message = Self::test_broadcast(next);
            let broadcast = self.broadcast_id(&message);
            let mut start = Block::new("event_broadcast");
            start.inputs.insert(
                "BROADCAST_INPUT".to_owned(),
                broadcast_input(message.clone(), broadcast.clone()),
            );
            self.push(&mut chain, start);
        }
    }

    /// Emits the stage script that starts the test chain.
    ///
    /// One green-flag hat for the whole project is what makes the order defined: without
    /// it every test is its own green-flag script and they all start in the same step.
    fn emit_test_sequencer(&mut self) {
        let Some(index) = self.test_order.first().copied() else {
            return;
        };
        let test = &self.project.tests[index];
        let (file, span) = (test.file, test.span);

        self.active = 0;
        self.active_file = file;
        self.span = span;

        let y = self.targets.first().map_or(0, |stage| {
            stage
                .scripts
                .iter()
                .filter_map(|script| script.y)
                .max()
                .unwrap_or(0)
        }) + 200;

        let hat = Block::new("event_whenflagclicked");
        let hat_id = self.push_script(hat, 0, y);
        let mut chain = Chain {
            first: Some(hat_id.clone()),
            last: Some(hat_id),
        };

        let message = Self::test_broadcast(0);
        let broadcast = self.broadcast_id(&message);
        let mut start = Block::new("event_broadcast");
        start.inputs.insert(
            "BROADCAST_INPUT".to_owned(),
            broadcast_input(message.clone(), broadcast.clone()),
        );
        self.push(&mut chain, start);
    }

    /// The broadcast message that starts the `index`th test of the run.
    ///
    /// Numbered rather than named: the name a human reads is the one written into
    /// `heddle_tests_run`, and two tests may legitimately share a display name.
    fn test_broadcast(index: usize) -> String {
        format!("heddle_test_{index}")
    }

    /// Where `node` sits in `Project::tests`, matched on file and span.
    ///
    /// The position decides the chain order, so it comes from the analyser's list rather
    /// than from a counter here: a counter would silently renumber the chain if the
    /// emitter ever visited a target out of source order.
    fn test_index(&self, file: usize, node: &SyntaxNode) -> Option<usize> {
        let range = node.text_range();
        let span = Span::new(u32::from(range.start()), u32::from(range.end()));
        self.project
            .tests
            .iter()
            .position(|test| test.file == file && test.span == span)
    }

    /// Emits an `assert`/`assert_eq`/`assert_ne` statement as a failure-only check.
    ///
    /// In test mode this is valid anywhere a statement is, including inside a function a
    /// test calls: the failure message reads the test name from `heddle_test_current` at run
    /// time instead of closing over the test that is being emitted. That is exact for a
    /// synchronous test (the documented requirement) and `heddle test` refuses to report a
    /// run green when a recorded failure names no test.
    fn emit_assertion(&mut self, file: usize, call: &SyntaxNode, callee: &str, chain: &mut Chain) {
        if self.test_current.is_none() {
            self.report(file, call, "assertions are only valid inside a test block");
            return;
        }
        let args = call_args(call);
        let fail_condition = match callee {
            "assert" => {
                let Some(argument) = args.first() else {
                    self.report(file, call, "`assert` needs a condition");
                    return;
                };
                let condition = self.lower_value(file, argument);
                let mut not = Block::new("operator_not");
                not.inputs.insert("OPERAND".to_owned(), condition.input);
                let id = self.push_block(not);
                as_block(id.clone())
            }
            "assert_eq" | "assert_ne" => {
                let (Some(left), Some(right)) = (args.first(), args.get(1)) else {
                    self.report(file, call, format!("`{callee}` needs two arguments"));
                    return;
                };
                let left = self.lower_value(file, left);
                let right = self.lower_value(file, right);
                let mut equals = Block::new("operator_equals");
                equals.inputs.insert("OPERAND1".to_owned(), left.input);
                equals.inputs.insert("OPERAND2".to_owned(), right.input);
                let equals_id = self.push_block(equals);
                if callee == "assert_eq" {
                    let mut not = Block::new("operator_not");
                    not.inputs
                        .insert("OPERAND".to_owned(), as_block(equals_id.clone()));
                    let id = self.push_block(not);
                    as_block(id.clone())
                } else {
                    as_block(equals_id.clone())
                }
            }
            _ => return,
        };

        let Some(message) = self.test_message(callee) else {
            return;
        };
        self.emit_test_failure(chain, fail_condition, message);
    }

    /// Builds `join(join(heddle_test_current, ": "), "<callee> failed")` as an input.
    ///
    /// The runner splits an entry on the first `": "`, so the shape of the message is part
    /// of the contract between codegen and `heddle test`.
    fn test_message(&mut self, callee: &str) -> Option<ValueRef> {
        let current = self.test_current.clone()?;
        let read = self.variable_block(&current);

        let mut inner = Block::new("operator_join");
        inner
            .inputs
            .insert("STRING1".to_owned(), as_block(read.clone()));
        inner.inputs.insert("STRING2".to_owned(), text_input(": "));
        let inner_id = self.push_block(inner);

        let mut outer = Block::new("operator_join");
        outer
            .inputs
            .insert("STRING1".to_owned(), as_block(inner_id.clone()));
        outer
            .inputs
            .insert("STRING2".to_owned(), text_input(format!("{callee} failed")));
        let outer_id = self.push_block(outer);
        Some(as_block(outer_id.clone()))
    }

    /// Emits `if <condition> { add_to(heddle_tests_failed, message) }`.
    fn emit_test_failure(&mut self, chain: &mut Chain, condition: ValueRef, message: ValueRef) {
        let Some(log) = self.test_log.clone() else {
            return;
        };

        let mut block = Block::new("control_if");
        block.inputs.insert("CONDITION".to_owned(), condition);
        let if_id = self.push(chain, block);

        let mut inner = Chain {
            first: None,
            last: None,
        };
        let mut add = Block::new("data_addtolist");
        add.fields
            .insert("LIST".to_owned(), bound_field(&log.name, &log.id));
        add.inputs.insert("ITEM".to_owned(), message);
        self.push(&mut inner, add);

        if let Some(first) = inner.first {
            if let Some(target) = self.targets.get_mut(self.active) {
                if let Some(entry) = target.blocks.get_mut(&first) {
                    entry.parent = Some(if_id.clone());
                }
            }
            self.set_input(&if_id, "SUBSTACK", as_block(first.clone()));
        }
    }

    /// Reads `list<Struct>` and returns the element's scalar leaf columns, in field order.
    ///
    /// A nested struct field is flattened into its leaves, so a `list<Outer>` whose
    /// `Outer` holds a `Vec2` becomes `inner.x`/`inner.y` columns instead of one numeric
    /// column.
    fn list_struct_leaves(&self, node: &SyntaxNode) -> Option<PackedLeaves> {
        let type_ref = node
            .children()
            .find(|child| child.kind() == SyntaxKind::TypeRef)?;
        if direct_ident(&type_ref).as_deref() != Some("list") {
            return None;
        }
        let inner = type_ref
            .children()
            .find(|child| child.kind() == SyntaxKind::TypeRef)?;
        let name = direct_ident(&inner)?;
        let index = self
            .project
            .structs
            .iter()
            .position(|structure| structure.name == name)?;
        let id = heddle_hir::StructId(u32::try_from(index).ok()?);
        let shape = self.shape_from_ty(&Ty::Struct(id))?;
        let Shape::Struct(_) = &shape else {
            return None;
        };
        let leaves = shape.leaves();
        (!leaves.is_empty()).then_some(leaves)
    }

    /// Creates one Scratch list per scalar struct leaf and returns the packed handle.
    fn add_packed_lists(
        &mut self,
        base: &str,
        scope: &str,
        stage: bool,
        fields: &PackedLeaves,
    ) -> ListInfo {
        let mut packed = Vec::with_capacity(fields.len());
        for (path, ty) in fields {
            let name = format!("{base}.{}", path.join("."));
            let id = heddle_ir::ids::list_id(scope, &name);
            let target = if stage {
                self.targets.first_mut()
            } else {
                self.targets.get_mut(self.active)
            };
            if let Some(target) = target {
                target.lists.insert(
                    id.clone(),
                    ListDef {
                        name: name.clone(),
                        contents: Vec::new(),
                    },
                );
            }
            packed.push(PackedField {
                path: path.clone(),
                name,
                id,
                ty: *ty,
            });
        }

        let first = packed.first().expect("caller checked for fields");
        ListInfo {
            name: base.to_owned(),
            id: first.id.clone(),
            elem: first.ty,
            packed: Some(packed),
        }
    }

    fn emit_list_init(
        &mut self,
        file: usize,
        statement: &SyntaxNode,
        info: &ListInfo,
        chain: &mut Chain,
    ) {
        if let Some(packed) = info.packed.clone() {
            for field in &packed {
                let mut clear = Block::new("data_deletealloflist");
                clear
                    .fields
                    .insert("LIST".to_owned(), bound_field(&field.name, &field.id));
                self.push(chain, clear);
            }
            let non_empty = statement
                .children()
                .find(|child| child.kind() == SyntaxKind::ArrayExpr)
                .is_some_and(|array| array.children().next().is_some());
            if non_empty {
                self.report(
                    file,
                    statement,
                    "a packed struct list starts empty; append with add_to",
                );
            }
            return;
        }

        let mut clear = Block::new("data_deletealloflist");
        clear
            .fields
            .insert("LIST".to_owned(), bound_field(&info.name, &info.id));
        self.push(chain, clear);

        let Some(array) = statement
            .children()
            .find(|child| child.kind() == SyntaxKind::ArrayExpr)
        else {
            return;
        };

        for element in array.children() {
            let value = self.lower_value(file, &element);
            let mut add = Block::new("data_addtolist");
            add.fields
                .insert("LIST".to_owned(), bound_field(&info.name, &info.id));
            add.inputs.insert("ITEM".to_owned(), value.input);
            self.push(chain, add);
        }
    }

    /// Heddle indexes lists from zero; Scratch indexes from one.
    fn list_index_input(&mut self, file: usize, index: &SyntaxNode) -> ValueRef {
        if let Some(value) = integer_literal(index) {
            return num_input(value + 1.0);
        }
        let lowered = self.lower_value(file, index);
        self.index_input(lowered)
    }

    /// The one zero-based-to-one-based conversion at the Scratch boundary, for a lowered
    /// index value.
    fn index_input(&mut self, lowered: Lowered) -> ValueRef {
        let mut block = Block::new("operator_add");
        block.inputs.insert("NUM1".to_owned(), lowered.input);
        block.inputs.insert("NUM2".to_owned(), num_input(1.0));
        let id = self.push_block(block);
        ValTy::Num.wrap(&id)
    }

    fn lower_index(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        let mut parts = expr.children();
        let (Some(base), Some(index_node)) = (parts.next(), parts.next()) else {
            return self.error_value();
        };
        let Some(info) = self.list_ref(&base) else {
            self.report(file, &base, "only a whole list variable can be indexed yet");
            return self.error_value();
        };
        if info.is_packed() {
            self.report(file, expr, "index into a struct list, then read a field");
            return self.error_value();
        }
        let index = self.list_index_input(file, &index_node);

        let mut block = Block::new("data_itemoflist");
        block
            .fields
            .insert("LIST".to_owned(), bound_field(&info.name, &info.id));
        block.inputs.insert("INDEX".to_owned(), index);
        let id = self.push_block(block);
        Lowered {
            input: info.elem.wrap(&id),
            ty: info.elem,
        }
    }

    fn lookup_var(&self, name: &str) -> Option<VarInfo> {
        let target = self.targets.get(self.active)?;
        if let Some((id, variable)) = target
            .variables
            .iter()
            .find(|(_, variable)| variable.name == name)
        {
            return Some(VarInfo {
                name: variable.name.clone(),
                id: id.clone(),
                ty: ValTy::Num,
            });
        }
        self.globals.get(name).cloned()
    }

    fn variable_id(&self, target: &str, name: &str) -> Id {
        heddle_ir::ids::variable_id(target, name)
    }

    fn broadcast_id(&mut self, name: &str) -> Id {
        if let Some(id) = self.broadcasts.get(name) {
            return id.clone();
        }
        let id = heddle_ir::ids::broadcast_id(name);
        self.broadcasts.insert(name.to_owned(), id.clone());
        if let Some(stage) = self.targets.first_mut() {
            stage.broadcasts.insert(id.clone(), name.to_owned());
        }
        id
    }

    fn push_block(&mut self, block: Block) -> Id {
        self.counter += 1;
        let id = heddle_ir::ids::block_id(self.counter);
        if let Some(target) = self.targets.get_mut(self.active) {
            target.blocks.insert(id.clone(), block);
        }
        self.map.insert(
            id.clone(),
            SourceSpan::new(self.active_file, self.span.start(), self.span.end()),
        );
        id
    }

    /// Pushes a hat and records it as a script root at `(x, y)`.
    ///
    /// The IR has no per-block `topLevel` flag: a script is a root id and a canvas position,
    /// so the emitter registers one here instead of setting flags the IR would drop.
    fn push_script(&mut self, block: Block, x: i64, y: i64) -> Id {
        let id = self.push_block(block);
        if let Some(target) = self.targets.get_mut(self.active) {
            target.scripts.push(Script {
                root: id.clone(),
                x: Some(x),
                y: Some(y),
            });
        }
        id
    }

    fn set_span(&mut self, node: &SyntaxNode) -> Span {
        let previous = self.span;
        let range = node.text_range();
        self.span = Span::new(u32::from(range.start()), u32::from(range.end()));
        previous
    }

    /// Chains calls hoisted out of the expression that is about to be emitted.
    fn flush_pending(&mut self, chain: &mut Chain) {
        let pending = std::mem::take(&mut self.pending);
        for id in pending {
            if let Some(target) = self.targets.get_mut(self.active) {
                if let Some(last) = &chain.last {
                    if let Some(previous) = target.blocks.get_mut(last) {
                        previous.next = Some(id.clone());
                    }
                }
                if let Some(entry) = target.blocks.get_mut(&id) {
                    entry.parent = chain.last.clone();
                }
            }
            if chain.first.is_none() {
                chain.first = Some(id.clone());
            }
            chain.last = Some(id);
        }
    }

    fn push(&mut self, chain: &mut Chain, block: Block) -> Id {
        self.flush_pending(chain);
        let id = self.push_block(block);
        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(last) = &chain.last {
                if let Some(previous) = target.blocks.get_mut(last) {
                    previous.next = Some(id.clone());
                }
            }
            if let Some(entry) = target.blocks.get_mut(&id) {
                entry.parent = chain.last.clone();
            }
        }
        if chain.first.is_none() {
            chain.first = Some(id.clone());
        }
        chain.last = Some(id.clone());
        id
    }

    fn nested(&mut self, file: usize, branch: &SyntaxNode, parent: &Id) -> Option<Id> {
        let mut chain = Chain {
            first: None,
            last: None,
        };
        if branch.kind() == SyntaxKind::IfExpr {
            self.emit_if(file, branch, &mut chain);
        } else {
            self.emit_statements(file, branch, &mut chain, None);
        }
        let first = chain.first?;
        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(entry) = target.blocks.get_mut(&first) {
                entry.parent = Some(parent.clone());
            }
        }
        Some(first)
    }

    fn set_input(&mut self, id: &Id, name: &str, value: ValueRef) {
        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(block) = target.blocks.get_mut(id) {
                block.inputs.insert(name.to_owned(), value);
            }
        }
    }

    fn menu(&mut self, opcode: &str, field: &str, value: &str) -> Id {
        let mut block = Block::new(opcode);
        block.shadow = true;
        block.fields.insert(field.to_owned(), plain_field(value));
        self.push_block(block)
    }

    fn report(&mut self, file: usize, node: &SyntaxNode, message: impl Into<String>) {
        let range = node.text_range();
        self.diagnostics.push(CodegenDiagnostic {
            file,
            span: Span::new(range.start().into(), range.end().into()),
            message: message.into(),
        });
    }

    fn error_value(&self) -> Lowered {
        Lowered {
            input: num_input(0.0),
            ty: ValTy::Num,
        }
    }
}

// ---- syntax helpers ------------------------------------------------------------

fn direct_ident_span(node: &SyntaxNode) -> Option<(String, Span)> {
    let token = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)?;
    let range = token.text_range();
    Some((
        token.text().to_owned(),
        Span::new(range.start().into(), range.end().into()),
    ))
}

/// The index of the tail expression statement in a block, mirroring the HIR rule: the
/// last expression statement, unless a `;` follows it inside the block.
fn value_tail_index(block: &SyntaxNode, statements: &[SyntaxNode]) -> Option<usize> {
    let index = statements
        .iter()
        .rposition(|child| child.kind() == SyntaxKind::ExprStmt)?;
    let end = statements[index].text_range().end();
    let ends_with_semicolon = block
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .any(|token| token.kind() == SyntaxKind::Semi && token.text_range().start() >= end);
    if ends_with_semicolon {
        None
    } else {
        Some(index)
    }
}

fn return_type(def: &SyntaxNode) -> Option<String> {
    let type_ref = def
        .children()
        .find(|child| child.kind() == SyntaxKind::TypeRef)?;
    type_ref
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)
        .map(|token| token.text().to_owned())
}

fn normalise_key(key: &str) -> String {
    match key {
        "left" => "left arrow".to_owned(),
        "right" => "right arrow".to_owned(),
        "up" => "up arrow".to_owned(),
        "down" => "down arrow".to_owned(),
        other => other.to_ascii_lowercase(),
    }
}

/// Every block reachable from a top-level script, including shadow prototypes.
fn script_blocks(target: &TargetIr, start: &str) -> Vec<Id> {
    let mut seen: BTreeSet<Id> = BTreeSet::new();
    let mut stack = vec![start.to_owned()];
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(block) = target.blocks.get(&id) else {
            continue;
        };
        if let Some(next) = &block.next {
            stack.push(next.clone());
        }
        for value in block.inputs.values() {
            if let Some(child) = value.block() {
                stack.push(child.clone());
            }
        }
    }
    seen.into_iter().collect()
}

fn direct_ident(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)
        .map(|token| token.text().to_owned())
}

/// A field chain rooted at an index expression: `xs[i].inner.x` is the index expression
/// `xs[i]` with the path `["inner", "x"]`.
struct IndexedField {
    index: SyntaxNode,
    path: Vec<String>,
}

/// Recognises a field chain rooted at an index expression, as `xs[i].inner.x` gives the
/// index expression `xs[i]` and the path `["inner", "x"]`. Returns `None` when the chain
/// is rooted somewhere else, such as a plain struct variable.
fn indexed_field_chain(expr: &SyntaxNode) -> Option<IndexedField> {
    let mut path = Vec::new();
    let mut current = expr.clone();
    loop {
        match current.kind() {
            SyntaxKind::ParenExpr => {
                current = current.children().next()?;
            }
            SyntaxKind::FieldExpr => {
                let field = direct_ident(&current)?;
                path.insert(0, field);
                current = current.children().next()?;
            }
            SyntaxKind::IndexExpr => {
                return (!path.is_empty()).then_some(IndexedField {
                    index: current,
                    path,
                });
            }
            _ => return None,
        }
    }
}

fn single_ident(node: &SyntaxNode) -> Option<String> {
    if node.kind() != SyntaxKind::PathExpr {
        return None;
    }
    let idents: Vec<_> = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::Ident)
        .collect();
    if idents.len() == 1 {
        Some(idents[0].text().to_owned())
    } else {
        None
    }
}

fn intrinsic_callee(call: &SyntaxNode) -> Option<String> {
    let callee = call
        .children()
        .find(|child| child.kind() == SyntaxKind::PathExpr)?;
    let idents: Vec<_> = callee
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::Ident)
        .collect();
    (idents.len() == 2 && idents[0].text() == "intrinsic").then(|| idents[1].text().to_owned())
}

fn callee_name(call: &SyntaxNode) -> Option<String> {
    let callee = call.children().find(|child| {
        matches!(
            child.kind(),
            SyntaxKind::PathExpr | SyntaxKind::FieldExpr | SyntaxKind::ParenExpr
        )
    })?;
    if callee.kind() != SyntaxKind::PathExpr {
        return None;
    }
    let idents: Vec<_> = callee
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::Ident)
        .collect();
    if idents.len() == 1 {
        Some(idents[0].text().to_owned())
    } else {
        None
    }
}

fn call_args(call: &SyntaxNode) -> Vec<SyntaxNode> {
    call.children()
        .find(|child| child.kind() == SyntaxKind::ArgList)
        .map(|args| args.children().collect())
        .unwrap_or_default()
}

fn direct_token(node: &SyntaxNode, kind: SyntaxKind) -> Option<heddle_syntax::SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == kind)
}

fn test_name(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Str)
        .map(|token| unquote(token.text()))
}

fn unquote(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The element type of a `list<T>` declaration, if `node` declares one.
fn list_decl_elem(node: &SyntaxNode) -> Option<ValTy> {
    let type_ref = node
        .children()
        .find(|child| child.kind() == SyntaxKind::TypeRef)?;
    let head = type_ref
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)?;
    if head.text() != "list" {
        return None;
    }

    let inner = type_ref
        .children()
        .find(|child| child.kind() == SyntaxKind::TypeRef);
    let text = inner
        .and_then(|inner| {
            inner
                .children_with_tokens()
                .filter_map(|element| element.into_token())
                .find(|token| token.kind() == SyntaxKind::Ident)
                .map(|token| token.text().to_owned())
        })
        .unwrap_or_else(|| "f64".to_owned());

    Some(match text.as_str() {
        "str" => ValTy::Text,
        "bool" => ValTy::Bool,
        _ => ValTy::Num,
    })
}

/// The element type of a list declaration, from its annotation or its literal.
fn declared_or_inferred_list_elem(node: &SyntaxNode) -> Option<ValTy> {
    if let Some(elem) = list_decl_elem(node) {
        return Some(elem);
    }

    let array = node
        .children()
        .find(|child| child.kind() == SyntaxKind::ArrayExpr)?;
    let elem = array.children().next().and_then(|first| {
        let token = first
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| !token.kind().is_trivia())?;
        Some(match token.kind() {
            SyntaxKind::Str => ValTy::Text,
            SyntaxKind::True | SyntaxKind::False => ValTy::Bool,
            _ => ValTy::Num,
        })
    });
    Some(elem.unwrap_or(ValTy::Num))
}

/// Literal elements of an array initialiser, baked into the project's list contents.
fn bake_elements(node: &SyntaxNode) -> Vec<IrValue> {
    let Some(array) = node
        .children()
        .find(|child| child.kind() == SyntaxKind::ArrayExpr)
    else {
        return Vec::new();
    };
    array
        .children()
        .filter_map(|element| literal_element(&element))
        .collect()
}

fn integer_literal(node: &SyntaxNode) -> Option<f64> {
    if node.kind() != SyntaxKind::LiteralExpr {
        return None;
    }
    let token = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())?;
    match token.kind() {
        SyntaxKind::Int | SyntaxKind::Float => token.text().parse().ok(),
        _ => None,
    }
}

/// A constant expression value, before it is stored in `project.json`.
#[derive(Debug, Clone, PartialEq)]
enum Constant {
    Number(f64),
    Bool(bool),
    Text(String),
}

impl Constant {
    fn into_ir_value(self) -> IrValue {
        match self {
            Self::Number(number) => IrValue::Float(number),
            Self::Bool(flag) => IrValue::Text(if flag { "true" } else { "false" }.to_owned()),
            Self::Text(text) => IrValue::Text(text),
        }
    }
}

/// Evaluates a constant initialiser expression to the value Scratch stores in
/// `project.json`; returns `None` for anything that depends on runtime state.
fn constant_ir_value(expression: &SyntaxNode) -> Option<IrValue> {
    constant_value(expression, 64).map(Constant::into_ir_value)
}

fn constant_value(expression: &SyntaxNode, depth: usize) -> Option<Constant> {
    if depth == 0 {
        return None;
    }
    match expression.kind() {
        SyntaxKind::LiteralExpr => constant_literal(expression),
        SyntaxKind::ParenExpr => {
            let inner = expression.children().next()?;
            constant_value(&inner, depth - 1)
        }
        SyntaxKind::PrefixExpr => {
            let inner = expression.children().next()?;
            let value = constant_value(&inner, depth - 1)?;
            if direct_token(expression, SyntaxKind::Bang).is_some() {
                match value {
                    Constant::Bool(flag) => Some(Constant::Bool(!flag)),
                    _ => None,
                }
            } else if direct_token(expression, SyntaxKind::Minus).is_some() {
                match value {
                    Constant::Number(number) => Some(Constant::Number(-number)),
                    _ => None,
                }
            } else {
                None
            }
        }
        SyntaxKind::BinaryExpr => constant_binary(expression, depth - 1),
        _ => None,
    }
}

fn constant_literal(expression: &SyntaxNode) -> Option<Constant> {
    let token = expression
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())?;
    match token.kind() {
        SyntaxKind::Int | SyntaxKind::Float => {
            token.text().parse::<f64>().ok().map(Constant::Number)
        }
        SyntaxKind::Str => Some(Constant::Text(unquote(token.text()))),
        SyntaxKind::True => Some(Constant::Bool(true)),
        SyntaxKind::False => Some(Constant::Bool(false)),
        _ => None,
    }
}

fn constant_binary(expression: &SyntaxNode, depth: usize) -> Option<Constant> {
    // A cast is not folded: Scratch's coercion of arbitrary values to text or bool has
    // edge cases that a literal here would have to match exactly.
    if direct_token(expression, SyntaxKind::As).is_some() {
        return None;
    }
    let mut operands = expression.children();
    let left = constant_value(&operands.next()?, depth)?;
    let right = constant_value(&operands.next()?, depth)?;

    if direct_token(expression, SyntaxKind::Plus).is_some() {
        return match (left, right) {
            (Constant::Number(a), Constant::Number(b)) => Some(Constant::Number(a + b)),
            (Constant::Text(a), Constant::Text(b)) => Some(Constant::Text(format!("{a}{b}"))),
            _ => None,
        };
    }
    if direct_token(expression, SyntaxKind::Minus).is_some() {
        return match (left, right) {
            (Constant::Number(a), Constant::Number(b)) => Some(Constant::Number(a - b)),
            _ => None,
        };
    }
    if direct_token(expression, SyntaxKind::Star).is_some() {
        return match (left, right) {
            (Constant::Number(a), Constant::Number(b)) => Some(Constant::Number(a * b)),
            _ => None,
        };
    }
    if direct_token(expression, SyntaxKind::Slash).is_some() {
        return match (left, right) {
            (Constant::Number(a), Constant::Number(b)) if b != 0.0 => Some(Constant::Number(a / b)),
            _ => None,
        };
    }
    if direct_token(expression, SyntaxKind::Percent).is_some() {
        return match (left, right) {
            (Constant::Number(a), Constant::Number(b)) if b != 0.0 => {
                Some(Constant::Number(a - (a / b).floor() * b))
            }
            _ => None,
        };
    }
    if direct_token(expression, SyntaxKind::EqEq).is_some()
        || direct_token(expression, SyntaxKind::NotEq).is_some()
    {
        let equal = match (&left, &right) {
            (Constant::Number(a), Constant::Number(b)) => a == b,
            (Constant::Bool(a), Constant::Bool(b)) => a == b,
            _ => return None,
        };
        let negate = direct_token(expression, SyntaxKind::NotEq).is_some();
        return Some(Constant::Bool(if negate { !equal } else { equal }));
    }
    if direct_token(expression, SyntaxKind::Lt).is_some()
        || direct_token(expression, SyntaxKind::Le).is_some()
        || direct_token(expression, SyntaxKind::Gt).is_some()
        || direct_token(expression, SyntaxKind::Ge).is_some()
    {
        let (Constant::Number(a), Constant::Number(b)) = (left, right) else {
            return None;
        };
        let result = if direct_token(expression, SyntaxKind::Lt).is_some() {
            a < b
        } else if direct_token(expression, SyntaxKind::Le).is_some() {
            a <= b
        } else if direct_token(expression, SyntaxKind::Gt).is_some() {
            a > b
        } else {
            a >= b
        };
        return Some(Constant::Bool(result));
    }
    if direct_token(expression, SyntaxKind::AmpAmp).is_some()
        || direct_token(expression, SyntaxKind::PipePipe).is_some()
    {
        let (Constant::Bool(a), Constant::Bool(b)) = (left, right) else {
            return None;
        };
        let result = if direct_token(expression, SyntaxKind::AmpAmp).is_some() {
            a && b
        } else {
            a || b
        };
        return Some(Constant::Bool(result));
    }
    None
}

fn literal_element(expr: &SyntaxNode) -> Option<IrValue> {
    let token = expr
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())?;

    match token.kind() {
        SyntaxKind::Int | SyntaxKind::Float => {
            let value: f64 = token.text().parse().ok()?;
            Some(IrValue::Text(format!("{value}")))
        }
        SyntaxKind::Str => Some(IrValue::Text(unquote(token.text()))),
        SyntaxKind::True => Some(IrValue::Text("true".to_owned())),
        SyntaxKind::False => Some(IrValue::Text("false".to_owned())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Options, compile_with};
    use heddle_hir::{Source, analyze};
    use heddle_syntax::parse;

    fn build_with(src: &str, optimize: bool) -> super::Output {
        let analysis = analyze(&[Source {
            path: "main.hd",
            text: src,
        }]);
        compile_with(
            &analysis.project,
            &[parse(src)],
            Options {
                optimize,
                test_mode: false,
                test_filter: None,
            },
        )
    }

    fn build_in_test_mode(src: &str) -> super::Output {
        build_in_test_mode_filtered(src, None)
    }

    fn build_in_test_mode_filtered(src: &str, filter: Option<&str>) -> super::Output {
        let analysis = analyze(&[Source {
            path: "main.hd",
            text: src,
        }]);
        compile_with(
            &analysis.project,
            &[parse(src)],
            Options {
                optimize: true,
                test_mode: true,
                test_filter: filter.map(str::to_owned),
            },
        )
    }

    fn build(src: &str) -> super::Output {
        build_with(src, true)
    }

    fn sprite_blocks(out: &super::Output) -> std::collections::BTreeMap<String, heddle_sb3::Block> {
        out.sb3().project.targets[1].blocks.clone()
    }

    fn stage_variables(out: &super::Output) -> Vec<String> {
        out.sb3().project.targets[0]
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect()
    }

    #[test]
    fn lowers_string_operations() {
        let out = build(
            "sprite Cat {\n    var s: str = \"\"\n    when flag {\n        s = join(\"a\", letter_at(\"heddle\", 1))\n        s = to_string(to_number(\"42\"))\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        for opcode in ["operator_join", "operator_letter_of", "operator_add"] {
            assert!(
                blocks.values().any(|block| block.opcode == opcode),
                "missing {opcode}"
            );
        }
    }

    #[test]
    fn packs_struct_lists_into_one_list_per_field() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var bullets: list<Vec2> = []\n    when flag {\n        add_to(bullets, .{ x: 1.0, y: 2.0 })\n        add_to(bullets, .{ x: 3.0, y: 4.0 })\n        bullets[0].x = 10.0\n        say(bullets[0].y + length(bullets))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let target = &out.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["bullets.x", "bullets.y"]);
        assert!(target.lists.values().all(|(_, items)| items.is_empty()));

        let blocks = sprite_blocks(&out);
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "data_addtolist")
                .count(),
            4,
            "two records, one add per column"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_replaceitemoflist")
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_itemoflist")
        );

        let columns: std::collections::BTreeSet<String> = blocks
            .values()
            .filter(|block| block.opcode == "data_addtolist")
            .filter_map(|block| block.fields.get("LIST"))
            .filter_map(|value| value.get(0))
            .filter_map(|value| value.as_str())
            .map(str::to_owned)
            .collect();
        assert_eq!(columns.len(), 2, "appends must touch both columns");
    }

    #[test]
    fn packs_nested_struct_list_fields_into_leaf_columns() {
        let src = "struct Inner { x: f64  y: f64 }\nstruct Item { inner: Inner  tag: str }\nsprite Cat {\n    var items: list<Item> = []\n    when flag {\n        add_to(items, .{ inner: .{ x: 1.0, y: 2.0 }, tag: \"a\" })\n        items[0].inner.x = 5.0\n        say(items[0].inner.y + length(items))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let target = &out.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["items.inner.x", "items.inner.y", "items.tag"]);
        let blocks = sprite_blocks(&out);
        let read_fields: std::collections::BTreeSet<String> = blocks
            .values()
            .filter(|block| block.opcode == "data_itemoflist")
            .filter_map(|block| block.fields.get("LIST"))
            .filter_map(|value| value.get(0))
            .filter_map(|value| value.as_str())
            .map(str::to_owned)
            .collect();
        assert!(
            read_fields.contains("items.inner.y"),
            "nested field reads must use the leaf column: {read_fields:?}"
        );
    }

    #[test]
    fn global_literal_initialisers_are_baked() {
        let src = "struct Vec2 { x: f64  y: f64 }\nglobal total: f64 = 7.0\nglobal hero: Vec2 = .{ x: 1.0, y: 2.0 }\nsprite Cat {\n    when flag { say(total + hero.x) }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let stage = &out.sb3().project.targets[0];
        let value = |name: &str| {
            stage
                .variables
                .values()
                .find(|(variable, _)| variable == name)
                .and_then(|(_, value)| value.as_f64())
        };
        assert_eq!(value("total"), Some(7.0));
        assert_eq!(value("hero.x"), Some(1.0));
        assert_eq!(value("hero.y"), Some(2.0));
    }

    #[test]
    fn global_struct_variables_scalarise_to_stage_fields() {
        let src = "struct Vec2 { x: f64  y: f64 }\nglobal hero: Vec2 = .{ x: 1.0, y: 2.0 }\nsprite Cat {\n    when flag {\n        hero.x = 3.0\n        let copy = .{ x: 1.0, y: 2.0 }\n        copy = hero\n        say(hero.x + copy.y)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let stage = &out.sb3().project.targets[0];
        let mut names: Vec<String> = stage
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert!(names.contains(&"hero.x".to_owned()), "{names:?}");
        assert!(names.contains(&"hero.y".to_owned()), "{names:?}");
        let blocks = sprite_blocks(&out);
        let fields: std::collections::BTreeSet<String> = blocks
            .values()
            .filter_map(|block| block.fields.get("VARIABLE"))
            .filter_map(|value| value.get(0))
            .filter_map(|value| value.as_str())
            .map(str::to_owned)
            .collect();
        assert!(
            fields.contains("hero.x"),
            "global struct fields must be addressable: {fields:?}"
        );
    }

    #[test]
    fn packed_delete_at_deletes_every_column_once() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var xs: list<Vec2> = []\n    var i: f64 = 0\n    when flag {\n        delete_at(xs, 0)\n        delete_at(xs, i)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "data_deleteoflist")
                .count(),
            4,
            "each delete_at removes one row from both columns"
        );
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "operator_add")
                .count(),
            1,
            "a computed index is evaluated once, not once per column"
        );
    }

    #[test]
    fn packed_contains_scans_rows_instead_of_columns() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var xs: list<Vec2> = []\n    when flag {\n        if contains(xs, .{ x: 1.0, y: 2.0 }) { say(1.0) }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            !blocks
                .values()
                .any(|block| block.opcode == "data_listcontainsitem"),
            "row equality cannot be a column membership check"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "control_repeat"),
            "a row scan needs a loop"
        );
        assert!(
            blocks.values().any(|block| block.opcode == "operator_and"),
            "every field must match in the same row"
        );
    }

    #[test]
    fn rejects_an_initialised_packed_list() {
        let out = build(
            "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var bullets: list<Vec2> = [.{ x: 1.0, y: 2.0 }]\n    when flag { say(1.0) }\n}\n",
        );
        assert!(
            out.diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("starts empty")),
            "{:?}",
            out.diagnostics
        );
    }

    #[test]
    fn unpacked_lists_keep_their_single_column() {
        let out = build(
            "sprite Cat {\n    var xs: list<f64> = []\n    when flag { add_to(xs, 1.0) }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let target = &out.sb3().project.targets[1];
        assert_eq!(target.lists.len(), 1);
    }

    #[test]
    fn bakes_list_literals_into_the_project() {
        let out = build(
            "sprite Cat {\n    var xs: list<f64> = [1.0, 2.0]\n    when flag { say(length(xs)) }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let target = &out.sb3().project.targets[1];
        assert_eq!(target.lists.len(), 1);
        let (name, items) = target.lists.values().next().expect("a list");
        assert_eq!(name, "xs");
        assert_eq!(items.len(), 2);
        assert!(
            sprite_blocks(&out)
                .values()
                .any(|block| block.opcode == "data_lengthoflist")
        );
    }

    #[test]
    fn lowers_index_read_write_and_append() {
        let src = "sprite Cat {\n    var xs: list<f64> = []\n    when flag {\n        xs[0] = 10.0\n        xs[1] += 2.0\n        add_to(xs, 4.0)\n        say(xs[0])\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_replaceitemoflist")
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_itemoflist")
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_addtolist")
        );
    }

    #[test]
    fn lowers_contains_and_clear() {
        let src = "sprite Cat {\n    var xs: list<str> = [\"a\"]\n    when flag {\n        if contains(xs, \"a\") { say(\"yes\") }\n        clear_list(xs)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_listcontainsitem")
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_deletealloflist")
        );
    }

    #[test]
    fn a_tail_expression_becomes_the_return_value() {
        let src = "sprite Cat {\n    fn double(n: f64) -> f64 { n * 2.0 }\n    when flag { set_x(double(21.0)) }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "procedures_definition")
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "procedures_call")
        );
        let stores = blocks
            .values()
            .filter(|block| block.opcode == "data_setvariableto")
            .count();
        assert!(stores >= 2, "expected a body store and a call-site copy");
    }

    #[test]
    fn return_stops_the_procedure() {
        let src = "sprite Cat {\n    fn pick(n: f64) -> f64 {\n        if n > 0.0 { return 1.0 }\n        0.0\n    }\n    when flag { set_x(pick(1.0)) }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert!(
            sprite_blocks(&out)
                .values()
                .any(|block| block.opcode == "control_stop")
        );
    }

    #[test]
    fn two_calls_in_one_expression_use_distinct_temporaries() {
        let src = "sprite Cat {\n    fn one() -> f64 { 1.0 }\n    when flag { set_x(one() + one()) }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "procedures_call")
                .count(),
            2
        );
        let temps: Vec<&str> = blocks
            .values()
            .filter(|block| block.opcode == "data_setvariableto")
            .filter_map(|block| block.fields.get("VARIABLE"))
            .filter_map(|value| value.get(0))
            .filter_map(|value| value.as_str())
            .filter(|name| name.starts_with("call$"))
            .collect();
        assert_eq!(temps.len(), 2, "{temps:?}");
        assert_ne!(temps[0], temps[1], "{temps:?}");
    }

    #[test]
    fn list_indexes_are_zero_based() {
        let out =
            build("sprite Cat {\n    var xs: list<f64> = []\n    when flag { say(xs[0]) }\n}\n");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let get = blocks
            .values()
            .find(|block| block.opcode == "data_itemoflist")
            .expect("index read");
        assert_eq!(
            get.inputs.get("INDEX"),
            Some(&serde_json::json!([1, [4, "1"]]))
        );
    }

    #[test]
    fn a_local_list_is_cleared_then_filled() {
        let src = "sprite Cat {\n    when flag {\n        let xs = [1.0, 2.0, 3.0]\n        say(length(xs))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_deletealloflist")
        );
        let adds = blocks
            .values()
            .filter(|block| block.opcode == "data_addtolist")
            .count();
        assert_eq!(adds, 3);
    }

    #[test]
    fn compiles_a_flag_handler() {
        let out = build("sprite Cat {\n    when flag { say(\"hi\") }\n}\n");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "event_whenflagclicked")
        );
        assert!(blocks.values().any(|block| block.opcode == "looks_say"));
    }

    #[test]
    fn chains_statements_in_order() {
        let out = build("sprite Cat { when flag { say(\"a\") wait(1.0) } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);

        let (_, hat) = blocks
            .iter()
            .find(|(_, block)| block.opcode == "event_whenflagclicked")
            .expect("hat");
        let first = hat.next.as_ref().expect("hat has a next block");
        assert_eq!(blocks[first].opcode, "looks_say");

        let second = blocks[first].next.as_ref().expect("say has a next block");
        assert_eq!(blocks[second].opcode, "control_wait");
        assert_eq!(blocks[second].parent.as_ref(), Some(first));
    }

    #[test]
    fn compiles_a_loop_and_an_if() {
        let src =
            "sprite Cat { var n: f64 = 0 when flag { repeat 3 { if n > 0.0 { change_x(2.0) } } } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(blocks.values().any(|b| b.opcode == "control_repeat"));
        assert!(blocks.values().any(|b| b.opcode == "control_if"));
        assert!(blocks.values().any(|b| b.opcode == "operator_gt"));
        assert!(blocks.values().any(|b| b.opcode == "motion_changexby"));
    }

    #[test]
    fn unsupported_constructs_are_reported() {
        let out = build("sprite Cat { when flag { struct S { x: f64 } } }");
        assert!(!out.diagnostics.is_empty());
    }

    #[test]
    fn a_single_unit_call_is_inlined_and_its_definition_pruned() {
        let src = "sprite Cat { fn go(n: f64) { change_x(n) } when flag { go(2.0) } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.stats.inlined, 1);
        let blocks = sprite_blocks(&out);

        assert!(!blocks.values().any(|b| b.opcode == "procedures_call"));
        assert!(!blocks.values().any(|b| b.opcode == "procedures_definition"));
        assert!(!blocks.values().any(|b| b.opcode == "procedures_prototype"));
        assert!(blocks.values().any(|b| b.opcode == "motion_changexby"));
        assert!(
            blocks.values().any(|b| b.opcode == "data_setvariableto"),
            "the argument is bound once, then read from the variable"
        );
    }

    #[test]
    fn uncalled_function_bodies_are_pruned() {
        let out = build("sprite Cat { fn unused() { say(1.0) } when flag { say(2.0) } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(!blocks.values().any(|b| b.opcode == "procedures_definition"));
        assert!(!blocks.values().any(|b| b.opcode == "procedures_prototype"));
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "looks_say")
                .count(),
            1,
            "the uncalled body's say must be gone"
        );
    }

    #[test]
    fn warp_and_returning_functions_are_not_inlined() {
        let src = "sprite Cat { warp fn fast() { change_x(1.0) } fn value() -> f64 { 1.0 } when flag { fast() say(value()) } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.stats.inlined, 0);
        let blocks = sprite_blocks(&out);
        assert!(blocks.values().any(|b| b.opcode == "procedures_definition"));
        assert!(blocks.values().any(|b| b.opcode == "procedures_call"));
    }

    #[test]
    fn warp_functions_mark_the_procedure() {
        let src = "sprite Cat { warp fn go() { change_x(1.0) } when flag { go() } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let warp = sprite_blocks(&out)
            .values()
            .filter_map(|block| block.mutation.as_ref())
            .any(|mutation| mutation["warp"] == "true");
        assert!(warp, "expected a warp procedure");
    }

    #[test]
    fn lets_become_scoped_variables() {
        let src = "sprite Cat { when flag { let n = 2.0 say(n) } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert!(
            out.sb3().project.targets[1]
                .variables
                .values()
                .any(|(name, _)| name == "n"),
            "expected a local variable"
        );
    }

    #[test]
    fn emits_a_source_map_for_every_block() {
        let out = build("sprite Cat { when flag { say(\"a\") } }");
        for id in sprite_blocks(&out).keys() {
            assert!(
                out.project.source_map.blocks.contains_key(id),
                "no map entry for {id}"
            );
        }

        let json = out.project.source_map.to_json(&["main.hd".to_owned()]);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(value["version"], 1);
        assert!(
            value["blocks"]
                .as_object()
                .is_some_and(|map| !map.is_empty())
        );
    }

    #[test]
    fn a_source_map_span_slices_back_to_the_call() {
        // The map is a byte range, not an opaque token: a consumer can read the source
        // text a block came from without asking the compiler again.
        let src = "sprite Cat { when flag { say(\"a\") } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let blocks = sprite_blocks(&out);
        let (say, _) = blocks
            .iter()
            .find(|(_, block)| block.opcode == "looks_say")
            .expect("the say");
        let span = out
            .project
            .source_map
            .get(say)
            .expect("the say has a source");
        assert_eq!(span.file, 0);
        let text = &src[span.start as usize..span.end as usize];
        // A CST node's range starts at its leading trivia, so the slice may carry the space
        // before the statement; what it must contain is the call and nothing but the call.
        assert_eq!(text.trim(), "say(\"a\")", "the span is the call expression");
        assert!(!span.is_empty());
    }

    #[test]
    fn scalarises_struct_literals_into_fields() {
        let src = "struct Vec2 { x: f64 y: f64 }\n\
                   sprite Cat { when flag { let v: Vec2 = .{ x: 1.0, y: 2.0 } change_x(v.x) } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let names: Vec<String> = out.sb3().project.targets[1]
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        assert!(names.iter().any(|name| name == "v.x"), "{names:?}");
        assert!(names.iter().any(|name| name == "v.y"), "{names:?}");

        assert!(
            sprite_blocks(&out)
                .values()
                .any(|block| block.opcode == "motion_changexby")
        );
    }

    #[test]
    fn sprite_struct_variables_scalarise_to_fields() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var v: Vec2 = .{ x: 1.5, y: 2.5 }\n    when flag {\n        change_x(v.x)\n        v.y = 4.0\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let target = &out.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["v.x", "v.y"]);
        let value = |name: &str| {
            target
                .variables
                .values()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
                .expect(name)
        };
        assert_eq!(value("v.x"), serde_json::json!(1.5));
        assert_eq!(value("v.y"), serde_json::json!(2.5));
    }

    #[test]
    fn chained_field_access_reads_and_writes() {
        let src = "struct Vec2 { x: f64  y: f64 }\nstruct Body { pos: Vec2  vel: Vec2 }\nsprite Cat {\n    when flag {\n        let b: Body = .{ pos: .{ x: 1.0, y: 2.0 }, vel: .{ x: 3.0, y: 4.0 } }\n        change_x(b.pos.x)\n        b.vel.y = 9.0\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let names: Vec<String> = out.sb3().project.targets[1]
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        assert!(names.iter().any(|name| name == "b.pos.x"), "{names:?}");
        assert!(names.iter().any(|name| name == "b.vel.y"), "{names:?}");
        assert!(
            sprite_blocks(&out)
                .values()
                .any(|block| block.opcode == "motion_changexby")
        );
    }

    #[test]
    fn struct_parameters_and_returns_scalarise() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    fn make(x: f64, y: f64) -> Vec2 {\n        .{ x, y }\n    }\n    fn add(a: Vec2, b: Vec2) -> Vec2 {\n        .{ x: a.x + b.x, y: a.y + b.y }\n    }\n    when flag {\n        let v: Vec2 = add(make(1.0, 2.0), make(3.0, 4.0))\n        say(v.x)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let blocks = sprite_blocks(&out);
        let proccodes: Vec<String> = blocks
            .values()
            .filter(|block| block.opcode == "procedures_prototype")
            .filter_map(|block| block.mutation.as_ref())
            .filter_map(|mutation| mutation["proccode"].as_str())
            .map(str::to_owned)
            .collect();
        assert!(
            proccodes.iter().any(|code| code == "add %s %s %s %s"),
            "a struct parameter becomes one Scratch argument per field: {proccodes:?}"
        );
        let call_args = blocks
            .values()
            .filter(|block| block.opcode == "procedures_call")
            .map(|block| block.inputs.len())
            .max()
            .unwrap_or(0);
        assert!(
            call_args >= 4,
            "a call to a struct-parameter function passes every leaf: {call_args}"
        );
        let names: Vec<String> = out.sb3().project.targets[1]
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        assert!(names.iter().any(|name| name == "add$ret.x"), "{names:?}");
        assert!(names.iter().any(|name| name == "make$ret.y"), "{names:?}");
    }

    #[test]
    fn desugars_for_ranges_to_repeat() {
        let src = "sprite Cat { when flag { for i in 0..10 { change_x(1.0) } } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(blocks.values().any(|b| b.opcode == "control_repeat"));
        assert!(blocks.values().any(|b| b.opcode == "data_changevariableby"));
        assert!(
            out.sb3().project.targets[1]
                .variables
                .values()
                .any(|(name, _)| name == "i")
        );
    }

    #[test]
    fn range_loop_variable_is_loop_local() {
        let src = "sprite Cat {\n    when flag {\n        let i: f64 = 7.0\n        for i in 0..3 {\n            say(i)\n        }\n        say(i)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let step = blocks
            .values()
            .find(|block| block.opcode == "data_changevariableby")
            .expect("the range loop steps its variable");
        let step_name = step
            .fields
            .get("VARIABLE")
            .and_then(|value| value.get(0))
            .and_then(serde_json::Value::as_str)
            .expect("step variable field");
        assert!(
            step_name.starts_with("i$"),
            "the loop steps its own fresh variable, not the outer `i`: {step_name}"
        );
    }

    #[test]
    fn lowers_size_reporter() {
        let out = build("sprite Cat { when flag { if size() < 50.0 { set_x(0.0) } } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let (size_id, _) = blocks
            .iter()
            .find(|(_, block)| block.opcode == "looks_size")
            .expect("looks_size reporter");
        let compare = blocks
            .values()
            .find(|block| block.opcode == "operator_lt")
            .expect("operator_lt");
        assert_eq!(
            compare.inputs.get("OPERAND1"),
            Some(&serde_json::json!([3, size_id, [4, "0"]])),
            "size() is a numeric-shadowed reporter"
        );
    }

    #[test]
    fn lowers_mouse_reporter() {
        let out = build("sprite Cat { when flag { if mouse() { set_x(0.0) } } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let (mouse_id, mouse) = blocks
            .iter()
            .find(|(_, block)| block.opcode == "sensing_mousedown")
            .expect("sensing_mousedown reporter");
        assert!(mouse.inputs.is_empty(), "mouse() takes no inputs");
        let cond = blocks
            .values()
            .find(|block| block.opcode == "control_if")
            .and_then(|block| block.inputs.get("CONDITION"));
        assert_eq!(
            cond,
            Some(&serde_json::json!([2, mouse_id])),
            "mouse() is a boolean reporter used as the condition"
        );
    }

    #[test]
    fn lowers_play_sound_statement() {
        let out = build("sprite Cat { when flag { play_sound(\"pop\") } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let play = blocks
            .values()
            .find(|block| block.opcode == "sound_play")
            .expect("sound_play statement");
        assert!(
            play.inputs.contains_key("SOUND_MENU"),
            "play_sound takes a sound menu"
        );
        assert!(
            blocks.values().any(|block| {
                block.opcode == "sound_sounds_menu"
                    && block
                        .fields
                        .get("SOUND_MENU")
                        .is_some_and(|value| value[0] == "pop")
            }),
            "the sound menu names the requested sound"
        );
    }

    #[test]
    fn lowers_play_sound_and_wait_statement() {
        let out = build("sprite Cat { when flag { play_sound_and_wait(\"pop\") } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let play = blocks
            .values()
            .find(|block| block.opcode == "sound_playuntildone")
            .expect("sound_playuntildone statement");
        assert!(
            play.inputs.contains_key("SOUND_MENU"),
            "play_sound_and_wait takes a sound menu"
        );
        assert!(
            blocks.values().any(|block| {
                block.opcode == "sound_sounds_menu"
                    && block
                        .fields
                        .get("SOUND_MENU")
                        .is_some_and(|value| value[0] == "pop")
            }),
            "the sound menu names the requested sound"
        );
    }

    #[test]
    fn a_local_shadowing_a_sprite_variable_keeps_its_own_storage() {
        let out = build(
            "sprite Cat {\n    var n: f64 = 0.0\n    fn bump() -> f64 {\n        let n: f64 = 0.0\n        n = 5.0\n        n\n    }\n    when flag {\n        n = bump()\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let stores: Vec<String> = blocks
            .values()
            .filter(|block| block.opcode == "data_setvariableto")
            .filter_map(|block| block.fields.get("VARIABLE"))
            .filter_map(|value| value.get(0))
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect();
        assert!(
            stores.iter().any(|name| name.starts_with("n$")),
            "the assignment must target the hoisted local, got {stores:?}"
        );
    }

    #[test]
    fn lowers_else_if_chain() {
        let out = build(
            "sprite Cat {\n    var n: f64 = 0.0\n    when flag {\n        if n > 1.0 { n = 1.0 } else if n > 0.5 { n = 2.0 } else { n = 3.0 }\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "control_if_else")
                .count(),
            2,
            "an else-if chain keeps both branches"
        );
    }

    #[test]
    fn lowers_math_intrinsics_and_ceil_operator() {
        let out = build(
            "sprite Cat { when flag { say(intrinsic::sqrt(4.0) + ceil(1.2) + round(2.6) + intrinsic::modulo(5.0, 2.0)) } }",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let operators: Vec<String> = blocks
            .values()
            .filter(|block| block.opcode == "operator_mathop")
            .filter_map(|block| block.fields.get("OPERATOR"))
            .filter_map(|value| value.get(0))
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect();
        assert!(operators.iter().any(|op| op == "sqrt"), "{operators:?}");
        assert!(operators.iter().any(|op| op == "ceiling"), "{operators:?}");
        assert!(
            blocks.values().any(|block| block.opcode == "operator_mod"),
            "intrinsic::modulo lowers to operator_mod"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "operator_round"),
            "round lowers to operator_round"
        );
    }

    #[test]
    fn rejects_unknown_intrinsic_in_codegen() {
        let out = build("sprite Cat { when flag { say(intrinsic::atan2(1.0, 2.0)) } }");
        assert!(!out.ok(), "atan2 must be rejected, not mislowered");
        assert!(
            out.diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("unknown intrinsic `atan2`")),
            "{:?}",
            out.diagnostics
        );
    }

    #[test]
    fn lowers_calls_to_imported_module_functions() {
        let sources = [
            (
                "lib.hd",
                "module lib/math\nfn double(n: f64) -> f64 {\n    n * 2.0\n}\n",
            ),
            (
                "main.hd",
                "module app\nuse lib/math.{double}\nsprite Cat {\n    var n: f64 = 0.0\n    when flag {\n        n = double(2.0)\n    }\n}\n",
            ),
        ];
        let inputs: Vec<Source<'_>> = sources
            .iter()
            .map(|(path, text)| Source { path, text })
            .collect();
        let analysis = analyze(&inputs);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let parses: Vec<_> = sources.iter().map(|(_, text)| parse(text)).collect();
        let out = compile_with(&analysis.project, &parses, Options::default());
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "procedures_call"),
            "imported function call should emit a procedure call"
        );
    }

    #[test]
    fn lowers_wait_until_statement() {
        let out = build("sprite Cat { var ready: bool = false  when flag { wait_until(ready) } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let wait = blocks
            .values()
            .find(|block| block.opcode == "control_wait_until")
            .expect("control_wait_until statement");
        let condition = wait
            .inputs
            .get("CONDITION")
            .expect("wait_until takes a condition");
        let id = condition
            .as_array()
            .and_then(|parts| parts.get(1))
            .and_then(|value| value.as_str())
            .expect("condition points at a block");
        let read = blocks.get(id).expect("condition block exists");
        assert_eq!(read.opcode, "data_variable");
        assert_eq!(
            read.fields
                .get("VARIABLE")
                .and_then(|value| value.get(0))
                .and_then(serde_json::Value::as_str),
            Some("ready")
        );

        let missing = build("sprite Cat { when flag { wait_until() } }");
        assert!(!missing.ok(), "wait_until needs a condition");
        assert!(
            missing.diagnostics.iter().any(|diagnostic| diagnostic
                .message
                .contains("`wait_until` needs a condition")),
            "{:?}",
            missing.diagnostics
        );
    }

    #[test]
    fn lowers_sensing_reporters() {
        let src =
            "sprite Cat { when flag { if x() > 0.0 { set_x(0.0) } say(key_pressed(\"left\")) } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(blocks.values().any(|b| b.opcode == "motion_xposition"));
        assert!(blocks.values().any(|b| b.opcode == "sensing_keypressed"));
        assert!(blocks.values().any(|b| {
            b.opcode == "sensing_keyoptions"
                && b.fields
                    .get("KEY_OPTION")
                    .is_some_and(|v| v[0] == "left arrow")
        }));
    }

    #[test]
    fn compilation_is_deterministic() {
        let src = "sprite Cat { when flag { say(\"a\") wait(1.0) } }";
        let first = build(src).sb3().to_bytes().expect("bytes");
        let second = build(src).sb3().to_bytes().expect("bytes");
        assert_eq!(first, second);
    }

    #[test]
    fn folds_constant_arithmetic() {
        let out = build("sprite Cat { when flag { say(2.0 + 3.0 * 4.0) } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.stats.folded, 2, "multiply then add");
        let blocks = sprite_blocks(&out);
        assert!(
            !blocks
                .values()
                .any(|block| block.opcode.starts_with("operator_")),
            "no operator blocks should survive constant folding"
        );
        let json = serde_json::to_string(&out.sb3().project).expect("json");
        assert!(json.contains("\"14\""), "the folded value is missing");
    }

    #[test]
    fn folds_constant_conditions() {
        let out =
            build("sprite Cat { when flag { if !false { say(\"yes\") } else { say(\"no\") } } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert!(out.stats.simplified >= 1, "the branch should be eliminated");
        let blocks = sprite_blocks(&out);
        assert!(
            !blocks
                .values()
                .any(|block| block.opcode.starts_with("control_if")),
            "a constant condition should not emit control_if"
        );
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "looks_say")
                .count(),
            1,
            "only the taken branch is emitted"
        );
    }

    #[test]
    fn drops_identity_operations() {
        let out = build("sprite Cat { var x: f64 = 1.0 when flag { say(x * 1.0 + 0.0) } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.stats.simplified, 2, "multiply and add identities");
        let blocks = sprite_blocks(&out);
        assert!(
            !blocks.values().any(|block| {
                matches!(block.opcode.as_str(), "operator_multiply" | "operator_add")
            }),
            "identities should leave only the variable read"
        );
    }

    #[test]
    fn folds_text_concatenation() {
        let out = build("sprite Cat { when flag { say(\"he\" + \"d\" + \"dle\") } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.stats.folded, 2);
        let blocks = sprite_blocks(&out);
        assert!(
            !blocks.values().any(|block| block.opcode == "operator_join"),
            "text + text must fold to one literal"
        );
        let json = serde_json::to_string(&out.sb3().project).expect("json");
        assert!(json.contains("\"heddle\""), "the joined literal is missing");
    }

    #[test]
    fn negation_is_boolean_in_expressions() {
        let out = build(
            "sprite Cat { var a: bool = true var b: bool = false when flag { if !a && b { say(1.0) } } }",
        );
        assert!(
            out.ok(),
            "a negated operand must be treated as a boolean: {:?}",
            out.diagnostics
        );
        let blocks = sprite_blocks(&out);
        assert!(
            blocks.values().any(|block| block.opcode == "operator_and"),
            "the conjunction must survive"
        );
    }

    #[test]
    fn lowers_new_comparisons_and_casts() {
        let out = build(
            "sprite Cat { var n: f64 = 5.0 when flag { if n >= 5.0 && n <= 10.0 && n != 4.0 { say(1.0) } say(n as str) if n as bool { say(2.0) } } }",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks.values().any(|block| block.opcode == "operator_not"),
            "!=, <= and >= must compose a not"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "operator_equals")
        );
        assert!(
            blocks.values().any(|block| block.opcode == "operator_join"),
            "as str must join with the empty string"
        );
    }

    #[test]
    fn decompiled_packed_struct_list_stays_packed() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var bullets: list<Vec2> = []\n    var result: f64 = 0\n    when flag {\n        add_to(bullets, .{ x: 1.0, y: 2.0 })\n        add_to(bullets, .{ x: 3.0, y: 4.0 })\n        bullets[0].x = 10.0\n        bullets[0].x += 5.0\n        result = bullets[0].x + length(bullets)\n        say(result)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");

        assert!(
            decompiled.source.contains("struct "),
            "a packed list must come back as a struct: {}",
            decompiled.source
        );
        assert!(
            decompiled.source.contains("list<"),
            "a packed list must come back as a list of structs: {}",
            decompiled.source
        );
        assert!(
            decompiled.source.contains(".x"),
            "field access must survive: {}",
            decompiled.source
        );
        assert!(
            !decompiled.source.contains("bullets_x"),
            "columns must not flatten: {}",
            decompiled.source
        );

        let parsed = parse(&decompiled.source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{}",
            parsed.errors(),
            decompiled.source
        );
        let analysis = analyze(&[Source {
            path: "rt-packed.hd",
            text: &decompiled.source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{}",
            analysis.diagnostics,
            decompiled.source
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(&decompiled.source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(
            rebuilt.ok(),
            "{:?}\n{}",
            rebuilt.diagnostics,
            decompiled.source
        );

        let target = &rebuilt.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["bullets.x".to_owned(), "bullets.y".to_owned()]);
    }

    fn append_chain(sb3: &mut heddle_sb3::Sb3) -> Vec<String> {
        let target = &sb3.project.targets[1];
        let mut cursor = target
            .blocks
            .iter()
            .find(|(_, block)| block.top_level && block.opcode == "event_whenflagclicked")
            .map(|(id, _)| id.clone());
        let mut adds = Vec::new();
        while let Some(id) = cursor {
            let Some(block) = target.blocks.get(&id) else {
                break;
            };
            if block.opcode == "data_addtolist" {
                adds.push(id.clone());
            }
            cursor = block.next.clone();
        }
        adds
    }

    #[test]
    fn decompiled_packed_append_accepts_reordered_columns() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var bullets: list<Vec2> = []\n    when flag {\n        add_to(bullets, .{ x: 1.0, y: 2.0 })\n        add_to(bullets, .{ x: 3.0, y: 4.0 })\n        say(bullets[0].x + length(bullets))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let mut sb3 = out.sb3();
        let adds = append_chain(&mut sb3);
        assert_eq!(adds.len(), 4, "two records of two columns");
        let target = &mut sb3.project.targets[1];
        let second = adds[2].clone();
        let third = adds[3].clone();
        let lists: Vec<_> = [&second, &third]
            .iter()
            .map(|id| {
                target
                    .blocks
                    .get(*id)
                    .and_then(|block| block.fields.get("LIST"))
                    .cloned()
                    .expect("append LIST")
            })
            .collect();
        let items: Vec<_> = [&second, &third]
            .iter()
            .map(|id| {
                target
                    .blocks
                    .get(*id)
                    .and_then(|block| block.inputs.get("ITEM"))
                    .cloned()
                    .expect("append ITEM")
            })
            .collect();
        for (id, (list, item)) in [second, third]
            .into_iter()
            .zip([(&lists[1], &items[1]), (&lists[0], &items[0])])
        {
            let block = target.blocks.get_mut(&id).expect("append block");
            block.fields.insert("LIST".to_owned(), list.clone());
            block.inputs.insert("ITEM".to_owned(), item.clone());
        }
        let bytes = sb3.to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(
            source.contains("add_to(bullets, .{ x: 1, y: 2 })"),
            "{source}"
        );
        assert!(
            source.contains("add_to(bullets, .{ x: 3, y: 4 })"),
            "{source}"
        );
        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
    }

    #[test]
    fn decompiled_packed_append_with_a_partial_run_stays_flat() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var bullets: list<Vec2> = []\n    when flag {\n        add_to(bullets, .{ x: 1.0, y: 2.0 })\n        add_to(bullets, .{ x: 3.0, y: 4.0 })\n        say(bullets[0].x + length(bullets))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let mut sb3 = out.sb3();
        let adds = append_chain(&mut sb3);
        assert_eq!(adds.len(), 4, "two records of two columns");
        let target = &mut sb3.project.targets[1];
        let previous = adds[2].clone();
        let removed = adds[3].clone();
        let after = target
            .blocks
            .get(&removed)
            .and_then(|block| block.next.clone());
        if let Some(block) = target.blocks.get_mut(&previous) {
            block.next = after;
        }
        target.blocks.remove(&removed);
        let bytes = sb3.to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(!source.contains("add_to(bullets, ."), "{source}");
        assert!(source.contains("bullets_x"), "{source}");
        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
    }

    #[test]
    fn decompiled_struct_variables_reconstruct_types() {
        let src = "struct Vec2 { x: f64  y: f64 }\nstruct Body { pos: Vec2  ok: bool  tag: str }\nglobal hero: Vec2 = .{ x: 1.0, y: 2.0 }\nsprite Cat {\n    var query: Vec2 = .{ x: 3.0, y: 4.0 }\n    var body: Body = .{ pos: .{ x: 5.0, y: 6.0 }, ok: true, tag: \"a\" }\n    when flag {\n        let local: Vec2 = .{ x: 7.0, y: 8.0 }\n        query.x += local.x\n        hero.y = body.pos.x\n        body.ok = false\n        say(query.y + hero.x + body.pos.y + local.y)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("struct Query {"), "{source}");
        assert!(source.contains("global hero: Hero = .{"), "{source}");
        assert!(source.contains("var query: Query = .{"), "{source}");
        assert!(
            source.contains("let local: Local = .{ x: 7, y: 8 }"),
            "{source}"
        );
        assert!(source.contains("query.x += local.x"), "{source}");
        assert!(source.contains("hero.y = body.pos.x"), "{source}");
        assert!(source.contains("body.ok = false"), "{source}");
        assert!(!source.contains("query_x"), "{source}");
        assert!(!source.contains("hero_y"), "{source}");
        assert!(!source.contains("body_pos_x"), "{source}");

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-struct-vars.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        let stage = &rebuilt.sb3().project.targets[0];
        let mut stage_names: Vec<String> = stage
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        stage_names.sort();
        assert!(
            stage_names.contains(&"hero.x".to_owned()),
            "{stage_names:?}"
        );
        assert!(
            stage_names.contains(&"hero.y".to_owned()),
            "{stage_names:?}"
        );
        let sprite = &rebuilt.sb3().project.targets[1];
        let mut names: Vec<String> = sprite
            .variables
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert!(names.contains(&"query.x".to_owned()), "{names:?}");
        assert!(names.contains(&"body.pos.x".to_owned()), "{names:?}");
        assert!(names.contains(&"local.y".to_owned()), "{names:?}");
    }

    #[test]
    fn decompiled_default_struct_variable_rebuilds_with_integer_zero() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    when flag {\n        let step: Vec2 = .{ x: 2.0, y: 0.0 }\n        change_x(step.x)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(
            source.contains("let step: Step = .{ x: 2, y: 0 }"),
            "{source}"
        );

        let analysis = analyze(&[Source {
            path: "rt-default-struct.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        let values = |project: &heddle_sb3::Project| {
            let sprite = &project.targets[1];
            ["step.x", "step.y"].map(|name| {
                sprite
                    .variables
                    .values()
                    .find(|(variable, _)| variable == name)
                    .map(|(_, value)| value.clone())
                    .expect(name)
            })
        };
        assert_eq!(
            values(&rebuilt.sb3().project),
            values(&out.sb3().project),
            "default struct leaves must keep the stored integer zero"
        );
    }

    #[test]
    fn decompiled_struct_functions_round_trip() {
        let src = "struct Vec2 { x: f64  y: f64 }\nstruct Flagged { pos: Vec2  ok: bool }\nsprite Cat {\n    fn make(x: f64, y: f64, ok: bool) -> Flagged {\n        .{ pos: .{ x, y }, ok }\n    }\n    fn shift(v: Vec2, d: f64) -> Vec2 {\n        .{ x: v.x + d, y: v.y }\n    }\n    fn total(v: Vec2) -> f64 {\n        v.x + v.y\n    }\n    fn label(n: Vec2) -> str {\n        if n.x > 0.0 {\n            return \"pos\"\n        }\n        return \"neg\"\n    }\n    var result: f64 = 0.0\n    when flag {\n        let f: Flagged = make(1.0, 2.0, true)\n        f.pos = shift(f.pos, 3.0)\n        result = total(f.pos) + make(4.0, 5.0, false).pos.y\n        say(result)\n        say(make(1.0, 1.0, true).pos.x)\n        say(label(f.pos))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("fn make(x: f64, y: f64, ok: bool) -> "),
            "struct parameters and return type must reconstruct: {source}"
        );
        assert!(
            source.contains("fn shift(v: ") && source.contains("fn total(v: "),
            "struct parameters must group into one typed parameter: {source}"
        );
        assert!(
            source.contains("f = make(1, 2, true)"),
            "a struct-returning call must fuse into one assignment: {source}"
        );
        assert!(
            source.contains("f.pos = shift(.{ x: f.pos.x, y: f.pos.y }, 3)"),
            "a nested struct destination must keep its field path: {source}"
        );
        assert!(
            source.contains("make(4, 5, false).pos.y"),
            "an expression call must render dotted field access: {source}"
        );
        assert!(
            source.contains("fn label(n: ") && source.contains("return \"neg\""),
            "an explicit tail return keeps its return keyword: {source}"
        );
        assert!(
            !source.contains("let call_"),
            "a scalar call temporary beside a struct call must inline: {source}"
        );
        assert!(
            !source.contains("$ret")
                && !source.contains("v_x_")
                && !source.contains("__heddle_tmp_"),
            "return slots, parameter copies and compiler temporaries must not leak: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-struct-fn.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        assert!(
            heddle_sb3::diff_projects(&out.sb3().project, &rebuilt.sb3().project).is_empty(),
            "the rebuilt struct-function project must be structurally identical: {source}"
        );
    }

    #[test]
    fn decompiled_suffixed_struct_locals_rebuild_identically() {
        let src = include_str!("../../../tests/fixtures/roundtrip/struct_functions.hd");
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(
            source.contains("let a: ") && source.contains("let b: "),
            "local struct leaves sharing a parameter base must rebuild as local lets: {source}"
        );
        assert!(
            !source.contains("a_x_17") && !source.contains("b_x_19"),
            "sanitised flattened leaf names must not leak: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-struct-functions.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        assert!(
            heddle_sb3::diff_projects(&out.sb3().project, &rebuilt.sb3().project).is_empty(),
            "suffixed local struct literals must rebuild structurally identical: {source}"
        );
    }

    #[test]
    fn decompiled_scalar_function_types_round_trip() {
        let src = "struct Pair { tag: str  n: f64  ok: bool }\nsprite Cat {\n    fn label(n: Pair) -> str {\n        n.tag\n    }\n    fn flipped(n: Pair) -> bool {\n        !n.ok\n    }\n    fn greet(name: str, n: Pair) -> str {\n        name + label(n)\n    }\n    var result: f64 = 0.0\n    when flag {\n        let p: Pair = .{ tag: \"ab\", n: 1.0, ok: true }\n        result = length(greet(\"hi\", p)) + length(label(p))\n        if flipped(p) {\n            result += 100.0\n        }\n        say(label(p))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("fn label(") && source.contains(" -> str {"),
            "a text return type must be inferred: {source}"
        );
        assert!(
            source.contains("fn flipped(") && source.contains(" -> bool {"),
            "a bool return type must be inferred: {source}"
        );
        assert!(
            source.contains("fn greet(name: str,"),
            "a scalar text parameter must be inferred: {source}"
        );
        assert!(
            source.contains("tag: str"),
            "a string struct parameter field must keep its type: {source}"
        );
        assert!(
            source.contains("length(greet(\"hi\",") && source.contains("say(label("),
            "scalar returning calls inline into their consumers: {source}"
        );
        assert!(
            !source.contains("let call_") && !source.contains("call_1"),
            "call temporaries must not leak into the reconstruction: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-struct-fn-types.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_scalar_call_temporaries_inline() {
        let src = "sprite Cat {\n    var result: f64 = 0.0\n    fn double(n: f64) -> f64 {\n        n * 2.0\n    }\n    fn clamp_low(n: f64) -> f64 {\n        if n < 0.0 {\n            return 0.0\n        }\n        n\n    }\n    when flag {\n        result = double(21.0) + clamp_low(-5.0)\n        say(double(result))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(
            source.contains("result = (double(21) + clamp_low(-5))"),
            "scalar calls in one expression must inline in order: {source}"
        );
        assert!(
            source.contains("say(double(result))"),
            "a call consumed by a statement must inline there: {source}"
        );
        assert!(
            !source.contains("let call_") && !source.contains("call_1"),
            "call temporaries must be hidden: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-call-inline.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_composed_comparisons_reconstruct_operators() {
        let src = "sprite Cat {\n    var result: f64 = 0.0\n    var b: bool = false\n    when flag {\n        let n: f64 = 5.0\n        if n >= 5.0 && n <= 10.0 && n != 4.0 {\n            result += 1.0\n        }\n        if !(n > 6.0) {\n            result += 1.0\n        }\n        if !b {\n            result += 1.0\n        }\n        say(result)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(
            source.contains("if (((n >= 5) && (n <= 10)) && (n != 4))"),
            "composed comparisons must render as their operators: {source}"
        );
        assert!(
            source.contains("if (n <= 6)"),
            "a negated greater-than must render as less-or-equal: {source}"
        );
        assert!(
            source.contains("if !(b)"),
            "a negated boolean read must keep the not form: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-compare.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_packed_delete_stays_packed() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var bullets: list<Vec2> = []\n    when flag {\n        add_to(bullets, .{ x: 1.0, y: 2.0 })\n        add_to(bullets, .{ x: 3.0, y: 4.0 })\n        delete_at(bullets, 0)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");

        assert!(
            decompiled.source.contains("delete_at(bullets, 0)"),
            "a packed delete must decompile as one call: {}",
            decompiled.source
        );
        assert!(
            !decompiled.source.contains("bullets_x"),
            "columns must not flatten: {}",
            decompiled.source
        );
        let parsed = parse(&decompiled.source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{}",
            parsed.errors(),
            decompiled.source
        );
        let analysis = analyze(&[Source {
            path: "rt-packed-delete.hd",
            text: &decompiled.source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{}",
            analysis.diagnostics,
            decompiled.source
        );
    }

    #[test]
    fn decompiled_packed_bool_and_single_column_stay_packed() {
        let src = "struct Flag { ok: bool  tag: str }\nstruct Score { score: f64 }\nsprite Cat {\n    var flags: list<Flag> = []\n    var scores: list<Score> = []\n    when flag {\n        add_to(flags, .{ ok: true, tag: \"a\" })\n        add_to(flags, .{ ok: false, tag: \"b\" })\n        add_to(scores, .{ score: 4.0 })\n        flags[1].ok = true\n        say(flags[0].ok)\n        say(scores[0].score)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("ok: bool"),
            "bool field type lost: {source}"
        );
        assert!(
            source.contains("struct ScoresRow {"),
            "a one-field struct list must come back as a struct: {source}"
        );
        assert!(
            source.contains("var scores: list<ScoresRow> = []"),
            "{source}"
        );
        assert!(
            source.contains("add_to(flags, .{ ok: true, tag: \"a\" })"),
            "bool literals must decompile unquoted: {source}"
        );
        assert!(
            source.contains("flags[1].ok = true"),
            "bool field assignment must decompile unquoted: {source}"
        );
        assert!(source.contains("add_to(scores, .{ score: 4 })"), "{source}");
        assert!(
            !source.contains("flags_ok") && !source.contains("scores_score"),
            "columns must not flatten: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-packed-types.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        let target = &rebuilt.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "flags.ok".to_owned(),
                "flags.tag".to_owned(),
                "scores.score".to_owned()
            ]
        );
    }

    #[test]
    fn a_literal_list_index_round_trips_without_the_boundary_add() {
        let src = "sprite Cat {\n    var xs: list<f64> = []\n    var n: f64 = 0\n    when flag {\n        add_to(xs, 7.0)\n        add_to(xs, 8.0)\n        xs[0] = 9.0\n        n = xs[1]\n        say(n)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");

        assert!(
            decompiled.source.contains("xs[0] = 9"),
            "a literal index must decompile as a literal, not `xs[(1) - 1]`: {}",
            decompiled.source
        );
        assert!(
            decompiled.source.contains("n = xs[1]"),
            "{}",
            decompiled.source
        );

        let parsed = parse(&decompiled.source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{}",
            parsed.errors(),
            decompiled.source
        );
        let analysis = analyze(&[Source {
            path: "rt-index.hd",
            text: &decompiled.source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{}",
            analysis.diagnostics,
            decompiled.source
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(&decompiled.source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(
            rebuilt.ok(),
            "{:?}\n{}",
            rebuilt.diagnostics,
            decompiled.source
        );

        for (index, target) in rebuilt.sb3().project.targets.iter().enumerate() {
            let adds = target
                .blocks
                .values()
                .filter(|block| block.opcode == "operator_add")
                .count();
            assert_eq!(
                adds, 0,
                "target {index} re-added the index boundary after the round trip: {}",
                decompiled.source
            );
        }
    }

    #[test]
    fn sprite_variable_initialisers_are_stored() {
        let out = build(
            "sprite Cat { var radius: f64 = 2.5 var label: str = \"hi\" when flag { say(radius) } }",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let target = &out.sb3().project.targets[1];
        let value = |name: &str| {
            target
                .variables
                .values()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
                .expect(name)
        };
        assert_eq!(value("radius"), serde_json::json!(2.5));
        assert_eq!(value("label"), serde_json::json!("hi"));
    }

    #[test]
    fn constant_variable_initialisers_are_folded() {
        let src = "struct Pair { x: f64  ok: bool }\nglobal g: f64 = 2.0 * 3.0\nsprite Cat {\n    var x: f64 = 1.0 + 2.0\n    var ready: bool = 1.0 < 2.0\n    var label: str = \"a\" + \"b\"\n    var neg: f64 = -(2.0 * 3.0)\n    var pair: Pair = .{ x: 1.0 + 2.0, ok: 1.0 < 2.0 }\n    var copy: f64 = x\n    when flag { say(x) }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let project = out.sb3().project;
        let stage = &project.targets[0];
        let global = stage
            .variables
            .values()
            .find(|(name, _)| name == "g")
            .map(|(_, value)| value.clone())
            .expect("g");
        assert_eq!(global, serde_json::json!(6.0));

        let target = &project.targets[1];
        let value = |name: &str| {
            target
                .variables
                .values()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_else(|| panic!("{name}"))
        };
        assert_eq!(value("x"), serde_json::json!(3.0));
        assert_eq!(value("ready"), serde_json::json!("true"));
        assert_eq!(value("label"), serde_json::json!("ab"));
        assert_eq!(value("neg"), serde_json::json!(-6.0));
        assert_eq!(value("pair.x"), serde_json::json!(3.0));
        assert_eq!(value("pair.ok"), serde_json::json!("true"));
        assert_eq!(
            value("copy"),
            serde_json::json!(0),
            "a non-constant initialiser must stay at zero"
        );
    }

    #[test]
    fn decompiled_packed_contains_reconstructs_the_row_scan() {
        let src = "struct Vec2 { x: f64  y: f64 }\nstruct Flag { ok: bool  tag: str }\nsprite Cat {\n    var rows: list<Vec2> = []\n    var flags: list<Flag> = []\n    var hits: f64 = 0\n    when flag {\n        add_to(rows, .{ x: 1.0, y: 2.0 })\n        add_to(rows, .{ x: 3.0, y: 4.0 })\n        add_to(flags, .{ ok: true, tag: \"a\" })\n        let query: Vec2 = .{ x: 3.0, y: 4.0 }\n        if contains(rows, .{ x: 1.0, y: 2.0 }) { hits += 1.0 }\n        if contains(rows, query) { hits += 2.0 }\n        if !contains(rows, .{ x: 1.0, y: 4.0 }) { hits += 4.0 }\n        if contains(rows, .{ x: rows[0].x, y: 2.0 }) { hits += 8.0 }\n        if contains(flags, .{ ok: true, tag: \"a\" }) { hits += 16.0 }\n        say(hits)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("contains(rows, .{ x: 1, y: 2 })"),
            "flat contains must reconstruct as one call: {source}"
        );
        assert!(
            source.contains("contains(rows, .{ x: query.x, y: query.y })"),
            "a struct value must reconstruct as its field reads: {source}"
        );
        assert!(
            source.contains("!(contains(rows, .{ x: 1, y: 4 }))"),
            "a negated contains must reconstruct in expression position: {source}"
        );
        assert!(
            source.contains("contains(rows, .{ x: rows[0].x, y: 2 })"),
            "expression operands must survive: {source}"
        );
        assert!(
            source.contains("contains(flags, .{ ok: true, tag: \"a\" })"),
            "bool fields must reconstruct unquoted: {source}"
        );
        assert!(
            !source.contains("__heddle_tmp_"),
            "scan temporaries must not leak: {source}"
        );
        assert!(
            !source.contains("repeat length(rows)"),
            "the lowered scan loop must not remain: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-packed-contains.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        let target = &rebuilt.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "flags.ok".to_owned(),
                "flags.tag".to_owned(),
                "rows.x".to_owned(),
                "rows.y".to_owned()
            ]
        );
    }

    #[test]
    fn a_row_scan_with_a_different_shape_stays_a_loop() {
        let src = "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var rows: list<Vec2> = []\n    when flag {\n        add_to(rows, .{ x: 1.0, y: 2.0 })\n        if contains(rows, .{ x: 1.0, y: 2.0 }) { say(1.0) }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let mut project = out.sb3().project;
        let mut changed = false;
        for block in project.targets[1].blocks.values_mut() {
            if block.opcode == "operator_and" {
                block.opcode = "operator_or".to_owned();
                changed = true;
            }
        }
        assert!(changed, "the scan condition should contain an and");
        let decompiled = heddle_sb3::decompile_project(&project);
        let source = &decompiled.source;

        assert!(
            source.contains("repeat length(rows)"),
            "a scan with a different condition shape must stay a loop: {source}"
        );
        assert!(
            !source.contains("contains("),
            "a non-codegen shape must not become contains: {source}"
        );
        assert!(
            source.contains("var __heddle_tmp_1: bool\n"),
            "an unreconstructed scan must keep its temporaries: {source}"
        );
        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
    }

    #[test]
    fn decompiled_nested_packed_list_reconstructs_structs() {
        let src = "struct Point { x: f64  y: f64  ok: bool }\nstruct Entity { pos: Point  tag: str }\nsprite Cat {\n    var items: list<Entity> = []\n    when flag {\n        add_to(items, .{ pos: .{ x: 1.0, y: 2.0, ok: true }, tag: \"a\" })\n        add_to(items, .{ pos: .{ x: 3.0, y: 4.0, ok: false }, tag: \"b\" })\n        items[0].pos.x = 9.0\n        items[0].pos.ok = false\n        delete_at(items, 1)\n        say(items[0].pos.y)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("struct ItemsRow {"),
            "nested packed list must reconstruct its row struct: {source}"
        );
        assert!(
            source.contains("struct ItemsPosRow {"),
            "nested struct must get its own declaration: {source}"
        );
        assert!(
            source.contains("    pos: ItemsPosRow"),
            "row struct must name the nested struct: {source}"
        );
        assert!(
            source.contains("    ok: bool"),
            "nested bool leaf keeps its type: {source}"
        );
        assert!(
            source.contains("var items: list<ItemsRow> = []"),
            "{source}"
        );
        assert!(
            source.contains("add_to(items, .{ pos: .{ x: 1, y: 2, ok: true }, tag: \"a\" })"),
            "nested append must rebuild as a nested literal: {source}"
        );
        assert!(
            source.contains("items[0].pos.x = 9"),
            "nested field write must keep its path: {source}"
        );
        assert!(
            source.contains("items[0].pos.ok = false"),
            "nested bool field write must decompile unquoted: {source}"
        );
        assert!(source.contains("delete_at(items, 1)"), "{source}");
        assert!(source.contains("items[0].pos.y"), "{source}");
        assert!(
            !source.contains("items_pos_x") && !source.contains("items_inner"),
            "nested columns must not flatten: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-nested-packed.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        let target = &rebuilt.sb3().project.targets[1];
        let mut names: Vec<String> = target
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "items.pos.ok".to_owned(),
                "items.pos.x".to_owned(),
                "items.pos.y".to_owned(),
                "items.tag".to_owned()
            ]
        );
    }

    #[test]
    fn decompiled_bool_variables_typecheck() {
        let src = "sprite Cat {\n    var ok: bool = false\n    var flag: bool = true\n    var count: f64 = 0\n    when flag {\n        ok = count > 0.0\n        if ok {\n            count += 1.0\n        }\n        flag = false\n        ok = true\n        if ok && !flag {\n            say(count)\n        }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("var ok: bool = false"),
            "boolean variable declaration lost: {source}"
        );
        assert!(
            source.contains("var flag: bool = true"),
            "a true initialiser must decompile as a bool literal: {source}"
        );
        assert!(
            source.contains("ok = true"),
            "a bool literal assignment must decompile unquoted: {source}"
        );
        assert!(
            !source.contains("ok = \"true\""),
            "a bool assignment must not become text: {source}"
        );
        assert!(
            source.contains("flag = false"),
            "a false literal assignment must decompile unquoted: {source}"
        );
        assert!(
            source.contains("ok = (count > 0)"),
            "a boolean reporter assignment must survive: {source}"
        );
        assert!(
            !source.contains("var ok: str") && !source.contains("var ok: f64"),
            "a boolean variable must not be typed str or f64: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-bool-vars.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_unassigned_bool_variables_typecheck() {
        let src = "sprite Cat {\n    var threshold: f64 = 1.0\n    var ready: bool = threshold < 2.0\n    var label: str = \"true\"\n    when flag {\n        label = \"changed\"\n        if ready {\n            say(label)\n        }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;

        assert!(
            source.contains("var ready: bool\n"),
            "boolean-context use must type the variable bool: {source}"
        );
        assert!(
            source.contains("var label: str = \"true\""),
            "a text assignment must keep the variable str: {source}"
        );
        assert!(source.contains("if ready {"), "{source}");

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-bool-init.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_range_loop_reconstructs_for_head() {
        let src = "sprite Cat {\n    var total: f64 = 0\n    when flag {\n        for i in 0..4 {\n            for i in 0..3 {\n                total += i\n            }\n            total += 100\n        }\n        for n in 2..5 {\n            total += n\n        }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("for i in 0..4 {"), "{source}");
        assert!(source.contains("for i in 0..3 {"), "{source}");
        assert!(!source.contains("i_2"), "{source}");
        assert!(source.contains("for n in 2..5 {"), "{source}");
        assert!(!source.contains("var i:"), "{source}");
        assert!(!source.contains("var n:"), "{source}");

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-for-range.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        assert!(
            heddle_sb3::diff_projects(&out.sb3().project, &rebuilt.sb3().project).is_empty(),
            "a nested shadowed loop must rebuild structurally identical: {source}"
        );
    }

    #[test]
    fn decompiled_list_loop_reconstructs_for_head() {
        let src = "sprite Cat {\n    var total: f64 = 0\n    when flag {\n        let xs: list<f64> = [1, 2, 3]\n        for x in xs {\n            total += x\n        }\n        let ys: list<f64> = [4, 5]\n        for y in ys {\n            total += y * 2.0\n        }\n        for x in xs {\n            total += x * 10.0\n        }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("let xs: list<f64> = [1, 2, 3]"), "{source}");
        assert!(source.contains("let ys: list<f64> = [4, 5]"), "{source}");
        assert_eq!(source.matches("for x in xs {").count(), 2, "{source}");
        assert!(source.contains("for y in ys {"), "{source}");
        assert!(!source.contains("var xs:"), "{source}");
        assert!(!source.contains("var ys:"), "{source}");
        assert!(!source.contains("var x:"), "{source}");
        assert!(!source.contains("var y:"), "{source}");
        assert!(!source.contains("__heddle_tmp_"), "{source}");

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-for-list.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
        assert!(
            heddle_sb3::diff_projects(&out.sb3().project, &rebuilt.sb3().project).is_empty(),
            "a local list literal loop must rebuild structurally identical: {source}"
        );
    }

    #[test]
    fn list_used_by_two_scripts_stays_a_sprite_declaration() {
        let src = "sprite Cat {\n    var xs: list<f64> = []\n    when flag {\n        clear_list(xs)\n        add_to(xs, 1)\n        say(length(xs))\n    }\n    when key(\"space\") {\n        say(length(xs))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("var xs: list<f64> = []"), "{source}");
        assert!(source.contains("clear_list(xs)"), "{source}");
        assert!(source.contains("add_to(xs, 1)"), "{source}");
        assert!(!source.contains("let xs:"), "{source}");
    }

    #[test]
    fn decompiled_packed_list_loop_reconstructs_for_head() {
        let src = "struct Vec2 {\n    x: f64\n    y: f64\n}\nstruct Tagged {\n    ok: bool\n    pt: Vec2\n}\nsprite Cat {\n    var total: f64 = 0.0\n    when flag {\n        let pts: list<Vec2> = []\n        add_to(pts, .{ x: 1.0, y: 2.0 })\n        add_to(pts, .{ x: 3.0, y: 4.0 })\n        for p in pts {\n            total += p.x + p.y\n        }\n        let tags: list<Tagged> = []\n        add_to(tags, .{ ok: true, pt: .{ x: 5.0, y: 6.0 } })\n        for t in tags {\n            if t.ok {\n                total += t.pt.x\n            }\n        }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("for p in pts {"), "{source}");
        assert!(source.contains("for t in tags {"), "{source}");
        assert!(!source.contains("var p:"), "{source}");
        assert!(!source.contains("var t:"), "{source}");
        assert!(!source.contains("__heddle_tmp_"), "{source}");
        assert!(!source.contains("struct P {"), "{source}");
        assert!(!source.contains("struct T {"), "{source}");
        assert!(!source.contains("struct TPt {"), "{source}");

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-for-packed.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_packed_loop_reuses_its_variable_name() {
        let src = "struct Vec2 {\n    x: f64\n    y: f64\n}\nsprite Cat {\n    var pts: list<Vec2> = []\n    var total: f64 = 0.0\n    when flag {\n        add_to(pts, .{ x: 1.0, y: 2.0 })\n        for p in pts {\n            total += p.x\n        }\n        for p in pts {\n            total += p.y\n        }\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert_eq!(source.matches("for p in pts {").count(), 2, "{source}");
        assert!(!source.contains("var p:"), "{source}");
        assert!(!source.contains("__heddle_tmp_"), "{source}");
        assert!(!source.contains("struct P {"), "{source}");
        assert!(!source.contains("struct P2 {"), "{source}");

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-for-packed-reuse.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_if_expressions_reconstruct_inline() {
        let src = "module app\nstruct Span {\n    lo: f64\n    hi: f64\n}\nsprite Cat {\n    var n: f64 = 0.0\n    var r: f64 = 0.0\n    var b: bool = false\n    var s: str = \"\"\n    var region: Span = .{ lo: 0.0, hi: 0.0 }\n    var spans: list<Span> = []\n    fn widen(n: f64) -> f64 {\n        if n < 0.0 { -n } else { n }\n    }\n    fn width(span: Span) -> f64 {\n        span.hi - span.lo\n    }\n    when flag {\n        n = -3.0\n        let abs_n: f64 = if n < 0.0 { -n } else { n }\n        r = abs_n\n        r = r + if n < 0.0 { 10.0 } else if n > 0.0 { 20.0 } else { 30.0 }\n        let flag_now: bool = if r > 0.0 { true } else { false }\n        b = flag_now\n        let label: str = if b { \"pos\" } else { \"neg\" }\n        s = label\n        let fallback: f64 = if n > 0.0 { 5.0 }\n        r = r + fallback\n        region = if n < 0.0 { .{ lo: n, hi: 0.0 } } else { .{ lo: 0.0, hi: n } }\n        r = r + region.hi - region.lo\n        add_to(spans, if n < 0.0 { .{ lo: n, hi: 0.0 } } else { .{ lo: 0.0, hi: n } })\n        r = r + width(if b { .{ lo: 1.0, hi: 2.0 } } else { .{ lo: 3.0, hi: 4.0 } })\n        r = r + widen(n)\n        say(s)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(!source.contains("__heddle_tmp_"), "{source}");
        assert!(
            source.contains("abs_n = if (n < 0) { (0 - n) } else { n }"),
            "{source}"
        );
        assert!(
            source.contains("r = (r + if (n < 0) { 10 } else if (n > 0) { 20 } else { 30 })"),
            "{source}"
        );
        assert!(
            source.contains("flag_now = if (r > 0) { true } else { false }"),
            "{source}"
        );
        assert!(
            source.contains("label = if b { \"pos\" } else { \"neg\" }"),
            "{source}"
        );
        assert!(
            source.contains("fallback = if (n > 0) { 5 } else { 0 }"),
            "{source}"
        );
        assert!(
            source.contains("if (n < 0) { (0 - n) } else { n }"),
            "{source}"
        );
        assert!(
            source.contains("region = if (n < 0) { .{ hi: 0, lo: n } } else { .{ hi: n, lo: 0 } }"),
            "{source}"
        );
        assert!(
            source.contains(
                "add_to(spans, if (n < 0) { .{ lo: n, hi: 0 } } else { .{ lo: 0, hi: n } })"
            ),
            "{source}"
        );
        assert!(
            source.contains("width(if b { .{ lo: 1, hi: 2 } } else { .{ lo: 3, hi: 4 } })"),
            "{source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-if-expr.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_if_expressions_with_statements_reconstruct_inline() {
        let src = "struct Span {\n    lo: f64\n    hi: f64\n}\nsprite Cat {\n    var n: f64 = 0.0\n    var r: f64 = 0.0\n    var y: f64 = 0.0\n    var region: Span = .{ lo: 0.0, hi: 0.0 }\n    when flag {\n        let x: f64 = if n < 0.0 {\n            n = 1.0\n            n\n        } else {\n            n\n        }\n        y = x\n        let inner: f64 = if n < 0.0 {\n            let z: f64 = if r > 10.0 {\n                r = r + 1.0\n                r\n            } else {\n                2.0\n            }\n            y = z\n            n + y\n        } else if n > 5.0 {\n            n = 3.0\n            4.0\n        } else {\n            n\n        }\n        r = inner\n        region = if n < 0.0 {\n            n = 4.0\n            .{ lo: n, hi: 0.0 }\n        } else {\n            .{ lo: 0.0, hi: n }\n        }\n        r = r + region.hi\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(!source.contains("__heddle_tmp_"), "{source}");
        assert!(
            source.contains(
                "x = if (n < 0) {\n            n = 1\n            n\n        } else {\n            n\n        }"
            ),
            "{source}"
        );
        assert!(
            source.contains(
                "inner = if (n < 0) {\n            z = if (r > 10) {\n                r = (r + 1)\n                r\n            } else {\n                2\n            }\n            y = z;\n            (n + y)\n        } else if (n > 5) {\n            n = 3\n            4\n        } else {\n            n\n        }"
            ),
            "{source}"
        );
        assert!(
            source.contains(
                "region = if (n < 0) {\n            n = 4\n            .{ hi: 0, lo: n }\n        } else {\n            .{ hi: n, lo: 0 }\n        }"
            ),
            "{source}"
        );
        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-if-expr-stmts.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_function_tail_parenthesised_after_assignment_terminates_statement() {
        let src = "sprite Cat {\n    var r: f64 = 0.0\n    fn scaled(x: f64) -> f64 {\n        r = x + 1.0\n        r * 2.0\n    }\n    when flag {\n        say(scaled(3.0))\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(
            source.contains("r = (x + 1);\n        (r * 2)"),
            "a parenthesised tail must not continue the assignment: {source}"
        );

        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
        let analysis = analyze(&[Source {
            path: "rt-fn-tail.hd",
            text: source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{source}",
            analysis.diagnostics
        );
        let rebuilt = compile_with(
            &analysis.project,
            &[parse(source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}\n{source}", rebuilt.diagnostics);
    }

    #[test]
    fn decompiled_if_expression_without_a_tail_keeps_the_statement_form() {
        let src = "sprite Cat {\n    var n: f64 = 0.0\n    var y: f64 = 0.0\n    when flag {\n        let x: f64 = if n < 0.0 {\n            n = 1.0;\n        } else {\n            n\n        }\n        y = x\n    }\n}\n";
        let out = build(src);
        assert!(!out.ok(), "a branch without a value is a diagnostic");
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("__heddle_tmp_1"), "{source}");
        assert!(source.contains("x = __heddle_tmp_1"), "{source}");
        assert!(source.contains("n = 1"), "{source}");
        let parsed = parse(source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{source}",
            parsed.errors()
        );
    }

    #[test]
    fn decompiled_range_loop_keeps_its_outer_shadowed_variable() {
        let src = "sprite Cat {\n    when flag {\n        let i: f64 = 7\n        for i in 0..3 {\n            say(i)\n        }\n        say(i)\n    }\n}\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        let source = &decompiled.source;
        assert!(source.contains("var i: f64\n"), "{source}");
        assert!(source.contains("i = 7"), "{source}");
        assert!(source.contains("for i_2 in 0..3 {"), "{source}");
        assert!(!source.contains("var i_2:"), "{source}");
    }

    #[test]
    fn decompiled_source_parses_and_recompiles() {
        let src = "sprite Cat { var n: f64 = 0 when flag { repeat 3 { n += 1.0 } if n > 2.0 { say(\"big\") } } }";
        let out = build(src);
        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");

        let parsed = parse(&decompiled.source);
        assert!(
            parsed.errors().is_empty(),
            "{:?}\n{}",
            parsed.errors(),
            decompiled.source
        );

        let analysis = analyze(&[Source {
            path: "round.hd",
            text: &decompiled.source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{}",
            analysis.diagnostics,
            decompiled.source
        );

        let rebuilt = compile_with(
            &analysis.project,
            &[parse(&decompiled.source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}", rebuilt.diagnostics);
    }

    #[test]
    fn an_explicit_stage_always_has_a_costume() {
        let out = build("stage { costume \"title\" }\nsprite Cat { when flag { say(1.0) } }");
        assert!(out.ok(), "{:?}", out.diagnostics);
        let stage = &out.sb3().project.targets[0];
        assert!(stage.is_stage);
        assert_eq!(stage.costumes.len(), 1);
        assert_eq!(stage.costumes[0].name, "title");
    }

    #[test]
    fn duplicate_sprite_names_get_their_own_scripts() {
        let out = build(
            "sprite Cat { var a: f64 = 1.0 when flag { change_x(1.0) } }\nsprite Cat { var b: f64 = 2.0 when flag { change_y(1.0) } }\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.sb3().project.targets.len(), 3, "stage plus two sprites");

        let first = &out.sb3().project.targets[1];
        let second = &out.sb3().project.targets[2];
        assert_eq!(
            first.blocks.values().filter(|b| b.top_level).count(),
            1,
            "the first Cat must own exactly its own hat"
        );
        assert_eq!(second.blocks.values().filter(|b| b.top_level).count(), 1);
        assert!(
            first
                .blocks
                .values()
                .any(|b| b.opcode == "motion_changexby")
        );
        assert!(
            second
                .blocks
                .values()
                .any(|b| b.opcode == "motion_changeyby")
        );
        assert!(
            !first
                .blocks
                .values()
                .any(|b| b.opcode == "motion_changeyby"),
            "the second sprite's script leaked into the first"
        );

        // Each target owns exactly its own variable: the names collide, the targets do not.
        let names = |target: &heddle_sb3::Target| {
            let mut names: Vec<String> = target
                .variables
                .values()
                .map(|(name, _)| name.clone())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(first), vec!["a".to_owned()]);
        assert_eq!(names(second), vec!["b".to_owned()]);
    }

    #[test]
    fn a_decompiled_aggregate_recompiles() {
        // An aggregate build puts every example into one project, so it carries several
        // targets with the same name. Decompiling it used to produce source that would
        // not compile: the duplicate `sprite` declarations were rejected, and the
        // name-keyed scope handed one sprite's variables to the other.
        let src = "struct Row { x: f64 y: f64 }\n\
                   sprite Cat { var step: f64 = 0 when flag { step = 2 change_x(step) } }\n\
                   sprite Cat { var xs: list<f64> = [1, 2, 3] when flag { add_to(xs, 4) say(xs[0]) } }\n\
                   sprite Cat { var row: list<Row> = [] when flag { add_to(row, .{ x: 1, y: 2 }) say(row[0].x) } }\n";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(
            out.sb3().project.targets.len(),
            4,
            "stage plus three sprites"
        );

        let bytes = out.sb3().to_bytes().expect("bytes");
        let decompiled = heddle_sb3::decompile_bytes(&bytes).expect("decompile");
        assert_eq!(
            decompiled.source.matches("sprite Cat").count(),
            3,
            "{}",
            decompiled.source
        );

        let analysis = analyze(&[Source {
            path: "round.hd",
            text: &decompiled.source,
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}\n{}",
            analysis.diagnostics,
            decompiled.source
        );

        let rebuilt = compile_with(
            &analysis.project,
            &[parse(&decompiled.source)],
            Options {
                optimize: true,
                test_mode: false,
                test_filter: None,
            },
        );
        assert!(rebuilt.ok(), "{:?}", rebuilt.diagnostics);
        assert_eq!(
            rebuilt.sb3().project.targets.len(),
            4,
            "the rebuilt project keeps all three same-named sprites"
        );
    }

    #[test]
    fn no_optimize_keeps_the_operators() {
        let out = build_with("sprite Cat { when flag { say(2.0 + 3.0) } }", false);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert_eq!(out.stats.folded, 0);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks.values().any(|block| block.opcode == "operator_add"),
            "unoptimised output must keep the add"
        );
    }

    fn stage_lists(out: &super::Output) -> Vec<String> {
        out.sb3().project.targets[0]
            .lists
            .values()
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn stage_blocks(out: &super::Output) -> BTreeMap<String, heddle_sb3::Block> {
        out.sb3().project.targets[0].blocks.clone()
    }

    /// Top-level green-flag scripts in a target.
    fn flag_hats(out: &super::Output, target: usize) -> usize {
        out.sb3().project.targets[target]
            .blocks
            .values()
            .filter(|block| block.top_level && block.opcode == "event_whenflagclicked")
            .count()
    }

    fn flag_hat(blocks: &BTreeMap<String, heddle_sb3::Block>) -> Option<String> {
        blocks
            .iter()
            .find(|(_, block)| block.top_level && block.opcode == "event_whenflagclicked")
            .map(|(id, _)| id.clone())
    }

    /// The hat of the stack that listens for `message`.
    fn receiver_hat(blocks: &BTreeMap<String, heddle_sb3::Block>, message: &str) -> Option<String> {
        blocks
            .iter()
            .find(|(_, block)| {
                block.top_level
                    && block.opcode == "event_whenbroadcastreceived"
                    && broadcast_of(block).as_deref() == Some(message)
            })
            .map(|(id, _)| id.clone())
    }

    /// Every block reachable from `hat` by following `next`, as `(opcode, broadcast name)`.
    ///
    /// Following the links is the only order in which the VM runs a stack; the block map
    /// is keyed by hash, so reading it directly would say nothing about execution order.
    fn stack_from(
        blocks: &BTreeMap<String, heddle_sb3::Block>,
        hat: &str,
    ) -> Vec<(String, Option<String>)> {
        let mut stack = Vec::new();
        let mut cursor = Some(hat.to_owned());
        while let Some(current) = cursor {
            let Some(block) = blocks.get(&current) else {
                break;
            };
            stack.push((block.opcode.clone(), broadcast_of(block)));
            cursor = block.next.clone();
        }
        stack
    }

    /// The broadcast message a block names, whether it is a hat field or a broadcast input.
    fn broadcast_of(block: &heddle_sb3::Block) -> Option<String> {
        if let Some(field) = block.fields.get("BROADCAST_OPTION") {
            return field.get(0)?.as_str().map(str::to_owned);
        }
        let input = block.inputs.get("BROADCAST_INPUT")?;
        input.get(1)?.get(1)?.as_str().map(str::to_owned)
    }

    #[test]
    fn a_normal_build_ignores_test_blocks() {
        let src = "sprite Cat { test \"works\" { assert(true) } when flag { say(1.0) } }";
        let out = build(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
        assert!(
            stage_lists(&out).is_empty(),
            "a normal build must not install the test harness"
        );
        // Only the `when flag` handler is a green-flag script; the test is not emitted.
        let hats = sprite_blocks(&out)
            .values()
            .filter(|block| block.opcode == "event_whenflagclicked")
            .count();
        assert_eq!(hats, 1);
    }

    #[test]
    fn test_mode_emits_the_harness_and_runs_only_tests() {
        let src = "sprite Cat { test \"works\" { assert_eq(1 + 1, 2) } when flag { forever { say(1.0) } } }";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let lists = stage_lists(&out);
        assert!(lists.contains(&"heddle_tests_run".to_owned()), "{lists:?}");
        assert!(
            lists.contains(&"heddle_tests_failed".to_owned()),
            "{lists:?}"
        );

        // The only green-flag script is the stage sequencer that starts the chain.
        assert_eq!(flag_hats(&out, 0), 1, "the stage starts the run");
        assert_eq!(flag_hats(&out, 1), 0, "a test is a broadcast receiver");

        let blocks = sprite_blocks(&out);
        assert!(
            !blocks
                .values()
                .any(|block| block.opcode == "control_forever"),
            "test mode must not emit ordinary handlers"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "operator_equals")
        );
        assert!(blocks.values().any(|block| block.opcode == "operator_not"));
        assert!(blocks.values().any(|block| block.opcode == "control_if"));
        let appends = blocks
            .values()
            .filter(|block| block.opcode == "data_addtolist")
            .count();
        assert!(appends >= 2, "expected a run marker and a failure log");
    }

    #[test]
    fn the_test_chain_follows_declared_order() {
        let src = "sprite Cat {
    test \"first\" { assert(true) }
    test \"second\" { assert(true) }
    test \"third\" { assert(true) }
}";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        // One flag hat for the whole project, on the stage, and it only starts the chain.
        assert_eq!(flag_hats(&out, 0), 1);
        assert_eq!(flag_hats(&out, 1), 0);
        let stage = stage_blocks(&out);
        let start = stack_from(&stage, &flag_hat(&stage).expect("the stage starts the run"));
        assert_eq!(
            start,
            vec![
                ("event_whenflagclicked".to_owned(), None),
                (
                    "event_broadcast".to_owned(),
                    Some("heddle_test_0".to_owned())
                )
            ],
            "{start:?}"
        );

        // Each test listens for its own number and hands over to the next one, so the
        // order the VM starts them in is the order they were declared in.
        let blocks = sprite_blocks(&out);
        let expected = [
            (0, "first", Some("heddle_test_1")),
            (1, "second", Some("heddle_test_2")),
            (2, "third", None),
        ];
        for (index, name, next) in expected {
            let message = format!("heddle_test_{index}");
            let hat = receiver_hat(&blocks, &message)
                .unwrap_or_else(|| panic!("test `{name}` listens for {message}"));
            let stack = stack_from(&blocks, &hat);
            let sends: Vec<Option<String>> = stack
                .iter()
                .filter(|(opcode, _)| opcode == "event_broadcast")
                .map(|(_, message)| message.clone())
                .collect();
            assert_eq!(
                sends,
                next.map(|next| vec![Some(next.to_owned())])
                    .unwrap_or_default(),
                "test `{name}` hands over to {next:?}"
            );
            // The name the test records is the one written in the source.
            let recorded = stack.iter().any(|(opcode, _)| opcode == "data_addtolist");
            assert!(recorded, "test `{name}` records that it started");
            let named = stack
                .iter()
                .any(|(opcode, _)| opcode == "data_setvariableto");
            assert!(named, "test `{name}` names itself before it runs");
        }
    }

    #[test]
    fn a_filter_emits_only_matching_tests_and_renumbers_the_chain() {
        let src = "sprite Cat {
    test \"alpha one\" { assert(true) }
    test \"beta two\" { assert(true) }
    test \"beta three\" { assert(true) }
}";
        let out = build_in_test_mode_filtered(src, Some("beta"));
        assert!(out.ok(), "{:?}", out.diagnostics);

        let blocks = sprite_blocks(&out);
        let receivers = blocks
            .values()
            .filter(|block| block.opcode == "event_whenbroadcastreceived")
            .count();
        assert_eq!(receivers, 2, "only the matching tests are emitted");

        // The chain has no gap where the skipped test used to be: the two survivors are
        // numbered 0 and 1, so the stage's `heddle_test_0` starts the first of them.
        assert!(receiver_hat(&blocks, "heddle_test_0").is_some());
        assert!(receiver_hat(&blocks, "heddle_test_1").is_some());
        assert!(receiver_hat(&blocks, "heddle_test_2").is_none());
    }

    #[test]
    fn a_single_test_is_started_by_the_sequencer_and_ends_the_chain() {
        let src = "sprite Cat { test \"only\" { assert(true) } }";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        // The stage broadcasts test 0 and the test broadcasts nothing back.
        let stage = stage_blocks(&out);
        let start = stack_from(&stage, &flag_hat(&stage).expect("the stage starts the run"));
        assert_eq!(
            start.last().and_then(|(_, message)| message.clone()),
            Some("heddle_test_0".to_owned()),
            "{start:?}"
        );

        let blocks = sprite_blocks(&out);
        let hat = receiver_hat(&blocks, "heddle_test_0").expect("the test listens for its number");
        let stack = stack_from(&blocks, &hat);
        assert_eq!(
            stack
                .iter()
                .filter(|(opcode, _)| opcode == "event_broadcast")
                .count(),
            0,
            "the last test ends the chain: {stack:?}"
        );
    }

    #[test]
    fn tests_in_two_sprites_share_one_ordered_chain() {
        let src = "sprite Cat {
    test \"cat one\" { assert(true) }
    test \"cat two\" { assert(true) }
}
sprite Dog {
    test \"dog one\" { assert(true) }
}";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        assert_eq!(flag_hats(&out, 0), 1, "only the stage starts the run");
        assert_eq!(flag_hats(&out, 1), 0);
        assert_eq!(flag_hats(&out, 2), 0);

        // Cat holds tests 0 and 1, Dog holds test 2, and the chain crosses targets.
        let cat_blocks = sprite_blocks(&out);
        let cat = stack_from(
            &cat_blocks,
            &receiver_hat(&cat_blocks, "heddle_test_0").expect("cat runs first"),
        );
        assert_eq!(
            cat.last().and_then(|(_, message)| message.clone()),
            Some("heddle_test_1".to_owned()),
            "{cat:?}"
        );

        let dog = stack_from(
            &out.sb3().project.targets[2].blocks,
            &receiver_hat(&out.sb3().project.targets[2].blocks, "heddle_test_2")
                .expect("dog runs last"),
        );
        assert_eq!(
            dog.iter()
                .filter(|(opcode, _)| opcode == "event_broadcast")
                .count(),
            0,
            "the chain ends in the last test: {dog:?}"
        );
    }

    #[test]
    fn an_assert_inside_a_function_a_test_calls_is_allowed() {
        let src = "sprite Cat {
    fn expect_positive(n: f64) {
        assert(n > 0.0)
    }
    test \"helpers can assert\" {
        expect_positive(1.0)
    }
}";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);
    }

    #[test]
    fn a_function_assertion_is_attributed_at_run_time() {
        // The callee's body is emitted once, so the test name cannot be baked into it: the
        // message joins the running test's name from `heddle_test_current` instead.
        let src = "sprite Cat {
    fn expect_positive(n: f64) {
        assert(n > 0.0)
    }
    test \"helpers can assert\" {
        expect_positive(1.0)
    }
}";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let variables = stage_variables(&out);
        assert!(
            variables.contains(&"heddle_test_current".to_owned()),
            "{variables:?}"
        );

        let blocks = sprite_blocks(&out);
        let reads = blocks
            .values()
            .filter(|block| block.opcode == "data_variable")
            .filter(|block| block.fields["VARIABLE"][0] == "heddle_test_current")
            .count();
        assert_eq!(reads, 1, "the assertion reads the current test's name");
        let joins: Vec<&heddle_sb3::Block> = blocks
            .values()
            .filter(|block| block.opcode == "operator_join")
            .collect();
        assert_eq!(joins.len(), 2, "name, separator and message are joined");
        for join in joins {
            assert!(
                join.inputs.contains_key("STRING1") && join.inputs.contains_key("STRING2"),
                "a join takes STRING1/STRING2: {:?}",
                join.inputs
            );
        }
    }

    #[test]
    fn a_test_names_itself_before_it_runs() {
        let src = "sprite Cat { fn f() { assert(true) } test \"names itself\" { f() } }";
        let out = build_in_test_mode(src);
        assert!(out.ok(), "{:?}", out.diagnostics);

        let blocks = sprite_blocks(&out);
        let set = blocks
            .values()
            .find(|block| {
                block.opcode == "data_setvariableto"
                    && block
                        .fields
                        .get("VARIABLE")
                        .is_some_and(|field| field[0] == "heddle_test_current")
            })
            .expect("a test sets heddle_test_current");
        assert!(
            set.inputs["VALUE"].to_string().contains("names itself"),
            "{:?}",
            set.inputs
        );
    }

    #[test]
    fn an_assert_outside_a_test_is_a_diagnostic() {
        let out = build("sprite Cat { when flag { assert(true) } }");
        assert!(!out.ok());
        assert!(
            out.diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("only valid inside a test")),
            "{:?}",
            out.diagnostics
        );
    }

    #[test]
    fn list_statements_name_the_list_as_a_field() {
        // Scratch reads the list from `fields.LIST` on `data_addtolist` and
        // `data_itemoflist`; an input of that name makes the VM create an unnamed list, so
        // the statement silently stops touching the declared one.
        let out = build(
            "sprite Cat {\n    when flag {\n        let xs: list<f64> = [1, 2]\n        xs[0] += 5\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);

        let blocks = sprite_blocks(&out);
        let mut seen = 0;
        for opcode in ["data_addtolist", "data_itemoflist"] {
            for block in blocks.values().filter(|block| block.opcode == opcode) {
                seen += 1;
                assert!(
                    block.fields.contains_key("LIST"),
                    "{opcode} must name its list in fields.LIST"
                );
                assert!(
                    !block.inputs.contains_key("LIST"),
                    "{opcode} must not encode its list as an input"
                );
            }
        }
        assert!(seen >= 2, "the fixture must emit both statements: {seen}");
    }

    #[test]
    fn lowers_if_expressions_in_value_position() {
        let out = build(
            "sprite Cat {\n    var n: f64 = 0.0\n    when flag {\n        let y = if n < 0.0 { -n } else { n }\n        n = y\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let control = blocks
            .values()
            .filter(|block| block.opcode == "control_if_else")
            .count();
        assert_eq!(control, 1, "one value-producing if");
        let stores = blocks
            .values()
            .filter(|block| block.opcode == "data_setvariableto")
            .filter(|block| {
                block
                    .fields
                    .get("VARIABLE")
                    .and_then(|value| value.get(0))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| name.starts_with("__heddle_tmp_"))
            })
            .count();
        assert_eq!(stores, 2, "both branches store into the same temporary");
    }

    #[test]
    fn lowers_else_if_chain_in_value_position() {
        let out = build(
            "sprite Cat {\n    var n: f64 = 0.0\n    when flag {\n        n = if n < 0.0 { -1.0 } else if n > 0.0 { 1.0 } else { 0.0 }\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "control_if_else")
                .count(),
            2,
            "an else-if chain in value position keeps both branches"
        );
    }

    #[test]
    fn lowers_struct_valued_if_expression() {
        let out = build(
            "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    fn zero() -> Vec2 { .{ x: 0.0, y: 0.0 } }\n    fn norm(v: Vec2) -> Vec2 {\n        if v.x == 0.0 || v.y == 0.0 {\n            zero()\n        } else {\n            .{ x: v.x, y: v.y }\n        }\n    }\n    var r: f64 = 0.0\n    when flag {\n        let w: Vec2 = norm(.{ x: 3.0, y: 4.0 })\n        r = w.x + w.y\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert_eq!(
            blocks
                .values()
                .filter(|block| block.opcode == "control_if_else")
                .count(),
            1,
            "a struct-valued if emits one control block"
        );
    }

    #[test]
    fn lowers_std_helpers_that_end_in_if_expressions() {
        let math = include_str!("../../../std/math.hd");
        let vec2 = include_str!("../../../std/vec2.hd");
        let main = "module app\nuse heddle/math.{abs, max, min, sign}\nuse heddle/vec2.{Vec2, new, normalized}\nsprite Cat {\n    var r: f64 = 0.0\n    when flag {\n        let v: Vec2 = normalized(new(0.0, 5.0))\n        r = abs(-5.0) + min(3.0, 7.0) + max(3.0, 7.0) + sign(-2.0) + v.y\n    }\n}\n";
        let sources = [("math.hd", math), ("vec2.hd", vec2), ("main.hd", main)];
        let inputs: Vec<Source<'_>> = sources
            .iter()
            .map(|(path, text)| Source { path, text })
            .collect();
        let analysis = analyze(&inputs);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let parses: Vec<_> = sources.iter().map(|(_, text)| parse(text)).collect();
        let out = compile_with(&analysis.project, &parses, Options::default());
        assert!(out.ok(), "{:?}", out.diagnostics);
    }

    #[test]
    fn lowers_for_over_a_scalar_list() {
        let out = build(
            "sprite Cat {\n    var xs: list<f64> = []\n    var total: f64 = 0.0\n    when flag {\n        for x in xs {\n            total += x\n        }\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "control_repeat"),
            "list iteration repeats once per element"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_lengthoflist"),
            "iteration count is the list length"
        );
        assert!(
            blocks
                .values()
                .any(|block| block.opcode == "data_itemoflist"),
            "each element is read by index"
        );
    }

    #[test]
    fn lowers_for_over_a_packed_struct_list() {
        let out = build(
            "struct Vec2 { x: f64  y: f64 }\nsprite Cat {\n    var pts: list<Vec2> = []\n    var total: f64 = 0.0\n    when flag {\n        add_to(pts, .{ x: 1.0, y: 2.0 })\n        for p in pts {\n            total += p.x + p.y\n        }\n    }\n}\n",
        );
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let reads = blocks
            .values()
            .filter(|block| block.opcode == "data_itemoflist")
            .count();
        assert!(reads >= 2, "both columns are copied each iteration");
        let sets = blocks
            .values()
            .filter(|block| block.opcode == "data_setvariableto")
            .filter(|block| {
                block
                    .fields
                    .get("VARIABLE")
                    .and_then(|value| value.get(0))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| name == "p.x" || name == "p.y")
            })
            .count();
        assert_eq!(sets, 2, "the loop variable's leaves are assigned each row");
    }

    #[test]
    fn rejects_for_over_a_non_list_value() {
        let out = build("sprite Cat { when flag { for x in 5.0 { say(x) } } }");
        assert!(!out.ok(), "a number is not iterable");
        assert!(
            out.diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("`for` over")),
            "{:?}",
            out.diagnostics
        );
    }

    #[test]
    fn disambiguates_same_named_functions_across_modules() {
        let sources = [
            (
                "a.hd",
                "module lib/a\nfn helper(x: f64) -> f64 { x + 1.0 }\nfn first(x: f64) -> f64 { helper(x) * 10.0 }\n",
            ),
            (
                "b.hd",
                "module lib/b\nfn helper(x: f64) -> f64 { x + 100.0 }\nfn second(x: f64) -> f64 { helper(x) }\n",
            ),
            (
                "main.hd",
                "module app\nuse lib/a.{first}\nuse lib/b.{second}\nsprite Cat {\n    var total: f64 = 0.0\n    when flag {\n        total = first(1.0) + second(1.0)\n    }\n}\n",
            ),
        ];
        let inputs: Vec<Source<'_>> = sources
            .iter()
            .map(|(path, text)| Source { path, text })
            .collect();
        let analysis = analyze(&inputs);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let parses: Vec<_> = sources.iter().map(|(_, text)| parse(text)).collect();
        let out = compile_with(&analysis.project, &parses, Options::default());
        assert!(out.ok(), "{:?}", out.diagnostics);
        let blocks = sprite_blocks(&out);
        let definitions = blocks
            .values()
            .filter(|block| block.opcode == "procedures_definition")
            .count();
        assert_eq!(definitions, 4, "both modules' helpers stay separate");
        let proccodes: std::collections::BTreeSet<String> = blocks
            .values()
            .filter(|block| block.opcode == "procedures_call")
            .filter_map(|block| block.mutation.as_ref())
            .filter_map(|mutation| mutation["proccode"].as_str())
            .map(str::to_owned)
            .collect();
        assert_eq!(
            proccodes
                .iter()
                .filter(|code| code.starts_with("helper"))
                .count(),
            2,
            "same-named helpers get distinct proccodes: {proccodes:?}"
        );
    }
}
