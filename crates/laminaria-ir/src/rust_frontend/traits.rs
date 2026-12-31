use std::cell::RefCell;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::*;
use crate::types::{
    AssociatedConstSignature, AssociatedTypeBound, ConstScalar, ConstantValue,
    GenericFunctionSignature, GenericTraitImplSignature, TraitImplItems, TraitSignature,
    TypePattern,
};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Bounds = (Vec<BTreeSet<String>>, Vec<AssociatedTypeBound>);
type Implementation = (String, BTreeMap<String, ItemFn>);
type GenericImplementation = (String, GenericTraitImplSignature, BTreeMap<String, ItemFn>);
type ReceiverCandidates = BTreeMap<String, Vec<Arc<GenericTraitImplSignature>>>;

#[derive(Clone)]
pub(super) struct DefaultMethod {
    pub unit: String,
    pub location: Location,
    pub function: ItemFn,
}

#[derive(Clone)]
struct ConstDefinition {
    unit: String,
    module: String,
    expr: SynExpr,
}

#[derive(Default)]
pub(super) struct Traits {
    declarations: RefCell<BTreeMap<String, TraitSignature>>,
    defaults: RefCell<BTreeMap<String, BTreeMap<String, DefaultMethod>>>,
    const_defaults: RefCell<BTreeMap<(String, String), ConstDefinition>>,
    implementations: RefCell<BTreeMap<(String, String), TraitImplItems>>,
    generic_implementations: RefCell<BTreeMap<String, ReceiverCandidates>>,
    active_obligations: RefCell<BTreeSet<(String, String)>>,
    active_projections: RefCell<BTreeSet<(String, String, String)>>,
    const_bodies: RefCell<BTreeMap<(String, String, String), ConstDefinition>>,
    active_constants: RefCell<BTreeSet<(String, String, String)>>,
}

impl Traits {
    pub(super) fn item_facts(&self) -> std::io::Result<Vec<RustItemFact>> {
        let mut facts = Vec::new();
        for (id, declaration) in self.declarations.borrow().iter() {
            facts.push(RustItemFact {
                kind: "trait",
                declaration: id.clone(),
                payload: serde_json::to_vec(declaration)?,
            });
        }
        for ((trait_id, receiver), items) in self.implementations.borrow().iter() {
            facts.push(RustItemFact {
                kind: "trait-impl",
                declaration: format!("{trait_id} for {receiver}"),
                payload: serde_json::to_vec(items)?,
            });
        }
        for (trait_id, families) in self.generic_implementations.borrow().iter() {
            for scheme in families.values().flatten() {
                facts.push(RustItemFact {
                    kind: "generic-impl-scheme",
                    declaration: format!(
                        "{trait_id} for {}",
                        serde_json::to_string(&scheme.receiver)?
                    ),
                    payload: serde_json::to_vec(scheme.as_ref())?,
                });
            }
        }
        Ok(facts)
    }
}

fn error(message: impl Into<String>, span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(message, span)]
}

pub(super) fn trait_id(names: &Names, path: &syn::Path) -> Result<String> {
    let mut base = path.clone();
    if let Some(last) = base.segments.last_mut() {
        last.arguments = syn::PathArguments::None;
    }
    let path_text = path_name(&base)?;
    let name = names.scoped_path(&path_text, path.span())?;
    names
        .resolve(&names.traits, &name, path.span())?
        .cloned()
        .ok_or_else(|| {
            error(
                if name.starts_with("$lib::") {
                    format!("trait semantics for '{path_text}' are outside the owned subset")
                } else {
                    format!("unknown or private trait '{path_text}'")
                },
                path.span(),
            )
        })
}

fn bound_id(names: &Names, bound: &syn::TypeParamBound) -> Result<String> {
    let syn::TypeParamBound::Trait(bound) = bound else {
        return Err(vec![unsupported("non-trait generic bound", bound.span())]);
    };
    if bound.lifetimes.is_some() || !matches!(bound.modifier, syn::TraitBoundModifier::None) {
        return Err(vec![unsupported(
            "modified or higher-ranked trait bound",
            bound.span(),
        )]);
    }
    trait_id(names, &bound.path)
        .or_else(|error| library::bound_path(&bound.path, names).ok_or(error))
}

// Every concrete type admitted by the owned value subset has a sized
// representation. Unsized types can only appear behind supported indirections.
fn sized_bound(names: &Names, bound: &syn::TypeParamBound) -> bool {
    matches!(bound, syn::TypeParamBound::Trait(bound)
        if bound.lifetimes.is_none()
            && bound.path.segments.iter().all(|segment| segment.arguments.is_empty())
            && library::path(&bound.path, names).as_deref() == Some("$lib::marker::Sized"))
}

