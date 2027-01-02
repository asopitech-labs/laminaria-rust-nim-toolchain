//! Canonical identities shared by analysis and advisory projections.
use std::collections::BTreeMap;
use std::io;

use ra_ap_base_db::Crate;
use ra_ap_hir::{
    AsAssocItem, AssocItemContainer, Function, GenericDef, GenericParam, Impl, ModuleDef,
    Semantics, Type, TypeParam,
};
use ra_ap_syntax::AstNode;

use super::super::{canonical_identifier, database};
use super::{artifacts, invalid, SelectedDeclaration};

pub(super) struct Identity<'a, 'db> {
    pub(super) closure: &'a database::Closure<'db>,
    pub(super) db: &'db database::Database,
}

impl<'db> Identity<'_, 'db> {
    pub(super) fn path(&self, def: ModuleDef) -> io::Result<String> {
        artifacts::canonical_path(self.closure, def)
    }

    pub(super) fn declaration(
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

    pub(super) fn identity(&self, ty: &Type<'db>) -> io::Result<String> {
        self.identity_with(ty, &BTreeMap::new())
    }

    pub(super) fn identity_with(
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

    pub(super) fn head(&self, ty: &Type<'db>) -> io::Result<String> {
        if let Some(adt) = ty.as_adt() {
            return self.path(ModuleDef::Adt(adt));
        }
        self.identity(ty)
    }

    pub(super) fn impl_value(
        &self,
        sem: &Semantics<'_, database::Database>,
        impls: impl Iterator<Item = Impl>,
    ) -> io::Result<Option<Vec<u8>>> {
        let mut headers = Vec::new();
        for implementation in impls {
            let source = sem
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
        (!headers.is_empty())
            .then(|| serde_json::to_vec(&headers))
            .transpose()
            .map_err(Into::into)
    }
}
