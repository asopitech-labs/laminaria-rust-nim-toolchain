use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use ra_ap_hir::{HirFileId, ModPath, Name, PathKind};
use ra_ap_hir_def::{
    expr_store::Body,
    item_scope::{ImportId, ImportOrExternCrate},
    nameres::{crate_def_map, diagnostics::DefDiagnosticKind, ModuleSource},
    per_ns::PerNs,
    resolver::HasResolver,
    src::{use_tree_to_ast, HasChildSource},
    visibility::{visibility_from_ast, Visibility, VisibilityExplicitness},
    Intern, ItemLoc, Lookup, ModuleDefId, ModuleId, UseId,
};
use ra_ap_hir_expand::{ErasedAstId, MacroCallId, MacroCallKind};
use ra_ap_syntax::{
    ast::{self, AstNode, HasAttrs, HasModuleItem, HasName, HasVisibility},
    TextRange,
};

use super::*;

#[derive(Clone, Copy)]
struct Binding {
    def: ModuleDefId,
    visibility: Visibility,
    origin: Option<ImportOrExternCrate>,
}

impl Namespace {
    const ALL: [Self; 3] = [Self::Type, Self::Value, Self::Macro];

    fn binding(self, items: PerNs) -> Option<Binding> {
        Some(match self {
            Self::Type => {
                let item = items.types?;
                Binding {
                    def: item.def,
                    visibility: item.vis,
                    origin: item.import,
                }
            }
            Self::Value => {
                let item = items.values?;
                Binding {
                    def: item.def,
                    visibility: item.vis,
                    origin: item.import.map(Into::into),
                }
            }
            Self::Macro => {
                let item = items.macros?;
                Binding {
                    def: item.def.into(),
                    visibility: item.vis,
                    origin: item.import,
                }
            }
        })
    }
}

#[derive(Clone)]
struct Import {
    module: ModuleId,
    path: ModPath,
    visibility: Visibility,
    glob: bool,
    type_only: bool,
}

fn compile_error_message(item: ast::MacroCall) -> Option<String> {
    if item.path()?.segment()?.name_ref()?.text() != "compile_error" {
        return None;
    }
    let mac = syn::parse_str::<syn::Macro>(&item.syntax().text().to_string()).ok()?;
    mac.parse_body::<syn::LitStr>()
        .ok()
        .map(|message| message.value())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LookupError {
    Private,
    PrivateConstructor,
    Reexport,
    Ambiguous,
}

impl LookupError {
    fn code(self) -> &'static str {
        match self {
            Self::Private | Self::PrivateConstructor => "private-import",
            Self::Reexport => "restricted-reexport",
            Self::Ambiguous => "ambiguous-glob",
        }
    }

    pub(crate) fn message(self, path: &str) -> String {
        match self {
            Self::Private => format!("unknown or private item '{path}'"),
            Self::PrivateConstructor => format!("cannot construct '{path}' with a private field"),
            Self::Reexport => format!("cannot re-export restricted item '{path}'"),
            Self::Ambiguous => format!("ambiguous glob import '{path}'"),
        }
    }
}

pub(crate) struct Resolution {
    db: database::Database,
    keys: BTreeMap<Crate, String>,
    modules: BTreeMap<DefinitionPath, ModuleId>,
    roots: Vec<ModuleId>,
    imports: BTreeMap<ImportId, Import>,
    globs: BTreeMap<ModuleId, Vec<ModuleDefId>>,
    derive_crates: BTreeMap<Crate, derives::RustDeriveCrate>,
    derive_blocks: BTreeMap<ModuleId, DefinitionPath>,
    derive_block_spans: HashMap<(HirFileId, TextRange), ModuleId>,
    empty_derive_statements: HashSet<(HirFileId, TextRange)>,
}

pub(crate) type DeriveOutputs = BTreeMap<String, Vec<(String, DeriveOutput)>>;

#[derive(serde::Serialize)]
pub(crate) struct DeriveOutput {
    pub owner: String,
    pub attribute: usize,
    pub index: u32,
    pub provider: derives::RustDeriveCrate,
    pub input: String,
    pub items: Vec<DeriveItem>,
}

#[derive(serde::Serialize)]
pub(crate) enum DeriveItem {
    Item(String),
    Block { module: String, text: String },
}

