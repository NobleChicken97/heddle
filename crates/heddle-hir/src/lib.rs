//! Name resolution: the module graph, the item table, and the diagnostics that come
//! before any code exists to run.
//!
//! This pass is deliberately separate from type inference. It answers "does every name
//! point at something?", which is the question that produces most of the value in an
//! editor and the one an incrementally compiled project must cache per module.

pub mod ty;

mod check;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use heddle_syntax::{Span, SyntaxError, SyntaxKind as K, SyntaxNode, SyntaxToken, parse};

pub use ty::{Effects, Ty};

/// A file handed to the analyser.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// Path used for diagnostics and as a module-name fallback.
    pub path: &'a str,
    /// File contents.
    pub text: &'a str,
}

/// A file whose syntax tree was parsed ahead of [`analyze_parsed`].
#[derive(Debug, Clone)]
pub struct ParsedSource<'a> {
    /// Path used for diagnostics and as a module-name fallback.
    pub path: &'a str,
    /// Root of the lossless syntax tree.
    pub root: SyntaxNode,
    /// Parse errors in source order.
    pub errors: &'a [SyntaxError],
}

/// A module path such as `heddle/vec2`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModulePath(pub Vec<String>);

impl ModulePath {
    /// The canonical lookup key.
    #[must_use]
    pub fn key(&self) -> String {
        self.0.join("/")
    }

    /// The last segment.
    #[must_use]
    pub fn name(&self) -> &str {
        self.0.last().map_or("", String::as_str)
    }
}

macro_rules! define_id {
    ($name:ident) => {
        /// A stable handle into one of the project arenas.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);

        impl $name {
            fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

define_id!(StructId);
define_id!(EnumId);
define_id!(FnId);
define_id!(GlobalId);
define_id!(SpriteId);

/// What a name refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Def {
    /// A struct declaration.
    Struct(StructId),
    /// An enum declaration.
    Enum(EnumId),
    /// A function.
    Fn(FnId),
    /// A global variable.
    Global(GlobalId),
    /// A sprite or the stage.
    Sprite(SpriteId),
}

/// One field of a struct.
#[derive(Debug, Clone)]
pub struct Field {
    /// Field name.
    pub name: String,
    /// Field type.
    pub ty: Ty,
    /// Where it is declared.
    pub span: Span,
}

/// One function parameter.
#[derive(Debug, Clone)]
pub struct Param {
    /// Parameter name.
    pub name: String,
    /// Parameter type.
    pub ty: Ty,
    /// Where it is declared.
    pub span: Span,
}

/// A struct declaration.
#[derive(Debug, Clone)]
pub struct StructDef {
    /// Name as written.
    pub name: String,
    /// Declaring module.
    pub module: ModulePath,
    /// Fields in source order.
    pub fields: Vec<Field>,
    /// Where it is declared.
    pub span: Span,
}

impl StructDef {
    /// Looks up a field by name.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.name == name)
    }
}

/// An enum declaration.
#[derive(Debug, Clone)]
pub struct EnumDef {
    /// Name as written.
    pub name: String,
    /// Declaring module.
    pub module: ModulePath,
    /// Variants in source order.
    pub variants: Vec<(String, Span)>,
    /// Where it is declared.
    pub span: Span,
}

/// A function signature.
#[derive(Debug, Clone)]
pub struct FnDef {
    /// Name as written.
    pub name: String,
    /// Declaring module.
    pub module: ModulePath,
    /// Parameters in order.
    pub params: Vec<Param>,
    /// Declared return type; `unit` when absent.
    pub ret: Ty,
    /// Whether the body runs without screen refresh.
    pub warp: bool,
    /// What the function does, inferred after checking.
    pub effects: Effects,
    /// Where it is declared.
    pub span: Span,
}

/// A global variable.
#[derive(Debug, Clone)]
pub struct GlobalDef {
    /// Name as written.
    pub name: String,
    /// Declaring module.
    pub module: ModulePath,
    /// Declared type.
    pub ty: Ty,
    /// Where it is declared.
    pub span: Span,
}

/// A sprite-local variable.
#[derive(Debug, Clone)]
pub struct VarDef {
    /// Name as written.
    pub name: String,
    /// Declared type.
    pub ty: Ty,
    /// Where it is declared.
    pub span: Span,
}

/// A sprite or the stage.
#[derive(Debug, Clone)]
pub struct SpriteDef {
    /// Name as written (`stage` for the stage).
    pub name: String,
    /// Declaring module.
    pub module: ModulePath,
    /// Whether this is the stage.
    pub is_stage: bool,
    /// Sprite-local variables.
    pub vars: Vec<VarDef>,
    /// Where it is declared.
    pub span: Span,
}

/// A `test "name" { ... }` block.
#[derive(Debug, Clone)]
pub struct TestDef {
    /// Name as written between the quotes.
    pub name: String,
    /// Runtime steps the test declares it needs, from `test "name" steps N { ... }`.
    ///
    /// `None` means the test did not ask for a budget and the runner's default applies.
    /// The budget exists because tests run one after another: a test that loops needs more
    /// than the default share of the run, and asking for it here is what keeps a slow test
    /// from being reported as a miss.
    pub steps: Option<u32>,
    /// Declaring module.
    pub module: ModulePath,
    /// Index of the file that declares it.
    pub file: usize,
    /// Where it is declared.
    pub span: Span,
}

/// One compilation module.
#[derive(Debug, Clone)]
pub struct Module {
    /// Module path.
    pub path: ModulePath,
    /// Index of the file that declares it.
    pub file: usize,
    /// Items declared here.
    pub items: BTreeMap<String, Def>,
    /// Names brought in by `use`.
    pub imports: BTreeMap<String, Def>,
    /// Sprite and stage declarations in source order.
    ///
    /// Two sprites may share a name: Scratch targets are paired by position, not by name,
    /// so [`items`](Self::items) can hold only the first declaration of a name. Anything
    /// that needs the variables or the body of a *specific* sprite must use this list.
    pub sprites: Vec<SpriteId>,
}

impl Module {
    /// Resolves a name, letting local declarations shadow imports.
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<Def> {
        self.items
            .get(name)
            .or_else(|| self.imports.get(name))
            .copied()
    }

    /// Resolves only names brought in by `use`.
    #[must_use]
    pub fn lookup_import(&self, name: &str) -> Option<Def> {
        self.imports.get(name).copied()
    }
}

/// Everything the analyser knows after a run.
#[derive(Debug, Default)]
pub struct Project {
    /// Modules in file order.
    pub modules: Vec<Module>,
    /// Struct declarations.
    pub structs: Vec<StructDef>,
    /// Enum declarations.
    pub enums: Vec<EnumDef>,
    /// Function signatures.
    pub fns: Vec<FnDef>,
    /// Global variables.
    pub globals: Vec<GlobalDef>,
    /// Sprites and stages.
    pub sprites: Vec<SpriteDef>,
    /// `test` blocks, in file and source order.
    pub tests: Vec<TestDef>,
}

impl Project {
    /// Looks a module up by path key.
    #[must_use]
    pub fn module(&self, path: &str) -> Option<&Module> {
        self.modules.iter().find(|module| module.path.key() == path)
    }

    /// The type a definition stands for.
    #[must_use]
    pub fn def_ty(&self, def: Def) -> Ty {
        match def {
            Def::Struct(id) => Ty::Struct(id),
            Def::Enum(id) => Ty::Enum(id),
            Def::Sprite(id) => Ty::Sprite(id),
            Def::Global(id) => self.globals[id.index()].ty.clone(),
            Def::Fn(_) => Ty::Unknown,
        }
    }
}

/// A diagnostic produced by name resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDiagnostic {
    /// Index into the `sources` slice passed to [`analyze`].
    pub file: usize,
    /// Byte range in that file.
    pub span: Span,
    /// What went wrong.
    pub message: String,
}

