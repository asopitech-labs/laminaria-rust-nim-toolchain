//! The A6 resolution boundary for code generation and pre-build queries.
use std::io;

use ra_ap_hir::{
    AsAssocItem, AssocItem, AssocItemContainer, Function, Impl, ModPath, ModuleDef, PathResolution,
    Semantics, Type,
};
use ra_ap_syntax::{
    ast::{self, HasGenericParams},
    AstNode,
};

use super::super::{
    canonical_identifier, database,
    resolution::{DemandLookup, LookupError},
    Namespace,
};
use super::{identity::Identity, invalid, Dependency, DependencySet, SelectedDeclaration};

pub(super) struct Selection<'a, 'db> {
    pub(super) sem: &'a Semantics<'db, database::Database>,
    pub(super) db: &'db database::Database,
    pub(super) lookups: &'a DemandLookup<'db>,
    pub(super) identity: Identity<'a, 'db>,
}

impl<'db> Selection<'_, 'db> {
    pub(super) fn resolve_path(
        &self,
        function: Function,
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
            .unwrap_or_else(|| function.module(self.db));
        let key = Dependency::Name {
            module: self.identity.path(ModuleDef::Module(module))?,
            namespace: Namespace::Value,
            name: canonical_identifier(name.text()).to_owned(),
        };
        let result = self.sem.resolve_path_with_subst(path);
        if matches!(result, Some((PathResolution::Local(_), _))) {
            return result.ok_or_else(|| invalid("missing local binding"));
        }
        let target = match &result {
            Some((PathResolution::Def(def), _)) => self.identity.path(*def).ok(),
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
                            let Ok(module) =
                                self.identity.path(ModuleDef::Module(read.module.into()))
                            else {
                                return;
                            };
                            let value = match read.definition {
                                Some(definition) => {
                                    let Ok(path) = self.identity.path(definition.into()) else {
                                        return;
                                    };
                                    Some(path)
                                }
                                None => None,
                            };
                            reads.record(
                                super::reads::lookup_key(module, &read),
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

    pub(super) fn dispatch(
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
        let receiver_head = self.identity.head(&self_ty)?;
        let same_head = |impl_: &Impl| {
            self.identity
                .head(&impl_.self_ty(self.db))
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
                    if self.identity.identity(&self_ty)? != receiver_head {
                        return Err(invalid(
                            "generic inherent methods require argument substitution",
                        ));
                    }
                    return Ok((
                        function,
                        self.identity.declaration(function, None)?,
                        Vec::new(),
                    ));
                };
                trait_
            }
        };
        let trait_id = self.identity.path(ModuleDef::Trait(trait_))?;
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
            self.identity.declaration(selected, Some(*implementation))?,
            vec![self.identity.identity(&self_ty)?],
        ))
    }

    pub(super) fn check_inherent_impl(&self, implementation: Impl) -> io::Result<()> {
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
        let value = self.identity.impl_value(self.sem, impls)?;
        reads.record(key, value.as_deref());
        Ok(())
    }
}

pub(super) fn unconstrained_generics(item: &impl HasGenericParams) -> bool {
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
