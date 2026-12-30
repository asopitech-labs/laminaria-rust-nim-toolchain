use super::*;
use crate::types::TypePattern;

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Args = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;

pub(super) enum Shape<T> {
    Array(T, usize),
    Slice(T, bool),
    Str,
    Boxed(T),
    Vec(T),
    String,
    Table(crate::types::TableKind, T, Option<T>),
    Shared(crate::types::SharedKind, T),
    Ordering,
}

impl Shape<ValueType> {
    pub(super) fn concrete(self) -> ValueType {
        match self {
            Self::Array(ty, n) => ValueType::Array(Box::new(ty), n),
            Self::Slice(ty, mutable) => ValueType::Slice(Box::new(ty), mutable),
            Self::Str => ValueType::Str,
            Self::Boxed(ty) => ValueType::Boxed(Box::new(ty)),
            Self::Vec(ty) => ValueType::Vec(Box::new(ty)),
            Self::String => ValueType::String,
            Self::Table(kind, key, value) => ValueType::Table(
                kind,
                Box::new(key),
                Box::new(value.unwrap_or(ValueType::Unit)),
            ),
            Self::Shared(kind, inner) => ValueType::Shared(kind, Box::new(inner)),
            Self::Ordering => ValueType::Ordering,
        }
    }
}

impl Shape<TypePattern> {
    pub(super) fn pattern(self) -> TypePattern {
        match self {
            Self::Array(ty, n) => TypePattern::Array(Box::new(ty), n),
            Self::Slice(ty, mutable) => TypePattern::Slice(Box::new(ty), mutable),
            Self::Boxed(ty) => TypePattern::Boxed(Box::new(ty)),
            Self::Vec(ty) => TypePattern::Vec(Box::new(ty)),
            Self::String => TypePattern::Concrete(ValueType::String),
            Self::Str => TypePattern::Concrete(ValueType::Str),
            Self::Table(kind, key, value) => TypePattern::Table(
                kind,
                Box::new(key),
                Box::new(value.unwrap_or(TypePattern::Concrete(ValueType::Unit))),
            ),
            Self::Shared(kind, inner) => TypePattern::Shared(kind, Box::new(inner)),
            Self::Ordering => TypePattern::Concrete(ValueType::Ordering),
        }
    }
}

pub(super) fn builtin(path: &syn::Path, names: &Names) -> Option<String> {
    let mut base = path.clone();
    base.segments.last_mut()?.arguments = syn::PathArguments::None;
    let name = path_name(&base).ok()?;
    if names.ty(&name, path.span()).is_ok() {
        return None;
    }
    if names
        .scoped_path(&name, path.span())
        .is_ok_and(|scoped| names.generic_types.contains_key(scoped.as_ref()))
    {
        return None;
    }
    if let Some(kind) =
        names
            .scoped_path(&name, path.span())
            .ok()
            .and_then(|path| match path.as_ref() {
                "$lib::boxed::Box" => Some("Box"),
                "$lib::vec::Vec" => Some("Vec"),
                "$lib::string::String" => Some("String"),
                _ => None,
            })
    {
        return Some(kind.into());
    }
    match name.as_str() {
        "Box" | "Vec" | "String" => Some(name),
        _ => None,
    }
}

pub(super) fn type_arguments(args: &syn::PathArguments) -> Result<Vec<&Type>> {
    if args.is_empty() {
        Ok(Vec::new())
    } else {
        generics::type_arguments(args)
    }
}

pub(super) fn type_pattern<T>(
    ty: &Type,
    names: &Names,
    mut lower: impl FnMut(&Type) -> Result<T>,
) -> Result<Option<Shape<T>>> {
    Ok(Some(match ty {
        Type::Array(array) => Shape::Array(
            lower(&array.elem)?,
            declarations::array_length(&array.len, names)?,
        ),
        Type::Reference(reference) if reference.lifetime.is_none() => match reference.elem.as_ref()
        {
            Type::Slice(slice) => Shape::Slice(lower(&slice.elem)?, reference.mutability.is_some()),
            Type::Path(path)
                if path.qself.is_none()
                    && path.path.is_ident("str")
                    && reference.mutability.is_none() =>
            {
                Shape::Str
            }
            _ => return Ok(None),
        },
        Type::Path(path) if path.qself.is_none() => {
            let Some(kind) = builtin(&path.path, names) else {
                return library::type_shape(&path.path, names, lower);
            };
            let args = type_arguments(&path.path.segments.last().unwrap().arguments)?;
            match (kind.as_str(), args.as_slice()) {
                ("Box", [arg]) => Shape::Boxed(lower(arg)?),
                ("Vec", [arg]) => Shape::Vec(lower(arg)?),
                ("String", []) => Shape::String,
                _ => {
                    return Err(vec![unsupported_shape(
                        format!("wrong number of type arguments for {kind}"),
                        ty.span(),
                    )])
                }
            }
        }
        _ => return Ok(None),
    }))
}