impl Resolution {
    pub(super) fn new(
        db: database::Database,
        keys: BTreeMap<Crate, &str>,
        derives: &BTreeMap<&str, derives::RustDeriveCrate>,
    ) -> Self {
        let derive_crates = keys
            .iter()
            .filter_map(|(&id, key)| Some((id, *derives.get(key)?)))
            .collect();
        let mut resolution = Self {
            db,
            keys: keys
                .into_iter()
                .map(|(id, key)| (id, key.to_owned()))
                .collect(),
            modules: BTreeMap::new(),
            roots: Vec::new(),
            imports: BTreeMap::new(),
            globs: BTreeMap::new(),
            derive_crates,
            derive_blocks: BTreeMap::new(),
            derive_block_spans: HashMap::new(),
            empty_derive_statements: HashSet::new(),
        };
        for &krate in resolution.keys.keys() {
            let db = &resolution.db;
            let map = crate_def_map(db, krate);
            resolution.roots.push(map.crate_root(db));
            let inactive = inactive_items(map.diagnostics());
            for (id, _) in map.modules() {
                resolution
                    .modules
                    .insert(module_path(db, &resolution.keys, id.into()), id);
                collect_scope_imports(db, id, &inactive, &mut resolution.imports);
            }
        }
        for import in resolution.imports.values().filter(|import| import.glob) {
            if let Ok(Some(target)) =
                resolution.path(import.module, &import.path, Namespace::Type, false)
            {
                resolution
                    .globs
                    .entry(import.module)
                    .or_default()
                    .push(target.def);
            }
        }
        resolution
    }

    pub(super) fn database(&self) -> &database::Database {
        &self.db
    }

    pub(super) fn modules(&self) -> impl Iterator<Item = (&DefinitionPath, ModuleId)> {
        self.modules
            .iter()
            .filter(|(_, id)| !self.derive_blocks.contains_key(id))
            .map(|(path, &id)| (path, id))
    }

    pub(crate) fn lookup(
        &self,
        unit: &str,
        module: &str,
        spelling: &str,
        namespace: Namespace,
    ) -> Result<Option<DefinitionPath>, LookupError> {
        let path = DefinitionPath {
            crate_key: Some(unit.to_owned()),
            segments: module
                .split("::")
                .filter(|segment| !segment.is_empty())
                .map(str::to_owned)
                .collect(),
        };
        let Some(&module) = self.modules.get(&path) else {
            return Ok(None);
        };
        let path = mod_path(spelling);
        self.path(module, &path, namespace, true)
            .map(|binding| binding.map(|binding| self.resolved_definition(binding.def.into())))
    }

    fn resolved_definition(&self, def: ModuleDef) -> DefinitionPath {
        let mut path = definition_path(&self.db, &self.keys, def);
        if let Some(module) = def.module(&self.db) {
            if let Some(block) = self.derive_blocks.get(&ModuleId::from(module)) {
                let parent = module_path(&self.db, &self.keys, module);
                let names = path.segments.split_off(parent.segments.len());
                path = block.clone();
                path.segments.extend(names);
            }
        }
        path
    }

    pub(crate) fn native_derive(
        &self,
        unit: &str,
        module: &str,
        spelling: &str,
    ) -> Result<Option<DefinitionPath>, LookupError> {
        if self.derive_crates.is_empty() {
            return Ok(None);
        }
        let Some(path) = self.lookup(unit, module, spelling, Namespace::Macro)? else {
            return Ok(None);
        };
        Ok(self
            .derive_crates
            .keys()
            .any(|id| path.crate_key.as_ref() == self.keys.get(id))
            .then_some(path))
    }

