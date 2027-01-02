//! Validate nominal layouts and retained inherent names from declarations.
use super::SourceNames;
use crate::ra_frontend::{canonical_identifier, Namespace};
use crate::types::ValueType;
use ra_ap_hir::{Adt, AssocItem, Function, HasSource, HirFileId, Impl, Module, ModuleDef, Struct};
use ra_ap_syntax::ast::{self, HasAttrs, HasGenericParams, HasName};
use std::collections::{BTreeMap, BTreeSet};

impl SourceNames<'_, '_> {
    pub(in super::super) fn retained_unit_method(
        &self,
        module: Module,
        file: HirFileId,
        initializer: ast::Path,
        receiver: &str,
        method: &str,
        previous: &str,
    ) -> Option<Function> {
        use ra_ap_hir::HasVisibility;

        let db = self.identity.db;
        let definition = self.resolve(module, file, initializer, Namespace::Value)?;
        let ModuleDef::Adt(Adt::Struct(structure)) = definition else {
            return None;
        };
        self.unit_struct(structure)?;
        if self.identity.path(definition).ok()? != receiver
            || self
                .earlier_trait_receivers
                .get_or_init(|| self.earlier_trait_receivers())
                .contains(method)
        {
            return None;
        }
        let mut inherent = Vec::new();
        for implementation in Impl::all_for_type(db, structure.ty(db)) {
            if implementation.trait_(db).is_some()
                || implementation.self_ty(db).as_adt() != Some(Adt::Struct(structure))
            {
                continue;
            }
            inherent.extend(implementation.items(db).into_iter().filter_map(|item| {
                let AssocItem::Function(function) = item else {
                    return None;
                };
                (function.name(db).as_str() == method).then_some((implementation, function))
            }));
        }
        let [(implementation, function)] = inherent.as_slice() else {
            return None;
        };
        let header = implementation.source(db)?.value;
        let syntax = function.source(db)?.value;
        let params = syntax.param_list()?;
        (header.generic_param_list().is_none()
            && header.where_clause().is_none()
            && syntax.generic_param_list().is_none()
            && syntax.where_clause().is_none()
            && params.params().next().is_none()
            && params.self_param().is_some_and(shared_self)
            && function.is_visible_from(db, module)
            && self.identity.declaration(*function, None).ok()?.id == previous)
            .then_some(*function)
    }

