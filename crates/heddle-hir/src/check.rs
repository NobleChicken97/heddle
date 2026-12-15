//! Expression and statement type checking.
//!
//! This is bidirectional in the small: statement contexts push an expected type down
//! (a `let` with an annotation, a call argument against its parameter, a tail expression
//! against the function's return type), and expressions push their inferred type back up.
//! Struct literals are the case that needs the downward direction, because `.{ x: 1 }`
//! has no identity of its own.

use std::collections::HashMap;

use heddle_syntax::{Span, SyntaxKind as K, SyntaxNode};

use crate::{
    BUILTINS, Def, HirDiagnostic, INTRINSICS, Project, Ty, first_ident, resolve_type, span_of,
    type_ref_of, unwrap_item,
};

/// Checks the bodies of every function and handler in one file.
pub(crate) fn check_bodies(
    root: &SyntaxNode,
    module_index: usize,
    project: &Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    let module = &project.modules[module_index];
    // Sprites pair with their declarations by position, not by name: two sprites may
    // share a name, and `items` holds only the first of them.
    let mut sprite_cursor = 0_usize;

    for raw in root.children() {
        let node = unwrap_item(&raw);
        match node.kind() {
            K::FnDef => {
                let mut checker = Checker::new(project, module_index, file, diagnostics);
                checker.check_fn(&node, &[]);
            }
            K::GlobalDecl => {
                let mut checker = Checker::new(project, module_index, file, diagnostics);
                checker.check_global(&node);
            }
            K::SpriteDef | K::StageDef => {
                let Some(&id) = module.sprites.get(sprite_cursor) else {
                    sprite_cursor += 1;
                    continue;
                };
                sprite_cursor += 1;
                let vars: Vec<(String, Ty)> = project.sprites[id.index()]
                    .vars
                    .iter()
                    .map(|var| (var.name.clone(), var.ty.clone()))
                    .collect();

                for child in node.children() {
                    match child.kind() {
                        K::FnDef => {
                            let mut checker =
                                Checker::new(project, module_index, file, diagnostics);
                            checker.check_fn(&child, &vars);
                        }
                        K::HandlerDef => {
                            let mut checker =
                                Checker::new(project, module_index, file, diagnostics);
                            checker.check_handler(&child, &vars);
                        }
                        K::TestDef => {
                            // A test body is a block with the sprite's variables in scope,
                            // exactly like a handler body.
                            let mut checker =
                                Checker::new(project, module_index, file, diagnostics);
                            checker.check_handler(&child, &vars);
                        }
                        K::VarDecl => {
                            let mut checker =
                                Checker::new(project, module_index, file, diagnostics);
                            checker.check_var_initializer(&child, &vars);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

struct Checker<'a> {
    project: &'a Project,
    module_index: usize,
    file: usize,
    diagnostics: &'a mut Vec<HirDiagnostic>,
    scopes: Vec<HashMap<String, Ty>>,
    returning: Ty,
}

impl<'a> Checker<'a> {
    fn new(
        project: &'a Project,
        module_index: usize,
        file: usize,
        diagnostics: &'a mut Vec<HirDiagnostic>,
    ) -> Self {
        Self {
            project,
            module_index,
            file,
            diagnostics,
            scopes: vec![HashMap::new()],
            returning: Ty::Unit,
        }
    }

    // ---- diagnostics ----------------------------------------------------------

    fn error(&mut self, span: Span, message: String) {
        self.diagnostics.push(HirDiagnostic {
            file: self.file,
            span,
            message,
        });
    }

    fn mismatch(&mut self, span: Span, expected: &Ty, found: &Ty) {
        if expected == found {
            return;
        }
        let message = format!(
            "expected `{}`, found `{}`",
            self.type_name(expected),
            self.type_name(found)
        );
        self.error(span, message);
    }

    fn type_name(&self, ty: &Ty) -> String {
        match ty {
            Ty::Error => "error".to_owned(),
            Ty::Unknown => "_".to_owned(),
            Ty::Unit => "unit".to_owned(),
            Ty::Bool => "bool".to_owned(),
            Ty::I64 => "i64".to_owned(),
            Ty::F64 => "f64".to_owned(),
            Ty::Str => "str".to_owned(),
            Ty::List(inner) => format!("list<{}>", self.type_name(inner)),
            Ty::Struct(id) => self.project.structs[id.index()].name.clone(),
            Ty::Enum(id) => self.project.enums[id.index()].name.clone(),
            Ty::Sprite(id) => self.project.sprites[id.index()].name.clone(),
        }
    }

    // ---- scopes ---------------------------------------------------------------

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare(&mut self, name: String, ty: Ty) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, ty);
        }
    }

    fn lookup(&self, name: &str) -> Option<Ty> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty.clone());
            }
        }
        self.lookup_def(name)
            .map(|def| self.project.def_ty(def))
            .or_else(|| BUILTINS.contains(&name).then_some(Ty::Unknown))
    }

    fn lookup_def(&self, name: &str) -> Option<Def> {
        self.project.modules[self.module_index].lookup(name)
    }

    // ---- items ----------------------------------------------------------------

    fn check_fn(&mut self, node: &SyntaxNode, outer: &[(String, Ty)]) {
        let signature = first_ident(node)
            .and_then(|(name, _)| self.lookup_def(&name))
            .and_then(|def| match def {
                Def::Fn(id) => Some(&self.project.fns[id.index()]),
                _ => None,
            });

        let (ret, params) = signature.map_or_else(
            || (Ty::Unit, Vec::new()),
            |signature| {
                (
                    signature.ret.clone(),
                    signature
                        .params
                        .iter()
                        .map(|param| (param.name.clone(), param.ty.clone()))
                        .collect::<Vec<_>>(),
                )
            },
        );

        let previous = std::mem::replace(&mut self.returning, ret.clone());

        self.push_scope();
        for (name, ty) in outer {
            self.declare(name.clone(), ty.clone());
        }
        for (name, ty) in &params {
            self.declare(name.clone(), ty.clone());
        }

        if let Some(body) = node.children().find(|child| child.kind() == K::Block) {
            let found = self.block_ty(&body, Some(&ret));
            if !ret.accepts(&found) {
                let span = span_of(&body);
                self.mismatch(span, &ret, &found);
            }
        }

        self.pop_scope();
        self.returning = previous;
    }

    fn check_global(&mut self, node: &SyntaxNode) {
        let declared = type_ref_of(node).map(|type_ref| {
            resolve_type(
                &type_ref,
                self.project,
                self.module_index,
                self.file,
                self.diagnostics,
            )
        });
        let initializer = node.children().find(|child| child.kind() != K::TypeRef);
        let Some(initializer) = initializer else {
            return;
        };

        let found = self.expr_ty(&initializer, declared.as_ref());
        if let Some(declared) = declared {
            if !declared.accepts(&found) {
                let span = span_of(&initializer);
                self.mismatch(span, &declared, &found);
            }
        }
    }

    fn check_handler(&mut self, node: &SyntaxNode, vars: &[(String, Ty)]) {
        self.push_scope();
        for (name, ty) in vars {
            self.declare(name.clone(), ty.clone());
        }

        for child in node.children() {
            match child.kind() {
                K::ArgList => {
                    for argument in child.children() {
                        self.expr_ty(&argument, None);
                    }
                }
                K::Block => {
                    self.block_ty(&child, None);
                }
                _ => {}
            }
        }

        self.pop_scope();
    }

    fn check_var_initializer(&mut self, node: &SyntaxNode, vars: &[(String, Ty)]) {
        self.push_scope();
        for (name, ty) in vars {
            self.declare(name.clone(), ty.clone());
        }
        self.let_like(node);
        self.pop_scope();
    }

    // ---- statements -----------------------------------------------------------

    fn block_ty(&mut self, node: &SyntaxNode, expected: Option<&Ty>) -> Ty {
        self.push_scope();

        let statements: Vec<SyntaxNode> = node.children().collect();
        let last_expression = statements
            .iter()
            .rposition(|child| child.kind() == K::ExprStmt);

        let ends_with_semicolon = last_expression.is_some_and(|index| {
            let end = statements[index].text_range().end();
            node.children_with_tokens()
                .filter_map(|element| element.into_token())
                .any(|token| token.kind() == K::Semi && token.text_range().start() >= end)
        });

        let mut tail = Ty::Unit;
        for (index, child) in statements.iter().enumerate() {
            let is_tail = Some(index) == last_expression && !ends_with_semicolon;
            if is_tail {
                if let Some(expression) = child.children().next() {
                    tail = self.expr_ty(&expression, expected);
                }
            } else {
                self.stmt(child);
            }
        }

        self.pop_scope();
        tail
    }

    fn stmt(&mut self, node: &SyntaxNode) {
        match node.kind() {
            K::LetStmt | K::VarDecl => self.let_like(node),
            K::ReturnStmt => {
                if let Some(expression) = node.children().next() {
                    let expected = self.returning.clone();
                    let found = self.expr_ty(&expression, Some(&expected));
                    if !expected.accepts(&found) {
                        let span = span_of(&expression);
                        self.mismatch(span, &expected, &found);
                    }
                }
            }
            K::AssignStmt => self.assign(node),
            K::ExprStmt => {
                if let Some(expression) = node.children().next() {
                    self.expr_ty(&expression, None);
                }
            }
            K::Block => {
                self.block_ty(node, None);
            }
            _ => {
                for child in node.children() {
                    self.expr_ty(&child, None);
                }
            }
        }
    }

    fn let_like(&mut self, node: &SyntaxNode) {
        let declared = type_ref_of(node).map(|type_ref| {
            resolve_type(
                &type_ref,
                self.project,
                self.module_index,
                self.file,
                self.diagnostics,
            )
        });

        let initializer = node.children().find(|child| child.kind() != K::TypeRef);
        let found = initializer
            .as_ref()
            .map(|expression| self.expr_ty(expression, declared.as_ref()));

        let ty = match (&declared, found) {
            (Some(declared), Some(found)) => {
                if !declared.accepts(&found) {
                    let span = initializer.as_ref().map_or_else(|| span_of(node), span_of);
                    self.mismatch(span, declared, &found);
                }
                declared.clone()
            }
            (Some(declared), None) => declared.clone(),
            (None, Some(found)) => found,
            (None, None) => Ty::Unknown,
        };

        if let Some((name, _)) = first_ident(node) {
            self.declare(name, ty);
        }
    }

    fn assign(&mut self, node: &SyntaxNode) {
        let mut children = node.children();
        let (Some(lhs), Some(rhs)) = (children.next(), children.next()) else {
            return;
        };

        let target = self.expr_ty(&lhs, None);
        let found = self.expr_ty(&rhs, Some(&target));
        // A `let` inferred from a struct literal has no name for its type, so its binding
        // is `Unknown`; the literal's fields are checked where the shape is known, and a
        // later assignment must not report against a type inference never named.
        if !matches!(target, Ty::Unknown) && !target.accepts(&found) {
            let span = span_of(&rhs);
            self.mismatch(span, &target, &found);
        }
    }

    // ---- expressions ----------------------------------------------------------

    fn expr_ty(&mut self, node: &SyntaxNode, expected: Option<&Ty>) -> Ty {
        match node.kind() {
            K::LiteralExpr => literal_ty(node),
            K::PathExpr => self.path_ty(node),
            K::ParenExpr => node
                .children()
                .next()
                .map_or(Ty::Unknown, |inner| self.expr_ty(&inner, expected)),
            K::PrefixExpr => self.prefix_ty(node),
            K::BinaryExpr => self.binary_ty(node),
            K::CallExpr => self.call_ty(node),
            K::FieldExpr => self.field_ty(node),
            K::IndexExpr => self.index_ty(node),
            K::StructLitExpr => self.struct_lit_ty(node, expected),
            K::ArrayExpr => self.array_ty(node, expected),
            K::IfExpr => self.if_ty(node, expected),
            K::WhileExpr => self.while_ty(node),
            K::RepeatExpr => self.repeat_ty(node),
            K::ForExpr => self.for_ty(node),
            K::ForeverExpr => {
                if let Some(body) = node.children().find(|child| child.kind() == K::Block) {
                    self.block_ty(&body, None);
                }
                Ty::Unit
            }
            K::Block | K::BlockExpr => {
                if let Some(body) = node
                    .children()
                    .find(|child| child.kind() == K::Block)
                    .or_else(|| (node.kind() == K::Block).then(|| node.clone()))
                {
                    self.block_ty(&body, expected)
                } else {
                    Ty::Unit
                }
            }
            _ => {
                for child in node.children() {
                    self.expr_ty(&child, None);
                }
                Ty::Unknown
            }
        }
    }

    fn path_ty(&mut self, node: &SyntaxNode) -> Ty {
        let idents: Vec<_> = node
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == K::Ident)
            .collect();

        if idents.len() != 1 {
            return Ty::Unknown;
        }

        let name = idents[0].text().to_owned();
        match self.lookup(&name) {
            Some(ty) => ty,
            None => {
                let span = span_of(node);
                self.error(span, format!("cannot find `{name}` in this scope"));
                Ty::Error
            }
        }
    }

    fn prefix_ty(&mut self, node: &SyntaxNode) -> Ty {
        let operator = direct_token(node);
        let Some(operand) = node.children().next() else {
            return Ty::Unknown;
        };
        let operand_ty = self.expr_ty(&operand, None);
        let span = span_of(node);

        match operator {
            Some(K::Bang) => {
                if !matches!(operand_ty, Ty::Bool | Ty::Unknown | Ty::Error) {
                    let message =
                        format!("expected `bool`, found `{}`", self.type_name(&operand_ty));
                    self.error(span, message);
                }
                Ty::Bool
            }
            Some(K::Minus) => {
                if !operand_ty.is_numeric() && !matches!(operand_ty, Ty::Unknown | Ty::Error) {
                    let message = format!(
                        "`-` needs a number, found `{}`",
                        self.type_name(&operand_ty)
                    );
                    self.error(span, message);
                }
                operand_ty
            }
            _ => operand_ty,
        }
    }

    fn binary_ty(&mut self, node: &SyntaxNode) -> Ty {
        // `as` is the one binary form whose right side is a type.
        if let Some(type_ref) = type_ref_of(node) {
            return resolve_type(
                &type_ref,
                self.project,
                self.module_index,
                self.file,
                self.diagnostics,
            );
        }

        let mut children = node.children();
        let (Some(lhs), Some(rhs)) = (children.next(), children.next()) else {
            return Ty::Unknown;
        };
        let left = self.expr_ty(&lhs, None);
        let right = self.expr_ty(&rhs, None);
        let operator = direct_token(node);
        let span = span_of(node);

        match operator {
            Some(K::EqEq | K::NotEq) => {
                self.require_comparable(span, &left, &right);
                Ty::Bool
            }
            Some(K::Lt | K::Le | K::Gt | K::Ge) => {
                self.require_comparable(span, &left, &right);
                Ty::Bool
            }
            Some(K::AmpAmp | K::PipePipe) => {
                for ty in [&left, &right] {
                    if !matches!(ty, Ty::Bool | Ty::Unknown | Ty::Error) {
                        let message = format!("expected `bool`, found `{}`", self.type_name(ty));
                        self.error(span, message);
                    }
                }
                Ty::Bool
            }
            Some(K::Plus) if matches!(left, Ty::Str) || matches!(right, Ty::Str) => {
                self.require_string(span, &left);
                self.require_string(span, &right);
                Ty::Str
            }
            Some(K::Plus | K::Minus | K::Star | K::Slash | K::Percent) => {
                self.require_number(span, &left);
                self.require_number(span, &right);
                if matches!(left, Ty::I64) && matches!(right, Ty::I64) {
                    Ty::I64
                } else {
                    Ty::F64
                }
            }
            Some(K::DotDot) => Ty::Unknown,
            _ => Ty::Unknown,
        }
    }

    fn call_ty(&mut self, node: &SyntaxNode) -> Ty {
        let callee = node.children().next();
        let callee_name = callee
            .as_ref()
            .filter(|node| node.kind() == K::PathExpr)
            .and_then(single_ident);

        let signature = callee_name
            .as_deref()
            .and_then(|name| self.lookup_def(name))
            .and_then(|def| match def {
                Def::Fn(id) => Some(id),
                _ => None,
            });

        let arguments: Vec<SyntaxNode> = node
            .children()
            .find(|child| child.kind() == K::ArgList)
            .map(|args| args.children().collect())
            .unwrap_or_default();

        if let Some(name) = callee
            .as_ref()
            .filter(|node| node.kind() == K::PathExpr)
            .and_then(intrinsic_name)
        {
            if !INTRINSICS.contains(&name.as_str()) {
                let span = callee.as_ref().map_or_else(|| span_of(node), span_of);
                self.error(span, format!("unknown intrinsic `{name}`"));
            } else {
                let expected = if name == "modulo" { 2 } else { 1 };
                if arguments.len() != expected {
                    let span = span_of(node);
                    self.error(
                        span,
                        format!(
                            "`intrinsic::{name}` takes {expected} argument(s), found {}",
                            arguments.len()
                        ),
                    );
                }
            }
            for argument in &arguments {
                let ty = self.expr_ty(argument, Some(&Ty::F64));
                self.require_number(span_of(argument), &ty);
            }
            return Ty::F64;
        }

        if let Some(name) = callee_name.as_deref() {
            if let Some(ty) = self.builtin_call_ty(name, &arguments) {
                return ty;
            }
        }

        let Some(id) = signature else {
            if let Some(name) = callee_name.as_deref() {
                if !BUILTINS.contains(&name) {
                    let span = callee.as_ref().map_or_else(|| span_of(node), span_of);
                    self.error(span, format!("cannot find `{name}` in this scope"));
                }
            }
            for argument in &arguments {
                self.expr_ty(argument, None);
            }
            return Ty::Unknown;
        };

        let parameters = self.project.fns[id.index()].params.clone();
        let ret = self.project.fns[id.index()].ret.clone();

        if parameters.len() != arguments.len() {
            let span = span_of(node);
            self.error(
                span,
                format!(
                    "`{}` takes {} argument(s), found {}",
                    self.project.fns[id.index()].name,
                    parameters.len(),
                    arguments.len()
                ),
            );
        }

        for (argument, parameter) in arguments.iter().zip(parameters.iter()) {
            let found = self.expr_ty(argument, Some(&parameter.ty));
            if !parameter.ty.accepts(&found) {
                let span = span_of(argument);
                self.mismatch(span, &parameter.ty, &found);
            }
        }

        ret
    }

    /// Types calls to the list builtins, returning `None` for every other name so the
    /// ordinary function path can handle it.
    fn builtin_call_ty(&mut self, name: &str, arguments: &[SyntaxNode]) -> Option<Ty> {
        match name {
            "length" => {
                if let Some(argument) = arguments.first() {
                    self.expr_ty(argument, None);
                }
                Some(Ty::I64)
            }
            "join" => {
                if let Some(argument) = arguments.first() {
                    self.expr_ty(argument, Some(&Ty::Str));
                }
                if let Some(argument) = arguments.get(1) {
                    self.expr_ty(argument, Some(&Ty::Str));
                }
                Some(Ty::Str)
            }
            "letter_at" => {
                if let Some(argument) = arguments.first() {
                    let ty = self.expr_ty(argument, Some(&Ty::Str));
                    self.require_string(span_of(argument), &ty);
                }
                if let Some(argument) = arguments.get(1) {
                    let ty = self.expr_ty(argument, Some(&Ty::I64));
                    self.require_number(span_of(argument), &ty);
                }
                Some(Ty::Str)
            }
            "to_number" => {
                if let Some(argument) = arguments.first() {
                    self.expr_ty(argument, None);
                }
                Some(Ty::F64)
            }
            "to_string" => {
                if let Some(argument) = arguments.first() {
                    self.expr_ty(argument, None);
                }
                Some(Ty::Str)
            }
            "contains" => {
                let element = self.list_element_of(arguments.first());
                self.check_list_item(arguments.get(1), element.as_ref());
                Some(Ty::Bool)
            }
            "add_to" => {
                let element = self.list_element_of(arguments.first());
                self.check_list_item(arguments.get(1), element.as_ref());
                Some(Ty::Unit)
            }
            "delete_at" => {
                self.list_element_of(arguments.first());
                if let Some(argument) = arguments.get(1) {
                    let ty = self.expr_ty(argument, Some(&Ty::I64));
                    self.require_number(span_of(argument), &ty);
                }
                Some(Ty::Unit)
            }
            "clear_list" => {
                self.list_element_of(arguments.first());
                Some(Ty::Unit)
            }
            "assert" => {
                if let Some(argument) = arguments.first() {
                    let ty = self.expr_ty(argument, Some(&Ty::Bool));
                    self.require_bool(span_of(argument), &ty);
                }
                Some(Ty::Unit)
            }
            "assert_eq" | "assert_ne" => {
                for argument in arguments {
                    self.expr_ty(argument, None);
                }
                Some(Ty::Unit)
            }
            _ => None,
        }
    }

    fn list_element_of(&mut self, argument: Option<&SyntaxNode>) -> Option<Ty> {
        let argument = argument?;
        let ty = self.expr_ty(argument, None);
        match ty {
            Ty::List(element) => Some(*element),
            Ty::Unknown | Ty::Error => None,
            other => {
                let span = span_of(argument);
                let name = self.type_name(&other);
                self.error(span, format!("expected a list, found `{name}`"));
                None
            }
        }
    }

    fn check_list_item(&mut self, argument: Option<&SyntaxNode>, element: Option<&Ty>) {
        let (Some(argument), Some(element)) = (argument, element) else {
            return;
        };
        let found = self.expr_ty(argument, Some(element));
        if !element.accepts(&found) && !matches!(found, Ty::Error) {
            let span = span_of(argument);
            self.mismatch(span, element, &found);
        }
    }

    fn field_ty(&mut self, node: &SyntaxNode) -> Ty {
        let Some(base) = node.children().next() else {
            return Ty::Unknown;
        };
        let base_ty = self.expr_ty(&base, None);
        let Some(field) = direct_ident(node) else {
            return Ty::Unknown;
        };

        match base_ty {
            Ty::Struct(id) => match self.project.structs[id.index()].field(&field) {
                Some(field) => field.ty.clone(),
                None => {
                    let span = span_of(node);
                    self.error(span, format!("struct has no field `{field}`"));
                    Ty::Error
                }
            },
            Ty::Unknown | Ty::Error => Ty::Unknown,
            other => {
                let span = span_of(node);
                let name = self.type_name(&other);
                self.error(span, format!("`{name}` has no fields"));
                Ty::Error
            }
        }
    }

    fn index_ty(&mut self, node: &SyntaxNode) -> Ty {
        let mut children = node.children();
        let Some(base) = children.next() else {
            return Ty::Unknown;
        };
        let base_ty = self.expr_ty(&base, None);

        if let Some(index) = children.next() {
            let index_ty = self.expr_ty(&index, None);
            self.require_number(span_of(&index), &index_ty);
        }

        match base_ty {
            Ty::List(inner) => *inner,
            Ty::Unknown | Ty::Error => Ty::Unknown,
            other => {
                let span = span_of(node);
                let name = self.type_name(&other);
                self.error(span, format!("`{name}` cannot be indexed"));
                Ty::Error
            }
        }
    }

    fn struct_lit_ty(&mut self, node: &SyntaxNode, expected: Option<&Ty>) -> Ty {
        let target = match expected {
            Some(Ty::Struct(id)) => Some(*id),
            _ => None,
        };

        let Some(list) = node
            .children()
            .find(|child| child.kind() == K::FieldInitList)
        else {
            return target.map_or(Ty::Unknown, Ty::Struct);
        };

        for init in list.children().filter(|child| child.kind() == K::FieldInit) {
            let Some((name, span)) = first_ident(&init) else {
                continue;
            };

            let field_ty = target.and_then(|id| {
                self.project.structs[id.index()]
                    .field(&name)
                    .map(|field| field.ty.clone())
            });

            if target.is_some() && field_ty.is_none() {
                self.error(span, format!("struct has no field `{name}`"));
            }

            match init.children().next() {
                Some(expression) => {
                    let found = self.expr_ty(&expression, field_ty.as_ref());
                    if let Some(field_ty) = &field_ty {
                        if !field_ty.accepts(&found) {
                            let span = span_of(&expression);
                            self.mismatch(span, field_ty, &found);
                        }
                    }
                }
                None => {
                    // Shorthand `.{ x }` reads the variable of the same name.
                    match self.lookup(&name) {
                        Some(found) => {
                            if let Some(field_ty) = &field_ty {
                                if !field_ty.accepts(&found) {
                                    self.mismatch(span, field_ty, &found);
                                }
                            }
                        }
                        None => self.error(span, format!("cannot find `{name}` in this scope")),
                    }
                }
            }
        }

        target.map_or(Ty::Unknown, Ty::Struct)
    }

    fn array_ty(&mut self, node: &SyntaxNode, expected: Option<&Ty>) -> Ty {
        let element = match expected {
            Some(Ty::List(inner)) => Some((**inner).clone()),
            _ => None,
        };

        let mut inferred: Option<Ty> = None;
        for child in node.children() {
            let found = self.expr_ty(&child, element.as_ref());
            if let Some(element) = &element {
                if !element.accepts(&found) {
                    let span = span_of(&child);
                    self.mismatch(span, element, &found);
                }
            } else {
                inferred = Some(match inferred {
                    None => found,
                    Some(previous) if previous == found => previous,
                    Some(_) => Ty::Unknown,
                });
            }
        }

        Ty::List(Box::new(
            element.unwrap_or_else(|| inferred.unwrap_or(Ty::Unknown)),
        ))
    }

    fn if_ty(&mut self, node: &SyntaxNode, expected: Option<&Ty>) -> Ty {
        let mut children = node.children();

        if let Some(condition) = children.next() {
            let found = self.expr_ty(&condition, Some(&Ty::Bool));
            self.require_bool(span_of(&condition), &found);
        }

        let mut branches: Vec<Ty> = Vec::new();
        for branch in children {
            if branch.kind() == K::Block || branch.kind() == K::IfExpr {
                branches.push(self.expr_ty(&branch, expected));
            }
        }

        if let Some(expected) = expected {
            return expected.clone();
        }

        match branches.as_slice() {
            [] => Ty::Unit,
            [only] => only.clone(),
            [first, rest @ ..] if rest.iter().all(|ty| ty == first) => first.clone(),
            _ => Ty::Unknown,
        }
    }

    fn while_ty(&mut self, node: &SyntaxNode) -> Ty {
        let mut children = node.children();
        if let Some(condition) = children.next() {
            let found = self.expr_ty(&condition, Some(&Ty::Bool));
            self.require_bool(span_of(&condition), &found);
        }
        if let Some(body) = children.find(|child| child.kind() == K::Block) {
            self.block_ty(&body, None);
        }
        Ty::Unit
    }

    fn repeat_ty(&mut self, node: &SyntaxNode) -> Ty {
        let mut children = node.children();
        if let Some(count) = children.next() {
            let found = self.expr_ty(&count, Some(&Ty::F64));
            self.require_number(span_of(&count), &found);
        }
        if let Some(body) = children.find(|child| child.kind() == K::Block) {
            self.block_ty(&body, None);
        }
        Ty::Unit
    }

    fn for_ty(&mut self, node: &SyntaxNode) -> Ty {
        let name = first_ident(node).map(|(name, _)| name);

        let iterable_ty = node
            .children()
            .find(|child| !matches!(child.kind(), K::Block) && child.kind() != K::TypeRef)
            .map(|iterable| self.expr_ty(&iterable, None))
            .unwrap_or(Ty::Unknown);

        let element = match iterable_ty {
            Ty::List(inner) => *inner,
            _ => Ty::Unknown,
        };

        self.push_scope();
        if let Some(name) = name {
            self.declare(name, element);
        }
        if let Some(body) = node.children().find(|child| child.kind() == K::Block) {
            self.block_ty(&body, None);
        }
        self.pop_scope();

        Ty::Unit
    }

    // ---- checks ---------------------------------------------------------------

    fn require_bool(&mut self, span: Span, ty: &Ty) {
        if matches!(ty, Ty::Bool | Ty::Unknown | Ty::Error) {
            return;
        }
        let message = format!("expected `bool`, found `{}`", self.type_name(ty));
        self.error(span, message);
    }

    fn require_number(&mut self, span: Span, ty: &Ty) {
        if ty.is_numeric() || matches!(ty, Ty::Unknown | Ty::Error) {
            return;
        }
        let message = format!("expected a number, found `{}`", self.type_name(ty));
        self.error(span, message);
    }

    fn require_string(&mut self, span: Span, ty: &Ty) {
        if matches!(ty, Ty::Str | Ty::Unknown | Ty::Error) {
            return;
        }
        let message = format!("expected `str`, found `{}`", self.type_name(ty));
        self.error(span, message);
    }

    fn require_comparable(&mut self, span: Span, left: &Ty, right: &Ty) {
        let compatible = match (left, right) {
            (Ty::Unknown | Ty::Error, _) | (_, Ty::Unknown | Ty::Error) => true,
            (a, b) => (a.is_numeric() && b.is_numeric()) || (a == b),
        };
        if !compatible {
            let message = format!(
                "cannot compare `{}` with `{}`",
                self.type_name(left),
                self.type_name(right)
            );
            self.error(span, message);
        }
    }
}

fn literal_ty(node: &SyntaxNode) -> Ty {
    let Some(token) = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())
    else {
        return Ty::Unknown;
    };

    match token.kind() {
        K::Int => Ty::I64,
        K::Float => Ty::F64,
        K::Str => Ty::Str,
        K::True | K::False => Ty::Bool,
        _ => Ty::Unknown,
    }
}

fn single_ident(node: &SyntaxNode) -> Option<String> {
    let idents: Vec<_> = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == K::Ident)
        .collect();
    (idents.len() == 1).then(|| idents[0].text().to_owned())
}

fn intrinsic_name(node: &SyntaxNode) -> Option<String> {
    let idents: Vec<_> = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == K::Ident)
        .collect();
    (idents.len() == 2 && idents[0].text() == "intrinsic").then(|| idents[1].text().to_owned())
}

fn direct_token(node: &SyntaxNode) -> Option<K> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .map(|token| token.kind())
        .find(|kind| !kind.is_trivia())
}

fn direct_ident(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == K::Ident)
        .map(|token| token.text().to_owned())
}