    pub(crate) fn exports(&self) -> (BTreeMap<DefinitionPath, Vec<Export>>, Vec<AmbiguousExport>) {
        let db = &self.db;
        let mut exports = BTreeMap::new();
        let mut ambiguous = Vec::new();
        let mut pending = self.roots.clone();
        let mut visited = HashSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let module_path = module_path(db, &self.keys, id.into());
            let mut rows = Vec::new();
            for (name, scope) in id.def_map(db)[id].scope.entries() {
                let public = scope.filter_visibility(|visibility| visibility == Visibility::Public);
                for namespace in Namespace::ALL {
                    let Some(binding) = namespace.binding(public) else {
                        continue;
                    };
                    match self.check_binding(
                        id,
                        name,
                        namespace,
                        binding,
                        &mut HashSet::new(),
                        &mut |_| {},
                    ) {
                        Ok(()) => {
                            if let ModuleDefId::ModuleId(child) = binding.def {
                                pending.push(child);
                            }
                            rows.push(export(
                                db,
                                &self.keys,
                                name.as_str(),
                                namespace,
                                binding.def.into(),
                            ));
                        }
                        Err(LookupError::Ambiguous) => ambiguous.push(AmbiguousExport {
                            module: module_path.clone(),
                            name: name.as_str().into(),
                            namespace,
                        }),
                        Err(_) => {}
                    }
                }
            }
            rows.sort();
            exports.insert(module_path, rows);
        }
        ambiguous.sort();
        (exports, ambiguous)
    }

    pub(super) fn diagnosed_imports(
        &self,
    ) -> impl Iterator<Item = (ImportId, FrontendDiagnostic)> + '_ {
        self.imports.iter().filter_map(|(&id, import)| {
            let error = self.import_issue(import)?;
            let path = import.path.display_verbatim(&self.db).to_string();
            Some((id, self.diagnostic(import.module, error, &path)))
        })
    }

    pub(super) fn import_site(&self, id: ImportId) -> (HirFileId, TextRange) {
        let loc = id.use_.lookup(&self.db);
        let leaf = use_tree_to_ast(&self.db, loc.id, id.idx);
        (loc.id.file_id, leaf.syntax().text_range())
    }

    pub(crate) fn import_diagnostics(&self) -> Vec<FrontendDiagnostic> {
        let mut diagnostics: Vec<_> = self.diagnosed_imports().map(|(_, error)| error).collect();
        diagnostics.sort();
        diagnostics
    }

    fn import_issue(&self, import: &Import) -> Option<LookupError> {
        let mut failure = None;
        let mut valid = false;
        for namespace in Namespace::ALL {
            if namespace != Namespace::Type && (import.type_only || import.glob) {
                continue;
            }
            match self.path(import.module, &import.path, namespace, true) {
                Ok(Some(binding))
                    if import.glob || permits(&self.db, binding.visibility, import.visibility) =>
                {
                    valid = true;
                }
                Ok(Some(_)) => {
                    failure.get_or_insert(LookupError::Reexport);
                }
                Err(LookupError::Ambiguous) => return Some(LookupError::Ambiguous),
                Err(error) => {
                    failure.get_or_insert(error);
                }
                Ok(None) => {}
            }
        }
        failure.filter(|_| !valid)
    }

    pub(crate) fn derives_diagnostics(&self) -> Vec<FrontendDiagnostic> {
        let mut diagnostics = Vec::new();
        if self.derive_crates.is_empty() {
            return diagnostics;
        }
        let db = &self.db;
        for (path, module) in self.modules() {
            for call in self.derive_calls(module) {
                let result = call.parse_macro_expansion(db);
                let syntax = &result.value.0;
                let syntax_errors = syntax.errors();
                let errors = result
                    .err
                    .iter()
                    .map(|error| error.render_to_string(db).message)
                    .chain(syntax_errors.iter().map(ToString::to_string))
                    .chain(
                        syntax
                            .syntax_node()
                            .descendants()
                            .filter_map(ast::MacroCall::cast)
                            .filter_map(compile_error_message),
                    );
                diagnostics.extend(errors.map(|message| FrontendDiagnostic {
                    site: DiagnosticSite::Module(path.clone()),
                    code: "derive-expansion",
                    message,
                    is_error: true,
                }));
            }
        }
        diagnostics.sort();
        diagnostics
    }

    fn derive_calls(&self, module: ModuleId) -> impl Iterator<Item = MacroCallId> + '_ {
        let db = &self.db;
        module.def_map(db)[module]
            .scope
            .all_macro_calls()
            .filter(|call| self.derive_crates.contains_key(&call.loc(db).def.krate))
    }

    fn collect_derive_blocks(&mut self) {
        let db = &self.db;
        let mut blocks = Vec::new();
        let mut empty_statements = HashSet::new();
        for (path, module) in self.modules() {
            let calls: HashSet<_> = self.derive_calls(module).map(HirFileId::from).collect();
            if calls.is_empty() {
                continue;
            }
            let scope = &module.def_map(db)[module].scope;
            for (index, konst) in scope.unnamed_consts().enumerate() {
                let source = konst.lookup(db).id;
                if !calls.contains(&source.file_id) {
                    continue;
                }
                // Use the same block DefMap that HIR uses to find generated
                // impls in unnamed constants (see Impl::all_in_crate).
                let Some(ast::Expr::BlockExpr(block)) = source.to_node(db).body() else {
                    continue;
                };
                let (body, source_map) = Body::with_source_map(db, konst.into());
                for (_, map) in body.blocks(db) {
                    let id = map.root_module_id();
                    let definition = map[id].definition_source(db);
                    if definition.file_id == source.file_id
                        && definition.value.node() == *block.syntax()
                    {
                        let mut path = path.clone();
                        path.segments.push(format!("$derive{index}"));
                        blocks.push((path, source.file_id, block.syntax().text_range(), id));
                        let calls = source_map
                            .macro_calls()
                            .map(|(ptr, call)| (ptr.file_id, ptr.value.text_range(), call))
                            .chain(map[id].scope.all_macro_calls().filter_map(|call| {
                                let MacroCallKind::FnLike { ast_id, .. } = call.loc(db).kind else {
                                    return None;
                                };
                                Some((
                                    ast_id.file_id,
                                    ast_id.to_node(db).syntax().text_range(),
                                    call,
                                ))
                            }));
                        for (file, range, call) in
                            calls.filter(|(file, _, _)| *file == source.file_id)
                        {
                            let expansion = call.parse_macro_expansion(db);
                            if expansion.err.is_none()
                                && expansion.value.0.syntax_node().text_range().is_empty()
                            {
                                empty_statements.insert((file, range));
                            }
                        }
                    }
                }
            }
        }
        // DefMap's collection order is also the order of the unnamed constants
        // in each module. These scope names cannot collide with Rust identifiers.
        for (path, file, range, id) in blocks {
            self.derive_blocks.insert(id, path.clone());
            self.derive_block_spans.insert((file, range), id);
            self.modules.insert(path, id);
        }
        self.empty_derive_statements = empty_statements;
    }

    /// Transfer the output of RA's memoized derive calls to the owned frontend.
    /// Lowering consumes these records, while the resolver keeps only the RA
    /// scopes it needs for subsequent name lookups.
    pub(crate) fn project_derives(&mut self) -> DeriveOutputs {
        if self.derive_crates.is_empty() {
            return BTreeMap::new();
        }
        self.collect_derive_blocks();
        let db = &self.db;
        let mut output = DeriveOutputs::new();
        for (path, module) in self.modules() {
            let Some(unit) = &path.crate_key else {
                continue;
            };
            let mut calls = self
                .derive_calls(module)
                .filter_map(|call| {
                    let loc = call.loc(db);
                    let MacroCallKind::Derive {
                        ast_id,
                        derive_attr_index,
                        derive_index,
                        ..
                    } = loc.kind
                    else {
                        return None;
                    };
                    let adt = ast_id.to_node(db);
                    let (attribute, _) = derive_attr_index.find_attr_range(db, loc.krate, ast_id);
                    let index = adt.attrs().position(|attr| attr == attribute)?;
                    Some((
                        (adt.syntax().text_range().start(), index, derive_index),
                        adt.name()?.text().to_string(),
                        adt.syntax().clone(),
                        call,
                    ))
                })
                .collect::<Vec<_>>();
            calls.sort_by_key(|(order, ..)| *order);
            for ((_, attribute, index), owner, adt, call) in calls {
                let expansion = call.parse_macro_expansion(db);
                let file = HirFileId::from(call);
                let render = |node| {
                    ra_ap_hir::prettify_macro_expansion(
                        db,
                        node,
                        &expansion.value.1,
                        call.loc(db).krate,
                    )
                    .text()
                    .to_string()
                };
                let items = expansion
                    .value
                    .0
                    .syntax_node()
                    .children()
                    .filter_map(ast::Item::cast)
                    .map(|item| {
                        if let ast::Item::Const(konst) = &item {
                            if let Some(ast::Expr::BlockExpr(block)) = konst.body() {
                                if let Some(id) = self
                                    .derive_block_spans
                                    .get(&(file, block.syntax().text_range()))
                                {
                                    return DeriveItem::Block {
                                        module: self.derive_blocks[id].segments.join("::"),
                                        text: self.derive_block_text(file, &block, &render),
                                    };
                                }
                            }
                        }
                        DeriveItem::Item(render(item.syntax().clone()))
                    })
                    .collect();
                let provider = self.derive_crates[&call.loc(db).def.krate];
                output.entry(unit.clone()).or_default().push((
                    path.segments.join("::"),
                    DeriveOutput {
                        owner,
                        attribute,
                        index,
                        provider,
                        input: adt
                            .text()
                            .to_string()
                            .parse::<proc_macro2::TokenStream>()
                            .map_or_else(|_| adt.text().to_string(), |tokens| tokens.to_string()),
                        items,
                    },
                ));
            }
        }
        output
    }

    fn derive_block_text(
        &self,
        file: HirFileId,
        block: &ast::BlockExpr,
        render: &impl Fn(ra_ap_syntax::SyntaxNode) -> String,
    ) -> String {
        let Some(list) = block.stmt_list() else {
            return render(block.syntax().clone());
        };
        // A derive can emit a validation macro as a statement. Only remove
        // statements that RA successfully expanded to no tokens. Carry all
        // other statements to the ordinary owned subset checks.
        let mut text = String::from("{");
        for stmt in list.statements() {
            let mac = match &stmt {
                ast::Stmt::Item(ast::Item::MacroCall(mac)) => Some(mac.clone()),
                ast::Stmt::ExprStmt(expr) => match expr.expr() {
                    Some(ast::Expr::MacroExpr(expr)) => expr.macro_call(),
                    _ => None,
                },
                _ => None,
            };
            if !mac.is_some_and(|mac| {
                self.empty_derive_statements
                    .contains(&(file, mac.syntax().text_range()))
            }) {
                text.push_str(&render(stmt.syntax().clone()));
                text.push('\n');
            }
        }
        if let Some(tail) = list.tail_expr() {
            text.push_str(&render(tail.syntax().clone()));
        }
        text.push('}');
        text
    }

    fn diagnostic(
        &self,
        module: ModuleId,
        error: LookupError,
        spelling: &str,
    ) -> FrontendDiagnostic {
        FrontendDiagnostic {
            site: DiagnosticSite::Module(module_path(&self.db, &self.keys, module.into())),
            code: error.code(),
            message: error.message(spelling),
            is_error: true,
        }
    }

    pub(super) fn ambiguity_diagnostics(
        &self,
        files: &[database::InputFile<'_>],
    ) -> Vec<FrontendDiagnostic> {
        if self.globs.is_empty() {
            return Vec::new();
        }
        let db = &self.db;
        let sem = ra_ap_hir::Semantics::new(db);
        let mut diagnostics = Vec::new();
        for file in files {
            let spans = HirFileId::from(file.id).span_map(db);
            for path in sem
                .parse(file.id)
                .syntax()
                .descendants()
                .filter_map(ast::Path::cast)
            {
                let Some(parent) = path.syntax().parent() else {
                    continue;
                };
                let namespace = match parent.kind() {
                    ra_ap_syntax::SyntaxKind::PATH_TYPE
                    | ra_ap_syntax::SyntaxKind::RECORD_EXPR
                    | ra_ap_syntax::SyntaxKind::RECORD_PAT => Namespace::Type,
                    ra_ap_syntax::SyntaxKind::PATH_EXPR
                    | ra_ap_syntax::SyntaxKind::PATH_PAT
                    | ra_ap_syntax::SyntaxKind::TUPLE_STRUCT_PAT => Namespace::Value,
                    _ => continue,
                };
                let Some(scope) = sem.scope(path.syntax()) else {
                    continue;
                };
                let module = scope.module().into();
                let Some(mod_path) = ModPath::from_src(db, path.clone(), &mut |range| {
                    spans.span_for_range(range).ctx
                }) else {
                    continue;
                };
                if matches!(
                    self.path(module, &mod_path, namespace, true),
                    Err(LookupError::Ambiguous)
                ) && !matches!(
                    sem.resolve_path(&path),
                    Some(
                        ra_ap_hir::PathResolution::Local(_)
                            | ra_ap_hir::PathResolution::TypeParam(_)
                            | ra_ap_hir::PathResolution::ConstParam(_)
                    )
                ) {
                    let spelling = path.syntax().text().to_string();
                    diagnostics.push(self.diagnostic(module, LookupError::Ambiguous, &spelling));
                }
            }
        }
        diagnostics
    }
}