/// The result of analysing a set of files.
#[derive(Debug, Default)]
pub struct Analysis {
    /// The resolved project.
    pub project: Project,
    /// Diagnostics in file and source order.
    pub diagnostics: Vec<HirDiagnostic>,
}

/// Math intrinsics callable through the `intrinsic::` namespace.
///
/// Only names Scratch can lower belong here: `atan2` has no operator block, so it stays
/// rejected rather than silently mislowered.
pub const INTRINSICS: &[&str] = &[
    "abs", "acos", "asin", "atan", "ceil", "cos", "floor", "ln", "log", "modulo", "round", "sin",
    "sqrt", "tan",
];

/// Names the language provides without declaring them.
pub const BUILTINS: &[&str] = &[
    "direction",
    "size",
    "mouse",
    "timer",
    "stage",
    "answer",
    "loudness",
    "touching",
    "random",
    "wait",
    "wait_until",
    "broadcast",
    "broadcast_and_wait",
    "play_sound",
    "play_sound_and_wait",
    "goto",
    "move",
    "turn",
    "show",
    "hide",
    "switch_costume",
    "change_x",
    "change_y",
    "set_x",
    "set_y",
    "delete_clone",
    "create_clone",
    "stop_all",
    "key_pressed",
    "say",
    "think",
    "x",
    "y",
    "mouse_x",
    "mouse_y",
    "costume_number",
    "costume_name",
    "days_since_2000",
    "next_costume",
    "set_direction",
    "turn_left",
    "stop_this_script",
    "length",
    "contains",
    "add_to",
    "delete_at",
    "clear_list",
    "join",
    "letter_at",
    "to_number",
    "to_string",
    "assert",
    "assert_eq",
    "assert_ne",
    "sqrt",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "ln",
    "log",
    "floor",
    "ceil",
    "abs",
    "round",
];

