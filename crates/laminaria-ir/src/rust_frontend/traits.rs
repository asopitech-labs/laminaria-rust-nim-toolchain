use std::cell::RefCell;

use super::*;
use crate::types::{GenericFunctionSignature, TraitSignature, TypePattern};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

#[derive(Default)]
pub(super) struct Traits {
    declarations: RefCell<BTreeMap<String, TraitSignature>>,
    implementations: RefCell<BTreeMap<String, BTreeSet<String>>>,
}

fn trait_id(names: &Names, path: &syn::Path) -> Result<String> {
    let path_text = path_name(path)?;
    let name = names.scoped_path(&path_text, path.span())?;
    names
        .resolve(&names.traits, &name, path.span())?
        .cloned()
        .ok_or_else(|| {
            vec![unsupported_shape(
                format!("unknown or private trait '{path_text}'"),
                path.span(),
            )]
        })
}

pub(super) fn bounds(
    generics: &syn::Generics,
    names: &Names,
    params: &BTreeMap<String, usize>,
) -> Result<Vec<BTreeSet<String>>> {
    let mut result = vec![BTreeSet::new(); params.len()];
    let mut add = |index: usize, bounds: &syn::punctuated::Punctuated<_, _>| {
        for bound in bounds {
            let syn::TypeParamBound::Trait(bound) = bound else {
                return Err(vec![unsupported("non-trait generic bound", bound.span())]);
            };
            if bound.lifetimes.is_some() || !matches!(bound.modifier, syn::TraitBoundModifier::None)
            {
                return Err(vec![unsupported(
                    "modified or higher-ranked trait bound",
                    bound.span(),
                )]);
            }
            result[index].insert(trait_id(names, &bound.path)?);
        }
        Ok(())
    };
    for param in generics.type_params() {
        add(params[&param.ident.to_string()], &param.bounds)?;
    }
    if let Some(clause) = &generics.where_clause {
        for predicate in &clause.predicates {
            if let syn::WherePredicate::Type(predicate) = predicate {
                if let Type::Path(ty) = &predicate.bounded_ty {
                    if ty.qself.is_none() && predicate.lifetimes.is_none() {
                        let name = path_name(&ty.path)?;
                        if let Some(&index) = params.get(&name) {
                            add(index, &predicate.bounds)?;
                            continue;
                        }
                    }
                }
            }
            return Err(vec![unsupported(
                "where predicate outside a type parameter's trait bounds",
                predicate.span(),
            )]);
        }
    }
    while result.last().is_some_and(BTreeSet::is_empty) {
        result.pop();
    }
    Ok(result)
}

pub(super) fn method_symbol(ty: &str, declaration: &str, method: &str) -> String {
    format!("{ty}::<{declaration}>::{method}")
}