pub(super) fn op(
    operation: CollectionOp,
    args: Vec<Expr>,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    let expr = Expr::Collection(operation, args, ctx.prov(span));
    ctx.type_of(&expr, span)?;
    Ok(expr)
}

pub(super) fn array(
    array: &syn::ExprArray,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr> {
    let (element, values) = lower_elements(
        &array.elems,
        expected.and_then(ValueType::element),
        "array",
        array.span(),
        ctx,
    )?;
    op(CollectionOp::Array(element), values, ctx, array.span())
}

fn lower_elements(
    items: &syn::punctuated::Punctuated<SynExpr, syn::Token![,]>,
    hint: Option<&ValueType>,
    kind: &str,
    span: Span,
    ctx: &mut Ctx,
) -> Result<(ValueType, Vec<Expr>)> {
    // A suffixed literal can supply the element type before an unsuffixed
    // literal is lowered. Operand order in the resulting IR is unchanged.
    let typed_index = if hint.is_none() {
        items
            .iter()
            .position(|expr| !generics::unsuffixed_integer(expr))
    } else {
        None
    };
    let typed = typed_index
        .map(|index| lower_expr(&items[index], ctx, None))
        .transpose()?;
    let mut element = hint.cloned();
    if let Some(typed) = &typed {
        element = Some(ctx.type_of(typed, span)?);
    }
    let mut values = Vec::with_capacity(items.len());
    for (index, expr) in items.iter().enumerate() {
        let value = if Some(index) == typed_index {
            typed.clone().unwrap()
        } else {
            lower_expr(expr, ctx, element.as_ref())?
        };
        if element.is_none() {
            element = Some(ctx.type_of(&value, expr.span())?);
        }
        values.push(value);
    }
    let element = element.ok_or_else(|| {
        vec![unsupported_shape(
            format!("empty {kind} requires an element type"),
            span,
        )]
    })?;
    Ok((element, values))
}

pub(super) fn vec_arguments(mac: &syn::Macro) -> syn::Result<SynExpr> {
    let tokens = &mac.tokens;
    syn::parse2(quote::quote_spanned!(mac.span()=> [#tokens]))
}

pub(super) fn vec_literal(
    mac: &syn::Macro,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr> {
    use control::{bind, evaluate, local, Cursor};

    let span = mac.span();
    let p = &ctx.prov(span);
    let hint = match expected {
        Some(ValueType::Vec(inner)) => Some(inner.as_ref()),
        _ => None,
    };
    let result = ctx.fresh_local();
    let push = |value| {
        Expr::Collection(
            CollectionOp::Push,
            vec![
                Expr::Borrow(Box::new(local(result, p)), true, p.clone()),
                value,
            ],
            p.clone(),
        )
    };
    let mut bindings = Vec::new();
    let arguments = vec_arguments(mac)
        .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
    let (element, operations) = match arguments {
        SynExpr::Array(list) => {
            let (element, values) = lower_elements(&list.elems, hint, "vector", span, ctx)?;
            (element, values.into_iter().map(push).collect::<Vec<_>>())
        }
        SynExpr::Repeat(repeat) => {
            let value = lower_expr(&repeat.expr, ctx, hint)?;
            let element = ctx.type_of(&value, repeat.expr.span())?;
            let count = lower_expr(&repeat.len, ctx, Some(&ValueType::Usize))?;
            ctx.require_type(&ValueType::Usize, &count, repeat.len.span())?;
            let value_id = ctx.fresh_local();
            bindings.push((value_id, value));
            let cursor = Cursor::new(
                Expr::IntLit(0, IntWidth::Usize, p.clone()),
                count,
                IntWidth::Usize,
                false,
                &mut bindings,
                ctx,
                p,
            );
            let clone = Expr::Collection(
                CollectionOp::CloneValue,
                vec![local(value_id, p)],
                p.clone(),
            );
            let fill = cursor.lower(evaluate(push(clone), Stmt::Fallthrough(p.clone()), p), p);
            (element, vec![fill])
        }
        _ => unreachable!("vector arguments parse as array syntax"),
    };
    bindings.push((
        result,
        Expr::Collection(CollectionOp::VecNew(element), Vec::new(), p.clone()),
    ));
    let body = operations
        .into_iter()
        .rev()
        .fold(local(result, p), |body, operation| {
            bind(ctx.fresh_local(), operation, body, p)
        });
    let value = bindings
        .into_iter()
        .rev()
        .fold(body, |body, (id, value)| bind(id, value, body, p));
    ctx.type_of(&value, span)?;
    Ok(value)
}

pub(super) fn repeat(
    repeat: &syn::ExprRepeat,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr> {
    let value = lower_expr(&repeat.expr, ctx, expected.and_then(ValueType::element))?;
    op(
        CollectionOp::Repeat(declarations::array_length(&repeat.len, ctx.names)?),
        vec![value],
        ctx,
        repeat.span(),
    )
}

pub(super) fn index(index: &syn::ExprIndex, ctx: &mut Ctx) -> Result<Expr> {
    let base = lower_expr(&index.expr, ctx, None)?;
    let base = if matches!(ctx.type_of(&base, index.span())?, ValueType::Array(..))
        && ctx.place(&base, false, index.span()).is_ok()
    {
        let mutable = ctx.place(&base, true, index.span()).is_ok();
        Expr::Borrow(Box::new(base), mutable, ctx.prov(index.span()))
    } else {
        base
    };
    let at = lower_expr(&index.index, ctx, Some(&ValueType::Usize))?;
    op(CollectionOp::Index, vec![base, at], ctx, index.span())
}

pub(super) fn borrow(expr: Expr, mutable: bool, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    let ty = ctx.type_of(&expr, span)?;
    if let ValueType::Ref {
        mutable: writable, ..
    } = ty
    {
        if writable == mutable {
            return Ok(expr);
        }
        let place = Expr::Deref(Box::new(expr), ctx.prov(span));
        ctx.place(&place, mutable, span)?;
        return Ok(Expr::Borrow(Box::new(place), mutable, ctx.prov(span)));
    }
    if matches!(ty, ValueType::Array(..)) && ctx.place(&expr, false, span).is_err() {
        return op(CollectionOp::ArrayRef(mutable), vec![expr], ctx, span);
    }
    ctx.place(&expr, mutable, span)?;
    Ok(Expr::Borrow(Box::new(expr), mutable, ctx.prov(span)))
}

pub(super) fn coerce_slice(
    expr: Expr,
    element: Option<&ValueType>,
    mutable: bool,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    let ty = ctx.type_of(&expr, span)?;
    let compatible = match &ty {
        ValueType::Slice(inner, true) if !mutable => Some(inner.as_ref()),
        ValueType::Ref {
            target,
            mutable: writable,
        } if !mutable || *writable => target.element(),
        _ => None,
    };
    if compatible.is_some_and(|inner| element.map_or(true, |expected| expected == inner)) {
        return op(
            CollectionOp::View {
                mutable,
                start: false,
                end: false,
            },
            vec![expr],
            ctx,
            span,
        );
    }
    Ok(expr)
}

pub(super) fn range(reference: &syn::ExprReference, ctx: &mut Ctx) -> Result<Option<Expr>> {
    let SynExpr::Index(index) = reference.expr.as_ref() else {
        return Ok(None);
    };
    let SynExpr::Range(range) = index.index.as_ref() else {
        return Ok(None);
    };
    if !matches!(range.limits, syn::RangeLimits::HalfOpen(_)) {
        return Err(vec![unsupported("inclusive slice range", range.span())]);
    }
    let mutable = reference.mutability.is_some();
    let base = lower_expr(&index.expr, ctx, None)?;
    let base = if matches!(ctx.type_of(&base, index.span())?, ValueType::Slice(..)) {
        base
    } else {
        borrow(base, mutable, ctx, index.span())?
    };
    let mut args = vec![base];
    for bound in range.start.iter().chain(range.end.iter()) {
        args.push(lower_expr(bound, ctx, Some(&ValueType::Usize))?);
    }
    op(
        CollectionOp::View {
            mutable,
            start: range.start.is_some(),
            end: range.end.is_some(),
        },
        args,
        ctx,
        reference.span(),
    )
    .map(Some)
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let span = call.span();
    let name = call.method.to_string();
    let base = ty.referent();
    let (operation, params) = match (base, name.as_str()) {
        (
            ValueType::Array(..)
            | ValueType::Slice(..)
            | ValueType::Vec(_)
            | ValueType::Str
            | ValueType::String,
            "len" | "is_empty",
        ) => (CollectionOp::Len, vec![]),
        (ValueType::Vec(inner), "push") => (CollectionOp::Push, vec![(**inner).clone()]),
        (ValueType::Vec(_), "pop") => (CollectionOp::Pop, vec![]),
        (ValueType::Vec(_), "as_slice" | "as_mut_slice") => (
            CollectionOp::View {
                mutable: name == "as_mut_slice",
                start: false,
                end: false,
            },
            vec![],
        ),
        (ValueType::String, "push_str") => (CollectionOp::PushStr, vec![ValueType::Str]),
        (ValueType::String, "as_str") => (CollectionOp::AsStr, vec![]),
        (ValueType::Str | ValueType::String, "as_bytes") => (
            CollectionOp::View {
                mutable: false,
                start: false,
                end: false,
            },
            vec![],
        ),
        _ => return Ok(None),
    };
    if call.turbofish.is_some() || call.args.len() != params.len() {
        return Err(vec![unsupported_shape(
            format!("wrong arguments for {name}"),
            span,
        )]);
    }
    let receiver = match operation {
        CollectionOp::Push
        | CollectionOp::Pop
        | CollectionOp::PushStr
        | CollectionOp::View { mutable: true, .. } => borrow(receiver.clone(), true, ctx, span)?,
        CollectionOp::View { .. }
            if matches!(base, ValueType::Vec(_)) && ctx.place(receiver, false, span).is_ok() =>
        {
            borrow(receiver.clone(), false, ctx, span)?
        }
        _ => receiver.clone(),
    };
    let mut args = vec![receiver];
    args.extend(lower_call_args(&call.args, &params, ctx)?);
    let value = op(operation, args, ctx, span)?;
    Ok(Some(if name == "is_empty" {
        Expr::BoolNot(
            Box::new(Expr::NotEqZero(Box::new(value), ctx.prov(span))),
            ctx.prov(span),
        )
    } else {
        value
    }))
}

/// Infer a bare Vec::new from a direct push in the same block, when that
/// operand's type is available at the declaration.
pub(super) fn infer_vec_binding(
    pat: &Pat,
    initializer: &SynExpr,
    rest: &[SynStmt],
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Option<ValueType> {
    let Pat::Ident(binding) = pat else {
        return None;
    };
    let SynExpr::Call(call) = initializer else {
        return None;
    };
    let SynExpr::Path(path) = call.func.as_ref() else {
        return None;
    };
    if path_name(&path.path).ok().as_deref() != Some("Vec::new") || !call.args.is_empty() {
        return None;
    }
    builtin(&syn::parse_quote!(Vec), ctx.names)?;
    let name = binding.ident.to_string();
    for statement in rest {
        match statement {
            SynStmt::Local(local) if binding_name(&local.pat).ok().as_deref() == Some(&name) => {
                break
            }
            SynStmt::Expr(SynExpr::MethodCall(call), _)
                if call.method == "push"
                    && call.args.len() == 1
                    && matches!(call.receiver.as_ref(), SynExpr::Path(path) if path.path.is_ident(&binding.ident)) =>
            {
                let argument = lower_expr(&call.args[0], ctx, None).ok()?;
                let element = ctx.type_of(&argument, call.args[0].span()).ok()?;
                return Some(ValueType::Vec(Box::new(element)));
            }
            SynStmt::Expr(SynExpr::Path(path), None) if path.path.is_ident(&binding.ident) => {
                return expected
                    .filter(|ty| matches!(ty, ValueType::Vec(_)))
                    .cloned();
            }
            _ => {}
        }
    }
    None
}

pub(super) fn constructor(
    path: &syn::Path,
    args: &Args,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    provenance: &Provenance,
) -> Result<Option<Expr>> {
    let span = path.span();
    if path.is_ident("drop") {
        if ctx.locals.contains_key("drop")
            || ctx.params.contains_key("drop")
            || ctx
                .names
                .function("drop", span)
                .is_ok_and(|id| id.is_some())
            || ctx.names.generic_functions.contains_key("drop")
        {
            return Ok(None);
        }
        if args.len() != 1 {
            return Err(vec![unsupported_shape(
                "drop requires one owned value",
                span,
            )]);
        }
        let value = lower_expr(&args[0], ctx, None)?;
        return op(CollectionOp::Drop, vec![value], ctx, span).map(Some);
    }
    if path.segments.len() < 2 || path.leading_colon.is_some() {
        return Ok(None);
    }
    let mut owner = path.clone();
    let method = owner.segments.pop().unwrap().into_value();
    owner.segments.pop_punct();
    let Some(kind) = builtin(&owner, ctx.names) else {
        return Ok(None);
    };
    let ty_args = type_arguments(&owner.segments.last().unwrap().arguments)?;
    let explicit = match ty_args.as_slice() {
        [] => None,
        [ty] if kind != "String" => {
            let ty = lower_type(ty, ctx.names)?;
            ctx.load_layout(&ty, span)?;
            Some(ty)
        }
        _ => {
            return Err(vec![unsupported_shape(
                format!("wrong type arguments for {kind}"),
                span,
            )])
        }
    };
    if !method.arguments.is_empty() {
        return Err(vec![unsupported(
            "type arguments on collection method",
            span,
        )]);
    }
    let allocation = match (kind.as_str(), method.ident.to_string().as_str(), args.len()) {
        ("Box", "new", 1) => {
            let hint = explicit.as_ref().or(match expected {
                Some(ValueType::Boxed(inner)) => Some(inner),
                _ => None,
            });
            let value = lower_expr(&args[0], ctx, hint)?;
            if let Some(hint) = hint {
                ctx.require_type(hint, &value, span)?;
            }
            op(CollectionOp::BoxNew, vec![value], ctx, span)?
        }
        ("Vec", "new", 0) => {
            let element = explicit
                .or_else(|| match expected {
                    Some(ValueType::Vec(inner)) => Some((**inner).clone()),
                    _ => None,
                })
                .ok_or_else(|| {
                    vec![unsupported_shape(
                        "Vec::new requires a known element type",
                        span,
                    )]
                })?;
            op(CollectionOp::VecNew(element), vec![], ctx, span)?
        }
        ("String", "new", 0) => op(CollectionOp::StringNew, vec![], ctx, span)?,
        ("String", "from", 1) => {
            let input = lower_expr(&args[0], ctx, Some(&ValueType::Str))?;
            if ctx.type_of(&input, span)? == ValueType::String {
                return Ok(Some(input));
            }
            ctx.require_type(&ValueType::Str, &input, span)?;
            let local = ctx.fresh_local();
            let init = Expr::Collection(CollectionOp::StringNew, vec![], provenance.clone());
            let value = Expr::Local(local, provenance.clone());
            let append = Expr::Collection(
                CollectionOp::PushStr,
                vec![
                    Expr::Borrow(Box::new(value.clone()), true, provenance.clone()),
                    input,
                ],
                provenance.clone(),
            );
            Expr::Let {
                local,
                value: Box::new(init),
                body: Box::new(Expr::Let {
                    local: ctx.fresh_local(),
                    value: Box::new(append),
                    body: Box::new(value),
                    provenance: provenance.clone(),
                }),
                provenance: provenance.clone(),
            }
        }
        _ => {
            return Err(vec![unsupported_shape(
                format!(
                    "unknown collection constructor or wrong arguments for {kind}::{}",
                    method.ident
                ),
                span,
            )])
        }
    };
    Ok(Some(allocation))
}