/// Analyses every source, resolving modules, items, imports, and names.
#[must_use]
pub fn analyze(sources: &[Source<'_>]) -> Analysis {
    let parsed: Vec<_> = sources.iter().map(|source| parse(source.text)).collect();
    let files: Vec<ParsedSource<'_>> = sources
        .iter()
        .zip(&parsed)
        .map(|(source, parse)| ParsedSource {
            path: source.path,
            root: parse.syntax(),
            errors: parse.errors(),
        })
        .collect();
    analyze_parsed(&files)
}

/// Analyses pre-parsed sources, resolving modules, items, imports, and names over the
/// supplied roots. [`analyze`] is the parse-and-analyse wrapper.
#[must_use]
pub fn analyze_parsed(files: &[ParsedSource<'_>]) -> Analysis {
    let mut analysis = Analysis::default();
    let mut roots: Vec<(usize, SyntaxNode)> = Vec::with_capacity(files.len());

    for (index, file) in files.iter().enumerate() {
        for error in file.errors {
            analysis.diagnostics.push(HirDiagnostic {
                file: index,
                span: error.span,
                message: error.message.clone(),
            });
        }
        roots.push((index, file.root.clone()));
    }

    // Pass 0: create one module per file, reporting duplicate declarations.
    let mut file_module: Vec<Option<usize>> = vec![None; files.len()];
    let mut by_key: HashMap<String, usize> = HashMap::new();

    for (index, root) in &roots {
        let path =
            module_path_of(root).unwrap_or_else(|| ModulePath(vec![stem_of(files[*index].path)]));
        let key = path.key();

        if let Some(&existing) = by_key.get(&key) {
            let first = analysis.project.modules[existing].file;
            analysis.diagnostics.push(HirDiagnostic {
                file: *index,
                span: Span::empty(0),
                message: format!("module `{key}` is already declared in file #{}", first + 1),
            });
            continue;
        }

        let module_index = analysis.project.modules.len();
        analysis.project.modules.push(Module {
            path,
            file: *index,
            items: BTreeMap::new(),
            imports: BTreeMap::new(),
            sprites: Vec::new(),
        });
        by_key.insert(key, module_index);
        file_module[*index] = Some(module_index);
    }

    // Pass 1: register items so later passes can resolve forward references.
    for (index, root) in &roots {
        let Some(module_index) = file_module[*index] else {
            continue;
        };
        register_items(
            root,
            module_index,
            &mut analysis.project,
            *index,
            &mut analysis.diagnostics,
        );
    }

    // Pass 1b: collect `test` blocks so the runner can name and locate them.
    for (index, root) in &roots {
        let Some(module_index) = file_module[*index] else {
            continue;
        };
        collect_tests(
            root,
            module_index,
            &mut analysis.project,
            *index,
            &mut analysis.diagnostics,
        );
    }

    // Pass 2: resolve imports. Types may name imported items, so this comes first.
    for (index, root) in &roots {
        let Some(module_index) = file_module[*index] else {
            continue;
        };
        resolve_imports(
            root,
            module_index,
            &mut analysis.project,
            &by_key,
            *index,
            &mut analysis.diagnostics,
        );
    }

    // Pass 3: resolve every declared type.
    for (index, root) in &roots {
        let Some(module_index) = file_module[*index] else {
            continue;
        };
        resolve_types(
            root,
            module_index,
            &mut analysis.project,
            *index,
            &mut analysis.diagnostics,
        );
    }

    // Pass 4: resolve every name used in a body.
    for (index, root) in &roots {
        let Some(module_index) = file_module[*index] else {
            continue;
        };
        check::check_bodies(
            root,
            module_index,
            &analysis.project,
            *index,
            &mut analysis.diagnostics,
        );
    }

    infer_effects(&mut analysis.project, &roots, &file_module);

    analysis
}

struct EffectSeed {
    base: Effects,
    callees: Vec<FnId>,
    has_loop: bool,
}

fn infer_effects(
    project: &mut Project,
    roots: &[(usize, SyntaxNode)],
    _file_module: &[Option<usize>],
) {
    // Index every function body once instead of scanning the whole file per declaration.
    let mut bodies: BTreeMap<usize, BTreeMap<String, SyntaxNode>> = BTreeMap::new();
    for (file, root) in roots {
        let by_name = bodies.entry(*file).or_default();
        for node in root.descendants() {
            if node.kind() != K::FnDef {
                continue;
            }
            let Some(name) = fn_name(&node) else {
                continue;
            };
            if let Some(body) = node.children().find(|child| child.kind() == K::Block) {
                by_name.entry(name).or_insert(body);
            }
        }
    }

    let mut seeds: Vec<EffectSeed> = Vec::with_capacity(project.fns.len());

    for def in &project.fns {
        let module_index = project
            .modules
            .iter()
            .position(|module| module.path == def.module);
        let mut seed = EffectSeed {
            base: Effects::default(),
            callees: Vec::new(),
            has_loop: false,
        };

        if let Some(module_index) = module_index {
            let file = project.modules[module_index].file;
            if let Some(body) = bodies.get(&file).and_then(|by_name| by_name.get(&def.name)) {
                scan_body(project, module_index, body, &mut seed);
            }
        }

        // A loop yields once per iteration unless the function is warp.
        if seed.has_loop && !def.warp {
            seed.base.yields = true;
        }
        seeds.push(seed);
    }

    let mut effects: Vec<Effects> = seeds.iter().map(|seed| seed.base).collect();
    for _ in 0..=project.fns.len() {
        let mut changed = false;
        for (index, seed) in seeds.iter().enumerate() {
            let mut merged = seed.base;
            for callee in &seed.callees {
                merged.merge(effects[callee.index()]);
            }
            if merged != effects[index] {
                effects[index] = merged;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    for (index, def) in project.fns.iter_mut().enumerate() {
        def.effects = effects[index];
    }
}

fn fn_name(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == K::Ident)
        .map(|token| token.text().to_owned())
}

fn scan_body(project: &Project, module_index: usize, body: &SyntaxNode, seed: &mut EffectSeed) {
    for node in body.descendants() {
        match node.kind() {
            K::AssignStmt => seed.base.mutates = true,
            K::WhileExpr | K::ForeverExpr | K::RepeatExpr | K::ForExpr => seed.has_loop = true,
            K::CallExpr => {
                let Some(name) = called_name(&node) else {
                    continue;
                };
                if let Some(Def::Fn(id)) = project.modules[module_index].lookup(&name) {
                    seed.callees.push(id);
                } else {
                    seed.base.merge(builtin_effects(&name));
                }
            }
            _ => {}
        }
    }
}

fn called_name(call: &SyntaxNode) -> Option<String> {
    let callee = call.children().next()?;
    if callee.kind() != K::PathExpr {
        return None;
    }
    callee
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == K::Ident)
        .last()
        .map(|token| token.text().to_owned())
}

fn builtin_effects(name: &str) -> Effects {
    let mut effects = Effects::default();
    match name {
        "wait" | "broadcast_and_wait" | "wait_until" | "play_sound_and_wait" => {
            effects.yields = true;
            effects.mutates = true;
        }
        "broadcast" | "create_clone" => {
            effects.spawns = true;
            effects.mutates = true;
        }
        "mouse_x" | "mouse_y" | "timer" | "answer" | "loudness" | "key_pressed" | "touching"
        | "mouse" | "x" | "y" | "direction" | "size" | "costume_number" | "costume_name"
        | "days_since_2000" | "random" => effects.volatile = true,
        "say" | "think" | "move" | "turn" | "turn_left" | "goto" | "set_x" | "set_y"
        | "change_x" | "change_y" | "show" | "hide" | "switch_costume" | "next_costume"
        | "set_direction" | "play_sound" | "add_to" | "delete_at" | "clear_list" | "stop_all"
        | "delete_clone" => effects.mutates = true,
        _ => {}
    }
    effects
}

fn stem_of(path: &str) -> String {
    Path::new(path).file_stem().map_or_else(
        || "main".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

fn module_path_of(root: &SyntaxNode) -> Option<ModulePath> {
    let declaration = root.children().find(|node| node.kind() == K::ModuleDecl)?;
    let path = declaration.children().find(|node| node.kind() == K::Path)?;
    let segments = path
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == K::Ident)
        .map(|token| token.text().to_owned())
        .collect::<Vec<_>>();
    (!segments.is_empty()).then_some(ModulePath(segments))
}

pub(crate) fn span_of(node: &SyntaxNode) -> Span {
    let range = node.text_range();
    Span::new(range.start().into(), range.end().into())
}

pub(crate) fn span_of_token(token: &SyntaxToken) -> Span {
    let range = token.text_range();
    Span::new(range.start().into(), range.end().into())
}

pub(crate) fn first_ident(node: &SyntaxNode) -> Option<(String, Span)> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == K::Ident)
        .map(|token| (token.text().to_owned(), span_of_token(&token)))
}

pub(crate) fn unwrap_item(node: &SyntaxNode) -> SyntaxNode {
    if node.kind() == K::Item {
        node.children().next().unwrap_or_else(|| node.clone())
    } else {
        node.clone()
    }
}

pub(crate) fn type_ref_of(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children().find(|child| child.kind() == K::TypeRef)
}

/// Strips the surrounding quotes from a string token, matching the codegen's reading so a
/// test name means the same thing on both sides of the pipeline.
fn unquote(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn declare(
    module: &mut Module,
    file: usize,
    name: &str,
    span: Span,
    def: Def,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    if module.items.contains_key(name) {
        diagnostics.push(HirDiagnostic {
            file,
            span,
            message: format!("`{name}` is defined more than once in this module"),
        });
        return;
    }
    module.items.insert(name.to_owned(), def);
}

fn register_items(
    root: &SyntaxNode,
    module_index: usize,
    project: &mut Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    for raw in root.children() {
        let node = unwrap_item(&raw);
        register_item(&node, module_index, project, file, diagnostics);
    }
}

fn register_item(
    node: &SyntaxNode,
    module_index: usize,
    project: &mut Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    let module = project.modules[module_index].path.clone();

    match node.kind() {
        K::StructDef => {
            let Some((name, span)) = first_ident(node) else {
                return;
            };
            let id = StructId(u32::try_from(project.structs.len()).unwrap_or(u32::MAX));
            project.structs.push(StructDef {
                name: name.clone(),
                module,
                fields: Vec::new(),
                span,
            });
            declare(
                &mut project.modules[module_index],
                file,
                &name,
                span,
                Def::Struct(id),
                diagnostics,
            );
        }
        K::EnumDef => {
            let Some((name, span)) = first_ident(node) else {
                return;
            };
            let id = EnumId(u32::try_from(project.enums.len()).unwrap_or(u32::MAX));
            project.enums.push(EnumDef {
                name: name.clone(),
                module,
                variants: Vec::new(),
                span,
            });
            declare(
                &mut project.modules[module_index],
                file,
                &name,
                span,
                Def::Enum(id),
                diagnostics,
            );
        }
        K::FnDef => register_fn(node, module_index, project, file, diagnostics),
        K::GlobalDecl => {
            let Some((name, span)) = first_ident(node) else {
                return;
            };
            let id = GlobalId(u32::try_from(project.globals.len()).unwrap_or(u32::MAX));
            project.globals.push(GlobalDef {
                name: name.clone(),
                module,
                ty: Ty::Error,
                span,
            });
            declare(
                &mut project.modules[module_index],
                file,
                &name,
                span,
                Def::Global(id),
                diagnostics,
            );
        }
        K::SpriteDef | K::StageDef => {
            let is_stage = node.kind() == K::StageDef;
            let (name, span) = if is_stage {
                ("stage".to_owned(), span_of(node))
            } else {
                first_ident(node).unwrap_or_else(|| ("sprite".to_owned(), span_of(node)))
            };
            let id = SpriteId(u32::try_from(project.sprites.len()).unwrap_or(u32::MAX));
            project.sprites.push(SpriteDef {
                name: name.clone(),
                module: module.clone(),
                is_stage,
                vars: Vec::new(),
                span,
            });
            project.modules[module_index].sprites.push(id);
            if is_stage {
                // A project has exactly one stage, so a second `stage` is a mistake.
                declare(
                    &mut project.modules[module_index],
                    file,
                    &name,
                    span,
                    Def::Sprite(id),
                    diagnostics,
                );
            } else {
                // Duplicate sprite names are legal: Scratch pairs targets by position, so
                // two `sprite Cat` blocks are two sprites that happen to share a name.
                // `items` keeps the first declaration, and everything that needs a
                // particular sprite indexes `Module::sprites` by position instead.
                project.modules[module_index]
                    .items
                    .entry(name)
                    .or_insert(Def::Sprite(id));
            }

            // Functions declared inside a sprite are callable from its handlers.
            for child in node.children() {
                if child.kind() == K::FnDef {
                    register_fn(&child, module_index, project, file, diagnostics);
                }
            }
        }
        _ => {}
    }
}

fn collect_tests(
    root: &SyntaxNode,
    module_index: usize,
    project: &mut Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    let module = project.modules[module_index].path.clone();
    for node in root.descendants() {
        if node.kind() != K::TestDef {
            continue;
        }
        let inside_sprite = node
            .ancestors()
            .any(|ancestor| matches!(ancestor.kind(), K::SpriteDef | K::StageDef));
        if !inside_sprite {
            diagnostics.push(HirDiagnostic {
                file,
                span: span_of(&node),
                message: "a test block must be declared inside a sprite or the stage".to_owned(),
            });
            continue;
        }
        let Some(name) = node
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| token.kind() == K::Str)
            .map(|token| unquote(token.text()))
        else {
            diagnostics.push(HirDiagnostic {
                file,
                span: span_of(&node),
                message: "a test block needs a name string".to_owned(),
            });
            continue;
        };

        let steps = match test_steps(&node) {
            Ok(steps) => steps,
            Err(message) => {
                diagnostics.push(HirDiagnostic {
                    file,
                    span: span_of(&node),
                    message,
                });
                None
            }
        };

        project.tests.push(TestDef {
            name,
            steps,
            module: module.clone(),
            file,
            span: span_of(&node),
        });
    }
}

/// Reads a test block's optional `steps N` budget from its header.
///
/// Returns `Err` with the diagnostic text when a budget is present but is not a positive
/// whole number: silently falling back to the default would hide a typo in the one place
/// the user is asking for more room.
fn test_steps(node: &SyntaxNode) -> Result<Option<u32>, String> {
    let header: Vec<SyntaxToken> = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia())
        .collect();

    let Some(index) = header.iter().position(|token| token.text() == "steps") else {
        return Ok(None);
    };
    let budget = header
        .get(index + 1)
        .filter(|token| token.kind() == K::Int)
        .and_then(|token| token.text().parse::<u32>().ok())
        .filter(|steps| *steps > 0);

    match budget {
        Some(steps) => Ok(Some(steps)),
        None => Err("a test's step budget must be a whole number above zero".to_owned()),
    }
}

fn register_fn(
    node: &SyntaxNode,
    module_index: usize,
    project: &mut Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    let Some((name, span)) = first_ident(node) else {
        return;
    };
    let warp = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .any(|token| token.kind() == K::Warp);
    let id = FnId(u32::try_from(project.fns.len()).unwrap_or(u32::MAX));
    project.fns.push(FnDef {
        name: name.clone(),
        module: project.modules[module_index].path.clone(),
        params: Vec::new(),
        ret: Ty::Unit,
        warp,
        effects: Effects::default(),
        span,
    });
    declare(
        &mut project.modules[module_index],
        file,
        &name,
        span,
        Def::Fn(id),
        diagnostics,
    );
}

fn resolve_imports(
    root: &SyntaxNode,
    module_index: usize,
    project: &mut Project,
    by_key: &HashMap<String, usize>,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    for declaration in root.descendants().filter(|node| node.kind() == K::UseDecl) {
        let Some(path_node) = declaration.children().find(|node| node.kind() == K::Path) else {
            continue;
        };
        let segments: Vec<String> = path_node
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == K::Ident)
            .map(|token| token.text().to_owned())
            .collect();
        let key = segments.join("/");

        let Some(&target) = by_key.get(&key) else {
            diagnostics.push(HirDiagnostic {
                file,
                span: span_of(&path_node),
                message: format!("cannot find module `{key}`"),
            });
            continue;
        };
        if target == module_index {
            diagnostics.push(HirDiagnostic {
                file,
                span: span_of(&path_node),
                message: format!("module `{key}` cannot import itself"),
            });
            continue;
        }

        let requested: Vec<(String, Span)> = declaration
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == K::Ident)
            .filter(|token| token.parent().is_none_or(|parent| parent.kind() != K::Path))
            .map(|token| (token.text().to_owned(), span_of_token(&token)))
            .collect();

        let mut found = Vec::new();
        for (name, span) in requested {
            match project.modules[target].items.get(&name).copied() {
                Some(def) => found.push((name, def)),
                None => diagnostics.push(HirDiagnostic {
                    file,
                    span,
                    message: format!("cannot find `{name}` in module `{key}`"),
                }),
            }
        }

        for (name, def) in found {
            project.modules[module_index].imports.insert(name, def);
        }
    }
}

