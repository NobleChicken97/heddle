//! Lowering from checked Heddle source to Scratch 3 blocks.
//!
//! This is a direct walk of the typed syntax tree into the block graph. The graph *is*
//! the IR at this stage: [`heddle_ir`] becomes the optimizer's representation in M5, when
//! passes need to rewrite scripts rather than emit them once.
//!
//! Coverage is deliberately explicit. Anything not yet lowered produces a diagnostic with
//! a span instead of silently emitting nothing, because a project that loads but does the
//! wrong thing is worse than one that refuses to build.

use std::collections::BTreeMap;

use heddle_hir::{Project as HirProject, Ty};
use heddle_sb3::{Block, Id, Sb3, Target, assets::default_costume, input};
use heddle_syntax::{Span, SyntaxKind, SyntaxNode};
use serde_json::{Value, json};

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

/// What compilation produced.
#[derive(Debug)]
pub struct Output {
    /// The project, ready to write.
    pub sb3: Sb3,
    /// Constructs that were not lowered.
    pub diagnostics: Vec<CodegenDiagnostic>,
    /// Number of blocks emitted.
    pub blocks: usize,
}

impl Output {
    /// Whether lowering completed with no diagnostics.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Compiles checked HIR plus its syntax trees into a Scratch project.
#[must_use]
pub fn compile(project: &HirProject, files: &[heddle_syntax::Parse]) -> Output {
    let mut compiler = Compiler {
        project,
        files,
        diagnostics: Vec::new(),
        targets: Vec::new(),
        globals: BTreeMap::new(),
        broadcasts: BTreeMap::new(),
        assets: BTreeMap::new(),
        counter: 0,
        seed: "heddle".to_owned(),
        active: 0,
    };
    compiler.run();

    let blocks = compiler.targets.iter().map(|t| t.blocks.len()).sum();
    let sb3 = Sb3 {
        project: heddle_sb3::Project {
            targets: compiler.targets,
            ..heddle_sb3::Project::default()
        },
        assets: compiler.assets,
    };

    Output {
        sb3,
        diagnostics: compiler.diagnostics,
        blocks,
    }
}

/// A value ready to sit in a Scratch input, plus what it means.
#[derive(Debug, Clone)]
struct Lowered {
    input: Value,
    ty: ValTy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValTy {
    Num,
    Text,
    Bool,
}

impl ValTy {
    fn wrap(self, block: &str) -> Value {
        match self {
            Self::Num => input::over_number(block),
            Self::Text => input::over_text(block),
            Self::Bool => input::block(block),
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

#[derive(Debug, Clone)]
struct VarInfo {
    name: String,
    id: Id,
    ty: ValTy,
}

#[derive(Debug, Default)]
struct Chain {
    first: Option<Id>,
    last: Option<Id>,
}

type HatParts = (
    &'static str,
    BTreeMap<String, Value>,
    BTreeMap<String, Value>,
);

struct Compiler<'a> {
    project: &'a HirProject,
    files: &'a [heddle_syntax::Parse],
    diagnostics: Vec<CodegenDiagnostic>,
    targets: Vec<Target>,
    globals: BTreeMap<String, VarInfo>,
    broadcasts: BTreeMap<String, Id>,
    assets: BTreeMap<String, Vec<u8>>,
    counter: u64,
    seed: String,
    active: usize,
}

impl Compiler<'_> {
    fn run(&mut self) {
        self.create_targets();
        self.collect_variables();
        self.emit_scripts();
    }

    // ---- project shape --------------------------------------------------------

    fn create_targets(&mut self) {
        let has_stage = self.project.sprites.iter().any(|sprite| sprite.is_stage);

        if has_stage {
            self.targets.push(Target::stage());
        } else {
            let mut stage = Target::stage();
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
            let mut target = Target::sprite(sprite.name.clone(), layer);
            self.attach_costume(&mut target, "costume1");
            self.targets.push(target);
        }
        let _ = layer;
    }

    fn attach_costume(&mut self, target: &mut Target, name: &str) {
        let (costume, bytes) = default_costume(name);
        let md5ext = costume.md5ext.clone();
        target.costumes.push(costume);
        self.assets.insert(md5ext, bytes);
    }

    fn collect_variables(&mut self) {
        for global in &self.project.globals {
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
                stage
                    .variables
                    .insert(id, (global.name.clone(), Value::from(0)));
            }
        }

        for sprite in &self.project.sprites {
            if sprite.is_stage {
                continue;
            }
            let Some(target) = self
                .targets
                .iter_mut()
                .find(|target| !target.is_stage && target.name == sprite.name)
            else {
                continue;
            };
            for var in &sprite.vars {
                let id = format!("v{}", hash_hex(&format!("{}:{}", target.name, var.name)));
                target
                    .variables
                    .insert(id, (var.name.clone(), Value::from(0)));
            }
        }
    }

