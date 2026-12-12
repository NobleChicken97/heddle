//! Name resolution: the module graph, the item table, and the diagnostics that come
//! before any code exists to run.
//!
//! This pass is deliberately separate from type inference. It answers "does every name
//! point at something?", which is the question that produces most of the value in an
//! editor and the one an incrementally compiled project must cache per module.

pub mod ty;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use heddle_syntax::{Span, SyntaxKind as K, SyntaxNode, SyntaxToken, parse};

pub use ty::Ty;

/// A file handed to the analyser.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// Path used for diagnostics and as a module-name fallback.
    pub path: &'a str,
    /// File contents.
    pub text: &'a str,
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

/// Names the language provides without declaring them.
pub const BUILTINS: &[&str] = &[
    "self",
    "pos",
    "direction",
    "costume",
    "size",
    "mouse",
    "timer",
    "stage",
    "keys",
    "answer",
    "loudness",
    "touching",
    "random",
    "axis",
    "wait",
    "broadcast",
    "broadcast_and_wait",
    "play_sound",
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
];

/// Analyses every source, resolving modules, items, imports, and names.
#[must_use]
pub fn analyze(sources: &[Source<'_>]) -> Analysis {
    let mut analysis = Analysis::default();
    let mut roots: Vec<(usize, SyntaxNode)> = Vec::with_capacity(sources.len());

    for (index, source) in sources.iter().enumerate() {
        let parsed = parse(source.text);
        for error in parsed.errors() {
            analysis.diagnostics.push(HirDiagnostic {
                file: index,
                span: error.span,
                message: error.message.clone(),
            });
        }
        roots.push((index, parsed.syntax()));
    }

    // Pass 0: create one module per file, reporting duplicate declarations.
    let mut file_module: Vec<Option<usize>> = vec![None; sources.len()];
    let mut by_key: HashMap<String, usize> = HashMap::new();

    for (index, root) in &roots {
        let path =
            module_path_of(root).unwrap_or_else(|| ModulePath(vec![stem_of(sources[*index].path)]));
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
        check_bodies(
            root,
            module_index,
            &analysis.project,
            *index,
            &mut analysis.diagnostics,
        );
    }

    analysis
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

fn span_of(node: &SyntaxNode) -> Span {
    let range = node.text_range();
    Span::new(range.start().into(), range.end().into())
}

fn span_of_token(token: &SyntaxToken) -> Span {
    let range = token.text_range();
    Span::new(range.start().into(), range.end().into())
}

fn first_ident(node: &SyntaxNode) -> Option<(String, Span)> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == K::Ident)
        .map(|token| (token.text().to_owned(), span_of_token(&token)))
}

fn unwrap_item(node: &SyntaxNode) -> SyntaxNode {
    if node.kind() == K::Item {
        node.children().next().unwrap_or_else(|| node.clone())
    } else {
        node.clone()
    }
}

fn type_ref_of(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children().find(|child| child.kind() == K::TypeRef)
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
            declare(
                &mut project.modules[module_index],
                file,
                &name,
                span,
                Def::Sprite(id),
                diagnostics,
            );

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
                let is_stage = node.kind() == K::StageDef;
                let (name, _) = if is_stage {
                    ("stage".to_owned(), span_of(&node))
                } else {
                    first_ident(&node).unwrap_or_else(|| ("sprite".to_owned(), span_of(&node)))
                };
                let Some(Def::Sprite(id)) = project.modules[module_index].lookup(&name) else {
                    continue;
                };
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
            _ => {}
        }
    }
}