fn resolve_types(
    root: &SyntaxNode,
    module_index: usize,
    project: &mut Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    for node in root.descendants() {
        match node.kind() {
            K::StructDef => {
                let Some((name, _)) = first_ident(&node) else {
                    continue;
                };
                let Some(Def::Struct(id)) = project.modules[module_index].lookup(&name) else {
                    continue;
                };

                let mut fields = Vec::new();
                if let Some(list) = node
                    .children()
                    .find(|child| child.kind() == K::StructFieldList)
                {
                    for field in list
                        .children()
                        .filter(|child| child.kind() == K::StructField)
                    {
                        let Some((field_name, field_span)) = first_ident(&field) else {
                            continue;
                        };
                        let ty = type_ref_of(&field).map_or(Ty::Error, |type_ref| {
                            resolve_type(&type_ref, project, module_index, file, diagnostics)
                        });
                        fields.push(Field {
                            name: field_name,
                            ty,
                            span: field_span,
                        });
                    }
                }
                project.structs[id.index()].fields = fields;
            }
            K::EnumDef => {
                let Some((name, _)) = first_ident(&node) else {
                    continue;
                };
                let Some(Def::Enum(id)) = project.modules[module_index].lookup(&name) else {
                    continue;
                };
                let variants = node
                    .descendants()
                    .filter(|child| child.kind() == K::EnumVariant)
                    .filter_map(|variant| first_ident(&variant))
                    .collect();
                project.enums[id.index()].variants = variants;
            }
            K::FnDef => {
                let Some((name, _)) = first_ident(&node) else {
                    continue;
                };
                let Some(Def::Fn(id)) = project.modules[module_index].lookup(&name) else {
                    continue;
                };

                let mut params = Vec::new();
                if let Some(list) = node.children().find(|child| child.kind() == K::ParamList) {
                    for param in list.children().filter(|child| child.kind() == K::Param) {
                        let Some((param_name, param_span)) = first_ident(&param) else {
                            continue;
                        };
                        let ty = type_ref_of(&param).map_or(Ty::Error, |type_ref| {
                            resolve_type(&type_ref, project, module_index, file, diagnostics)
                        });
                        params.push(Param {
                            name: param_name,
                            ty,
                            span: param_span,
                        });
                    }
                }

                let ret = type_ref_of(&node).map_or(Ty::Unit, |type_ref| {
                    resolve_type(&type_ref, project, module_index, file, diagnostics)
                });

                let signature = &mut project.fns[id.index()];
                signature.params = params;
                signature.ret = ret;
            }
            K::GlobalDecl => {
                let Some((name, _)) = first_ident(&node) else {
                    continue;
                };
                let Some(Def::Global(id)) = project.modules[module_index].lookup(&name) else {
                    continue;
                };
                let ty = type_ref_of(&node).map_or(Ty::Error, |type_ref| {
                    resolve_type(&type_ref, project, module_index, file, diagnostics)
                });
                project.globals[id.index()].ty = ty;
            }
            K::SpriteDef | K::StageDef => {
                // Sprites are handled below, in a top-level pass that pairs each node
                // with its declaration by position: a name lookup would hand every
                // same-named sprite the first one's id.
            }
            _ => {}
        }
    }

    // Sprite and stage variables, paired positionally with pass 1's declarations.
    // `root.children()` is the same walk `register_items` uses, so index `i` here is the
    // i-th sprite or stage of the file, whatever its name.
    let mut sprite_cursor = 0_usize;
    for raw in root.children() {
        let node = unwrap_item(&raw);
        if !matches!(node.kind(), K::SpriteDef | K::StageDef) {
            continue;
        }
        let Some(&id) = project.modules[module_index].sprites.get(sprite_cursor) else {
            break;
        };
        sprite_cursor += 1;
        let vars = node
            .children()
            .filter(|child| child.kind() == K::VarDecl)
            .filter_map(|declaration| {
                let (var_name, var_span) = first_ident(&declaration)?;
                let ty = type_ref_of(&declaration).map_or(Ty::Error, |type_ref| {
                    resolve_type(&type_ref, project, module_index, file, diagnostics)
                });
                Some(VarDef {
                    name: var_name,
                    ty,
                    span: var_span,
                })
            })
            .collect();
        project.sprites[id.index()].vars = vars;
    }
}

