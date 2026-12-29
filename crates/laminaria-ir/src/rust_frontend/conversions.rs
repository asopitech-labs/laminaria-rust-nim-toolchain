use std::cell::RefCell;

use super::*;

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
const PREFIX: &str = "$from::";

#[derive(Default)]
pub(super) struct Conversions(RefCell<BTreeMap<ValueType, BTreeSet<ValueType>>>);

pub(super) fn is_symbol(symbol: &str) -> bool {
    symbol.starts_with(PREFIX)
}

fn symbol(source: &ValueType, target: &ValueType) -> String {
    format!(
        "{PREFIX}{}<{}>",
        generics::type_id(target),
        generics::type_id(source)
    )
}

fn error(message: impl Into<String>, span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(message, span)]
}

pub(super) fn implementation(
    names: &Names,
    target: &ValueType,
    path: &syn::Path,
    item: &syn::ItemImpl,
) -> Result<Option<String>> {
    let mut base = path.clone();
    let arguments = std::mem::replace(
        &mut base.segments.last_mut().unwrap().arguments,
        syn::PathArguments::None,
    );
    let name = path_name(&base)?;
    let scoped = names.scoped_path(&name, base.span()).ok();
    let builtin = match scoped.as_deref() {
        Some("$lib::convert::From") => true,
        None | Some("From") => name == "From" && !names.traits.contains_key(&name),
        _ => false,
    };
    if !builtin {
        return Ok(None);
    }
    let arguments = collections::type_arguments(&arguments)?;
    let [source] = arguments.as_slice() else {
        return Err(error("From requires one type argument", path.span()));
    };
    let source = lower_type(source, names)?;
    let [syn::ImplItem::Fn(method)] = item.items.as_slice() else {
        return Err(error(
            "From requires one associated function 'from'",
            item.span(),
        ));
    };
    let scope = names.clone().with_receiver(target.clone(), None);
    let (_, signature) = lower_fn_signature(&traits::impl_function(method), &scope)?;
    if method.sig.ident != "from"
        || method.defaultness.is_some()
        || method.sig.receiver().is_some()
        || !matches!(method.vis, syn::Visibility::Inherited)
        || signature.params != [source.clone()]
        || signature.result != *target
    {
        return Err(error(
            "From requires 'fn from(value: Source) -> Self'",
            method.span(),
        ));
    }
    if source == *target
        || !names
            .graph
            .unwrap()
            .conversions
            .0
            .borrow_mut()
            .entry(source.clone())
            .or_default()
            .insert(target.clone())
    {
        return Err(error("conflicting From implementation", item.span()));
    }
    Ok(Some(symbol(&source, target)))
}

fn resolve(
    source: &ValueType,
    target: &ValueType,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Option<FnId>> {
    if source == target {
        return Ok(None);
    }
    if !ctx.names.graph.is_some_and(|graph| {
        graph
            .conversions
            .0
            .borrow()
            .get(source)
            .is_some_and(|targets| targets.contains(target))
    }) {
        return Err(error(
            format!(
                "missing From<{}> implementation for {}",
                generics::type_id(source),
                generics::type_id(target)
            ),
            span,
        ));
    }
    let symbol = symbol(source, target);
    ctx.load_layout(source, span)?;
    ctx.load_layout(target, span)?;
    ctx.types.signatures.to_mut().insert(
        symbol.clone(),
        FnSignature {
            params: vec![source.clone()],
            result: target.clone(),
        },
    );
    Ok(Some(FnId(symbol)))
}

pub(super) fn convert(
    value: Expr,
    source: &ValueType,
    target: &ValueType,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    Ok(match resolve(source, target, ctx, span)? {
        Some(id) => Expr::Call(id, vec![value], ctx.prov(span)),
        None => value,
    })
}

pub(super) fn residual(value: &Expr, ctx: &mut Ctx, span: Span) -> Result<Option<FnId>> {
    let source = ctx.type_of(value, span)?;
    let target = ctx.types.signature.result.clone();
    if let (ValueType::Result(_, source), ValueType::Result(_, target)) = (source, target) {
        resolve(&source, &target, ctx, span)
    } else {
        Ok(None)
    }
}

pub(super) fn associated_call(
    path: &syn::Path,
    args: &syn::punctuated::Punctuated<SynExpr, syn::Token![,]>,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    span: Span,
) -> Result<Option<Expr>> {
    let Ok(name) = path_name(path) else {
        return Ok(None);
    };
    let Some(prefix) = name.strip_suffix("::from") else {
        return Ok(None);
    };
    if ctx.names.function(&name, span).ok().flatten().is_some() {
        return Ok(None);
    }
    let target = if prefix == "From"
        || ctx.names.scoped_path(prefix, span).ok().as_deref() == Some("$lib::convert::From")
    {
        expected.cloned()
    } else {
        ctx.names
            .ty(prefix, span)
            .ok()
            .or_else(|| ValueType::primitive(prefix))
    };
    let Some(target) = target else {
        return Ok(None);
    };
    generics::check_arity(&name, args.len(), 1, span)?;
    let source_hint = ctx.names.graph.and_then(|graph| {
        let impls = graph.conversions.0.borrow();
        let mut sources = impls
            .iter()
            .filter(|(_, targets)| targets.contains(&target));
        let first = sources.next();
        first
            .filter(|_| sources.next().is_none())
            .map(|(source, _)| source.clone())
    });
    let value = lower_expr(&args[0], ctx, source_hint.as_ref())?;
    let source = ctx.type_of(&value, span)?;
    convert(value, &source, &target, ctx, span).map(Some)
}