impl Traits {
    pub fn declare(
        &self,
        names: &Names,
        name: &str,
        item: &syn::ItemTrait,
        interface: &mut PublicInterface,
    ) -> Result<()> {
        let mut errors = Vec::new();
        reject_unsupported_attrs(&item.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        if item.unsafety.is_some()
            || item.auto_token.is_some()
            || item.restriction.is_some()
            || !item.supertraits.is_empty()
            || !item.generics.params.is_empty()
            || item.generics.where_clause.is_some()
        {
            return Err(vec![unsupported(
                "trait declaration outside the owned subset",
                item.span(),
            )]);
        }
        let mut methods = BTreeMap::new();
        let params = BTreeMap::from([("Self".into(), 0)]);
        for member in &item.items {
            let syn::TraitItem::Fn(method) = member else {
                return Err(vec![unsupported("non-method trait item", member.span())]);
            };
            let Some(receiver) = method.sig.receiver() else {
                return Err(vec![unsupported(
                    "trait function without a receiver",
                    method.span(),
                )]);
            };
            if method.default.is_some()
                || receiver.colon_token.is_some()
                || !method.sig.generics.params.is_empty()
                || method.sig.generics.where_clause.is_some()
            {
                return Err(vec![unsupported(
                    "default or generic trait method, or explicit receiver type",
                    method.span(),
                )]);
            }
            check_fn_shape(&ItemFn {
                attrs: method.attrs.clone(),
                vis: syn::Visibility::Inherited,
                sig: method.sig.clone(),
                block: Box::new(syn::parse_quote!({})),
            })?;
            let inputs = method
                .sig
                .inputs
                .iter()
                .map(|arg| {
                    let ty = match arg {
                        FnArg::Receiver(arg) => arg.ty.as_ref(),
                        FnArg::Typed(arg) => arg.ty.as_ref(),
                    };
                    generics::pattern(ty, names, &params)
                })
                .collect::<Result<_>>()?;
            let result = match &method.sig.output {
                ReturnType::Default => TypePattern::Concrete(ValueType::Unit),
                ReturnType::Type(_, ty) => generics::pattern(ty, names, &params)?,
            };
            if methods
                .insert(
                    method.sig.ident.to_string(),
                    GenericFunctionSignature {
                        parameters: 1,
                        bounds: Vec::new(),
                        inputs,
                        result,
                    },
                )
                .is_some()
            {
                return Err(vec![unsupported_shape(
                    format!("duplicate trait method '{}'", method.sig.ident),
                    method.span(),
                )]);
            }
        }
        let declaration = TraitSignature {
            public: names.published(name, &item.vis),
            methods,
        };
        let id = names.traits[name].clone();
        if declaration.public {
            interface.traits.insert(id.clone(), declaration.clone());
        }
        self.declarations.borrow_mut().insert(id, declaration);
        Ok(())
    }

    pub fn implementation(
        &self,
        names: &Names,
        ty: &ValueType,
        path: &syn::Path,
        item: &syn::ItemImpl,
        interface: &mut PublicInterface,
    ) -> Result<String> {
        let graph = names.graph.unwrap();
        let id = trait_id(names, path)?;
        let declarations = self.declarations.borrow();
        let declaration = &declarations[&id];
        let type_id = ty.named().unwrap();
        let mut names = names.clone();
        names.self_type = Some(ty.clone());
        let mut defined = BTreeSet::new();
        for member in &item.items {
            let syn::ImplItem::Fn(method) = member else {
                return Err(vec![unsupported(
                    "non-method trait implementation item",
                    member.span(),
                )]);
            };
            let name = method.sig.ident.to_string();
            let scheme = declaration.methods.get(&name).ok_or_else(|| {
                vec![unsupported_shape(
                    format!("method '{name}' is absent from trait '{id}'"),
                    method.span(),
                )]
            })?;
            if !matches!(method.vis, syn::Visibility::Inherited) || method.sig.receiver().is_none()
            {
                return Err(vec![unsupported(
                    "trait impl method visibility or missing receiver",
                    method.span(),
                )]);
            }
            let (_, actual) = lower_fn_signature(&impl_function(method), &names)?;
            let expected = concrete_signature(graph, scheme, ty, method.span())?;
            if actual != expected {
                return Err(vec![unsupported_shape(
                    format!("signature mismatch for trait method '{id}::{name}': expected {expected:?}, found {actual:?}"),
                    method.span(),
                )]);
            }
            defined.insert(name);
        }
        if let Some(missing) = declaration
            .methods
            .keys()
            .find(|name| !defined.contains(*name))
        {
            return Err(vec![unsupported_shape(
                format!("missing trait method '{id}::{missing}'"),
                item.span(),
            )]);
        }
        if !self
            .implementations
            .borrow_mut()
            .entry(id.clone())
            .or_default()
            .insert(type_id.into())
        {
            return Err(vec![unsupported_shape(
                format!("duplicate impl of '{id}' for '{type_id}'"),
                item.span(),
            )]);
        }
        if names.scopes.is_none()
            || (names.exposed.contains(type_id)
                && (declaration.public
                    || names.external.exports.values().any(|target| target == &id)))
        {
            interface
                .trait_impls
                .entry(id.clone())
                .or_default()
                .insert(type_id.into());
        }
        Ok(id)
    }

    pub fn include_public_schemes(&self, interface: &mut PublicInterface) {
        let declarations = self.declarations.borrow();
        let referenced = interface
            .generic_functions
            .values()
            .flat_map(|scheme| scheme.bounds.iter().flatten())
            .chain(interface.trait_impls.keys());
        for id in referenced {
            if !interface.traits.contains_key(id) {
                interface
                    .traits
                    .insert(id.clone(), declarations[id].clone());
            }
        }
    }

    pub fn check_bounds(
        &self,
        ty: &ValueType,
        bounds: &BTreeSet<String>,
        span: Span,
    ) -> Result<()> {
        let implementations = self.implementations.borrow();
        for id in bounds {
            if !implementations
                .get(id)
                .is_some_and(|types| ty.named().is_some_and(|ty| types.contains(ty)))
            {
                return Err(vec![unsupported_shape(
                    format!("type {ty:?} does not implement trait '{id}'"),
                    span,
                )]);
            }
        }
        Ok(())
    }

    pub fn dispatch(
        &self,
        names: &Names,
        type_parameter: Option<&str>,
        ty: &ValueType,
        method: &str,
        span: Span,
    ) -> Result<Option<(String, FnSignature)>> {
        let trait_ids = if let Some(param) = type_parameter {
            names.type_bounds[param].clone()
        } else {
            names.visible_traits()
        };
        let Some(type_id) = ty.named() else {
            return Ok(None);
        };
        let implementations = self.implementations.borrow();
        let declarations = self.declarations.borrow();
        let mut candidates = trait_ids.iter().filter_map(|id| {
            if !implementations
                .get(id)
                .is_some_and(|types| types.contains(type_id))
            {
                return None;
            }
            declarations[id]
                .methods
                .get(method)
                .map(|scheme| (id, scheme))
        });
        let Some((id, scheme)) = candidates.next() else {
            return Ok(None);
        };
        if candidates.next().is_some() {
            return Err(vec![unsupported_shape(
                format!("ambiguous trait method '{method}' for '{type_id}'"),
                span,
            )]);
        }
        Ok(Some((
            method_symbol(type_id, id, method),
            concrete_signature(names.graph.unwrap(), scheme, ty, span)?,
        )))
    }
}

pub(super) fn impl_function(method: &syn::ImplItemFn) -> ItemFn {
    ItemFn {
        attrs: method.attrs.clone(),
        vis: method.vis.clone(),
        sig: method.sig.clone(),
        block: Box::new(method.block.clone()),
    }
}

fn concrete_signature(
    graph: &GenericGraph,
    scheme: &GenericFunctionSignature,
    ty: &ValueType,
    span: Span,
) -> Result<FnSignature> {
    let apply = |pattern| {
        graph
            .apply(pattern, &[Some(ty.clone())], span, &mut Vec::new())
            .map(Option::unwrap)
    };
    Ok(FnSignature {
        params: scheme.inputs.iter().map(apply).collect::<Result<_>>()?,
        result: apply(&scheme.result)?,
    })
}

pub(super) fn type_parameter(ty: &Type, names: &Names) -> Option<String> {
    match ty {
        Type::Reference(reference) => type_parameter(&reference.elem, names),
        Type::Slice(slice) => type_parameter(&slice.elem, names),
        Type::Array(array) => type_parameter(&array.elem, names),
        Type::Path(ty) if ty.qself.is_none() => {
            let name = ty.path.get_ident()?.to_string();
            names.type_bounds.contains_key(&name).then_some(name)
        }
        _ => None,
    }
}