fn resolve_type(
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

fn check_bodies(
    root: &SyntaxNode,
    module_index: usize,
    project: &Project,
    file: usize,
    diagnostics: &mut Vec<HirDiagnostic>,
) {
    let module = &project.modules[module_index];

    for raw in root.children() {
        let node = unwrap_item(&raw);
        match node.kind() {
            K::FnDef => {
                let mut checker = Checker::new(project, module_index, file, diagnostics);
                checker.check_fn(&node, &[]);
            }
            K::SpriteDef | K::StageDef => {
                let is_stage = node.kind() == K::StageDef;
                let (name, _) = if is_stage {
                    ("stage".to_owned(), span_of(&node))
                } else {
                    first_ident(&node).unwrap_or_else(|| ("sprite".to_owned(), span_of(&node)))
                };
                let Some(Def::Sprite(id)) = module.lookup(&name) else {
                    continue;
                };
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
        }
    }

    fn error(&mut self, span: Span, message: String) {
        self.diagnostics.push(HirDiagnostic {
            file: self.file,
            span,
            message,
        });
    }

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
        let module = &self.project.modules[self.module_index];
        module
            .lookup(name)
            .map(|def| self.project.def_ty(def))
            .or_else(|| BUILTINS.contains(&name).then_some(Ty::Unknown))
    }

    fn lookup_def(&self, name: &str) -> Option<Def> {
        if self.scopes.iter().any(|scope| scope.contains_key(name)) {
            return None;
        }
        self.project.modules[self.module_index].lookup(name)
    }

    fn check_fn(&mut self, node: &SyntaxNode, outer: &[(String, Ty)]) {
        self.push_scope();
        for (name, ty) in outer {
            self.declare(name.clone(), ty.clone());
        }

        if let Some(list) = node.children().find(|child| child.kind() == K::ParamList) {
            for param in list.children().filter(|child| child.kind() == K::Param) {
                if let Some((name, _)) = first_ident(&param) {
                    self.declare(name, Ty::Unknown);
                }
            }
        }

        if let Some(body) = node.children().find(|child| child.kind() == K::Block) {
            self.walk_block(&body);
        }

        self.pop_scope();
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
                        self.walk_expr(&argument);
                    }
                }
                K::Block => self.walk_block(&child),
                _ => {}
            }
        }

        self.pop_scope();
    }

    fn walk_block(&mut self, node: &SyntaxNode) {
        self.push_scope();
        for child in node.children() {
            self.walk_stmt(&child);
        }
        self.pop_scope();
    }

    fn walk_stmt(&mut self, node: &SyntaxNode) {
        match node.kind() {
            K::LetStmt | K::VarDecl => {
                let name = first_ident(node).map(|(name, _)| name);
                let declared = if let Some(type_ref) =
                    node.children().find(|child| child.kind() == K::TypeRef)
                {
                    resolve_type(
                        &type_ref,
                        self.project,
                        self.module_index,
                        self.file,
                        self.diagnostics,
                    )
                } else {
                    Ty::Unknown
                };

                for child in node.children() {
                    if child.kind() != K::TypeRef {
                        self.walk_expr(&child);
                    }
                }

                if let Some(name) = name {
                    self.declare(name, declared);
                }
            }
            _ => {
                for child in node.children() {
                    self.walk_expr(&child);
                }
            }
        }
    }

    fn walk_expr(&mut self, node: &SyntaxNode) {
        match node.kind() {
            K::PathExpr => self.resolve_path(node),
            K::CallExpr => {
                self.check_call_arity(node);
                for child in node.children() {
                    self.walk_expr(&child);
                }
            }
            K::FieldExpr => {
                if let Some(base) = node.children().next() {
                    self.walk_expr(&base);
                }
            }
            K::ForExpr => {
                self.push_scope();
                if let Some((name, _)) = first_ident(node) {
                    self.declare(name, Ty::Unknown);
                }
                for child in node.children() {
                    self.walk_expr(&child);
                }
                self.pop_scope();
            }
            K::Block => self.walk_block(node),
            K::LiteralExpr => {}
            _ => {
                for child in node.children() {
                    self.walk_expr(&child);
                }
            }
        }
    }

    fn resolve_path(&mut self, node: &SyntaxNode) {
        let idents: Vec<SyntaxToken> = node
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == K::Ident)
            .collect();

        // Qualified paths (`intrinsic::sqrt`) name an external surface; leave them to
        // the intrinsic table rather than the module graph.
        if idents.len() != 1 {
            return;
        }

        let name = idents[0].text();
        if self.lookup(name).is_none() {
            let span = span_of_token(&idents[0]);
            self.error(span, format!("cannot find `{name}` in this scope"));
        }
    }

    fn check_call_arity(&mut self, node: &SyntaxNode) {
        let Some(callee) = node.children().next() else {
            return;
        };
        if callee.kind() != K::PathExpr {
            return;
        }

        let idents: Vec<SyntaxToken> = callee
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == K::Ident)
            .collect();
        if idents.len() != 1 {
            return;
        }

        let name = idents[0].text();
        let Some(Def::Fn(id)) = self.lookup_def(name) else {
            return;
        };

        let expected = self.project.fns[id.index()].params.len();
        let found = node
            .children()
            .find(|child| child.kind() == K::ArgList)
            .map_or(0, |args| args.children().count());

        if expected != found {
            let span = span_of(node);
            self.error(
                span,
                format!("`{name}` takes {expected} argument(s), found {found}"),
            );
        }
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
        let found = messages(&[("a.hd", "module a\nfn f() {\n    let x = y\n}\n")]);
        assert!(
            found.iter().any(|m| m.contains("cannot find `y`")),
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
}