    fn emit_scripts(&mut self) {
        for (file_index, parsed) in self.files.iter().enumerate() {
            let root = parsed.syntax();
            for node in root.descendants() {
                match node.kind() {
                    SyntaxKind::StageDef => {
                        self.emit_body(file_index, &node, 0);
                    }
                    SyntaxKind::SpriteDef => {
                        let Some(name) = direct_ident(&node) else {
                            continue;
                        };
                        let Some(index) = self
                            .targets
                            .iter()
                            .position(|target| !target.is_stage && target.name == name)
                        else {
                            continue;
                        };
                        self.emit_body(file_index, &node, index);
                    }
                    _ => {}
                }
            }
        }
    }

    // ---- scripts --------------------------------------------------------------

    fn emit_body(&mut self, file: usize, node: &SyntaxNode, target: usize) {
        self.active = target;

        let mut y = 0_i64;
        for item in node.children() {
            if item.kind() == SyntaxKind::CostumeDecl {
                self.apply_costume(target, &item);
            }
        }

        for item in node.children() {
            if item.kind() != SyntaxKind::HandlerDef {
                continue;
            }
            let Some((opcode, inputs, fields)) = self.hat_for(file, &item) else {
                continue;
            };

            let mut hat = Block::hat(opcode, 0, y);
            hat.inputs = inputs;
            hat.fields = fields;
            let hat_id = self.push_block(hat);
            y += 200;

            let mut chain = Chain {
                first: Some(hat_id.clone()),
                last: Some(hat_id.clone()),
            };
            if let Some(body) = item
                .children()
                .find(|child| child.kind() == SyntaxKind::Block)
            {
                self.emit_statements(file, &body, &mut chain);
            }
        }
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
                fields.insert("KEY_OPTION".to_owned(), json!([key]));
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
                fields.insert("BROADCAST_OPTION".to_owned(), json!([name, id]));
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

    fn emit_statements(&mut self, file: usize, block: &SyntaxNode, chain: &mut Chain) {
        for statement in block.children() {
            self.emit_statement(file, &statement, chain);
        }
    }

    fn emit_statement(&mut self, file: usize, statement: &SyntaxNode, chain: &mut Chain) {
        match statement.kind() {
            SyntaxKind::ExprStmt => {
                if let Some(expr) = statement.children().next() {
                    self.emit_expression_statement(file, &expr, chain);
                }
            }
            SyntaxKind::AssignStmt => self.emit_assignment(file, statement, chain),
            SyntaxKind::ReturnStmt => {
                self.report(file, statement, "`return` is not lowered yet");
            }
            SyntaxKind::LetStmt | SyntaxKind::VarDecl => {
                self.report(file, statement, "local declarations are not lowered yet");
            }
            _ => self.report(file, statement, "unsupported statement"),
        }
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
            SyntaxKind::BlockExpr => {
                if let Some(body) = expr.children().find(|c| c.kind() == SyntaxKind::Block) {
                    self.emit_statements(file, &body, chain);
                }
            }
            _ => self.report(file, expr, "expression has no effect"),
        }
    }

