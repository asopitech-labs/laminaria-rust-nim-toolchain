use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::rc::Rc;

use ra_ap_base_db::Crate;
use ra_ap_hir::{
    AsAssocItem, AssocItem, AssocItemContainer, Function, GenericDef, GenericParam, HasVisibility,
    Impl, Local, ModPath, ModuleDef, PathResolution, Semantics, Type, TypeParam,
};
use ra_ap_hir_expand::{FileRange, InFile};
use ra_ap_syntax::{
    ast::{self, HasArgList, HasAttrs, HasGenericParams, HasName},
    AstNode, SyntaxNode,
};

use super::super::{
    canonical_identifier, database,
    resolution::{DemandLookup, LookupError},
    Namespace,
};
use super::{
    artifacts::{self, Demands, Root},
    incremental::{self, Origin, Replay},
    invalid, Analysis, ArtifactRoots, Dependency, DependencySet, Diagnostic, DiagnosticKind,
    Metrics, OwnedCrate, RejectedDemand, SelectedDeclaration, TARGET,
};
use crate::monomorphization::{
    AdmissionOutcome, InstantiationKey, InstantiationRequest, MonomorphizationWorklist,
};
use crate::rust_frontend::{generics::instance_symbol, item_graph::RustItemFact, RustItemGraph};
use crate::types::{
    CollectionOp, Expr, FnFact, FnId, FnSignature, ForeignFunction, LibraryOp, LocalId, Program,
    Provenance, SourceLanguage, SourceSpan, Stmt, ValueType,
};

struct Demand<'db> {
    function: Function,
    declaration: SelectedDeclaration,
    symbol: String,
    signature: FnSignature,
    arguments: BTreeMap<String, Type<'db>>,
}

pub(super) fn source_provenance(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    crates: &BTreeMap<&str, &OwnedCrate>,
    syntax: &SyntaxNode,
) -> io::Result<Provenance> {
    let range = sem
        .original_range_opt(syntax)
        .or_else(|| {
            sem.hir_file_for(syntax)
                .is_macro()
                .then(|| sem.original_range(syntax))
        })
        .ok_or_else(|| invalid("source span unavailable"))?;
    file_provenance(closure, crates, range)
}

fn file_provenance(
    closure: &database::Closure<'_>,
    crates: &BTreeMap<&str, &OwnedCrate>,
    range: FileRange,
) -> io::Result<Provenance> {
    let file = closure
        .files
        .iter()
        .find(|file| file.id.file_id(&closure.db) == range.file_id.file_id(&closure.db))
        .ok_or_else(|| invalid("source span left the closure"))?;
    let content = &crates[file.crate_key].files[file.path];
    Ok(Provenance {
        source_file: std::path::Path::new(file.crate_key).join(file.path),
        span: SourceSpan {
            start: incremental::position(content, usize::from(range.range.start()))?,
            end: incremental::position(content, usize::from(range.range.end()))?,
        },
        language: SourceLanguage::Rust,
    })
}

struct PreparedBody<'db> {
    block: ast::BlockExpr,
    declaration: String,
    parameters: Vec<String>,
    bindings: HashMap<Local<'db>, Place>,
    reads: DependencySet,
    tokens: Vec<u8>,
    provenance: Provenance,
    direct: bool,
    named_template: bool,
    inference_valid: bool,
}

struct Lowerer<'a, 'db> {
    sem: &'a Semantics<'db, database::Database>,
    db: &'db database::Database,
    lookups: DemandLookup<'db>,
    closure: &'a database::Closure<'db>,
    crates: &'a BTreeMap<&'db str, &'db OwnedCrate>,
    program: Program,
    facts: Vec<RustItemFact>,
    origins: BTreeMap<String, Origin>,
    replay: Option<&'a Replay<'a>>,
    pending: VecDeque<Demand<'db>>,
    generic_pending: BTreeMap<InstantiationKey, Demand<'db>>,
    instances: BTreeMap<String, InstantiationKey>,
    scheduled: BTreeSet<String>,
    definitions: BTreeMap<String, (Function, FnSignature)>,
    prepared: HashMap<Function, Rc<PreparedBody<'db>>>,
    metrics: &'a mut Metrics,
    worklist: MonomorphizationWorklist,
    requests: Vec<InstantiationRequest>,
}

pub(super) fn lower<'a, 'db>(
    sem: &'a Semantics<'db, database::Database>,
    closure: &'db database::Closure<'db>,
    crates: &'a BTreeMap<&'db str, &'db OwnedCrate>,
    demands: Demands,
    replay: Option<&'a Replay<'a>>,
    metrics: &'a mut Metrics,
) -> io::Result<Analysis> {
    let db = &closure.db;
    let mut this = Lowerer {
        sem,
        db,
        lookups: DemandLookup::new(db),
        closure,
        crates,
        program: Program::default(),
        pending: Default::default(),
        generic_pending: Default::default(),
        instances: Default::default(),
        scheduled: Default::default(),
        definitions: Default::default(),
        prepared: Default::default(),
        metrics,
        worklist: MonomorphizationWorklist::new(),
        facts: Vec::new(),
        origins: BTreeMap::new(),
        replay,
        requests: Vec::new(),
    };
    let mut artifacts = BTreeMap::new();
    let mut cached_roots = BTreeSet::new();
    // Seed all requested outputs before running either body queue. The same
    // canonical definition can be a root of several artifacts.
    for (artifact, (kind, roots)) in demands {
        let mut exports = BTreeMap::new();
        for (native_name, root) in roots {
            let function = match root {
                Root::Fresh(function) => function,
                Root::Cached(symbol) => {
                    cached_roots.insert(symbol.clone());
                    this.metrics.reused_roots += 1;
                    exports.insert(native_name, symbol);
                    continue;
                }
            };
            this.metrics.resolved_roots += 1;
            let declaration = this.declaration(function, None)?;
            let symbol = declaration.id.clone();
            let parameter_count = if let Some((owner, signature)) = this.definitions.get(&symbol) {
                if *owner != function {
                    return Err(invalid(format!("multiple typed producers of {symbol}")));
                }
                signature.params.len()
            } else {
                let signature = this.signature(
                    function
                        .params_without_self(db)
                        .into_iter()
                        .map(|param| param.ty().clone()),
                    function.ret_type(db),
                )?;
                if !native_signature(&signature) {
                    return Err(invalid(format!(
                        "unsupported native artifact ABI for {symbol}"
                    )));
                }
                let syntax = sem
                    .source(function)
                    .ok_or_else(|| invalid("artifact root has no source"))?
                    .value;
                if syntax.generic_param_list().is_some() {
                    return Err(invalid(format!(
                        "artifact root requires a non-generic function: {symbol}"
                    )));
                }
                if syntax.attrs().any(|attr| {
                    attr.meta().is_some_and(|meta| {
                        meta.path()
                            .and_then(|path| path.segment())
                            .and_then(|segment| segment.name_ref())
                            .is_some_and(|name| {
                                matches!(
                                    name.text(),
                                    "unsafe" | "no_mangle" | "export_name" | "link_section"
                                )
                            })
                    })
                }) {
                    return Err(invalid(format!(
                        "artifact root has unsupported native linkage attributes: {symbol}"
                    )));
                }
                let parameter_count = signature.params.len();
                this.scheduled.insert(symbol.clone());
                this.definitions
                    .insert(symbol.clone(), (function, signature.clone()));
                this.pending.push_back(Demand {
                    function,
                    declaration,
                    symbol: symbol.clone(),
                    signature,
                    arguments: BTreeMap::new(),
                });
                parameter_count
            };
            if kind.is_executable() && parameter_count != 0 {
                return Err(invalid("executable entry must have no parameters"));
            }
            exports.insert(native_name, symbol);
        }
        artifacts.insert(artifact, ArtifactRoots { kind, exports });
    }
    for symbol in cached_roots {
        let signature = replay
            .expect("cached root has replay")
            .signature(&symbol)
            .ok_or_else(|| invalid(format!("missing cached root {symbol}")))?;
        this.replay_body(&symbol, &signature, None)?;
    }
    loop {
        if let Some(demand) = this.pending.pop_front() {
            this.body(demand)?;
        } else if let Some(request) = this.worklist.pop_pending() {
            let demand = this
                .generic_pending
                .remove(&request.key)
                .ok_or_else(|| invalid("A7 demand has no body projection"))?;
            this.body(demand)?;
            this.worklist.mark_visited(&request.key);
        } else {
            break;
        }
    }
    let started = std::time::Instant::now();
    let diagnostics = this.name_diagnostics();
    this.metrics.name_tables += started.elapsed();
    let graph =
        RustItemGraph::from_typed_bodies(this.program, this.instances, this.requests, this.facts)?;
    Ok(Analysis {
        graph,
        artifacts,
        origins: this.origins,
        diagnostics,
        effective: BTreeMap::new(),
    })
}