fn is_external_root(db: &database::Database, caller: ModuleId, def: ModuleDefId) -> bool {
    let ModuleDefId::ModuleId(target) = def else {
        return false;
    };
    let target = ra_ap_hir::Module::from(target);
    let caller = ra_ap_hir::Module::from(caller);
    target.krate(db) != caller.krate(db) && target.parent(db).is_none()
}

pub(super) struct LookupRead {
    pub module: ModuleId,
    pub namespace: Namespace,
    pub name: Name,
    pub definition: Option<ModuleDefId>,
    pub extern_root: Option<bool>,
}

#[derive(Default)]
struct GlobSearch {
    candidates: HashSet<ModuleDefId>,
    visited: HashSet<ModuleId>,
}

/// Both frontends use the same path, visibility and glob checks. The legacy
/// frontend supplies an eager index for all public exports and diagnostics.
/// Typed A6 only opens the import tables reached by an evaluated path.
trait LookupScopes {
    fn database(&self) -> &database::Database;
    fn import(&self, id: ImportId) -> Option<Import>;
    fn glob_sources(&self, module: ModuleId) -> impl AsRef<[ModuleDefId]>;

    // RA resolves each prefix, including the extern prelude and crate-relative
    // paths. Keep the original caller's visibility when a prefix enters
    // another crate, where DefMap continues in that crate's context.
    fn path(
        &self,
        module: ModuleId,
        path: &ModPath,
        namespace: Namespace,
        check_imports: bool,
    ) -> Result<Option<Binding>, LookupError> {
        self.path_with_stack(
            module,
            path,
            namespace,
            check_imports,
            &mut HashSet::new(),
            &mut |_| {},
        )
    }