    fn emit_assignment(&mut self, file: usize, statement: &SyntaxNode, chain: &mut Chain) {
        let Some(lhs) = statement.children().next() else {
            return;
        };
        let Some(name) = single_ident(&lhs) else {
            self.report(file, &lhs, "only direct variable assignment is lowered");
            return;
        };
        let Some(info) = self.lookup_var(&name) else {
            self.report(file, &lhs, format!("unknown variable `{name}`"));
            return;
        };
        let Some(value) = statement.children().nth(1) else {
            return;
        };

        let operator = if direct_token(statement, SyntaxKind::PlusEq).is_some()
            || direct_token(statement, SyntaxKind::MinusEq).is_some()
        {
            "data_changevariableby"
        } else {
            "data_setvariableto"
        };

        let mut lowered = self.lower_value(file, &value);
        if direct_token(statement, SyntaxKind::MinusEq).is_some() {
            let mut negate = Block::new("operator_subtract");
            negate.inputs.insert("NUM1".to_owned(), input::number(0.0));
            negate.inputs.insert("NUM2".to_owned(), lowered.input);
            let id = self.push_block(negate);
            lowered.input = input::over_number(&id);
        }

        let mut block = Block::new(operator);
        block
            .fields
            .insert("VARIABLE".to_owned(), json!([info.name, info.id]));
        block.inputs.insert("VALUE".to_owned(), lowered.input);
        self.push(chain, block);
    }