pub(super) fn bounds(
    generics: &syn::Generics,
    names: &mut Names,
    params: &BTreeMap<String, usize>,
) -> Result<Bounds> {
    let mut result = vec![BTreeSet::new(); params.len()];
    let mut equalities = Vec::new();
    let mut add = |index: usize, bounds: &syn::punctuated::Punctuated<_, _>| {
        for bound in bounds {
            if matches!(bound, syn::TypeParamBound::Trait(bound)
                if bound.path.get_ident().is_some_and(|id| params.contains_key(&id.to_string())))
            {
                return Err(error("type parameter used as a trait bound", bound.span()));
            }
            if sized_bound(names, bound) {
                continue;
            }
            let id = bound_id(names, bound)?;
            let syn::TypeParamBound::Trait(bound) = bound else {
                unreachable!()
            };
            match &bound.path.segments.last().unwrap().arguments {
                syn::PathArguments::None => {}
                syn::PathArguments::AngleBracketed(args) => {
                    for arg in &args.args {
                        let syn::GenericArgument::AssocType(eq) = arg else {
                            return Err(vec![unsupported("trait bound argument", arg.span())]);
                        };
                        let name = eq.ident.to_string();
                        let graph = names.graph.unwrap();
                        let owner = graph
                            .traits
                            .member(BTreeSet::from([id.clone()]), &name, Member::Type, eq.span())?
                            .ok_or_else(|| {
                                error(format!("unknown associated type '{id}::{name}'"), eq.span())
                            })?;
                        equalities.push((index, owner, name, eq.ty.clone()));
                    }
                }
                args => return Err(vec![unsupported("trait bound arguments", args.span())]),
            }
            result[index].insert(id);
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
                    if let Some(ident) = ty
                        .path
                        .get_ident()
                        .filter(|_| ty.qself.is_none() && predicate.lifetimes.is_none())
                    {
                        if let Some(&index) = params.get(&ident.to_string()) {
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
    names.type_bounds = params
        .iter()
        .map(|(name, i)| (name.clone(), result[*i].clone()))
        .collect();
    let equalities = equalities
        .into_iter()
        .map(|(parameter, trait_id, item, ty)| {
            Ok(AssociatedTypeBound {
                parameter,
                trait_id,
                item,
                expected: generics::pattern(&ty, names, params)?,
            })
        })
        .collect::<Result<_>>()?;
    while result.last().is_some_and(BTreeSet::is_empty) {
        result.pop();
    }
    Ok((result, equalities))
}

pub(super) fn method_symbol(ty: &str, declaration: &str, method: &str) -> String {
    format!("{ty}::<{declaration}>::{method}")
}

#[derive(Clone, Copy)]
enum Member {
    Type,
    Const,
    Method,
}

impl Member {
    fn exists(self, declaration: &TraitSignature, item: &str) -> bool {
        match self {
            Self::Type => declaration.associated_types.contains(item),
            Self::Const => declaration.constants.contains_key(item),
            Self::Method => {
                declaration.methods.contains_key(item)
                    && !declaration.associated_functions.contains(item)
            }
        }
    }
}

fn dyn_method_issue(sig: &syn::Signature) -> Option<&'static str> {
    let Some(receiver) = sig.receiver() else {
        return Some("associated function without a receiver");
    };
    if receiver.reference.is_none() || receiver.colon_token.is_some() {
        return Some("receiver must be &self or &mut self");
    }
    if !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        return Some("generic method");
    }
    #[derive(Default)]
    struct SelfUse(bool);
    impl<'ast> Visit<'ast> for SelfUse {
        fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
            self.0 |= path
                .path
                .segments
                .first()
                .is_some_and(|segment| segment.ident == "Self");
            syn::visit::visit_type_path(self, path);
        }
    }
    let mut uses_self = SelfUse::default();
    uses_self.visit_return_type(&sig.output);
    for arg in sig.inputs.iter().skip(1) {
        uses_self.visit_fn_arg(arg);
    }
    uses_self.0.then_some("Self occurs outside the receiver")
}

fn concrete_family(ty: &ValueType) -> String {
    match ty {
        ValueType::Struct(id) | ValueType::Enum(id) => id.split('<').next().unwrap().into(),
        ValueType::Array(..) => "[]".into(),
        ValueType::Tuple(..) => "()".into(),
        ValueType::Boxed(..) => "Box".into(),
        ValueType::Vec(..) => "Vec".into(),
        ValueType::Option(..) => "Option".into(),
        ValueType::Result(..) => "Result".into(),
        _ => generics::type_id(ty),
    }
}

fn receiver_family(receiver: &TypePattern) -> Option<&str> {
    Some(match receiver {
        TypePattern::Struct(id, _) => id,
        TypePattern::Array(..) | TypePattern::ConstArray(..) => "[]",
        TypePattern::Tuple(..) => "()",
        TypePattern::Boxed(..) => "Box",
        TypePattern::Vec(..) => "Vec",
        TypePattern::Option(..) => "Option",
        TypePattern::Result(..) => "Result",
        TypePattern::Parameter(_) => "*",
        _ => return None,
    })
}

fn receiver_parameters(pattern: &TypePattern, found: &mut BTreeSet<usize>) -> bool {
    match pattern {
        TypePattern::Parameter(index) => {
            found.insert(*index);
            true
        }
        TypePattern::Const(_) | TypePattern::Concrete(_) => true,
        TypePattern::ConstArray(a, b) | TypePattern::Result(a, b) => {
            receiver_parameters(a, found) && receiver_parameters(b, found)
        }
        TypePattern::Array(inner, _)
        | TypePattern::Option(inner)
        | TypePattern::Boxed(inner)
        | TypePattern::Vec(inner) => receiver_parameters(inner, found),
        TypePattern::Struct(_, fields) | TypePattern::Tuple(fields) => {
            fields.iter().all(|field| receiver_parameters(field, found))
        }
        _ => false,
    }
}

/// Like rustc's coherence fast rejection, only rule out an intersection
/// when the headers contain a provably different type or constant.
fn headers_may_unify(left: &TypePattern, right: &TypePattern) -> bool {
    use TypePattern::*;
    let fields_may_unify = |left: &[TypePattern], right: &[TypePattern]| {
        left.len() == right.len() && left.iter().zip(right).all(|(a, b)| headers_may_unify(a, b))
    };
    match (left, right) {
        (Concrete(a), Concrete(b)) => a == b,
        (Const(a), Const(b)) => a == b,
        (Struct(a, left), Struct(b, right)) => a == b && fields_may_unify(left, right),
        (Tuple(a), Tuple(b)) => fields_may_unify(a, b),
        (Array(a, n), Array(b, m)) => n == m && headers_may_unify(a, b),
        (ConstArray(a, n), ConstArray(b, m)) => headers_may_unify(a, b) && headers_may_unify(n, m),
        (Array(a, n), ConstArray(b, m)) | (ConstArray(b, m), Array(a, n)) => {
            let fixed = Const(ConstScalar::Integer(IntWidth::Usize, *n as u64, 0));
            headers_may_unify(a, b) && headers_may_unify(&fixed, m)
        }
        (Boxed(a), Boxed(b)) | (Vec(a), Vec(b)) | (Option(a), Option(b)) => headers_may_unify(a, b),
        (Result(a, b), Result(c, d)) => headers_may_unify(a, c) && headers_may_unify(b, d),
        _ => true,
    }
}

impl Traits {
    pub fn header(&self, names: &Names, name: &str, item: &syn::ItemTrait) -> Result<()> {
        let mut errors = Vec::new();
        reject_unsupported_attrs(&item.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        if item.unsafety.is_some()
            || item.auto_token.is_some()
            || item.restriction.is_some()
            || !item.generics.params.is_empty()
            || item.generics.where_clause.is_some()
        {
            return Err(vec![unsupported(
                "trait declaration outside the owned subset",
                item.span(),
            )]);
        }
        let mut associated_types = BTreeSet::new();
        for member in &item.items {
            if let syn::TraitItem::Type(ty) = member {
                if !ty.generics.params.is_empty()
                    || ty.generics.where_clause.is_some()
                    || ty.bounds.iter().any(|bound| {
                        !sized_bound(names, bound)
                            || matches!(bound, syn::TypeParamBound::Trait(bound)
                            if !matches!(bound.modifier, syn::TraitBoundModifier::None))
                    })
                    || ty.default.is_some()
                {
                    return Err(vec![unsupported(
                        "associated type arguments, bounds or default",
                        ty.span(),
                    )]);
                }
                if !associated_types.insert(ty.ident.to_string()) {
                    return Err(error(
                        format!("duplicate associated type '{}'", ty.ident),
                        ty.span(),
                    ));
                }
            }
        }
        let supertraits = item
            .supertraits
            .iter()
            .map(|bound| {
                if let syn::TypeParamBound::Trait(trait_bound) = bound {
                    if trait_bound
                        .path
                        .segments
                        .iter()
                        .any(|s| !matches!(s.arguments, syn::PathArguments::None))
                    {
                        return Err(vec![unsupported("supertrait arguments", bound.span())]);
                    }
                }
                let id = bound_id(names, bound)?;
                if id == "$lib::default::Default" {
                    return Err(error(
                        "Default supertraits are outside the owned subset",
                        bound.span(),
                    ));
                }
                Ok(id)
            })
            .collect::<Result<_>>()?;
        let dyn_incompatible = item.items.iter().find_map(|member| match member {
            syn::TraitItem::Type(_) => Some("associated types require an object binding".into()),
            syn::TraitItem::Const(_) => Some("associated constant".into()),
            syn::TraitItem::Fn(method) => dyn_method_issue(&method.sig)
                .map(|reason| format!("{}: {reason}", method.sig.ident)),
            _ => None,
        });
        self.declarations.borrow_mut().insert(
            names.traits[name].clone(),
            TraitSignature {
                public: names.published(name, &item.vis),
                dyn_incompatible,
                methods: BTreeMap::new(),
                associated_functions: BTreeSet::new(),
                supertraits,
                associated_types,
                constants: BTreeMap::new(),
                default_methods: BTreeSet::new(),
            },
        );
        Ok(())
    }

    pub fn declare(
        &self,
        names: &Names,
        name: &str,
        item: &syn::ItemTrait,
        location: &Location,
        interface: &mut PublicInterface,
    ) -> Result<()> {
        let id = names.traits[name].clone();
        let mut declaration = self.declarations.borrow()[&id].clone();
        if self.expanded(declaration.supertraits.clone()).contains(&id) {
            return Err(error(
                format!("cyclic supertrait bound for '{id}'"),
                item.span(),
            ));
        }
        let mut names = names.clone();
        names
            .type_bounds
            .insert("Self".into(), BTreeSet::from([id.clone()]));
        let params = BTreeMap::from([("Self".into(), 0)]);
        for member in &item.items {
            match member {
                syn::TraitItem::Type(_) => {}
                syn::TraitItem::Const(item) => {
                    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
                        return Err(vec![unsupported(
                            "generic associated constant",
                            item.span(),
                        )]);
                    }
                    let name = item.ident.to_string();
                    let ty = generics::pattern(&item.ty, &names, &params)?;
                    if declaration
                        .constants
                        .insert(
                            name.clone(),
                            AssociatedConstSignature {
                                ty,
                                has_default: item.default.is_some(),
                            },
                        )
                        .is_some()
                    {
                        return Err(error(
                            format!("duplicate associated constant '{name}'"),
                            item.span(),
                        ));
                    }
                    if let Some((_, expr)) = &item.default {
                        self.const_defaults.borrow_mut().insert(
                            (id.clone(), name),
                            ConstDefinition {
                                unit: names.unit.clone(),
                                module: names.module.clone(),
                                expr: expr.clone(),
                            },
                        );
                    }
                }
                syn::TraitItem::Fn(method) => {
                    if method
                        .sig
                        .receiver()
                        .is_some_and(|receiver| receiver.colon_token.is_some())
                        || !method.sig.generics.params.is_empty()
                        || method.sig.generics.where_clause.is_some()
                    {
                        return Err(vec![unsupported(
                            "trait is not object-safe: generic trait method or explicit receiver type",
                            method.span(),
                        )]);
                    }
                    if method.sig.receiver().is_none() {
                        declaration
                            .associated_functions
                            .insert(method.sig.ident.to_string());
                    }
                    let function = ItemFn {
                        attrs: method.attrs.clone(),
                        vis: syn::Visibility::Inherited,
                        sig: method.sig.clone(),
                        block: Box::new(
                            method
                                .default
                                .clone()
                                .unwrap_or_else(|| syn::parse_quote!({})),
                        ),
                    };
                    check_fn_shape(&function)?;
                    let inputs = method
                        .sig
                        .inputs
                        .iter()
                        .map(|arg| {
                            let ty = match arg {
                                FnArg::Receiver(arg) => &arg.ty,
                                FnArg::Typed(arg) => &arg.ty,
                            };
                            generics::pattern(ty, &names, &params)
                        })
                        .collect::<Result<_>>()?;
                    let result = match &method.sig.output {
                        ReturnType::Default => TypePattern::Concrete(ValueType::Unit),
                        ReturnType::Type(_, ty) => generics::pattern(ty, &names, &params)?,
                    };
                    let name = method.sig.ident.to_string();
                    if declaration
                        .methods
                        .insert(
                            name.clone(),
                            GenericFunctionSignature {
                                parameters: 1,
                                unsafe_call: method.sig.unsafety.is_some(),
                                const_parameters: Vec::new(),
                                bounds: Vec::new(),
                                associated_bounds: Vec::new(),
                                inputs,
                                result,
                            },
                        )
                        .is_some()
                    {
                        return Err(error(
                            format!("duplicate trait method '{name}'"),
                            method.span(),
                        ));
                    }
                    if method.default.is_some() {
                        declaration.default_methods.insert(name.clone());
                        self.defaults
                            .borrow_mut()
                            .entry(id.clone())
                            .or_default()
                            .insert(
                                name,
                                DefaultMethod {
                                    unit: names.unit.clone(),
                                    location: location.clone(),
                                    function,
                                },
                            );
                    }
                }
                _ => {
                    return Err(vec![unsupported(
                        "trait item outside the owned subset",
                        member.span(),
                    )])
                }
            }
        }
        if declaration.public {
            interface.traits.insert(id.clone(), declaration.clone());
        }
        self.declarations.borrow_mut().insert(id, declaration);
        Ok(())
    }

    pub fn declare_generic_impl(
        &self,
        names: &Names,
        path: &syn::Path,
        item: &syn::ItemImpl,
        interface: &mut PublicInterface,
    ) -> Result<GenericImplementation> {
        let span = item.span();
        if path
            .segments
            .iter()
            .any(|segment| !segment.arguments.is_empty())
        {
            return Err(vec![unsupported(
                "generic trait impl arguments",
                path.span(),
            )]);
        }
        let id = trait_id(names, path)?;
        let declaration = self.declarations.borrow()[&id].clone();
        if !declaration.constants.is_empty() || !declaration.supertraits.is_empty() {
            return Err(vec![unsupported(
                "generic impl of a trait with associated constants or supertraits",
                span,
            )]);
        }
        let mut scope = names.clone();
        let params = generics::parameters(&item.generics)?;
        scope.const_parameters = generics::const_parameters(&item.generics, names)?;
        let (bounds, associated_bounds) = bounds(&item.generics, &mut scope, &params)?;
        let receiver = generics::pattern(&item.self_ty, &scope, &params)?;
        let family = receiver_family(&receiver)
            .ok_or_else(|| {
                vec![unsupported(
                    "generic trait impl receiver",
                    item.self_ty.span(),
                )]
            })?
            .to_owned();
        let mut constrained = BTreeSet::new();
        if !receiver_parameters(&receiver, &mut constrained) || constrained.len() != params.len() {
            return Err(vec![unsupported(
                "generic trait impl requires parameters inferable from its receiver",
                item.self_ty.span(),
            )]);
        }
        let local_receiver = matches!(&receiver, TypePattern::Struct(owner, _)
            if owner.starts_with(&format!("{}::", names.unit)));
        let local_trait = id.starts_with(&format!("{}::", names.unit));
        if !local_receiver && !local_trait {
            return Err(error(
                "generic impl requires a local trait or local receiver",
                span,
            ));
        }
        if self
            .generic_implementations
            .borrow()
            .get(&id)
            .is_some_and(|schemes| {
                let relevant = schemes.iter().filter(|(existing, _)| {
                    family == "*" || existing.as_str() == "*" || existing.as_str() == family
                });
                relevant
                    .flat_map(|(_, candidates)| candidates)
                    .any(|candidate| headers_may_unify(&candidate.receiver, &receiver))
            })
            || self.implementations.borrow().keys().any(|(trait_id, ty)| {
                trait_id == &id && (family == "*" || ty.split('<').next() == Some(&family))
            })
        {
            return Err(error(
                format!("potentially overlapping impl of '{id}' for '{family}'"),
                span,
            ));
        }
        // The receiver scheme identifies the impl independently of its body,
        // order, and other impls in the same receiver family.
        let fingerprint =
            Sha256::digest(serde_json::to_vec(&receiver).expect("serializable type scheme"));
        let impl_id = owned_name(
            &names.unit,
            &format!("{{impl {id} for {family}#{fingerprint:x}}}"),
        );
        let mut scheme = GenericTraitImplSignature {
            receiver,
            parameters: params.len(),
            const_parameters: generics::by_index(&scope.const_parameters),
            bounds,
            associated_bounds,
            associated_types: BTreeMap::new(),
            methods: BTreeMap::new(),
        };
        let mut methods = BTreeMap::new();
        for member in &item.items {
            match member {
                syn::ImplItem::Type(associated)
                    if declaration
                        .associated_types
                        .contains(&associated.ident.to_string())
                        && associated.generics.params.is_empty()
                        && associated.generics.where_clause.is_none()
                        && associated.defaultness.is_none()
                        && matches!(associated.vis, syn::Visibility::Inherited) =>
                {
                    let name = associated.ident.to_string();
                    let ty = generics::pattern(&associated.ty, &scope, &params)?;
                    if scheme.associated_types.insert(name.clone(), ty).is_some() {
                        return Err(error(
                            format!("duplicate associated type '{id}::{name}'"),
                            associated.span(),
                        ));
                    }
                }
                syn::ImplItem::Fn(method)
                    if declaration
                        .methods
                        .contains_key(&method.sig.ident.to_string())
                        && (method.sig.receiver().is_some()
                            != declaration
                                .associated_functions
                                .contains(&method.sig.ident.to_string()))
                        && method.sig.generics.params.is_empty()
                        && method.sig.generics.where_clause.is_none()
                        && method.defaultness.is_none()
                        && matches!(method.vis, syn::Visibility::Inherited) =>
                {
                    let name = method.sig.ident.to_string();
                    let mut function = impl_function(method);
                    function.sig.generics = item.generics.clone();
                    if methods.insert(name.clone(), function).is_some() {
                        return Err(error(
                            format!("duplicate trait method '{id}::{name}'"),
                            method.span(),
                        ));
                    }
                    let symbol = owned_name(&impl_id, &name);
                    scheme.methods.insert(name, symbol);
                }
                _ => {
                    return Err(vec![unsupported(
                        "generic trait implementation item",
                        member.span(),
                    )])
                }
            }
        }
        for name in &declaration.associated_types {
            if !scheme.associated_types.contains_key(name) {
                return Err(error(
                    format!("missing associated type '{id}::{name}'"),
                    span,
                ));
            }
        }
        for name in declaration.methods.keys() {
            if !scheme.methods.contains_key(name) {
                return Err(error(
                    format!("generic impl requires an explicit trait method '{id}::{name}'"),
                    span,
                ));
            }
        }
        let exported_trait = declaration.public || names.exposed.contains(&id);
        let exported_receiver = match &scheme.receiver {
            TypePattern::Struct(owner, _) => names.exposed.contains(owner) || !local_receiver,
            _ => true,
        };
        if names.scopes.is_none() || (exported_trait && exported_receiver) {
            interface
                .generic_trait_impls
                .entry(id.clone())
                .or_default()
                .insert(impl_id, scheme.clone());
        }
        self.generic_implementations
            .borrow_mut()
            .entry(id.clone())
            .or_default()
            .entry(family)
            .or_default()
            .push(Arc::new(scheme.clone()));
        Ok((id, scheme, methods))
    }

    pub fn verify_generic_method(
        &self,
        id: &str,
        symbol: &str,
        method: &str,
        actual: &mut GenericFunctionSignature,
        span: Span,
    ) -> Result<()> {
        let schemes = self.generic_implementations.borrow();
        let implementation = schemes[id]
            .values()
            .flatten()
            .find(|scheme| {
                scheme
                    .methods
                    .get(method)
                    .is_some_and(|method| method == symbol)
            })
            .unwrap();
        let declarations = self.declarations.borrow();
        let expected = &declarations[id].methods[method];
        let arguments = (0..actual.parameters)
            .map(TypePattern::Parameter)
            .collect::<Vec<_>>();
        let project = |receiver: &TypePattern, trait_id: &str, item: &str| {
            if receiver == &implementation.receiver && trait_id == id {
                implementation.associated_types.get(item).cloned()
            } else {
                None
            }
        };
        let instantiate = |ty: &TypePattern| {
            ty.substitute_with(std::slice::from_ref(&implementation.receiver), &project)
        };
        let normalize = |ty: &TypePattern| ty.substitute_with(&arguments, &project);
        if expected.unsafe_call != actual.unsafe_call
            || !actual
                .inputs
                .iter()
                .map(normalize)
                .eq(expected.inputs.iter().map(instantiate))
            || normalize(&actual.result) != instantiate(&expected.result)
        {
            return Err(error(
                format!("signature mismatch for trait method '{id}::{method}'"),
                span,
            ));
        }
        // Use the normalized contract in A6 and in the signature of each caller.
        actual.inputs = expected.inputs.iter().map(instantiate).collect();
        actual.result = instantiate(&expected.result);
        Ok(())
    }

    pub fn implementation(
        &self,
        names: &Names,
        ty: &ValueType,
        path: &syn::Path,
        item: &syn::ItemImpl,
        interface: &mut PublicInterface,
    ) -> Result<Implementation> {
        if path
            .segments
            .iter()
            .any(|segment| !matches!(segment.arguments, syn::PathArguments::None))
        {
            return Err(vec![unsupported("trait impl arguments", item.span())]);
        }
        let id = trait_id(names, path)?;
        let declaration = self
            .declarations
            .borrow()
            .get(&id)
            .cloned()
            .ok_or_else(|| {
                error(
                    format!("trait implementation for '{id}' requires its source graph"),
                    item.span(),
                )
            })?;
        let graph = names.graph.unwrap();
        if self.generic_candidates(&id, ty).into_iter().any(|scheme| {
            let mut args = vec![None; scheme.parameters];
            graph
                .infer(&scheme.receiver, ty, &mut args, item.span())
                .is_ok()
        }) {
            return Err(error(
                format!(
                    "potentially overlapping impl of '{id}' for {}",
                    concrete_family(ty)
                ),
                item.span(),
            ));
        }
        let type_id = ty.named().unwrap();
        let names = names.clone().with_receiver(ty.clone(), Some(&id));
        let mut methods = BTreeMap::new();
        let mut types = BTreeMap::new();
        let mut constants = BTreeSet::new();
        for member in &item.items {
            match member {
                syn::ImplItem::Type(associated) => {
                    let name = associated.ident.to_string();
                    if !declaration.associated_types.contains(&name)
                        || types.contains_key(&name)
                        || !associated.generics.params.is_empty()
                        || associated.generics.where_clause.is_some()
                        || associated.defaultness.is_some()
                        || !matches!(associated.vis, syn::Visibility::Inherited)
                    {
                        return Err(error(
                            format!("invalid or duplicate associated type '{id}::{name}'"),
                            associated.span(),
                        ));
                    }
                    types.insert(name, lower_type(&associated.ty, &names)?);
                }
                syn::ImplItem::Const(associated) => {
                    let name = associated.ident.to_string();
                    if !declaration.constants.contains_key(&name)
                        || !constants.insert(name.clone())
                        || !associated.generics.params.is_empty()
                        || associated.generics.where_clause.is_some()
                        || associated.defaultness.is_some()
                        || !matches!(associated.vis, syn::Visibility::Inherited)
                    {
                        return Err(error(
                            format!("invalid or duplicate associated constant '{id}::{name}'"),
                            associated.span(),
                        ));
                    }
                    self.const_bodies.borrow_mut().insert(
                        (id.clone(), type_id.into(), name),
                        ConstDefinition {
                            unit: names.unit.clone(),
                            module: names.module.clone(),
                            expr: associated.expr.clone(),
                        },
                    );
                }
                syn::ImplItem::Fn(method) => {
                    let name = method.sig.ident.to_string();
                    if !declaration.methods.contains_key(&name)
                        || methods.contains_key(&name)
                        || method.defaultness.is_some()
                        || !matches!(method.vis, syn::Visibility::Inherited)
                        || (method.sig.receiver().is_some()
                            == declaration.associated_functions.contains(&name))
                    {
                        return Err(error(
                            format!("invalid or duplicate trait method '{id}::{name}'"),
                            method.span(),
                        ));
                    }
                    methods.insert(name, impl_function(method));
                }
                _ => {
                    return Err(vec![unsupported(
                        "trait implementation item",
                        member.span(),
                    )])
                }
            }
        }
        for associated in &declaration.associated_types {
            if !types.contains_key(associated) {
                return Err(error(
                    format!("missing associated type '{id}::{associated}'"),
                    item.span(),
                ));
            }
        }
        for (name, signature) in &declaration.constants {
            if !signature.has_default && !constants.contains(name) {
                return Err(error(
                    format!("missing associated constant '{id}::{name}'"),
                    item.span(),
                ));
            }
        }
        for method in declaration.methods.keys() {
            if !methods.contains_key(method) && !declaration.default_methods.contains(method) {
                return Err(error(
                    format!("missing trait method '{id}::{method}'"),
                    item.span(),
                ));
            }
        }
        if self
            .implementations
            .borrow_mut()
            .insert(
                (id.clone(), type_id.into()),
                TraitImplItems {
                    types,
                    constants: BTreeMap::new(),
                },
            )
            .is_some()
        {
            return Err(error(
                format!("duplicate impl of '{id}' for '{type_id}'"),
                item.span(),
            ));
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
        Ok((id, methods))
    }

    pub fn defaults(&self, declaration: &str) -> BTreeMap<String, DefaultMethod> {
        self.defaults
            .borrow()
            .get(declaration)
            .cloned()
            .unwrap_or_default()
    }

    pub fn verify_impl(
        &self,
        id: &str,
        ty: &ValueType,
        item: &syn::ItemImpl,
        names: &Names,
    ) -> Result<()> {
        let declaration = self.declarations.borrow()[id].clone();
        for parent in self.expanded(declaration.supertraits) {
            if !self.implemented(names.graph.unwrap(), &parent, ty, item.span()) {
                return Err(error(
                    format!(
                        "type {ty:?} does not implement supertrait '{parent}' required by '{id}'"
                    ),
                    item.span(),
                ));
            }
        }
        let graph = names.graph.unwrap();
        let scope = names.clone().with_receiver(ty.clone(), Some(id));
        for member in &item.items {
            match member {
                syn::ImplItem::Fn(method) => {
                    let name = method.sig.ident.to_string();
                    let scheme = &declaration.methods[&name];
                    if scheme.unsafe_call != method.sig.unsafety.is_some() {
                        return Err(error(
                            format!("safety mismatch for trait method '{id}::{name}'"),
                            method.span(),
                        ));
                    }
                    let expected = concrete_signature(graph, scheme, ty, method.span())?;
                    let (_, actual) = lower_fn_signature(&impl_function(method), &scope)?;
                    if actual != expected {
                        return Err(error(format!("signature mismatch for trait method '{id}::{name}': expected {expected:?}, found {actual:?}"), method.span()));
                    }
                }
                syn::ImplItem::Const(item) => {
                    let name = item.ident.to_string();
                    let expected = apply(graph, &declaration.constants[&name].ty, ty, item.span())?;
                    let actual = lower_type(&item.ty, &scope)?;
                    if actual != expected {
                        return Err(error(format!("associated constant type mismatch for '{id}::{name}': expected {expected:?}, found {actual:?}"), item.span()));
                    }
                }
                _ => {}
            }
        }
        for name in declaration.constants.keys() {
            self.constant_value(id, ty, name, names, item.span())?;
        }
        Ok(())
    }

    fn expanded(&self, mut ids: BTreeSet<String>) -> BTreeSet<String> {
        let mut next = ids.iter().cloned().collect::<Vec<_>>();
        let declarations = self.declarations.borrow();
        while let Some(id) = next.pop() {
            if library::bound(&id).is_some() {
                continue;
            }
            for parent in &declarations[&id].supertraits {
                if ids.insert(parent.clone()) {
                    next.push(parent.clone());
                }
            }
        }
        ids
    }

    fn member(
        &self,
        ids: BTreeSet<String>,
        item: &str,
        member: Member,
        span: Span,
    ) -> Result<Option<String>> {
        let ids = self.expanded(ids);
        let declarations = self.declarations.borrow();
        let mut candidates = ids
            .into_iter()
            .filter(|id| library::bound(id).is_none())
            .filter(|id| member.exists(&declarations[id], item));
        let first = candidates.next();
        if candidates.next().is_some() {
            return Err(error(format!("ambiguous trait member '{item}'"), span));
        }
        Ok(first)
    }

    pub fn include_public_schemes(&self, interface: &mut PublicInterface) {
        fn object_traits(ty: &ValueType, ids: &mut BTreeSet<String>) {
            if let ValueType::Dyn(_, id) = ty.referent() {
                ids.insert(id.clone());
            }
            for child in ty.referent().structural_children() {
                object_traits(child, ids);
            }
        }
        let mut object_contracts = BTreeSet::new();
        for ty in interface
            .functions
            .values()
            .flat_map(FnSignature::types)
            .chain(
                interface
                    .layouts
                    .structs
                    .values()
                    .flatten()
                    .map(|field| &field.ty),
            )
            .chain(
                interface
                    .layouts
                    .enums
                    .values()
                    .flatten()
                    .flat_map(|variant| &variant.payload),
            )
        {
            object_traits(ty, &mut object_contracts);
        }
        let roots = interface
            .traits
            .keys()
            .cloned()
            .chain(
                interface
                    .generic_functions
                    .values()
                    .flat_map(|scheme| scheme.bounds.iter().flatten().cloned()),
            )
            .chain(
                interface
                    .generic_structs
                    .values()
                    .flat_map(|scheme| scheme.bounds.iter().flatten().cloned()),
            )
            .chain(interface.trait_impls.keys().cloned())
            .chain(interface.generic_trait_impls.keys().cloned())
            .chain(interface.generic_trait_impls.values().flat_map(|impls| {
                impls
                    .values()
                    .flat_map(|scheme| scheme.bounds.iter().flatten().cloned())
            }))
            .chain(object_contracts)
            .collect();
        let declarations = self.declarations.borrow();
        for id in self.expanded(roots) {
            if library::bound(&id).is_some() {
                continue;
            }
            interface
                .traits
                .entry(id.clone())
                .or_insert_with(|| declarations[&id].clone());
        }
        let implementations = self.implementations.borrow();
        for (id, types) in &interface.trait_impls {
            for ty in types {
                let items = &implementations[&(id.clone(), ty.clone())];
                if !items.types.is_empty() || !items.constants.is_empty() {
                    interface
                        .trait_impl_items
                        .entry(id.clone())
                        .or_default()
                        .insert(ty.clone(), items.clone());
                }
            }
        }
    }

    fn concrete_impl(&self, id: &str, ty: &ValueType) -> bool {
        ty.named().is_some_and(|ty| {
            self.implementations
                .borrow()
                .contains_key(&(id.into(), ty.into()))
        })
    }

    fn generic_candidates(&self, id: &str, ty: &ValueType) -> Vec<Arc<GenericTraitImplSignature>> {
        let all = self.generic_implementations.borrow();
        let Some(schemes) = all.get(id) else {
            return Vec::new();
        };
        schemes
            .get("*")
            .into_iter()
            .chain(schemes.get(&concrete_family(ty)))
            .flatten()
            .cloned()
            .collect()
    }

    fn select_generic(
        &self,
        graph: &GenericGraph,
        id: &str,
        ty: &ValueType,
        span: Span,
    ) -> Result<Option<(Arc<GenericTraitImplSignature>, Vec<generics::Argument>)>> {
        let mut matches = self
            .generic_candidates(id, ty)
            .into_iter()
            .filter_map(|scheme| {
                let mut args = vec![None; scheme.parameters];
                graph.infer(&scheme.receiver, ty, &mut args, span).ok()?;
                Some((scheme, args))
            });
        let Some((scheme, inferred)) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(error(
                format!("multiple applicable impl headers for '{id}' and {ty:?}"),
                span,
            ));
        }
        let arguments = inferred
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                error(
                    "could not infer generic trait implementation arguments",
                    span,
                )
            })?;
        let key = (id.to_owned(), generics::type_id(ty));
        {
            let mut active = self.active_obligations.borrow_mut();
            if active.len() >= 64 || !active.insert(key.clone()) {
                return Err(error(
                    format!("recursive trait obligation '{id}' for {ty:?}"),
                    span,
                ));
            }
        }
        let result = graph.check_parameter_bounds(
            &scheme.const_parameters,
            &scheme.bounds,
            &scheme.associated_bounds,
            &arguments,
            span,
        );
        self.active_obligations.borrow_mut().remove(&key);
        result?;
        Ok(Some((scheme, arguments)))
    }

    fn implemented(&self, graph: &GenericGraph, id: &str, ty: &ValueType, span: Span) -> bool {
        self.concrete_impl(id, ty)
            || self
                .select_generic(graph, id, ty, span)
                .is_ok_and(|found| found.is_some())
    }

    pub fn check_dyn(&self, id: &str, span: Span) -> Result<()> {
        let ids = self.expanded(BTreeSet::from([id.into()]));
        let declarations = self.declarations.borrow();
        for owner in ids {
            let reason = declarations
                .get(&owner)
                .map_or(Some("unsupported object supertrait"), |declaration| {
                    declaration.dyn_incompatible.as_deref()
                });
            if let Some(reason) = reason {
                return Err(error(
                    format!("trait '{id}' is not object-safe: {owner}: {reason}"),
                    span,
                ));
            }
        }
        Ok(())
    }

    pub fn dyn_methods(&self, id: &str) -> Vec<(String, String, GenericFunctionSignature)> {
        let ids = self.expanded(BTreeSet::from([id.into()]));
        let declarations = self.declarations.borrow();
        ids.iter()
            .flat_map(|owner| {
                declarations[owner]
                    .methods
                    .iter()
                    .map(move |(method, scheme)| (owner.clone(), method.clone(), scheme.clone()))
            })
            .collect()
    }

    pub fn check_bounds(
        &self,
        graph: &GenericGraph,
        ty: &ValueType,
        bounds: &BTreeSet<String>,
        span: Span,
    ) -> Result<()> {
        for id in self.expanded(bounds.clone()) {
            if !self.concrete_impl(&id, ty) && self.select_generic(graph, &id, ty, span)?.is_none()
            {
                return Err(error(
                    format!("type {ty:?} does not implement trait '{id}'"),
                    span,
                ));
            }
        }
        Ok(())
    }

    pub fn project(
        &self,
        graph: &GenericGraph,
        ty: &ValueType,
        id: &str,
        item: &str,
        span: Span,
    ) -> Result<ValueType> {
        if let Some((scheme, args)) = self.select_generic(graph, id, ty, span)? {
            if let Some(pattern) = scheme.associated_types.get(item) {
                let key = (id.into(), generics::type_id(ty), item.into());
                {
                    let mut active = self.active_projections.borrow_mut();
                    if active.len() >= 64 || !active.insert(key.clone()) {
                        return Err(error(
                            format!("recursive associated type '{id}::{item}' for {ty:?}"),
                            span,
                        ));
                    }
                }
                let args = args.into_iter().map(Some).collect::<Vec<_>>();
                let projected = graph.apply(pattern, &args, span, &mut Vec::new());
                self.active_projections.borrow_mut().remove(&key);
                if let Some(ty) = projected? {
                    return Ok(ty);
                }
            }
        } else if let Some(ty) = ty.named().and_then(|name| {
            self.implementations
                .borrow()
                .get(&(id.into(), name.into()))?
                .types
                .get(item)
                .cloned()
        }) {
            return Ok(ty);
        }
        Err(error(
            format!("missing associated type '{id}::{item}' for {ty:?}"),
            span,
        ))
    }

    fn constant_value(
        &self,
        id: &str,
        ty: &ValueType,
        item: &str,
        names: &Names,
        span: Span,
    ) -> Result<ConstantValue> {
        self.check_bounds(names.graph.unwrap(), ty, &BTreeSet::from([id.into()]), span)?;
        let impl_key = (id.into(), ty.named().unwrap().into());
        if let Some(value) = self.implementations.borrow()[&impl_key]
            .constants
            .get(item)
            .cloned()
        {
            return Ok(value);
        }
        let key = (id.into(), ty.named().unwrap().into(), item.into());
        let source = self
            .const_bodies
            .borrow()
            .get(&key)
            .cloned()
            .or_else(|| {
                self.const_defaults
                    .borrow()
                    .get(&(id.into(), item.into()))
                    .cloned()
            })
            .ok_or_else(|| error(format!("unknown associated constant '{id}::{item}'"), span))?;
        let signature = self.declarations.borrow()[id].constants[item].ty.clone();
        if !self.active_constants.borrow_mut().insert(key.clone()) {
            return Err(error(
                format!("cyclic associated constant '{id}::{item}'"),
                span,
            ));
        }
        let result: Result<ConstantValue> = (|| {
            let scope = names
                .in_definition(&source.unit, &source.module)
                .with_receiver(ty.clone(), Some(id));
            let expected = apply(names.graph.unwrap(), &signature, ty, span)?;
            let value = declarations::evaluate(&source.expr, &scope, Some(&expected))?;
            declarations::require_type(&value, &expected, source.expr.span())?;
            Ok(value)
        })();
        self.active_constants.borrow_mut().remove(&key);
        let value: ConstantValue = result?;
        self.implementations
            .borrow_mut()
            .get_mut(&impl_key)
            .unwrap()
            .constants
            .insert(item.into(), value.clone());
        Ok(value)
    }

    pub fn method_target(
        &self,
        graph: &GenericGraph,
        ty: &ValueType,
        id: &str,
        method: &str,
        caller: &str,
        span: Span,
    ) -> Result<String> {
        if self.concrete_impl(id, ty) {
            return Ok(method_symbol(ty.named().unwrap(), id, method));
        }
        if let Some((scheme, arguments)) = self.select_generic(graph, id, ty, span)? {
            return graph.request(&scheme.methods[method], arguments, caller, span);
        }
        Err(error(
            format!("type {ty:?} does not implement trait '{id}'"),
            span,
        ))
    }

    pub fn dispatch(
        &self,
        names: &Names,
        type_parameter: Option<&str>,
        ty: &ValueType,
        method: &str,
        caller: &str,
        span: Span,
    ) -> Result<Option<(String, FnSignature, bool)>> {
        let graph = names.graph.unwrap();
        let ids = match type_parameter {
            Some(param) => names.type_bounds[param].clone(),
            None => names
                .visible_traits()
                .into_iter()
                .filter(|id| self.implemented(graph, id, ty, span))
                .collect(),
        };
        let Some(id) = self.member(ids, method, Member::Method, span)? else {
            return Ok(None);
        };
        let scheme = self.declarations.borrow()[&id].methods[method].clone();
        Ok(Some((
            self.method_target(graph, ty, &id, method, caller, span)?,
            concrete_signature(graph, &scheme, ty, span)?,
            scheme.unsafe_call,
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

fn apply(
    graph: &GenericGraph,
    pattern: &TypePattern,
    ty: &ValueType,
    span: Span,
) -> Result<ValueType> {
    graph
        .apply(
            pattern,
            &[Some(generics::Argument::Type(ty.clone()))],
            span,
            &mut Vec::new(),
        )
        .map(Option::unwrap)
}

pub(super) fn concrete_signature(
    graph: &GenericGraph,
    scheme: &GenericFunctionSignature,
    ty: &ValueType,
    span: Span,
) -> Result<FnSignature> {
    Ok(FnSignature {
        params: scheme
            .inputs
            .iter()
            .map(|pattern| apply(graph, pattern, ty, span))
            .collect::<Result<_>>()?,
        result: apply(graph, &scheme.result, ty, span)?,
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

fn qualified_trait(
    names: &Names,
    qself: &syn::QSelf,
    path: &syn::Path,
) -> Result<BTreeSet<String>> {
    if qself.position + 1 != path.segments.len() || qself.position == 0 {
        return Err(vec![unsupported(
            "qualified associated item path",
            path.span(),
        )]);
    }
    let mut prefix = path.clone();
    prefix.segments.pop();
    prefix.segments.pop_punct();
    if prefix
        .segments
        .iter()
        .any(|segment| !segment.arguments.is_empty())
    {
        return Err(vec![unsupported("qualified trait arguments", path.span())]);
    }
    Ok(BTreeSet::from([trait_id(names, &prefix)?]))
}

pub(super) fn qualified_call(
    path: &syn::ExprPath,
    args: &syn::punctuated::Punctuated<SynExpr, syn::Token![,]>,
    ctx: &mut Ctx,
) -> Result<Expr> {
    let span = path.span();
    let graph = ctx.names.graph.ok_or_else(|| {
        vec![unsupported(
            "qualified trait calls require a source graph",
            span,
        )]
    })?;
    let self_type = path.qself.as_ref().unwrap();
    let trait_id = qualified_trait(ctx.names, self_type, &path.path)?
        .pop_first()
        .unwrap();
    if let Some(param) = type_parameter(&self_type.ty, ctx.names) {
        if matches!(self_type.ty.as_ref(), Type::Path(ty) if ty.path.is_ident(&param))
            && !graph
                .traits
                .expanded(ctx.names.type_bounds[&param].clone())
                .contains(&trait_id)
        {
            return Err(error(
                format!("no trait bound on '{param}' provides '{trait_id}'"),
                span,
            ));
        }
    }
    let ty = lower_type(&self_type.ty, ctx.names)?;
    let member = path.path.segments.last().unwrap();
    if !member.arguments.is_empty() {
        return Err(vec![unsupported(
            "qualified generic trait method arguments",
            span,
        )]);
    }
    let method = member.ident.to_string();
    let scheme = graph.traits.declarations.borrow()[&trait_id]
        .methods
        .get(&method)
        .cloned()
        .ok_or_else(|| error(format!("unknown trait method '{trait_id}::{method}'"), span))?;
    let identifier =
        graph
            .traits
            .method_target(graph, &ty, &trait_id, &method, ctx.types.function, span)?;
    if scheme.unsafe_call {
        ctx.require_unsafe(&format!("call to unsafe method '{identifier}'"), span)?;
    }
    let signature = concrete_signature(graph, &scheme, &ty, span)?;
    for ty in signature.types() {
        ctx.load_layout(ty, span)?;
    }
    generics::check_arity(&identifier, args.len(), signature.params.len(), span)?;
    let args = lower_call_args(args, &signature.params, ctx)?;
    ctx.types
        .signatures
        .to_mut()
        .insert(identifier.clone(), signature);
    Ok(Expr::Call(FnId(identifier), args, ctx.prov(span)))
}

pub(super) fn symbolic_projection(
    path: &syn::TypePath,
    names: &Names,
    params: &BTreeMap<String, usize>,
) -> Result<Option<TypePattern>> {
    let Some(graph) = names.graph else {
        return Ok(None);
    };
    let (receiver, bounds) = if let Some(qself) = &path.qself {
        (
            generics::pattern(&qself.ty, names, params)?,
            qualified_trait(names, qself, &path.path)?,
        )
    } else {
        let mut parts = path.path.segments.iter();
        let Some(base) = parts.next().filter(|_| parts.len() == 1) else {
            return Ok(None);
        };
        let name = base.ident.to_string();
        let receiver = if let Some(&index) = params.get(&name) {
            TypePattern::Parameter(index)
        } else if let Some(receiver) = names.symbolic_self.as_ref().filter(|_| name == "Self") {
            receiver.clone()
        } else {
            return Ok(None);
        };
        (
            receiver,
            names.type_bounds.get(&name).cloned().unwrap_or_default(),
        )
    };
    let member = path.path.segments.last().unwrap();
    if !member.arguments.is_empty() {
        return Err(vec![unsupported(
            "generic associated type arguments",
            member.span(),
        )]);
    }
    let item = member.ident.to_string();
    let trait_id = graph
        .traits
        .member(bounds, &item, Member::Type, path.span())?
        .ok_or_else(|| {
            error(
                format!("no trait bound provides associated type '{item}'"),
                path.span(),
            )
        })?;
    Ok(Some(TypePattern::Projection {
        receiver: Box::new(receiver),
        trait_id,
        item,
    }))
}

pub(super) fn concrete_projection(
    path: &syn::TypePath,
    names: &Names,
) -> Result<Option<ValueType>> {
    let mut params = names.type_args.clone();
    if let Some(ty) = &names.self_type {
        params.insert("Self".into(), ty.clone());
    }
    let indices = params
        .keys()
        .enumerate()
        .map(|(i, name)| (name.clone(), i))
        .collect();
    let Some(projection) = symbolic_projection(path, names, &indices)? else {
        return Ok(None);
    };
    names.graph.unwrap().apply(
        &projection,
        &params
            .into_values()
            .map(|ty| Some(generics::Argument::Type(ty)))
            .collect::<Vec<_>>(),
        path.span(),
        &mut Vec::new(),
    )
}

pub(super) fn constant(path: &syn::ExprPath, names: &Names) -> Result<Option<ConstantValue>> {
    let span = path.span();
    let Some(item) = path
        .path
        .segments
        .last()
        .filter(|_| path.path.segments.len() >= 2)
    else {
        return Ok(None);
    };
    let item = item.ident.to_string();
    let mut base = path.path.clone();
    base.segments.pop();
    base.segments.pop_punct();
    let (ty, provided, qualified) = if let Some(qself) = &path.qself {
        (
            lower_type(&qself.ty, names)?,
            qualified_trait(names, qself, &path.path)?,
            true,
        )
    } else {
        let parameter = base
            .get_ident()
            .and_then(|base| names.type_bounds.get(&base.to_string()));
        let Ok(ty) = lower_type(
            &Type::Path(syn::TypePath {
                qself: None,
                path: base,
            }),
            names,
        ) else {
            return Ok(None);
        };
        (
            ty,
            parameter.cloned().unwrap_or_default(),
            parameter.is_some(),
        )
    };
    if !qualified {
        if let Some(type_id) = ty.named() {
            if let Some(value) = names
                .declarations
                .inherent_value(type_id, &item, names, span)?
            {
                return Ok(Some(value));
            }
        }
        if let Some(width) = ty.integer() {
            let bits = match item.as_str() {
                "MIN" => width.min() as u128,
                "MAX" => width.max(),
                _ => return Ok(None),
            };
            return Ok(Some(if width.bits() == 128 {
                ConstantValue::WideInteger(crate::types::WideInteger::new(bits), width)
            } else {
                ConstantValue::Integer(bits as i64, width)
            }));
        }
    }
    let Some(graph) = names.graph else {
        return Ok(None);
    };
    let provided = if qualified {
        provided
    } else {
        names
            .visible_traits()
            .into_iter()
            .filter(|id| graph.traits.concrete_impl(id, &ty))
            .collect()
    };
    let Some(id) = graph.traits.member(provided, &item, Member::Const, span)? else {
        if qualified {
            return Err(error(
                format!("no trait bound provides associated constant '{item}'"),
                span,
            ));
        }
        return Ok(None);
    };
    graph
        .traits
        .constant_value(&id, &ty, &item, names, span)
        .map(Some)
}
