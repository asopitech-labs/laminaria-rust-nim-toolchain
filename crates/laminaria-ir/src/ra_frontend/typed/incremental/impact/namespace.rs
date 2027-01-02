//! Proposed A6/A7 edges. Resolver and type IDs stay inside the source view.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;

use ra_ap_hir::{
    AsAssocItem, AssocItemContainer, Function, HasVisibility, ModuleDef, PathResolution, Semantics,
    Type,
};
use ra_ap_syntax::{ast, AstNode, WalkEvent};

use crate::monomorphization::InstantiationKey;
use crate::ra_frontend::resolution::DemandLookup;
use crate::ra_frontend::typed::{
    artifacts::{self, Root},
    database,
    identity::Identity,
    invalid,
    selection::Selection,
    ArtifactRoots, Dependency, DependencySet, SelectedDeclaration, Snapshot, DATA_LAYOUT, TARGET,
};
use crate::rust_frontend::generics::instance_symbol;

#[derive(Default)]
pub(super) struct Projection {
    pub(super) roots: BTreeMap<String, ArtifactRoots>,
    pub(super) items: BTreeMap<String, Item>,
    pub(super) unresolved: BTreeSet<String>,
    pub(super) unresolved_artifacts: BTreeSet<String>,
}

#[derive(Default)]
pub(super) struct Item {
    pub(super) callees: BTreeSet<String>,
    pub(super) reads: DependencySet,
    pub(super) complete: bool,
}

struct Demand<'db> {
    function: Function,
    declaration: SelectedDeclaration,
    arguments: BTreeMap<String, Type<'db>>,
    type_ids: Vec<String>,
}

impl Projection {
    pub(super) fn for_snapshot(snapshot: &Snapshot) -> io::Result<Self> {
        let inputs = snapshot
            .0
            .crates
            .iter()
            .map(|source| source.input())
            .collect::<Vec<_>>();
        let configs = snapshot
            .0
            .crates
            .iter()
            .map(|source| Ok((source.key.as_str(), source.settings()?)))
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let closure =
            database::build_configured(&inputs, &BTreeMap::new(), &configs, Some(DATA_LAYOUT))
                .map_err(invalid)?;
        let db = &closure.db;
        let sem = Semantics::new(db);
        let lookups = DemandLookup::new(db);
        let selection = Selection {
            sem: &sem,
            db,
            lookups: &lookups,
            identity: Identity {
                closure: &closure,
                db,
            },
        };
        let crates = snapshot
            .0
            .crates
            .iter()
            .map(|source| (source.key.as_str(), source))
            .collect::<BTreeMap<_, _>>();
        let mut projection = Self::default();
        let mut owners = BTreeMap::new();
        let mut queue = VecDeque::new();

        for (artifact, request) in &snapshot.0.artifacts {
            let requests = [(artifact.clone(), request.clone())].into();
            let Ok(demands) = artifacts::resolve(&closure, &requests, None) else {
                projection.unresolved_artifacts.insert(artifact.clone());
                continue;
            };
            for (name, (kind, bindings)) in demands {
                let mut exports = BTreeMap::new();
                for (export, root) in bindings {
                    let Root::Fresh(function) = root else {
                        return Err(invalid("proposed roots must come from source"));
                    };
                    let declaration = selection.identity.declaration(function, None)?;
                    let symbol = enqueue(
                        &crates,
                        &mut owners,
                        &mut queue,
                        Demand {
                            function,
                            declaration,
                            arguments: BTreeMap::new(),
                            type_ids: Vec::new(),
                        },
                    )?;
                    exports.insert(export, symbol);
                }
                projection
                    .roots
                    .insert(name, ArtifactRoots { kind, exports });
            }
        }

        while let Some((symbol, demand)) = queue.pop_front() {
            let mut item = Item {
                complete: true,
                ..Item::default()
            };
            if let Some(block) = sem
                .source(demand.function)
                .and_then(|source| source.value.body())
            {
                let mut walk = block.syntax().preorder();
                while let Some(event) = walk.next() {
                    let WalkEvent::Enter(node) = event else {
                        continue;
                    };
                    if ast::Item::can_cast(node.kind()) {
                        // A nested definition has its own owner. It is not
                        // executed just because its enclosing function is.
                        walk.skip_subtree();
                        continue;
                    }
                    if ast::MacroExpr::can_cast(node.kind()) {
                        item.complete = false;
                    }
                    let target = if let Some(call) = ast::CallExpr::cast(node.clone()) {
                        path_target(&selection, demand.function, &call, &mut item.reads)
                    } else if let Some(call) = ast::MethodCallExpr::cast(node) {
                        method_target(&selection, &demand, &call, &mut item.reads).map(Some)
                    } else {
                        continue;
                    };
                    match target.and_then(|target| {
                        target
                            .map(|target| enqueue(&crates, &mut owners, &mut queue, target))
                            .transpose()
                    }) {
                        Ok(Some(target)) => {
                            item.callees.insert(target);
                        }
                        Ok(None) => {}
                        Err(_) => item.complete = false,
                    }
                }
            } else {
                item.complete = false;
            }
            if !item.complete || !item.reads.reusable() {
                item.complete = false;
                projection.unresolved.insert(demand.declaration.owner);
            }
            projection.items.insert(symbol, item);
        }

        Ok(projection)
    }
}