    fn path_with_stack(
        &self,
        module: ModuleId,
        path: &ModPath,
        namespace: Namespace,
        check_imports: bool,
        active: &mut HashSet<(ModuleId, Name, Namespace)>,
        observe: &mut dyn FnMut(LookupRead),
    ) -> Result<Option<Binding>, LookupError> {
        let db = self.database();
        let resolver = module.resolver(db);
        let mut prefix = ModPath::from_kind(path.kind);
        let segments = path.segments();
        if segments.is_empty() {
            return Ok(namespace.binding(resolver.resolve_module_path_in_items(db, path)));
        }
        let mut scope = match path.kind {
            PathKind::Plain => Some(module),
            PathKind::Abs => None,
            _ => match resolver
                .resolve_module_path_in_items(db, &prefix)
                .take_types()
            {
                Some(ModuleDefId::ModuleId(id)) => Some(id),
                _ => None,
            },
        };
        for (index, name) in segments.iter().enumerate() {
            prefix.push_segment(name.clone());
            let last = index + 1 == segments.len();
            let ns = if last { namespace } else { Namespace::Type };
            let items = resolver.resolve_module_path_in_items(db, &prefix);
            let scoped = scope.and_then(|id| {
                let found = ns.binding(id.def_map(db)[id].scope.get(name));
                observe(LookupRead {
                    module: id,
                    name: name.clone(),
                    namespace: ns,
                    definition: found.map(|binding| binding.def),
                    extern_root: None,
                });
                found
            });
            if let Some(inaccessible) =
                scoped.filter(|binding| !resolver.is_visible(db, binding.visibility))
            {
                if ns == Namespace::Value
                    && matches!(
                        inaccessible.def,
                        ModuleDefId::AdtId(ra_ap_hir_def::AdtId::StructId(_))
                    )
                    && items.types.is_some_and(|item| {
                        item.def == inaccessible.def && resolver.is_visible(db, item.vis)
                    })
                {
                    return Err(LookupError::PrivateConstructor);
                }
                return Err(LookupError::Private);
            }
            let Some(binding) = ns.binding(items) else {
                return Ok(None);
            };
            // rustc 55c4dfed, rustc_resolve/src/ident.rs:1030–1042 treats
            // the extern prelude as a separate lookup from the module slot.
            if index == 0
                && ns == Namespace::Type
                && scoped.is_none()
                && matches!(path.kind, PathKind::Plain | PathKind::Abs)
                && is_external_root(db, module, binding.def)
            {
                observe(LookupRead {
                    module,
                    namespace: ns,
                    name: name.clone(),
                    definition: Some(binding.def),
                    extern_root: Some(path.kind == PathKind::Abs),
                });
            }
            if !resolver.is_visible(db, binding.visibility) {
                return Err(LookupError::Private);
            }
            if let (true, Some(id), Some(candidate)) = (
                check_imports,
                scope,
                scoped.filter(|candidate| candidate.def == binding.def),
            ) {
                self.check_binding(id, name, ns, candidate, active, observe)?;
            }
            if last {
                return Ok(Some(binding));
            }
            scope = match binding.def {
                ModuleDefId::ModuleId(id) => Some(id),
                _ => None,
            };
        }
        Ok(None)
    }