    // Rust probes receiver candidates in order, preferring inherent methods
    // within a candidate. A same-name trait with a by-value or an explicitly
    // typed receiver might win at an earlier candidate.
    fn earlier_trait_receivers(&self) -> BTreeSet<String> {
        let db = self.identity.db;
        let mut modules: Vec<_> = self
            .identity
            .closure
            .keys
            .keys()
            .map(|&krate| ra_ap_hir::Crate::from(krate).root_module(db))
            .collect();
        let mut names = BTreeSet::new();
        while let Some(module) = modules.pop() {
            for definition in module.declarations(db) {
                match definition {
                    ModuleDef::Module(child) => modules.push(child),
                    ModuleDef::Trait(trait_) => {
                        for item in trait_.items(db) {
                            let AssocItem::Function(function) = item else {
                                continue;
                            };
                            let receiver = function.source(db).map(|source| {
                                source
                                    .value
                                    .param_list()
                                    .and_then(|params| params.self_param())
                            });
                            if !matches!(receiver, Some(None))
                                && !receiver.flatten().is_some_and(shared_self)
                            {
                                names.insert(function.name(db).as_str().to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        names
    }

    pub(in super::super) fn same_declared_type(
        &self,
        module: Module,
        file: HirFileId,
        syntax: ast::Type,
        previous: &ValueType,
    ) -> bool {
        match (syntax, previous) {
            (ast::Type::TupleType(tuple), ValueType::Unit) => tuple.fields().next().is_none(),
            (ast::Type::PathType(ty), ValueType::Struct(previous)) => {
                ty.path().is_some_and(|path| {
                    self.zero_sized_schema(module, file, path, Namespace::Type, previous)
                        .is_some()
                })
            }
            (syntax, previous) => {
                self.type_id(module, file, syntax)
                    .and_then(|name| ValueType::primitive(&name))
                    .as_ref()
                    == Some(previous)
            }
        }
    }

    pub(in super::super) fn same_zero_sized_value(
        &self,
        module: Module,
        file: HirFileId,
        value: ast::Expr,
        previous: &str,
    ) -> Option<()> {
        match value {
            ast::Expr::PathExpr(unit) => {
                let path = unit.path()?;
                let constructor = self.resolve(module, file, path, Namespace::Value)?;
                let ModuleDef::Adt(Adt::Struct(structure)) = constructor else {
                    return None;
                };
                self.unit_struct(structure)?;
                (self.identity.path(constructor).ok()? == previous).then_some(())
            }
            ast::Expr::RecordExpr(record) => {
                let fields = self.zero_sized_schema(
                    module,
                    file,
                    record.path()?,
                    Namespace::Type,
                    previous,
                )?;
                let mut fields = fields?;
                let list = record.record_expr_field_list()?;
                if list.spread().is_some() {
                    return None;
                }
                for field in list.fields() {
                    if field.attrs().next().is_some() {
                        return None;
                    }
                    let name = field.name_ref()?;
                    let expected = fields.remove(canonical_identifier(name.text()))?;
                    let ast::Expr::PathExpr(unit) = field.expr()? else {
                        return None;
                    };
                    if self.resolve(module, file, unit.path()?, Namespace::Value)
                        != Some(ModuleDef::Adt(Adt::Struct(expected)))
                    {
                        return None;
                    }
                }
                fields.is_empty().then_some(())
            }
            _ => None,
        }
    }

    fn zero_sized_schema(
        &self,
        module: Module,
        file: HirFileId,
        path: ast::Path,
        namespace: Namespace,
        previous: &str,
    ) -> Option<Option<BTreeMap<String, Struct>>> {
        let definition = self.resolve(module, file, path, namespace)?;
        let ModuleDef::Adt(Adt::Struct(structure)) = definition else {
            return None;
        };
        if self.identity.path(definition).ok()? != previous {
            return None;
        }
        let source = self.plain_struct(structure)?;
        match source.value.kind() {
            ast::StructKind::Unit => Some(None),
            ast::StructKind::Tuple(_) => None,
            ast::StructKind::Record(fields) => {
                let module = structure.module(self.identity.db);
                let mut schema = BTreeMap::new();
                for field in fields.fields() {
                    if field.attrs().next().is_some() {
                        return None;
                    }
                    let ast::Type::PathType(ty) = field.ty()? else {
                        return None;
                    };
                    let ModuleDef::Adt(Adt::Struct(unit)) =
                        self.resolve(module, source.file_id, ty.path()?, Namespace::Type)?
                    else {
                        return None;
                    };
                    self.unit_struct(unit)?;
                    let name = field.name()?;
                    if schema
                        .insert(canonical_identifier(name.text()).to_owned(), unit)
                        .is_some()
                    {
                        return None;
                    }
                }
                Some(Some(schema))
            }
        }
    }

    fn unit_struct(&self, structure: Struct) -> Option<()> {
        matches!(
            self.plain_struct(structure)?.value.kind(),
            ast::StructKind::Unit
        )
        .then_some(())
    }

    fn plain_struct(&self, structure: Struct) -> Option<ra_ap_hir::InFile<ast::Struct>> {
        let db = self.identity.db;
        let source = structure.source(db)?;
        // Use declarations only. A trait impl can introduce a destructor,
        // and a representation attribute can change the ABI of a ZST.
        (source.value.attrs().next().is_none()
            && source.value.generic_param_list().is_none()
            && Impl::all_for_type(db, structure.ty(db))
                .iter()
                .all(|implementation| {
                    implementation.trait_(db).is_none_or(|trait_| {
                        trait_.name(db).as_str() != "Drop"
                            && trait_.source(db).is_some_and(|source| {
                                source.value.attrs().all(|attr| {
                                    attr.simple_name().is_none_or(|name| name != "lang")
                                })
                            })
                    })
                }))
        .then_some(source)
    }
}

fn shared_self(receiver: ast::SelfParam) -> bool {
    receiver.amp_token().is_some()
        && receiver.colon_token().is_none()
        && receiver.mut_token().is_none()
}