fn enqueue<'db>(
    crates: &BTreeMap<&str, &crate::ra_frontend::typed::OwnedCrate>,
    owners: &mut BTreeMap<String, Function>,
    queue: &mut VecDeque<(String, Demand<'db>)>,
    demand: Demand<'db>,
) -> io::Result<String> {
    let symbol = if demand.type_ids.is_empty() {
        demand.declaration.id.clone()
    } else {
        instance_symbol(&InstantiationKey {
            declaration_id: demand.declaration.id.clone(),
            type_arguments: demand.type_ids.clone(),
            const_generic_values: Vec::new(),
            abi_target: TARGET.into(),
            enabled_features: crates[demand.declaration.owner.as_str()]
                .configuration
                .features
                .iter()
                .cloned()
                .collect(),
        })
    };
    match owners.entry(symbol.clone()) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(demand.function);
            queue.push_back((symbol.clone(), demand));
        }
        std::collections::btree_map::Entry::Occupied(slot) if *slot.get() != demand.function => {
            return Err(invalid("ambiguous proposed A7 owner"));
        }
        _ => {}
    }
    Ok(symbol)
}

fn path_target<'db>(
    selection: &Selection<'_, 'db>,
    caller: Function,
    call: &ast::CallExpr,
    reads: &mut DependencySet,
) -> io::Result<Option<Demand<'db>>> {
    let Some(ast::Expr::PathExpr(path)) = call.expr() else {
        return Err(invalid("non-path call in proposed graph"));
    };
    let path = path
        .path()
        .ok_or_else(|| invalid("missing proposed callee path"))?;
    let (resolution, substitution) = selection.resolve_path(caller, &path, reads)?;
    let PathResolution::Def(ModuleDef::Function(function)) = resolution else {
        return Err(invalid("unresolved proposed function"));
    };
    if !function.is_visible_from(selection.db, caller.module(selection.db)) {
        return Err(invalid("private proposed function"));
    }
    if selection.sem.source(function).is_some_and(|source| {
        source
            .value
            .syntax()
            .ancestors()
            .any(|node| ast::ExternBlock::can_cast(node.kind()))
    }) {
        return Ok(None);
    }
    match function
        .as_assoc_item(selection.db)
        .map(|associated| associated.container(selection.db))
    {
        Some(AssocItemContainer::Impl(implementation))
            if implementation.trait_(selection.db).is_none() =>
        {
            selection.check_inherent_impl(implementation)?;
        }
        Some(_) => return Err(invalid("unproven proposed associated function")),
        None => {}
    }
    let declaration = selection.identity.declaration(function, None)?;
    reads.record(Dependency::Selected(declaration.clone()), Some(b"selected"));
    let type_ids = substitution
        .as_ref()
        .map(|values| values.all_types(selection.db))
        .unwrap_or_default()
        .iter()
        .map(|ty| selection.identity.identity(ty))
        .collect::<io::Result<Vec<_>>>()?;
    let arguments = substitution
        .map(|values| values.types(selection.db))
        .unwrap_or_default()
        .into_iter()
        .map(|(name, ty)| (name.as_str().into(), ty))
        .collect();
    Ok(Some(Demand {
        function,
        declaration,
        arguments,
        type_ids,
    }))
}

fn method_target<'db>(
    selection: &Selection<'_, 'db>,
    caller: &Demand<'db>,
    call: &ast::MethodCallExpr,
    reads: &mut DependencySet,
) -> io::Result<Demand<'db>> {
    let receiver = call
        .receiver()
        .ok_or_else(|| invalid("missing proposed method receiver"))?;
    let receiver = selection
        .sem
        .type_of_expr(&receiver)
        .ok_or_else(|| invalid("unknown proposed receiver type"))?
        .original;
    let receiver = if let Some(param) = receiver.as_type_param(selection.db) {
        caller
            .arguments
            .get(param.name(selection.db).as_str())
            .ok_or_else(|| invalid("unknown proposed receiver substitution"))?
            .clone()
    } else {
        receiver
    };
    let callable = selection.sem.resolve_method_call_as_callable(call);
    let (function, declaration, type_ids) = selection.dispatch(
        call,
        &receiver,
        callable.as_ref().and_then(|call| call.as_function()),
        reads,
    )?;
    reads.record(Dependency::Selected(declaration.clone()), Some(b"selected"));
    Ok(Demand {
        function,
        declaration,
        arguments: BTreeMap::new(),
        type_ids,
    })
}