fn native_signature(signature: &FnSignature) -> bool {
    signature
        .params
        .iter()
        .all(|param| *param == ValueType::I32)
        && matches!(signature.result, ValueType::I32 | ValueType::Unit)
}

impl<'db> Lowerer<'_, 'db> {
    fn path(&self, def: ModuleDef) -> io::Result<String> {
        artifacts::canonical_path(self.closure, def)
    }

    fn declaration(
        &self,
        function: Function,
        selected_impl: Option<Impl>,
    ) -> io::Result<SelectedDeclaration> {
        let crate_key = |module: ra_ap_hir::Module| {
            self.closure.keys[&Crate::from(module.krate(self.db))].to_owned()
        };
        let owner = crate_key(function.module(self.db));
        let container = function
            .as_assoc_item(self.db)
            .map(|item| item.container(self.db));
        let implementation = match container {
            Some(AssocItemContainer::Impl(implementation)) => Some(implementation),
            Some(AssocItemContainer::Trait(_)) => {
                Some(selected_impl.ok_or_else(|| invalid("default method has no selected impl"))?)
            }
            None => None,
        };
        let implementation_owner = implementation.map(|item| crate_key(item.module(self.db)));
        let id = if let Some(implementation) = implementation {
            let module = self.path(ModuleDef::Module(implementation.module(self.db)))?;
            let generics = GenericDef::Impl(implementation).params(self.db);
            if generics
                .iter()
                .any(|param| matches!(param, GenericParam::ConstParam(_)))
            {
                return Err(invalid(
                    "impl const parameters require a projected substitution",
                ));
            }
            let receiver = self.type_identity(&implementation.self_ty(self.db), &|param| {
                generics
                    .iter()
                    .position(|declared| *declared == GenericParam::TypeParam(param))
                    .map(|slot| format!("${slot}"))
                    .ok_or_else(|| invalid("type parameter is outside the selected impl"))
            })?;
            let name = function.name(self.db);
            let name = canonical_identifier(name.as_str());
            match container {
                Some(AssocItemContainer::Trait(trait_)) => {
                    let trait_id = self.path(ModuleDef::Trait(trait_))?;
                    format!("{module}::impl<{trait_id} for {receiver}>::default::{name}")
                }
                _ => match implementation.trait_(self.db) {
                    Some(trait_) => {
                        let trait_id = self.path(ModuleDef::Trait(trait_))?;
                        format!("{module}::impl<{trait_id} for {receiver}>::override::{name}")
                    }
                    None => format!("{module}::impl<{receiver}>::{name}"),
                },
            }
        } else {
            self.path(ModuleDef::Function(function))?
        };
        Ok(SelectedDeclaration {
            id,
            owner,
            implementation_owner,
        })
    }

    fn identity(&self, ty: &Type<'db>) -> io::Result<String> {
        self.identity_with(ty, &BTreeMap::new())
    }

    fn identity_with(
        &self,
        ty: &Type<'db>,
        arguments: &BTreeMap<String, Type<'db>>,
    ) -> io::Result<String> {
        self.type_identity(ty, &|param| {
            let ty = arguments
                .get(param.name(self.db).as_str())
                .ok_or_else(|| invalid("unsubstituted type argument"))?;
            self.identity(ty)
        })
    }

    fn type_identity(
        &self,
        ty: &Type<'db>,
        parameter: &impl Fn(TypeParam) -> io::Result<String>,
    ) -> io::Result<String> {
        if let Some(param) = ty.as_type_param(self.db) {
            return parameter(param);
        }
        if let Some(builtin) = ty.as_builtin() {
            return Ok(builtin.name().as_str().into());
        }
        if ty.is_unit() {
            return Ok("()".into());
        }
        if let Some((adt, type_arguments)) = ty.as_adt_with_args() {
            let head = self.path(ModuleDef::Adt(adt))?;
            let args = type_arguments
                .into_iter()
                .map(|argument| {
                    self.type_identity(
                        &argument.ok_or_else(|| invalid("missing type argument"))?,
                        parameter,
                    )
                })
                .collect::<io::Result<Vec<_>>>()?;
            return Ok(if args.is_empty() {
                head
            } else {
                format!("{head}<{}>", args.join(","))
            });
        }
        if let Some((inner, mutability)) = ty.as_reference() {
            return Ok(format!(
                "&{}{}",
                if mutability.is_mut() { "mut " } else { "" },
                self.type_identity(&inner, parameter)?
            ));
        }
        let tuple = ty.tuple_fields(self.db);
        if !tuple.is_empty() {
            let fields = tuple
                .iter()
                .map(|field| self.type_identity(field, parameter))
                .collect::<io::Result<Vec<_>>>()?;
            return Ok(format!("({},)", fields.join(",")));
        }
        if let Some((element, length)) = ty.as_array(self.db) {
            return Ok(format!(
                "[{};{length}]",
                self.type_identity(&element, parameter)?
            ));
        }
        if let Some(element) = ty.as_slice() {
            return Ok(format!("[{}]", self.type_identity(&element, parameter)?));
        }
        Err(invalid("type has no supported concrete identity"))
    }

    fn head(&self, ty: &Type<'db>) -> io::Result<String> {
        if let Some(adt) = ty.as_adt() {
            return self.path(ModuleDef::Adt(adt));
        }
        self.identity(ty)
    }

    fn value_type(&mut self, ty: &Type<'db>) -> io::Result<ValueType> {
        if let Some(abi) = super::revalidate::scalar_type(ty) {
            return Ok(abi);
        }
        if let Some(builtin) = ty.as_builtin() {
            let name = builtin.name();
            return Err(invalid(format!(
                "unsupported builtin ABI {}",
                name.as_str()
            )));
        }
        if ty.as_dyn_trait().is_some() {
            return Err(invalid("dyn dispatch requires an owned vtable"));
        }
        if let Some((inner, mutability)) = ty.as_reference() {
            if mutability.is_mut() {
                return Err(invalid("mutable-reference ABI is outside typed A6"));
            }
            return Ok(ValueType::Ref {
                target: Box::new(self.value_type(&inner)?),
                mutable: false,
            });
        }
        if matches!(ty.as_adt(), Some(ra_ap_hir::Adt::Struct(_)))
            && ty
                .layout(self.db)
                .is_ok_and(|layout| layout.size() == 0 && layout.align() == 1)
            && ty.drop_glue(self.db) == ra_ap_hir::DropGlue::None
        {
            let id = self.identity(ty)?;
            self.program.layouts.structs.entry(id.clone()).or_default();
            return Ok(ValueType::Struct(id));
        }
        Err(invalid(
            "type is outside the admitted scalar and zero-sized ABI",
        ))
    }

    fn signature(
        &mut self,
        params: impl IntoIterator<Item = Type<'db>>,
        result: Type<'db>,
    ) -> io::Result<FnSignature> {
        Ok(FnSignature {
            params: params
                .into_iter()
                .map(|ty| self.value_type(&ty))
                .collect::<io::Result<_>>()?,
            result: self.value_type(&result)?,
        })
    }

    fn symbol(
        &mut self,
        work: &Demand<'db>,
        function: Function,
        declaration: SelectedDeclaration,
        arguments: BTreeMap<String, Type<'db>>,
        type_ids: Vec<String>,
        signature: FnSignature,
    ) -> io::Result<String> {
        let krate = Crate::from(function.module(self.db).krate(self.db));
        let features = &self.crates[self.closure.keys[&krate]]
            .configuration
            .features;
        let instance = (!type_ids.is_empty()).then(|| InstantiationKey {
            declaration_id: declaration.id.clone(),
            type_arguments: type_ids,
            const_generic_values: Vec::new(),
            abi_target: TARGET.into(),
            enabled_features: features.iter().cloned().collect(),
        });
        let symbol = instance
            .as_ref()
            .map_or_else(|| declaration.id.clone(), instance_symbol);
        if self
            .definitions
            .get(&symbol)
            .is_some_and(|(previous, abi)| *previous != function || *abi != signature)
        {
            return Err(invalid(format!("multiple typed producers of {symbol}")));
        }
        self.definitions
            .entry(symbol.clone())
            .or_insert_with(|| (function, signature.clone()));
        let demand = Demand {
            function,
            declaration,
            symbol: symbol.clone(),
            signature,
            arguments,
        };
        if let Some(key) = instance {
            let request = InstantiationRequest {
                key: key.clone(),
                requesting_declaration: work.symbol.clone(),
            };
            if self.worklist.admit(request.clone()) == AdmissionOutcome::NewlyQueued {
                self.instances.insert(symbol.clone(), key.clone());
                self.generic_pending.insert(key, demand);
            }
            self.requests.push(request);
        } else if self.scheduled.insert(symbol.clone()) {
            self.pending.push_back(demand);
        }
        Ok(symbol)
    }

    fn provenance(&self, syntax: &SyntaxNode) -> io::Result<Provenance> {
        source_provenance(self.closure, self.sem, self.crates, syntax)
    }

    fn file_provenance(&self, range: FileRange) -> io::Result<Provenance> {
        file_provenance(self.closure, self.crates, range)
    }

    fn name_diagnostics(&mut self) -> Vec<Diagnostic> {
        use ra_ap_hir_def::nameres::{crate_def_map, diagnostics::DefDiagnosticKind};
        let mut diagnostics = self
            .replay
            .map_or_else(Vec::new, |replay| replay.diagnostics().cloned().collect());
        let mut scopes: Vec<_> = self.closure.keys.iter().collect();
        scopes.sort_by_key(|(_, owner)| **owner);
        for (&krate, &owner) in scopes {
            if self
                .replay
                .is_some_and(|replay| !replay.query_name_table(owner))
            {
                continue;
            }
            self.metrics.name_scopes += 1;
            for diagnostic in crate_def_map(self.db, krate).diagnostics() {
                let (kind, node) = match &diagnostic.kind {
                    DefDiagnosticKind::UnresolvedExternCrate { ast } => (
                        DiagnosticKind::UnresolvedExternCrate,
                        InFile::new(ast.file_id, ast.to_ptr(self.db))
                            .to_node(self.db)
                            .syntax()
                            .clone(),
                    ),
                    DefDiagnosticKind::UnresolvedImport { id, index } => (
                        DiagnosticKind::UnresolvedImport,
                        ra_ap_hir_def::src::use_tree_to_ast(self.db, *id, *index)
                            .syntax()
                            .clone(),
                    ),
                    _ => continue,
                };
                let file_id = match diagnostic.kind {
                    DefDiagnosticKind::UnresolvedExternCrate { ast } => ast.file_id,
                    DefDiagnosticKind::UnresolvedImport { id, .. } => id.file_id,
                    _ => unreachable!("only name diagnostics"),
                };
                let location = InFile::new(file_id, &node)
                    .original_file_range_opt(self.db)
                    .and_then(|(range, _)| self.file_provenance(range).ok());
                diagnostics.push(Diagnostic {
                    owner: owner.into(),
                    kind,
                    text: node.text().to_string(),
                    location,
                });
            }
        }
        diagnostics.sort_by(|a, b| a.owner.cmp(&b.owner));
        diagnostics
    }

    fn replay_body(
        &mut self,
        name: &str,
        signature: &FnSignature,
        selected: Option<&SelectedDeclaration>,
    ) -> io::Result<bool> {
        let Some(replay) = self.replay else {
            return Ok(false);
        };
        let mut pending = vec![name.to_owned()];
        while let Some(symbol) = pending.pop() {
            if self.program.functions.contains_key(&symbol) {
                continue;
            }
            let Some(item) = replay.item(&symbol)? else {
                if symbol == name {
                    return Ok(false);
                }
                if self.scheduled.insert(symbol.clone()) {
                    let (function, signature, arguments) =
                        if let Some((key, signature, recorded)) = replay.builtin_demand(&symbol) {
                            let function = artifacts::function(self.closure, &key.declaration_id)?;
                            let arguments = recorded
                                .iter()
                                .map(|(parameter, name)| {
                                    let ty = super::revalidate::builtin_argument(name).ok_or_else(
                                        || invalid("unknown owned builtin type argument"),
                                    )?;
                                    Ok((parameter.clone(), ty.ty(self.db)))
                                })
                                .collect::<io::Result<_>>()?;
                            self.instances.insert(symbol.clone(), key);
                            (function, signature, arguments)
                        } else {
                            let function = artifacts::function(self.closure, &symbol)?;
                            let signature = self.signature(
                                function
                                    .params_without_self(self.db)
                                    .into_iter()
                                    .map(|param| param.ty().clone()),
                                function.ret_type(self.db),
                            )?;
                            (function, signature, BTreeMap::new())
                        };
                    self.definitions
                        .insert(symbol.clone(), (function, signature.clone()));
                    self.pending.push_back(Demand {
                        function,
                        declaration: self.declaration(function, None)?,
                        symbol,
                        signature,
                        arguments,
                    });
                }
                continue;
            };
            if symbol == name {
                if selected.is_some_and(|selected| selected != &item.origin.declaration) {
                    return Ok(false);
                }
                if item.body.signature() != *signature {
                    return Err(invalid(format!("replayed ABI disagrees for {symbol}")));
                }
            }
            for ty in item.layouts {
                self.program
                    .layouts
                    .include(&ty, replay.layouts())
                    .map_err(invalid)?;
            }
            self.scheduled.insert(symbol.clone());
            if let Some(instance) = item.instance {
                self.instances.insert(symbol.clone(), instance);
            }
            self.requests.extend(item.requests);
            self.origins.insert(symbol.clone(), item.origin);
            self.facts.push(RustItemFact {
                kind: "typed-observations",
                declaration: symbol.clone(),
                payload: item.observations,
            });
            if replay.projected(&symbol) {
                self.metrics.projected_bodies.push(symbol);
            } else {
                self.metrics.reused_bodies.push(symbol);
            }
            self.program.insert(item.body);
            pending.extend(item.callees);
        }
        Ok(true)
    }

    fn prepare_body(&mut self, demand: &Demand<'db>) -> io::Result<PreparedBody<'db>> {
        let id = demand.function;
        let symbol = &demand.symbol;
        // Different concrete impls may use the same source default. Keep the
        // prepared A6 declaration shared; the demand owns the concrete A7 key.
        let declaration = match id
            .as_assoc_item(self.db)
            .map(|item| item.container(self.db))
        {
            Some(AssocItemContainer::Trait(trait_)) => format!(
                "{}::{}",
                self.path(ModuleDef::Trait(trait_))?,
                canonical_identifier(id.name(self.db).as_str()),
            ),
            _ => demand.declaration.id.clone(),
        };
        let source = self
            .sem
            .source(id)
            .ok_or_else(|| invalid(format!("body source unavailable: {symbol}")))?;
        let named = !source.file_id.is_macro()
            && id.as_assoc_item(self.db).is_none()
            && artifacts::function(self.closure, &demand.declaration.id)
                .is_ok_and(|found| found == id);
        let direct = named && symbol == &demand.declaration.id;
        let syntax = source.value;
        if id.is_unsafe(self.db)
            || id.is_async(self.db)
            || syntax.abi().is_some()
            || syntax.generic_param_list().is_some_and(|list| {
                list.generic_params()
                    .any(|param| matches!(param, ast::GenericParam::ConstParam(_)))
            })
        {
            return Err(invalid(format!("unsupported qualifiers on {symbol}")));
        }
        if !unconstrained_generics(&syntax) {
            return Err(invalid(format!(
                "generic bounds require a proven substitution: {symbol}"
            )));
        }
        let body_id = ra_ap_hir_def::FunctionId::try_from(id)
            .map_err(|_| invalid("body is supplied by an unsupported compiler builtin"))?;
        let inference = ra_ap_hir_ty::InferenceResult::of(self.db, body_id);
        let mut bindings = HashMap::new();
        let mut names = Vec::new();
        let params = syntax
            .param_list()
            .ok_or_else(|| invalid("missing parameter list"))?;
        if params.self_param().is_some() {
            names.push("self".into());
        }
        for param in params.params() {
            let Some(ast::Pat::IdentPat(pattern)) = param.pat() else {
                return Err(invalid(
                    "only simple typed parameter bindings are supported",
                ));
            };
            let (local, name) = self.binding(&pattern)?;
            bindings.insert(local, Place::Param(names.len()));
            names.push(name);
        }
        let mut reads = DependencySet::default();
        let tokens = super::reads::source_tokens(syntax.syntax())?;
        let krate = Crate::from(id.module(self.db).krate(self.db));
        let source = self.crates[self.closure.keys[&krate]];
        let cfg = source.settings()?.cfg;
        for predicate in syntax
            .syntax()
            .descendants()
            .filter_map(ast::CfgPredicate::cast)
        {
            if predicate
                .syntax()
                .parent()
                .and_then(ast::Meta::cast)
                .is_none()
            {
                continue;
            }
            read_cfg(
                &mut reads,
                source,
                &cfg,
                &ra_ap_cfg::CfgExpr::parse_from_ast(predicate),
            );
        }
        let provenance = self.provenance(syntax.syntax())?;
        if let Ok(path) = provenance.source_file.strip_prefix(&source.key) {
            if let Some(generated) = path.to_str().filter(|path| path.starts_with("$out/")) {
                reads.record(
                    Dependency::Generated {
                        owner: source.key.clone(),
                        path: generated.into(),
                    },
                    source.files.get(generated).map(|text| text.as_bytes()),
                );
                reads.record(
                    Dependency::Environment {
                        owner: source.key.clone(),
                        name: "OUT_DIR".into(),
                    },
                    Some(b"$out"),
                );
            }
        }
        let block = syntax
            .body()
            .ok_or_else(|| invalid(format!("missing body: {symbol}")))?;
        let named_template = named && !direct;
        self.metrics.prepared_bodies.push(declaration.clone());
        Ok(PreparedBody {
            block,
            declaration,
            parameters: names,
            bindings,
            reads,
            tokens,
            provenance,
            direct,
            named_template,
            inference_valid: !inference.has_errors
                && !inference.has_type_mismatches()
                && inference.diagnostics().is_empty(),
        })
    }

    fn body(&mut self, demand: Demand<'db>) -> io::Result<()> {
        if self.program.functions.contains_key(&demand.symbol)
            || self.replay_body(&demand.symbol, &demand.signature, Some(&demand.declaration))?
        {
            return Ok(());
        }
        if matches!(demand.signature.result, ValueType::Ref { .. }) {
            return Err(invalid(format!(
                "unsupported return ABI on {}",
                demand.symbol
            )));
        }
        let prepared = if let Some(body) = self.prepared.get(&demand.function) {
            body.clone()
        } else {
            // RA query IDs and the source map stay in this one closure's DB.
            // Concrete A7 demands only instantiate this prepared declaration.
            let body = Rc::new(self.prepare_body(&demand)?);
            self.prepared.insert(demand.function, body.clone());
            body
        };
        if prepared.parameters.len() != demand.signature.params.len() {
            return Err(invalid("inferred ABI has wrong arity"));
        }
        let mut bindings = prepared.bindings.clone();
        let mut reads = prepared.reads.clone();
        reads.record(
            Dependency::Tokens(prepared.declaration.clone()),
            Some(&prepared.tokens),
        );
        let body = match self.block(&demand, &prepared.block, &mut bindings, &mut reads) {
            Ok(body) => body,
            Err(cause) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    RejectedDemand {
                        symbol: demand.symbol,
                        reads,
                        cause,
                    },
                ))
            }
        };
        if !prepared.inference_valid {
            return Err(invalid(format!(
                "{}: invalid inference result",
                demand.symbol
            )));
        }
        let fact = FnFact {
            name: demand.symbol.clone(),
            params: prepared
                .parameters
                .iter()
                .cloned()
                .zip(demand.signature.params)
                .collect(),
            return_type: demand.signature.result,
            body,
            provenance: prepared.provenance.clone(),
        };
        let builtin_arguments = if prepared.named_template && !demand.arguments.is_empty() {
            demand
                .arguments
                .iter()
                .map(|(parameter, ty)| {
                    let name = ty.as_builtin()?.name().as_str().to_owned();
                    super::revalidate::builtin_argument(&name)?;
                    Some((parameter.clone(), name))
                })
                .collect()
        } else {
            None
        };
        self.origins.insert(
            demand.symbol.clone(),
            incremental::origin(
                demand.declaration,
                &prepared.provenance.source_file,
                prepared.direct,
                builtin_arguments,
                !reads.reusable(),
            ),
        );
        if self.instances.contains_key(&demand.symbol) {
            self.metrics
                .monomorphized_bodies
                .push(demand.symbol.clone());
        }
        self.metrics.projected_bodies.push(demand.symbol.clone());
        self.facts.push(RustItemFact {
            kind: "typed-observations",
            declaration: demand.symbol,
            payload: reads.encode()?,
        });
        self.program.insert(fact);
        Ok(())
    }

    fn binding(&self, pattern: &ast::IdentPat) -> io::Result<(Local<'db>, String)> {
        if pattern.ref_token().is_some() || pattern.mut_token().is_some() || pattern.pat().is_some()
        {
            return Err(invalid("reference, mutable or nested binding"));
        }
        let local = self
            .sem
            .to_def(pattern)
            .ok_or_else(|| invalid("unresolved binding"))?;
        let name = pattern
            .name()
            .ok_or_else(|| invalid("binding lacks name"))?
            .text()
            .to_string();
        Ok((local, name))
    }

    fn block(
        &mut self,
        work: &Demand<'db>,
        block: &ast::BlockExpr,
        bindings: &mut HashMap<Local<'db>, Place>,
        reads: &mut DependencySet,
    ) -> io::Result<Stmt> {
        let list = block
            .stmt_list()
            .ok_or_else(|| invalid("missing statement list"))?;
        let mut prefix = Vec::new();
        for statement in list.statements() {
            let ast::Stmt::LetStmt(let_) = statement else {
                return Err(invalid("only immutable let statements are supported"));
            };
            let Some(ast::Pat::IdentPat(pattern)) = let_.pat() else {
                return Err(invalid("only simple let bindings are supported"));
            };
            let (local, _) = self.binding(&pattern)?;
            let id = LocalId(u32::try_from(bindings.len()).map_err(invalid)?);
            let value = let_
                .initializer()
                .ok_or_else(|| invalid("let binding lacks initializer"))?;
            let value = self.expression(work, &value, bindings, reads)?;
            bindings.insert(local, Place::Local(id));
            prefix.push((id, value, self.provenance(let_.syntax())?));
        }
        let provenance = self.provenance(block.syntax())?;
        let mut result = match list.tail_expr() {
            Some(ast::Expr::IfExpr(if_)) => Stmt::If {
                cond: self.expression(
                    work,
                    &if_.condition()
                        .ok_or_else(|| invalid("if lacks condition"))?,
                    bindings,
                    reads,
                )?,
                then: Box::new(
                    self.block(
                        work,
                        &if_.then_branch()
                            .ok_or_else(|| invalid("if lacks branch"))?,
                        &mut bindings.clone(),
                        reads,
                    )?,
                ),
                els: Box::new(match if_.else_branch() {
                    Some(ast::ElseBranch::Block(block)) => {
                        self.block(work, &block, &mut bindings.clone(), reads)?
                    }
                    _ => return Err(invalid("typed if requires an else block")),
                }),
                provenance,
            },
            Some(value) => {
                Stmt::Return(self.expression(work, &value, bindings, reads)?, provenance)
            }
            None if work.signature.result == ValueType::Unit => Stmt::ReturnUnit(provenance),
            None => return Err(invalid("missing tail expression")),
        };
        for (local, value, provenance) in prefix.into_iter().rev() {
            result = Stmt::Let {
                local,
                value,
                body: Box::new(result),
                provenance,
            };
        }
        Ok(result)
    }

    fn expression(
        &mut self,
        work: &Demand<'db>,
        expression: &ast::Expr,
        bindings: &HashMap<Local<'db>, Place>,
        reads: &mut DependencySet,
    ) -> io::Result<Expr> {
        let p = self.provenance(expression.syntax())?;
        if let ast::Expr::MethodCallExpr(call) = expression {
            let receiver = call
                .receiver()
                .ok_or_else(|| invalid("method lacks receiver"))?;
            let ty = self.expr_type(work, &receiver)?;
            let callable = self.sem.resolve_method_call_as_callable(call);
            let (function, declaration, type_ids) = self.dispatch(
                call,
                &ty,
                callable.as_ref().and_then(|c| c.as_function()),
                reads,
            )?;
            reads.record(Dependency::Selected(declaration.clone()), Some(b"selected"));
            let callable = callable.ok_or_else(|| invalid("unresolved method signature"))?;
            let receiver_param = callable
                .receiver_param(self.db)
                .ok_or_else(|| invalid("method lacks receiver parameter"))?
                .1;
            let signature = self.signature(
                std::iter::once(receiver_param.clone()).chain(
                    callable
                        .params(self.db)
                        .into_iter()
                        .map(|param| param.ty().clone()),
                ),
                callable.return_type(self.db),
            )?;
            let first = if receiver_param.as_reference().is_some() && ty.as_reference().is_none() {
                let ast::Expr::PathExpr(path) = &receiver else {
                    return Err(invalid("auto-borrow of a temporary"));
                };
                let path = path
                    .path()
                    .ok_or_else(|| invalid("missing receiver path"))?;
                let (resolved, _) = self.resolve_path(work, &path, reads)?;
                let PathResolution::Local(local) = resolved else {
                    return Err(invalid("auto-borrow requires a local place"));
                };
                let place = place_expression(bindings.get(&local), p.clone())?;
                Expr::Borrow(Box::new(place), false, p.clone())
            } else {
                self.expression(work, &receiver, bindings, reads)?
            };
            let mut lowered = vec![first];
            for argument in call
                .arg_list()
                .ok_or_else(|| invalid("missing method arguments"))?
                .args()
            {
                lowered.push(self.expression(work, &argument, bindings, reads)?);
            }
            let symbol = self.symbol(
                work,
                function,
                declaration,
                BTreeMap::new(),
                type_ids,
                signature,
            )?;
            return Ok(Expr::Call(FnId(symbol), lowered, p));
        }
        match expression {
            ast::Expr::Literal(literal) => match literal.kind() {
                ast::LiteralKind::Bool(value) => Ok(Expr::BoolLit(value, p)),
                ast::LiteralKind::IntNumber(value) => {
                    let ty = self.expr_type(work, expression)?;
                    let width = self
                        .value_type(&ty)?
                        .integer()
                        .ok_or_else(|| invalid("invalid literal type"))?;
                    let value = value.value().map_err(invalid)?;
                    if value > width.max() {
                        return Err(invalid("integer literal is out of range"));
                    }
                    let value = u64::try_from(value).map_err(invalid)?;
                    Ok(Expr::IntLit(value as i64, width, p))
                }
                _ => Err(invalid("unsupported literal")),
            },
            ast::Expr::PathExpr(path) => {
                let path = path
                    .path()
                    .ok_or_else(|| invalid("missing expression path"))?;
                let resolved = self.resolve_path(work, &path, reads)?;
                let ty = self.expr_type(work, expression)?;
                match resolved.0 {
                    PathResolution::Local(local)
                        if ty.as_builtin().is_some()
                            || ty.is_unit()
                            || ty.as_reference().is_some()
                            || ty.is_copy(self.db) =>
                    {
                        place_expression(bindings.get(&local), p)
                    }
                    PathResolution::Local(_) => {
                        Err(invalid("cannot move a non-Copy binding in typed A6"))
                    }
                    PathResolution::Def(ModuleDef::Adt(ra_ap_hir::Adt::Struct(s)))
                        if s.fields(self.db).is_empty() =>
                    {
                        let ValueType::Struct(id) = self.value_type(&ty)? else {
                            return Err(invalid("unsupported unit struct"));
                        };
                        Ok(Expr::Struct(id, Vec::new(), p))
                    }
                    _ => Err(invalid("unsupported path expression")),
                }
            }
            ast::Expr::RecordExpr(record) => {
                let ty = self.expr_type(work, expression)?;
                self.zero_record(record, &ty, &work.arguments, p)
            }
            ast::Expr::TupleExpr(tuple) if tuple.fields().next().is_none() => Ok(Expr::Unit(p)),
            ast::Expr::ParenExpr(paren) => self.expression(
                work,
                &paren.expr().ok_or_else(|| invalid("empty parentheses"))?,
                bindings,
                reads,
            ),
            ast::Expr::CallExpr(call) => {
                let Some(ast::Expr::PathExpr(callee)) = call.expr() else {
                    return Err(invalid("only declared direct calls are supported"));
                };
                let path = callee
                    .path()
                    .ok_or_else(|| invalid("missing callee path"))?;
                let (resolved, substitution) = self.resolve_path(work, &path, reads)?;
                let PathResolution::Def(ModuleDef::Function(function)) = resolved else {
                    return Err(invalid("call did not resolve to a function declaration"));
                };
                if !function.is_visible_from(self.db, work.function.module(self.db)) {
                    return Err(invalid("call targets a private function"));
                }
                let callee = ast::Expr::PathExpr(callee);
                let callable = self
                    .sem
                    .resolve_expr_as_callable(&callee)
                    .ok_or_else(|| invalid("missing callable signature"))?;
                let signature = self.signature(
                    callable
                        .params(self.db)
                        .into_iter()
                        .map(|param| param.ty().clone()),
                    callable.return_type(self.db),
                )?;
                let mut lowered = Vec::new();
                for argument in call
                    .arg_list()
                    .ok_or_else(|| invalid("missing call arguments"))?
                    .args()
                {
                    lowered.push(self.expression(work, &argument, bindings, reads)?);
                }
                if let Some(source) = self.sem.source(function) {
                    let syntax = source.value;
                    if let Some(block) =
                        syntax.syntax().ancestors().find_map(ast::ExternBlock::cast)
                    {
                        let c_abi = block
                            .abi()
                            .and_then(|abi| abi.string_token())
                            .is_some_and(|token| token.text() == "\"C\"");
                        if !c_abi
                            || function.is_unsafe(self.db)
                            || !native_signature(&signature)
                            || syntax.attrs().next().is_some()
                            || block.attrs().next().is_some()
                            || syntax.param_list().is_some_and(|params| {
                                params
                                    .params()
                                    .any(|param| param.dotdotdot_token().is_some())
                            })
                        {
                            return Err(invalid("expected a safe scalar extern C declaration"));
                        }
                        return Ok(Expr::Collection(
                            CollectionOp::Library(LibraryOp::ForeignCall(ForeignFunction {
                                symbol: function.name(self.db).as_str().into(),
                                signature,
                            })),
                            lowered,
                            p,
                        ));
                    }
                }
                let type_ids = substitution
                    .as_ref()
                    .map(|subst| subst.all_types(self.db))
                    .unwrap_or_default()
                    .iter()
                    .map(|ty| self.identity(ty))
                    .collect::<io::Result<Vec<_>>>()?;
                let arguments = substitution
                    .map(|subst| subst.types(self.db))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(name, ty)| (name.as_str().into(), ty))
                    .collect();
                match function
                    .as_assoc_item(self.db)
                    .map(|item| item.container(self.db))
                {
                    Some(AssocItemContainer::Impl(impl_)) if impl_.trait_(self.db).is_none() => {
                        self.check_inherent_impl(impl_)?;
                    }
                    Some(_) => {
                        return Err(invalid(
                            "trait associated calls require a selected implementation",
                        ))
                    }
                    None => {}
                }
                let declaration = self.declaration(function, None)?;
                reads.record(Dependency::Selected(declaration.clone()), Some(b"selected"));
                let symbol =
                    self.symbol(work, function, declaration, arguments, type_ids, signature)?;
                Ok(Expr::Call(FnId(symbol), lowered, p))
            }
            _ => Err(invalid(format!(
                "unsupported typed expression {:?}",
                expression.syntax().kind()
            ))),
        }
    }

    fn expr_type(&self, work: &Demand<'db>, expression: &ast::Expr) -> io::Result<Type<'db>> {
        let ty = self
            .sem
            .type_of_expr(expression)
            .ok_or_else(|| invalid("missing expression type"))?
            .original;
        if let Some(param) = ty.as_type_param(self.db) {
            return work
                .arguments
                .get(param.name(self.db).as_str())
                .cloned()
                .ok_or_else(|| invalid("unsubstituted type parameter"));
        }
        if ty.is_unknown() {
            return Err(invalid(format!(
                "expression has a recovery type: {}",
                expression.syntax().text()
            )));
        }
        Ok(ty)
    }

    fn zero_record(
        &mut self,
        record: &ast::RecordExpr,
        ty: &Type<'db>,
        arguments: &BTreeMap<String, Type<'db>>,
        p: Provenance,
    ) -> io::Result<Expr> {
        // The value is erased only for a fully initialized, inert, drop-free
        // ZST. Expressions capable of evaluating code are rejected here.
        let list = record
            .record_expr_field_list()
            .ok_or_else(|| invalid("missing record fields"))?;
        if list.spread().is_some() {
            return Err(invalid("record update is outside typed A6"));
        }
        let mut fields = BTreeSet::new();
        for field in list.fields() {
            let Some(ast::Expr::PathExpr(value)) = field.expr() else {
                return Err(invalid("non-inert zero-sized initializer"));
            };
            let path = value
                .path()
                .ok_or_else(|| invalid("missing zero-sized initializer path"))?;
            let Some(PathResolution::Def(ModuleDef::Adt(ra_ap_hir::Adt::Struct(ctor)))) =
                self.sem.resolve_path(&path)
            else {
                return Err(invalid("zero-sized initializer must name a unit struct"));
            };
            let declaration = self
                .sem
                .source(ctor)
                .ok_or_else(|| invalid("missing unit struct source"))?
                .value;
            if !matches!(declaration.kind(), ast::StructKind::Unit) {
                return Err(invalid("zero-sized initializer is not a unit constructor"));
            }
            let (field, _, field_ty) = self
                .sem
                .resolve_record_field_with_substitution(&field)
                .map(|(field, local, ty, _)| (field, local, ty))
                .ok_or_else(|| invalid("unresolved record field"))?;
            if field_ty.as_adt() != Some(ra_ap_hir::Adt::Struct(ctor))
                || !fields.insert(field.name(self.db).as_str().to_owned())
            {
                return Err(invalid("invalid zero-sized record initializer"));
            }
        }
        let expected: BTreeSet<_> = ty
            .fields(self.db)
            .into_iter()
            .map(|(field, _)| field.name(self.db).as_str().to_owned())
            .collect();
        if fields != expected {
            return Err(invalid("incomplete zero-sized initializer"));
        }
        let id = self.identity_with(ty, arguments)?;
        if !self
            .program
            .layouts
            .structs
            .get(&id)
            .is_some_and(Vec::is_empty)
        {
            return Err(invalid("record ABI is not a zero-sized struct"));
        }
        Ok(Expr::Struct(id, Vec::new(), p))
    }

    fn resolve_path(
        &self,
        work: &Demand<'db>,
        path: &ast::Path,
        reads: &mut DependencySet,
    ) -> io::Result<(
        PathResolution<'db>,
        Option<ra_ap_hir::GenericSubstitution<'db>>,
    )> {
        let name = path
            .segment()
            .and_then(|segment| segment.name_ref())
            .ok_or_else(|| invalid("missing path name"))?;
        let module = path
            .qualifier()
            .and_then(|prefix| match self.sem.resolve_path(&prefix) {
                Some(PathResolution::Def(ModuleDef::Module(module))) => Some(module),
                _ => None,
            })
            .unwrap_or_else(|| work.function.module(self.db));
        let key = Dependency::Name {
            module: self.path(ModuleDef::Module(module))?,
            namespace: Namespace::Value,
            name: canonical_identifier(name.text()).to_owned(),
        };
        let result = self.sem.resolve_path_with_subst(path);
        if matches!(result, Some((PathResolution::Local(_), _))) {
            return result.ok_or_else(|| invalid("missing local binding"));
        }
        let target = match &result {
            Some((PathResolution::Def(def), _)) => self.path(*def).ok(),
            _ => None,
        };
        reads.record(key, target.as_deref().map(str::as_bytes));
        // Block scopes have no owned module key. Their structural changes are
        // covered by the conservative source stamp.
        let scope = self
            .sem
            .scope(path.syntax())
            .map(|scope| ra_ap_hir_def::ModuleId::from(scope.module()))
            .filter(|scope| scope.block(self.db).is_none());
        if let Some(scope) = scope {
            let file = self.sem.hir_file_for(path.syntax());
            let spans = file.span_map(self.db);
            if let Some(module_path) = ModPath::from_src(self.db, path.clone(), &mut |range| {
                spans.span_for_range(range).ctx
            }) {
                let checked =
                    self.lookups
                        .observe(scope, &module_path, Namespace::Value, &mut |read| {
                            let Ok(module) = self.path(ModuleDef::Module(read.module.into()))
                            else {
                                return;
                            };
                            let value = match read.definition {
                                Some(definition) => {
                                    let Ok(path) = self.path(definition.into()) else {
                                        return;
                                    };
                                    Some(path)
                                }
                                None => None,
                            };
                            reads.record(
                                Dependency::LookupBinding {
                                    module,
                                    namespace: read.namespace,
                                    name: read.name.as_str().into(),
                                },
                                value.as_deref().map(str::as_bytes),
                            );
                        });
                if let Err(LookupError::Ambiguous) = checked {
                    return Err(invalid(
                        LookupError::Ambiguous.message(&path.syntax().text().to_string()),
                    ));
                }
            }
        }
        result.ok_or_else(|| invalid(format!("unresolved name {}", name.text())))
    }

    fn dispatch(
        &self,
        call: &ast::MethodCallExpr,
        receiver: &Type<'db>,
        candidate: Option<Function>,
        reads: &mut DependencySet,
    ) -> io::Result<(Function, SelectedDeclaration, Vec<String>)> {
        let mut self_ty = receiver.clone();
        while let Some(inner) = self_ty.as_reference_inner() {
            self_ty = inner;
        }
        if self_ty.as_dyn_trait().is_some() {
            return Err(invalid("dyn dispatch requires an owned vtable"));
        }
        let receiver_head = self.head(&self_ty)?;
        let same_head = |impl_: &Impl| {
            self.head(&impl_.self_ty(self.db))
                .is_ok_and(|head| head == receiver_head)
        };
        let inherent: Vec<_> = Impl::all_for_type(self.db, self_ty.clone())
            .into_iter()
            .filter(|impl_| impl_.trait_(self.db).is_none() && same_head(impl_))
            .collect();
        self.record_impls(
            reads,
            Dependency::Inherent {
                self_head: receiver_head.clone(),
            },
            inherent.into_iter(),
        )?;
        let function = candidate
            .or_else(|| {
                let method_name = call.name_ref()?.text().to_string();
                let method_name = canonical_identifier(&method_name);
                let scope = self.sem.scope(call.syntax())?;
                let mut candidates = Vec::new();
                scope.process_all_names(&mut |_, def| {
                    if let ra_ap_hir::ScopeDef::ModuleDef(ModuleDef::Trait(trait_)) = def {
                        candidates.extend(trait_.items(self.db).into_iter().filter_map(|item| {
                            match item {
                                AssocItem::Function(function)
                                    if function.name(self.db).as_str() == method_name =>
                                {
                                    Some(function)
                                }
                                _ => None,
                            }
                        }));
                    }
                });
                let [function] = candidates.as_slice() else {
                    return None;
                };
                Some(*function)
            })
            .ok_or_else(|| invalid("unresolved method selection"))?;
        let syntax = self
            .sem
            .source(function)
            .ok_or_else(|| invalid("method source unavailable"))?
            .value;
        if syntax.generic_param_list().is_some_and(|list| {
            list.generic_params()
                .any(|param| !matches!(param, ast::GenericParam::LifetimeParam(_)))
        }) {
            return Err(invalid(
                "method type or const parameters are outside typed A6",
            ));
        }
        let method = function
            .as_assoc_item(self.db)
            .ok_or_else(|| invalid("method is not an associated item"))?;
        let trait_ = match method.container(self.db) {
            AssocItemContainer::Trait(trait_) => trait_,
            AssocItemContainer::Impl(impl_) => {
                let Some(trait_) = impl_.trait_(self.db) else {
                    self.check_inherent_impl(impl_)?;
                    if self.identity(&self_ty)? != receiver_head {
                        return Err(invalid(
                            "generic inherent methods require argument substitution",
                        ));
                    }
                    return Ok((function, self.declaration(function, None)?, Vec::new()));
                };
                trait_
            }
        };
        let trait_id = self.path(ModuleDef::Trait(trait_))?;
        let trait_source = self
            .sem
            .source(trait_)
            .ok_or_else(|| invalid("trait declaration unavailable"))?
            .value;
        if trait_source.generic_param_list().is_some_and(|list| {
            list.generic_params()
                .any(|param| !matches!(param, ast::GenericParam::LifetimeParam(_)))
        }) {
            return Err(invalid(
                "trait type or const arguments require a projected substitution",
            ));
        }
        let all = Impl::all_for_trait(self.db, trait_);
        let matching: Vec<_> = all.iter().copied().filter(same_head).collect();
        let blankets: Vec<_> = all
            .iter()
            .filter(|impl_| impl_.self_ty(self.db).as_type_param(self.db).is_some())
            .collect();
        self.record_impls(
            reads,
            Dependency::Impl {
                trait_id: trait_id.clone(),
                self_head: receiver_head.clone(),
            },
            matching.iter().copied(),
        )?;
        self.record_impls(
            reads,
            Dependency::Blanket {
                trait_id: trait_id.clone(),
            },
            blankets.iter().copied().copied(),
        )?;
        let [implementation] = matching.as_slice() else {
            return Err(invalid("missing or ambiguous concrete impl"));
        };
        if !blankets.is_empty()
            || implementation.is_negative(self.db)
            || !implementation.check_orphan_rules(self.db)
            || !self_ty.impls_trait(self.db, trait_, &[])
        {
            return Err(invalid("trait selection has an unproven obligation"));
        }
        let selected = self
            .sem
            .resolve_method_call(call)
            .ok_or_else(|| invalid("unresolved concrete method"))?;
        let items = implementation.items(self.db);
        for item in trait_.items(self.db) {
            let required = match item {
                AssocItem::Function(function) => !function.has_body(self.db),
                AssocItem::Const(constant) => !constant.has_body(self.db),
                AssocItem::TypeAlias(alias) => !alias.has_type(self.db),
            };
            if required
                && !items.iter().any(|found| {
                    std::mem::discriminant(found) == std::mem::discriminant(&item)
                        && found.name(self.db) == item.name(self.db)
                })
            {
                return Err(invalid("impl is missing a required associated item"));
            }
        }
        let has_override = items.into_iter().find_map(|item| match item {
            AssocItem::Function(function) if function.name(self.db) == selected.name(self.db) => {
                Some(function)
            }
            _ => None,
        });
        if has_override != Some(selected)
            && (has_override.is_some()
                || !selected.has_body(self.db)
                || !matches!(AssocItem::Function(selected).container(self.db), AssocItemContainer::Trait(owner) if owner == trait_))
        {
            return Err(invalid("method selection does not prove a default body"));
        }
        Ok((
            selected,
            self.declaration(selected, Some(*implementation))?,
            vec![self.identity(&self_ty)?],
        ))
    }

    fn check_inherent_impl(&self, implementation: Impl) -> io::Result<()> {
        let source = self
            .sem
            .source(implementation)
            .ok_or_else(|| invalid("inherent impl source unavailable"))?;
        if !unconstrained_generics(&source.value) {
            return Err(invalid(
                "inherent impl bounds require a proven substitution",
            ));
        }
        Ok(())
    }

    fn record_impls(
        &self,
        reads: &mut DependencySet,
        key: Dependency,
        impls: impl Iterator<Item = Impl>,
    ) -> io::Result<()> {
        let mut headers = Vec::new();
        for implementation in impls {
            let source = self
                .sem
                .source(implementation)
                .ok_or_else(|| invalid("impl header unavailable"))?
                .value;
            let item_range = source
                .assoc_item_list()
                .map(|list| list.syntax().text_range());
            let tokens = source
                .syntax()
                .descendants_with_tokens()
                .filter_map(|node| node.into_token())
                .filter(|token| {
                    !token.kind().is_trivia()
                        && item_range.is_none_or(|range| !range.contains_range(token.text_range()))
                })
                .map(|token| token.text().to_owned())
                .collect::<Vec<_>>();
            let mut members = implementation
                .items(self.db)
                .into_iter()
                .filter_map(|item| item.name(self.db))
                .map(|name| name.as_str().to_owned())
                .collect::<Vec<_>>();
            members.sort();
            headers.push((
                self.path(ModuleDef::Module(implementation.module(self.db)))?,
                tokens,
                members,
            ));
        }
        headers.sort();
        let digest_input = (!headers.is_empty())
            .then(|| serde_json::to_vec(&headers))
            .transpose()?;
        reads.record(key, digest_input.as_deref());
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Place {
    Param(usize),
    Local(LocalId),
}

fn place_expression(place: Option<&Place>, provenance: Provenance) -> io::Result<Expr> {
    match place {
        Some(Place::Param(index)) => Ok(Expr::Param(*index, provenance)),
        Some(Place::Local(id)) => Ok(Expr::Local(*id, provenance)),
        None => Err(invalid("expression uses an unsupported binding")),
    }
}

fn unconstrained_generics(item: &impl HasGenericParams) -> bool {
    use ra_ap_syntax::ast::HasTypeBounds;
    item.where_clause().is_none()
        && item.generic_param_list().is_none_or(|list| {
            list.generic_params().all(|param| match param {
                ast::GenericParam::TypeParam(param) => param.type_bound_list().is_none(),
                ast::GenericParam::LifetimeParam(param) => param.type_bound_list().is_none(),
                ast::GenericParam::ConstParam(_) => false,
            })
        })
}

fn read_cfg(
    reads: &mut DependencySet,
    source: &OwnedCrate,
    cfg: &ra_ap_cfg::CfgOptions,
    expression: &ra_ap_cfg::CfgExpr,
) {
    use ra_ap_cfg::{CfgAtom, CfgExpr};
    match expression {
        CfgExpr::Atom(atom) => {
            let (name, value) = match atom {
                CfgAtom::Flag(key) => (key.as_str().to_owned(), None),
                CfgAtom::KeyValue { key, value } => {
                    (key.as_str().to_owned(), Some(value.as_str().to_owned()))
                }
            };
            reads.record(
                Dependency::Cfg {
                    owner: source.key.clone(),
                    name,
                    value,
                },
                cfg.check_atom(atom).then_some(b"enabled"),
            );
        }
        CfgExpr::All(items) => {
            for item in items {
                read_cfg(reads, source, cfg, item);
                if item.fold(&|atom| cfg.check_atom(atom)) == Some(false) {
                    break;
                }
            }
        }
        CfgExpr::Any(items) => {
            for item in items {
                read_cfg(reads, source, cfg, item);
                if item.fold(&|atom| cfg.check_atom(atom)) == Some(true) {
                    break;
                }
            }
        }
        CfgExpr::Not(item) => read_cfg(reads, source, cfg, item),
        CfgExpr::Invalid => {}
    }
}