pub(crate) fn resolve_type(
    node: &SyntaxNode,
    project: &Project,
    module_index: usize,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) -> Ty {
    let Some((name, span)) = first_ident(node) else {
        return Ty::Error;
    };

    match name.as_str() {
        "f64" => Ty::F64,
        "i64" => Ty::I64,
        "str" => Ty::Str,
        "bool" => Ty::Bool,
        "unit" => Ty::Unit,
        "list" => {
            let Some(inner) = node.children().find(|child| child.kind() == K::TypeRef) else {
                diagnostics.push(HirDiagnostic {
                    file,
                    span,
                    message: "`list` needs an element type, as in `list<f64>`".to_owned(),
                });
                return Ty::Error;
            };
            Ty::List(Box::new(resolve_type(
                &inner,
                project,
                module_index,
                file,
                diagnostics,
            )))
        }
        _ => match project.modules[module_index].lookup(&name) {
            Some(Def::Struct(id)) => Ty::Struct(id),
            Some(Def::Enum(id)) => Ty::Enum(id),
            Some(Def::Sprite(id)) => Ty::Sprite(id),
            _ => {
                diagnostics.push(HirDiagnostic {
                    file,
                    span,
                    message: format!("cannot find type `{name}`"),
                });
                Ty::Error
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Source, analyze};

    fn messages(files: &[(&str, &str)]) -> Vec<String> {
        let sources: Vec<Source<'_>> = files
            .iter()
            .map(|(path, text)| Source { path, text })
            .collect();
        analyze(&sources)
            .diagnostics
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    fn std_project() -> Vec<(&'static str, &'static str)> {
        vec![
            ("std/vec2.hd", include_str!("../../../std/vec2.hd")),
            ("std/math.hd", include_str!("../../../std/math.hd")),
            ("std/physics.hd", include_str!("../../../std/physics.hd")),
        ]
    }

    #[test]
    fn stdlib_resolves_cleanly() {
        assert_eq!(messages(&std_project()), Vec::<String>::new());
    }

    #[test]
    fn analyze_parsed_uses_supplied_roots() {
        use super::{ParsedSource, analyze_parsed};
        use heddle_syntax::parse;

        let texts = [
            (
                "a.hd",
                "module a\nuse b.{helper}\nfn caller() -> f64 {\n    helper()\n}\n",
            ),
            ("b.hd", "module b\nfn helper() -> f64 {\n    1\n}\n"),
        ];
        let parsed: Vec<_> = texts.iter().map(|(_, text)| parse(text)).collect();
        let files: Vec<ParsedSource<'_>> = texts
            .iter()
            .zip(&parsed)
            .map(|((path, _), parse)| ParsedSource {
                path,
                root: parse.syntax(),
                errors: parse.errors(),
            })
            .collect();
        let analysis = analyze_parsed(&files);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        assert_eq!(analysis.project.fns.len(), 2);

        let broken_text = "module a\nfn f() {\n    let = 1\n}\n";
        let broken = parse(broken_text);
        let broken_files = [ParsedSource {
            path: "a.hd",
            root: broken.syntax(),
            errors: broken.errors(),
        }];
        let broken_messages: Vec<String> = analyze_parsed(&broken_files)
            .diagnostics
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect();
        assert_eq!(broken_messages, messages(&[("a.hd", broken_text)]));
    }

    #[test]
    fn reports_an_unknown_type() {
        let found = messages(&[("a.hd", "module a\nstruct S {\n    x: Missing\n}\n")]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("cannot find type `Missing`")),
            "{found:?}"
        );
    }

    #[test]
    fn reports_an_unknown_name() {
        let found = messages(&[("a.hd", "module a\nfn f() {\n    let x = zzz\n}\n")]);
        assert!(
            found.iter().any(|m| m.contains("cannot find `zzz`")),
            "{found:?}"
        );
    }

    #[test]
    fn rejects_removed_builtin_names() {
        for name in ["self", "pos", "costume", "keys", "axis"] {
            assert!(
                !super::BUILTINS.contains(&name),
                "`{name}` should not be a builtin"
            );
        }
        for name in ["self", "pos", "keys", "axis"] {
            let source = format!("module a\nfn f() -> f64 {{\n    let v = {name}()\n    0.0\n}}\n");
            let found = messages(&[("a.hd", &source)]);
            assert!(
                found
                    .iter()
                    .any(|m| m.contains(&format!("cannot find `{name}` in this scope"))),
                "{name}: {found:?}"
            );
        }
    }

    #[test]
    fn accepts_math_intrinsic_calls() {
        let found = messages(&[(
            "a.hd",
            "module a\nfn f() -> f64 {\n    sqrt(4.0) + floor(1.5) + abs(-2.0)\n}\n",
        )]);
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn accepts_intrinsic_namespace_and_rejects_unknown_ones() {
        let found = messages(&[(
            "a.hd",
            "module a\nfn f() -> f64 {\n    intrinsic::sqrt(4.0) + intrinsic::modulo(5.0, 2.0)\n}\n",
        )]);
        assert_eq!(found, Vec::<String>::new());

        let found = messages(&[(
            "a.hd",
            "module a\nfn f() -> f64 {\n    intrinsic::atan2(1.0, 2.0) + intrinsic::nope(1.0)\n}\n",
        )]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("unknown intrinsic `atan2`")),
            "{found:?}"
        );
        assert!(
            found.iter().any(|m| m.contains("unknown intrinsic `nope`")),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_duplicate_definition() {
        let found = messages(&[("a.hd", "module a\nfn f() {}\nfn f() {}\n")]);
        assert!(
            found.iter().any(|m| m.contains("defined more than once")),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_missing_import() {
        let found = messages(&[
            ("a.hd", "module a\nuse b/c.{Nope}\n"),
            ("c.hd", "module b/c\nfn ok() {}\n"),
        ]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("cannot find `Nope` in module `b/c`")),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_missing_module() {
        let found = messages(&[("a.hd", "module a\nuse nope/nowhere.{x}\n")]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("cannot find module `nope/nowhere`")),
            "{found:?}"
        );
    }

    #[test]
    fn reports_wrong_arity() {
        let found = messages(&[(
            "a.hd",
            "module a\nfn g(x: f64) -> f64 {\n    x\n}\nfn f() {\n    g()\n}\n",
        )]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("`g` takes 1 argument(s), found 0")),
            "{found:?}"
        );
    }

    #[test]
    fn resolves_imports_across_modules() {
        let found = messages(&[
            (
                "a.hd",
                "module p/a\nstruct V {\n    x: f64\n}\nfn make() -> V {\n    .{ x: 1.0 }\n}\n",
            ),
            (
                "b.hd",
                "module p/b\nuse p/a.{V, make}\nfn use_it() {\n    let v = make()\n    let w = v.x\n}\n",
            ),
        ]);
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn sprite_variables_are_in_scope_in_handlers() {
        let found = messages(&[(
            "a.hd",
            "module a\nsprite P {\n    var speed: f64 = 1.0\n    when flag {\n        speed += 1.0\n    }\n}\n",
        )]);
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn duplicate_sprite_names_are_distinct_targets() {
        // Scratch pairs targets by position, so two sprites may share a name. Each must
        // keep its own variables: a name-keyed lookup used to hand the second sprite's
        // variables to the first, and every handler then failed to resolve its own.
        let sources = [Source {
            path: "a.hd",
            text: "module a\nsprite Cat {\n    var a: f64 = 0\n    when flag {\n        a += 1\n    }\n}\nsprite Cat {\n    var b: f64 = 0\n    when flag {\n        b += 1\n    }\n}\n",
        }];
        let analysis = analyze(&sources);
        assert_eq!(analysis.diagnostics, Vec::new());

        let vars: Vec<Vec<&str>> = analysis
            .project
            .sprites
            .iter()
            .map(|sprite| sprite.vars.iter().map(|var| var.name.as_str()).collect())
            .collect();
        assert_eq!(vars, vec![vec!["a"], vec!["b"]]);

        let ids = &analysis.project.modules[0].sprites;
        assert_eq!(ids.len(), 2, "both declarations keep a distinct sprite id");
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn a_second_stage_is_still_an_error() {
        // Unlike a sprite, a project has exactly one stage.
        let found = messages(&[(
            "a.hd",
            "module a\nstage {\n    costume \"backdrop1\"\n}\nstage {\n    costume \"backdrop1\"\n}\n",
        )]);
        assert!(
            found.iter().any(|m| m.contains("defined more than once")),
            "{found:?}"
        );
    }

    #[test]
    fn tests_are_collected_with_their_names() {
        let sources = [Source {
            path: "a.hd",
            text: "module a\nsprite P {\n    test \"adds\" {\n        assert_eq(1 + 1, 2)\n    }\n    test \"doubles\" {\n        assert(true)\n    }\n}\n",
        }];
        let analysis = analyze(&sources);
        assert_eq!(analysis.diagnostics, Vec::new());
        let names: Vec<&str> = analysis
            .project
            .tests
            .iter()
            .map(|test| test.name.as_str())
            .collect();
        assert_eq!(names, vec!["adds", "doubles"]);
        assert!(
            analysis
                .project
                .tests
                .iter()
                .all(|test| test.steps.is_none()),
            "a test that declares no budget keeps the runner's default"
        );
    }

    #[test]
    fn a_test_step_budget_is_carried_into_hir() {
        let sources = [Source {
            path: "a.hd",
            text: "module a\nsprite P {\n    test \"slow\" steps 120 {\n        assert(true)\n    }\n}\n",
        }];
        let analysis = analyze(&sources);
        assert_eq!(analysis.diagnostics, Vec::new());
        assert_eq!(analysis.project.tests[0].steps, Some(120));
    }

    #[test]
    fn a_zero_step_budget_is_diagnosed() {
        let found = messages(&[(
            "a.hd",
            "module a\nsprite P {\n    test \"slow\" steps 0 {\n        assert(true)\n    }\n}\n",
        )]);
        assert!(found.iter().any(|m| m.contains("step budget")), "{found:?}");
    }

    #[test]
    fn a_test_body_type_checks_like_a_handler() {
        // `assert` needs a boolean; a number is a type error, not a silent pass.
        let found = messages(&[(
            "a.hd",
            "module a\nsprite P {\n    test \"bad\" {\n        assert(1)\n    }\n}\n",
        )]);
        assert!(
            found.iter().any(|m| m.contains("expected `bool`, found")),
            "{found:?}"
        );
    }

    #[test]
    fn a_top_level_test_is_diagnosed() {
        let found = messages(&[(
            "a.hd",
            "module a\ntest \"outside\" {\n    assert(true)\n}\n",
        )]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("must be declared inside a sprite or the stage")),
            "{found:?}"
        );
    }

    #[test]
    fn parameters_shadow_module_items() {
        let found = messages(&[("a.hd", "module a\nfn f(x: f64) -> f64 {\n    x\n}\n")]);
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn reports_an_unknown_local_type() {
        let found = messages(&[("a.hd", "module a\nfn f() {\n    let x: Nope = 0\n}\n")]);
        assert!(
            found.iter().any(|m| m.contains("cannot find type `Nope`")),
            "{found:?}"
        );
    }

    #[test]
    fn a_local_annotation_types_the_local() {
        let sources = [Source {
            path: "a.hd",
            text: "module a\nfn f() {\n    let x: f64 = 0.0\n}\n",
        }];
        let analysis = analyze(&sources);
        assert_eq!(analysis.diagnostics, Vec::new());
        assert_eq!(analysis.project.modules.len(), 1);
    }

    #[test]
    fn reports_a_type_mismatch() {
        let found = messages(&[("a.hd", "module a\nfn f() {\n    let x: f64 = \"hi\"\n}\n")]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("expected `f64`, found `str`")),
            "{found:?}"
        );
    }

    #[test]
    fn widens_integers_to_floats() {
        let found = messages(&[("a.hd", "module a\nfn f() {\n    let x: f64 = 1\n}\n")]);
        assert_eq!(found, Vec::<String>::new(), "{found:?}");
    }

    #[test]
    fn reports_a_non_bool_condition() {
        let found = messages(&[("a.hd", "module a\nfn f() {\n    if 1 {\n    }\n}\n")]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("expected `bool`, found `i64`")),
            "{found:?}"
        );
    }

    #[test]
    fn checks_call_argument_types() {
        let found = messages(&[(
            "a.hd",
            "module a\nfn g(x: f64) {\n}\nfn f() {\n    g(\"s\")\n}\n",
        )]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("expected `f64`, found `str`")),
            "{found:?}"
        );
    }

    #[test]
    fn checks_the_tail_expression_against_the_return_type() {
        let found = messages(&[("a.hd", "module a\nfn f() -> f64 {\n    \"s\"\n}\n")]);
        assert!(
            found
                .iter()
                .any(|m| m.contains("expected `f64`, found `str`")),
            "{found:?}"
        );
    }

    #[test]
    fn checks_struct_literal_fields() {
        let found = messages(&[(
            "a.hd",
            "module a\nstruct V {\n    x: f64\n}\nfn f() -> V {\n    .{ z: 1.0 }\n}\n",
        )]);
        assert!(
            found.iter().any(|m| m.contains("struct has no field `z`")),
            "{found:?}"
        );
    }

    #[test]
    fn types_a_field_access_from_the_struct() {
        let found = messages(&[(
            "a.hd",
            "module a\nstruct V {\n    x: f64\n}\nfn f(v: V) {\n    let n: f64 = v.x\n}\n",
        )]);
        assert_eq!(found, Vec::<String>::new(), "{found:?}");
    }

    #[test]
    fn accepts_assignment_to_an_inferred_struct_variable() {
        let found = messages(&[(
            "a.hd",
            "module a\nstruct V {\n    x: f64\n    y: f64\n}\nfn f(w: V) {\n    let v = .{ x: 1.0, y: 2.0 }\n    v = w\n    v.x = 3.0\n}\n",
        )]);
        assert_eq!(found, Vec::<String>::new(), "{found:?}");
    }

    #[test]
    fn reports_indexing_a_non_list() {
        let found = messages(&[(
            "a.hd",
            "module a\nfn f() {\n    let n: f64 = 1.0\n    let q = n[0]\n}\n",
        )]);
        assert!(
            found.iter().any(|m| m.contains("`f64` cannot be indexed")),
            "{found:?}"
        );
    }

    #[test]
    fn infers_effects_and_propagates_them() {
        let analysis = analyze(&[Source {
            path: "effects.hd",
            text: "fn pure_add(a: f64, b: f64) -> f64 { a + b }\nfn mover() { change_x(1.0) }\nfn waiter() { wait(0.1) }\nfn caller() { mover() waiter() }\nfn reader() -> f64 { x() }\nfn mouse_reader() -> bool { mouse() }\nfn sound_waiter() { play_sound_and_wait(\"pop\") }\nfn until_waiter() { wait_until(true) }\n",
        }]);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );

        let find = |name: &str| {
            analysis
                .project
                .fns
                .iter()
                .find(|def| def.name == name)
                .expect(name)
                .effects
        };

        assert!(find("pure_add").is_pure());
        assert!(find("mover").mutates && !find("mover").yields);
        assert!(find("waiter").yields);
        assert!(find("caller").yields && find("caller").mutates);
        assert!(find("reader").volatile && !find("reader").mutates);
        assert!(find("mouse_reader").volatile && !find("mouse_reader").mutates);
        assert!(find("sound_waiter").yields && find("sound_waiter").mutates);
        assert!(find("until_waiter").yields && find("until_waiter").mutates);
    }

    #[test]
    fn warp_loops_do_not_yield() {
        let analysis = analyze(&[Source {
            path: "warp.hd",
            text: "warp fn spin() { repeat 3 { change_x(1.0) } }\nfn slow() { repeat 3 { change_x(1.0) } }\n",
        }]);
        let find = |name: &str| {
            analysis
                .project
                .fns
                .iter()
                .find(|def| def.name == name)
                .expect(name)
                .effects
        };
        assert!(!find("spin").yields && find("spin").mutates);
        assert!(find("slow").yields);
    }

    #[test]
    fn recursive_effects_converge() {
        let analysis = analyze(&[Source {
            path: "rec.hd",
            text: "fn a() { b() }\nfn b() { a() }\nfn c() { wait(0.1) }\nfn d() { c() }\n",
        }]);
        let find = |name: &str| {
            analysis
                .project
                .fns
                .iter()
                .find(|def| def.name == name)
                .expect(name)
                .effects
        };
        assert!(
            find("a").is_pure(),
            "mutual recursion with no effects is pure"
        );
        assert!(find("d").yields, "effects propagate through a chain");
    }
}