    fn check_binding(
        &self,
        module: ModuleId,
        name: &Name,
        ns: Namespace,
        binding: Binding,
        active: &mut HashSet<(ModuleId, Name, Namespace)>,
        observe: &mut dyn FnMut(LookupRead),
    ) -> Result<(), LookupError> {
        match binding.origin {
            Some(ImportOrExternCrate::Glob(_)) => {
                let mut search = GlobSearch::default();
                self.glob_candidates(module, name, ns, &mut search, active, observe)?;
                if search.candidates.len() > 1 {
                    return Err(LookupError::Ambiguous);
                }
                // RA can retain a binding from an inaccessible external glob.
                if !search.candidates.contains(&binding.def) {
                    return Err(LookupError::Private);
                }
            }
            Some(ImportOrExternCrate::Import(id)) if active.insert((module, name.clone(), ns)) => {
                let result = if let Some(import) = self.import(id) {
                    match self.path_with_stack(
                        import.module,
                        &import.path,
                        ns,
                        true,
                        active,
                        observe,
                    ) {
                        Ok(Some(target))
                            if !permits(self.database(), target.visibility, import.visibility) =>
                        {
                            Err(LookupError::Reexport)
                        }
                        result => result.map(|_| ()),
                    }
                } else {
                    Ok(())
                };
                active.remove(&(module, name.clone(), ns));
                result?;
            }
            _ => {}
        }
        Ok(())
    }