    fn emit_if(&mut self, file: usize, expr: &SyntaxNode, chain: &mut Chain) {
        let Some(condition) = expr.children().next() else {
            return;
        };
        let blocks: Vec<SyntaxNode> = expr
            .children()
            .filter(|child| child.kind() == SyntaxKind::Block)
            .collect();

        let condition = self.lower_value(file, &condition);
        let has_else = blocks.len() > 1;
        let mut block = Block::new(if has_else {
            "control_if_else"
        } else {
            "control_if"
        });
        block.inputs.insert("CONDITION".to_owned(), condition.input);
        let id = self.push(chain, block);

        if let Some(then) = blocks.first() {
            if let Some(first) = self.nested(file, then, &id) {
                self.set_input(&id, "SUBSTACK", input::substack(&first));
            }
        }
        if let Some(otherwise) = blocks.get(1) {
            if let Some(first) = self.nested(file, otherwise, &id) {
                self.set_input(&id, "SUBSTACK2", input::substack(&first));
            }
        }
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
                            .insert("CONDITION".to_owned(), input::block(&id));
                    }
                }
            }
            _ => {}
        }

        let id = self.push(chain, block);
        if let Some(body) = body {
            if let Some(first) = self.nested(file, &body, &id) {
                self.set_input(&id, "SUBSTACK", input::substack(&first));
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

        let opcode = match callee {
            "say" | "think" => {
                let message = args
                    .first()
                    .map(|arg| self.lower_value(file, arg))
                    .map_or_else(|| input::text(""), |lowered| lowered.input);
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
            "delete_clone" => "control_delete_this_clone",
            "stop_all" => "control_stop",
            "broadcast" | "broadcast_and_wait" => {
                let name = args
                    .first()
                    .map(|arg| unquote(arg.text().to_string().as_str()))
                    .unwrap_or_else(|| "message1".to_owned());
                let id = self.broadcast_id(&name);
                inputs.insert("BROADCAST_INPUT".to_owned(), input::broadcast(&name, &id));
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
                inputs.insert("COSTUME".to_owned(), input::block(&menu));
                "looks_switchcostumeto"
            }
            "create_clone" => {
                let menu = self.menu("control_create_clone_of_menu", "CLONE_OPTION", "_myself_");
                inputs.insert("CLONE_OPTION".to_owned(), input::block(&menu));
                "control_create_clone_of"
            }
            other => {
                self.report(file, call, format!("call to `{other}` is not lowered yet"));
                return;
            }
        };

        let mut block = Block::new(opcode);
        block.inputs = inputs;
        if opcode == "control_stop" {
            block
                .fields
                .insert("STOP_OPTION".to_owned(), json!(["all"]));
            block.mutation = Some(json!({"tagName":"mutation","children":[],"hasnext":"false"}));
        }
        self.push(chain, block);
    }

    // ---- expressions ----------------------------------------------------------

    fn lower_value(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        match expr.kind() {
            SyntaxKind::LiteralExpr => self.lower_literal(expr),
            SyntaxKind::ParenExpr => match expr.children().next() {
                Some(inner) => self.lower_value(file, &inner),
                None => self.error_value(),
            },
            SyntaxKind::PathExpr => self.lower_path(file, expr),
            SyntaxKind::PrefixExpr => self.lower_prefix(file, expr),
            SyntaxKind::BinaryExpr => self.lower_binary(file, expr),
            SyntaxKind::CallExpr => self.lower_call(file, expr),
            _ => {
                self.report(file, expr, "expression is not lowered yet");
                self.error_value()
            }
        }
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
                input: input::number(token.text().parse().unwrap_or(0.0)),
                ty: ValTy::Num,
            },
            SyntaxKind::Str => Lowered {
                input: input::text(&unquote(token.text())),
                ty: ValTy::Text,
            },
            SyntaxKind::True => Lowered {
                input: input::boolean(true),
                ty: ValTy::Bool,
            },
            SyntaxKind::False => Lowered {
                input: input::boolean(false),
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
            let name = &segments[0];
            if let Some(info) = self.lookup_var(name) {
                let mut block = Block::new("data_variable");
                block
                    .fields
                    .insert("VARIABLE".to_owned(), json!([info.name, info.id]));
                let id = self.push_block(block);
                return Lowered {
                    input: info.ty.wrap(&id),
                    ty: info.ty,
                };
            }
            self.report(file, expr, format!("unknown variable `{name}`"));
            return self.error_value();
        }

        self.report(file, expr, "qualified names are not lowered yet");
        self.error_value()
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

        let mut block = Block::new(opcode);
        if opcode == "operator_not" {
            block.inputs.insert("OPERAND".to_owned(), inner.input);
        } else {
            block.inputs.insert("NUM1".to_owned(), input::number(0.0));
            block.inputs.insert("NUM2".to_owned(), inner.input);
        }
        let id = self.push_block(block);
        Lowered {
            input: ValTy::Num.wrap(&id),
            ty: ValTy::Num,
        }
    }

    fn lower_binary(&mut self, file: usize, expr: &SyntaxNode) -> Lowered {
        let mut operands = expr.children();
        let (Some(left), Some(right)) = (operands.next(), operands.next()) else {
            return self.error_value();
        };
        let left = self.lower_value(file, &left);
        let right = self.lower_value(file, &right);

        let opcode = if direct_token(expr, SyntaxKind::Plus).is_some() {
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
        } else if direct_token(expr, SyntaxKind::AmpAmp).is_some() {
            "operator_and"
        } else if direct_token(expr, SyntaxKind::PipePipe).is_some() {
            "operator_or"
        } else {
            self.report(file, expr, "operator is not lowered yet");
            return self.error_value();
        };

        let ty = if matches!(
            opcode,
            "operator_and" | "operator_or" | "operator_equals" | "operator_lt" | "operator_gt"
        ) {
            ValTy::Bool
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

        let (left_name, right_name) = if matches!(
            opcode,
            "operator_and" | "operator_or" | "operator_equals" | "operator_lt" | "operator_gt"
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

    fn lower_call(&mut self, file: usize, call: &SyntaxNode) -> Lowered {
        let Some(callee) = callee_name(call) else {
            self.report(file, call, "only named calls are lowered");
            return self.error_value();
        };
        let args = call_args(call);

        match callee.as_str() {
            "sqrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "ln" | "log" | "floor"
            | "ceil" | "abs" | "round" => {
                let value = match args.first() {
                    Some(arg) => self.lower_value(file, arg),
                    None => self.error_value(),
                };
                let mut block = Block::new("operator_mathop");
                block.fields.insert("OPERATOR".to_owned(), json!([callee]));
                block.inputs.insert("NUM".to_owned(), value.input);
                let id = self.push_block(block);
                Lowered {
                    input: ValTy::Num.wrap(&id),
                    ty: ValTy::Num,
                }
            }
            other => {
                self.report(file, call, format!("call to `{other}` is not lowered yet"));
                self.error_value()
            }
        }
    }

    fn arg(&mut self, file: usize, arg: Option<&SyntaxNode>, default: f64) -> Value {
        arg.map_or_else(
            || input::number(default),
            |arg| self.lower_value(file, arg).input,
        )
    }

    // ---- plumbing -------------------------------------------------------------

    fn lookup_var(&self, name: &str) -> Option<VarInfo> {
        let target = self.targets.get(self.active)?;
        if let Some((id, (name, _))) = target
            .variables
            .iter()
            .find(|(_, (var_name, _))| var_name == name)
        {
            return Some(VarInfo {
                name: name.clone(),
                id: id.clone(),
                ty: ValTy::Num,
            });
        }
        self.globals.get(name).cloned()
    }

    fn variable_id(&self, target: &str, name: &str) -> Id {
        format!("v{}", hash_hex(&format!("{target}:{name}")))
    }

    fn broadcast_id(&mut self, name: &str) -> Id {
        if let Some(id) = self.broadcasts.get(name) {
            return id.clone();
        }
        let id = format!("b{}", hash_hex(name));
        self.broadcasts.insert(name.to_owned(), id.clone());
        if let Some(stage) = self.targets.first_mut() {
            stage.broadcasts.insert(id.clone(), name.to_owned());
        }
        id
    }

    fn push_block(&mut self, block: Block) -> Id {
        self.counter += 1;
        let id = hash_hex(&format!("{}:{}", self.seed, self.counter));
        if let Some(target) = self.targets.get_mut(self.active) {
            target.blocks.insert(id.clone(), block);
        }
        id
    }

    fn push(&mut self, chain: &mut Chain, block: Block) -> Id {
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

    fn nested(&mut self, file: usize, block: &SyntaxNode, parent: &Id) -> Option<Id> {
        let mut chain = Chain {
            first: None,
            last: None,
        };
        self.emit_statements(file, block, &mut chain);
        let first = chain.first?;
        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(entry) = target.blocks.get_mut(&first) {
                entry.parent = Some(parent.clone());
            }
        }
        Some(first)
    }

    fn set_input(&mut self, id: &Id, name: &str, value: Value) {
        if let Some(target) = self.targets.get_mut(self.active) {
            if let Some(block) = target.blocks.get_mut(id) {
                block.inputs.insert(name.to_owned(), value);
            }
        }
    }

    fn menu(&mut self, opcode: &str, field: &str, value: &str) -> Id {
        let mut block = Block::new(opcode);
        block.shadow = true;
        block.fields.insert(field.to_owned(), json!([value]));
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
            input: input::number(0.0),
            ty: ValTy::Num,
        }
    }
}

// ---- syntax helpers ------------------------------------------------------------

fn direct_ident(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::Ident)
        .map(|token| token.text().to_owned())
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

fn unquote(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// FNV-1a, 64-bit. Deterministic, dependency-free, and good enough for block ids.
fn hash_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::compile;
    use heddle_hir::{Source, analyze};
    use heddle_syntax::parse;

    fn build(src: &str) -> super::Output {
        let analysis = analyze(&[Source {
            path: "main.hd",
            text: src,
        }]);
        compile(&analysis.project, &[parse(src)])
    }

    fn sprite_blocks(out: &super::Output) -> &std::collections::BTreeMap<String, super::Block> {
        &out.sb3.project.targets[1].blocks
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
        let src = "sprite Cat { when flag { repeat 3 { if 1.0 > 0.0 { change_x(2.0) } } } }";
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
    fn compilation_is_deterministic() {
        let src = "sprite Cat { when flag { say(\"a\") wait(1.0) } }";
        let first = build(src).sb3.to_bytes().expect("bytes");
        let second = build(src).sb3.to_bytes().expect("bytes");
        assert_eq!(first, second);
    }
}
