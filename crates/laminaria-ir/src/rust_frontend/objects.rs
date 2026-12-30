use super::*;
use crate::types::{DynKind, LibraryOp};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

fn emit(op: LibraryOp, args: Vec<Expr>, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    collections::op(CollectionOp::Library(op), args, ctx, span)
}

pub(super) fn type_of(ty: &Type, names: &Names) -> Result<Option<ValueType>> {
    let (kind, object) = match ty {
        Type::Reference(reference) => {
            let Type::TraitObject(object) = reference.elem.as_ref() else {
                return Ok(None);
            };
            (
                if reference.mutability.is_some() {
                    DynKind::Mut
                } else {
                    DynKind::Ref
                },
                object,
            )
        }
        Type::Path(path) if path.qself.is_none() => {
            let Some(last) = path.path.segments.last() else {
                return Ok(None);
            };
            let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
                return Ok(None);
            };
            let Some(syn::GenericArgument::Type(Type::TraitObject(object))) =
                args.args.first().filter(|_| args.args.len() == 1)
            else {
                return Ok(None);
            };
            let mut base = path.path.clone();
            base.segments.last_mut().unwrap().arguments = syn::PathArguments::None;
            let name = path_name(&base)?;
            let kind = match names.scoped_path(&name, ty.span()).ok().as_deref() {
                Some("$lib::boxed::Box") => DynKind::Box,
                Some("$lib::sync::Arc") => DynKind::Arc,
                _ if name == "Box" && names.ty(&name, ty.span()).is_err() => DynKind::Box,
                _ => return Ok(None),
            };
            (kind, object)
        }
        _ => return Ok(None),
    };
    let graph = names
        .graph
        .ok_or_else(|| vec![unsupported("dyn requires source graph lowering", ty.span())])?;
    let mut bounds = object.bounds.iter();
    let Some(syn::TypeParamBound::Trait(bound)) = bounds.next() else {
        return Err(vec![unsupported(
            "dyn requires one principal trait",
            object.span(),
        )]);
    };
    if bounds.next().is_some()
        || bound.lifetimes.is_some()
        || !matches!(bound.modifier, syn::TraitBoundModifier::None)
        || bound
            .path
            .segments
            .iter()
            .any(|segment| !segment.arguments.is_empty())
    {
        return Err(vec![unsupported(
            "dyn trait bounds outside the owned subset",
            object.span(),
        )]);
    }
    let id = traits::trait_id(names, &bound.path)?;
    graph.traits.check_dyn(&id, object.span())?;
    Ok(Some(ValueType::Dyn(kind, id)))
}

pub(super) fn coerce(
    value: Expr,
    kind: DynKind,
    trait_id: &str,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    let actual = ctx.type_of(&value, span)?;
    if let ValueType::Dyn(actual_kind, id) = &actual {
        if *actual_kind == kind && id == trait_id {
            return Ok(value);
        }
        if *actual_kind == DynKind::Mut && kind == DynKind::Ref && id == trait_id {
            return emit(LibraryOp::DynBorrow(false), vec![value], ctx, span);
        }
    }
    let concrete = kind.concrete(&actual).ok_or_else(|| {
        vec![unsupported_shape(
            format!(
                "cannot coerce {actual:?} to {:?}",
                ValueType::Dyn(kind, trait_id.into())
            ),
            span,
        )]
    })?;
    let graph = ctx.names.graph.unwrap();
    graph
        .traits
        .check_bounds(graph, concrete, &BTreeSet::from([trait_id.into()]), span)?;
    let mut methods = Vec::new();
    for (owner, method, scheme) in graph.traits.dyn_methods(trait_id) {
        let symbol = graph.traits.method_target(
            graph,
            concrete,
            &owner,
            &method,
            ctx.types.function,
            span,
        )?;
        let signature = traits::concrete_signature(graph, &scheme, concrete, span)?;
        for ty in signature.types() {
            ctx.load_layout(ty, span)?;
        }
        ctx.types
            .signatures
            .to_mut()
            .insert(symbol.clone(), signature);
        methods.push(FnId(symbol));
    }
    emit(
        LibraryOp::DynUpcast {
            kind,
            trait_id: trait_id.into(),
            methods,
        },
        vec![value],
        ctx,
        span,
    )
}

pub(super) fn borrow(reference: &syn::ExprReference, ctx: &mut Ctx) -> Result<Option<Expr>> {
    let SynExpr::Unary(deref) = reference.expr.as_ref() else {
        return Ok(None);
    };
    if !matches!(deref.op, syn::UnOp::Deref(_)) {
        return Ok(None);
    }
    let value = lower_expr(&deref.expr, ctx, None);
    let Ok(value) = value else { return Ok(None) };
    let span = reference.span();
    let ty = ctx.type_of(&value, span)?;
    if !matches!(ty.referent(), ValueType::Dyn(..)) {
        return Ok(None);
    }
    let mutable = reference.mutability.is_some();
    if mutable && matches!(ty, ValueType::Dyn(DynKind::Box, _)) {
        ctx.place(&value, true, span)?;
    }
    emit(LibraryOp::DynBorrow(mutable), vec![value], ctx, span).map(Some)
}

pub(super) fn has_method(ty: &ValueType, method: &str, names: &Names) -> bool {
    let ValueType::Dyn(_, id) = ty.referent() else {
        return false;
    };
    names
        .graph
        .unwrap()
        .traits
        .dyn_methods(id)
        .iter()
        .any(|(_, name, _)| name == method)
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Expr> {
    let ValueType::Dyn(kind, id) = ty.referent() else {
        unreachable!("dyn receiver")
    };
    let span = call.span();
    let graph = ctx.names.graph.unwrap();
    let methods = graph.traits.dyn_methods(id);
    let mut matching = methods
        .iter()
        .enumerate()
        .filter(|(_, (_, name, _))| call.method == name);
    let Some((slot, (_, _, scheme))) = matching.next() else {
        return Err(vec![unsupported_shape(
            format!("trait '{id}' has no method '{}'", call.method),
            span,
        )]);
    };
    if matching.next().is_some() || call.turbofish.is_some() {
        return Err(vec![unsupported_shape(
            format!("ambiguous or generic dyn method '{}'", call.method),
            span,
        )]);
    }
    if scheme.unsafe_call {
        ctx.require_unsafe(
            &format!("call to unsafe method '{id}::{}'", call.method),
            span,
        )?;
    }
    let mut signature = traits::concrete_signature(graph, scheme, &ValueType::U8, span)?;
    let mutable = matches!(
        signature.params.remove(0),
        ValueType::Ref { mutable: true, .. }
    );
    for ty in signature.types() {
        ctx.load_layout(ty, span)?;
    }
    if mutable && matches!(ty, ValueType::Dyn(DynKind::Box, _)) {
        ctx.place(&receiver, true, span)?;
    }
    let mut args = lower_call_args(&call.args, &signature.params, ctx)?;
    let op = LibraryOp::DynCall {
        slot,
        mutable,
        signature,
    };
    if !kind.borrowed() && ty == ty.referent() && ctx.place(&receiver, false, span).is_err() {
        let local = LocalId(ctx.next_local);
        ctx.next_local += 1;
        args.insert(0, Expr::Local(local, ctx.prov(span)));
        return Ok(Expr::Let {
            local,
            value: Box::new(receiver),
            body: Box::new(Expr::Collection(
                CollectionOp::Library(op),
                args,
                ctx.prov(span),
            )),
            provenance: ctx.prov(span),
        });
    }
    args.insert(0, receiver);
    emit(op, args, ctx, span)
}