    // ItemScope retains only one glob result. Follow the RA glob origins to
    // collect distinct upstream definitions, keeping its per-namespace
    // decision that declarations and explicit imports shadow glob candidates.
    fn glob_candidates(
        &self,
        module: ModuleId,
        name: &Name,
        ns: Namespace,
        search: &mut GlobSearch,
        active: &mut HashSet<(ModuleId, Name, Namespace)>,
        observe: &mut dyn FnMut(LookupRead),
    ) -> Result<(), LookupError> {
        if !search.visited.insert(module) {
            return Ok(());
        }
        let db = self.database();
        let resolver = module.resolver(db);
        for &source in self.glob_sources(module).as_ref() {
            match source {
                ModuleDefId::ModuleId(id) => {
                    let found = ns.binding(id.def_map(db)[id].scope.get(name));
                    observe(LookupRead {
                        module: id,
                        name: name.clone(),
                        namespace: ns,
                        definition: found.map(|binding| binding.def),
                        extern_root: None,
                    });
                    let Some(binding) =
                        found.filter(|binding| resolver.is_visible(db, binding.visibility))
                    else {
                        continue;
                    };
                    if matches!(binding.origin, Some(ImportOrExternCrate::Glob(_))) {
                        self.glob_candidates(id, name, ns, search, active, observe)?;
                    } else if self
                        .check_binding(id, name, ns, binding, active, observe)
                        .is_ok()
                    {
                        search.candidates.insert(binding.def);
                    }
                }
                ModuleDefId::AdtId(ra_ap_hir_def::AdtId::EnumId(id)) => {
                    if let Some(&(variant, _)) =
                        id.enum_variants(db)
                            .variants
                            .get(name)
                            .filter(|(_, shape)| {
                                ns == Namespace::Type
                                    || (ns == Namespace::Value && shape.has_value_ns_ctor())
                            })
                    {
                        search.candidates.insert(variant.into());
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl LookupScopes for Resolution {
    fn database(&self) -> &database::Database {
        &self.db
    }

    fn import(&self, id: ImportId) -> Option<Import> {
        self.imports.get(&id).cloned()
    }

    fn glob_sources(&self, module: ModuleId) -> impl AsRef<[ModuleDefId]> {
        self.globs
            .get(&module)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

struct ScopeImports {
    imports: BTreeMap<ImportId, Import>,
    globs: Rc<[ModuleDefId]>,
}

pub(super) struct DemandLookup<'a> {
    db: &'a database::Database,
    scopes: RefCell<BTreeMap<ModuleId, Rc<ScopeImports>>>,
}

impl<'a> DemandLookup<'a> {
    pub(super) fn new(db: &'a database::Database) -> Self {
        Self {
            db,
            scopes: RefCell::new(BTreeMap::new()),
        }
    }

    pub(super) fn observe(
        &self,
        module: ModuleId,
        path: &ModPath,
        namespace: Namespace,
        observe: &mut dyn FnMut(LookupRead),
    ) -> Result<(), LookupError> {
        self.observed_definition(module, path, namespace, observe)
            .map(|_| ())
    }

    /// Look up a slot recorded by the typed path resolver. Absence is
    /// explicit; an ambiguous or inaccessible forwarding route is an error.
    pub(super) fn observed_definition(
        &self,
        module: ModuleId,
        path: &ModPath,
        namespace: Namespace,
        observe: &mut dyn FnMut(LookupRead),
    ) -> Result<Option<ModuleDefId>, LookupError> {
        self.path_with_stack(module, path, namespace, true, &mut HashSet::new(), observe)
            .map(|binding| binding.map(|binding| binding.def))
    }

    fn scope(&self, module: ModuleId) -> Rc<ScopeImports> {
        if let Some(scope) = self.scopes.borrow().get(&module) {
            return Rc::clone(scope);
        }
        let inactive = inactive_items(module.def_map(self.db).diagnostics());
        let mut imports = BTreeMap::new();
        collect_scope_imports(self.db, module, &inactive, &mut imports);
        // With import checking disabled, path uses the RA resolver without
        // recursively building import tables. Candidate checks happen later.
        let globs = imports
            .values()
            .filter(|import| import.glob)
            .filter_map(|import| {
                self.path(module, &import.path, Namespace::Type, false)
                    .ok()
                    .flatten()
                    .map(|binding| binding.def)
            })
            .collect();
        let scope = Rc::new(ScopeImports { imports, globs });
        self.scopes.borrow_mut().insert(module, Rc::clone(&scope));
        scope
    }
}

impl LookupScopes for DemandLookup<'_> {
    fn database(&self) -> &database::Database {
        self.db
    }

    fn import(&self, id: ImportId) -> Option<Import> {
        let module = id.use_.lookup(self.db).container;
        self.scope(module).imports.get(&id).cloned()
    }

    fn glob_sources(&self, module: ModuleId) -> impl AsRef<[ModuleDefId]> {
        Rc::clone(&self.scope(module).globs)
    }
}

fn inactive_items(
    diagnostics: &[ra_ap_hir_def::nameres::diagnostics::DefDiagnostic],
) -> HashSet<ErasedAstId> {
    diagnostics
        .iter()
        .filter_map(|diagnostic| match &diagnostic.kind {
            DefDiagnosticKind::UnconfiguredCode { ast_id, .. } => Some(*ast_id),
            _ => None,
        })
        .collect()
}

fn collect_scope_imports(
    db: &database::Database,
    module: ModuleId,
    inactive: &HashSet<ErasedAstId>,
    imports: &mut BTreeMap<ImportId, Import>,
) {
    let data = &module.def_map(db)[module];
    // ItemScope retains origins of expanded imports. Source use items also
    // expose globs whose bindings were all shadowed or are still absent.
    let mut uses = HashSet::new();
    for (_, items) in data.scope.entries() {
        uses.extend(
            Namespace::ALL
                .into_iter()
                .filter_map(|ns| ns.binding(items)?.origin?.use_()),
        );
    }
    let source = data.definition_source(db);
    let items = match source.value {
        ModuleSource::SourceFile(file) => Some(file.items()),
        ModuleSource::Module(module) => module.item_list().map(|items| items.items()),
        ModuleSource::BlockExpr(_) => None,
    };
    let ids = source.file_id.ast_id_map(db);
    for item in items.into_iter().flatten() {
        if let ast::Item::Use(item) = item {
            let ast_id = ra_ap_hir::InFile::new(source.file_id, ids.ast_id(&item));
            if !inactive.contains(&ast_id.erase()) {
                uses.insert(
                    ItemLoc {
                        container: module,
                        id: ast_id,
                    }
                    .intern(db),
                );
            }
        }
    }
    for use_id in uses {
        collect_imports(db, module, use_id, imports);
    }
}

fn permits(db: &database::Database, actual: Visibility, requested: Visibility) -> bool {
    match (actual, requested) {
        (Visibility::Public, _) => true,
        // DefMap caps this binding at the explicit module restriction.
        // The path lookup has already checked visibility at the use site.
        (Visibility::Module(_, VisibilityExplicitness::Explicit), Visibility::Public) => true,
        (_, Visibility::Public) => false,
        (actual, Visibility::Module(module, _)) => module.resolver(db).is_visible(db, actual),
        (Visibility::PubCrate(owner), Visibility::PubCrate(requester)) => owner == requester,
        (Visibility::Module(..), Visibility::PubCrate(_)) => false,
    }
}

fn mod_path(spelling: &str) -> ModPath {
    let absolute = spelling.starts_with("::");
    let mut segments = spelling
        .trim_start_matches("::")
        .split("::")
        .map(str::trim)
        .peekable();
    let kind = if absolute {
        PathKind::Abs
    } else {
        match segments.peek().copied() {
            Some("crate") => {
                segments.next();
                PathKind::Crate
            }
            Some("self" | "super") => {
                let mut levels = u8::from(segments.next() == Some("super"));
                while segments.next_if_eq(&"super").is_some() {
                    levels = levels.saturating_add(1);
                }
                PathKind::Super(levels)
            }
            _ => PathKind::Plain,
        }
    };
    ModPath::from_segments(
        kind,
        segments
            .filter(|name| !name.is_empty())
            .map(|name| Name::new_root(super::canonical_identifier(name))),
    )
}

fn collect_imports(
    db: &database::Database,
    module: ModuleId,
    use_id: UseId,
    imports: &mut BTreeMap<ImportId, Import>,
) {
    let loc = use_id.lookup(db);
    let source = loc.id.to_node(db);
    let Some(tree) = source.use_tree() else {
        return;
    };
    if tree
        .syntax()
        .descendants()
        .any(|node| node.kind() == ra_ap_syntax::SyntaxKind::ERROR)
        || (tree.star_token().is_some() && tree.rename().is_some())
    {
        return;
    }
    let visibility = visibility_from_ast(db, module, loc.id.with_value(source.visibility()));
    let trees = use_id.child_source(db);
    let spans = loc.id.file_id.span_map(db);
    for (idx, tree) in trees.value.iter() {
        if tree.use_tree_list().is_some() {
            continue;
        }
        let glob = tree.star_token().is_some();
        let mut parts = tree
            .syntax()
            .ancestors()
            .filter_map(ast::UseTree::cast)
            .filter_map(|tree| tree.path())
            .collect::<Vec<_>>();
        let type_only = parts.len() > 1 && parts[0].syntax().text() == "self";
        if type_only {
            parts.remove(0);
        }
        let mut parts = parts.into_iter().rev();
        let mut lower =
            |part| ModPath::from_src(db, part, &mut |range| spans.span_for_range(range).ctx);
        let Some(mut path) = parts.next().and_then(&mut lower) else {
            continue;
        };
        for part in parts.filter_map(&mut lower) {
            if let (PathKind::Super(levels), PathKind::Super(more)) = (&mut path.kind, part.kind) {
                *levels = levels.saturating_add(more);
            }
            path.extend(part.segments().iter().cloned());
        }
        imports.insert(
            ImportId { use_: use_id, idx },
            Import {
                module,
                path,
                visibility,
                glob,
                type_only,
            },
        );
    }
}
