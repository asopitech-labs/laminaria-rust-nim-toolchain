use super::collections::{borrow, op, type_arguments, Shape};
use super::*;
use crate::types::{BuiltinTrait, CellOp, LibraryOp, SharedKind, TableKind, TableOp};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Args = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;

enum Builtin {
    Table(TableKind),
    Shared(SharedKind),
    Ordering,
}

pub(super) fn path(path: &syn::Path, names: &Names) -> Option<String> {
    let mut base = path.clone();
    base.segments.last_mut()?.arguments = syn::PathArguments::None;
    let text = path_name(&base).ok()?;
    let resolved = names.scoped_path(&text, path.span()).ok()?;
    resolved
        .starts_with("$lib::")
        .then(|| resolved.into_owned())
}

fn owner(ty: &syn::Path, names: &Names) -> Option<Builtin> {
    use Builtin::*;
    Some(match path(ty, names)?.as_str() {
        "$lib::collections::BTreeMap" => Table(TableKind::BTreeMap),
        "$lib::collections::HashMap" => Table(TableKind::HashMap),
        "$lib::collections::HashSet" => Table(TableKind::HashSet),
        "$lib::sync::Arc" => Shared(SharedKind::Arc),
        "$lib::sync::Mutex" => Shared(SharedKind::Mutex),
        "$lib::sync::RwLock" => Shared(SharedKind::RwLock),
        "$lib::sync::MutexGuard" => Shared(SharedKind::MutexGuard),
        "$lib::sync::RwLockReadGuard" => Shared(SharedKind::ReadGuard),
        "$lib::sync::RwLockWriteGuard" => Shared(SharedKind::WriteGuard),
        "$lib::cell::Cell" => Shared(SharedKind::Cell),
        "$lib::cell::UnsafeCell" => Shared(SharedKind::UnsafeCell),
        "$lib::cell::RefCell" => Shared(SharedKind::RefCell),
        "$lib::cell::Ref" => Shared(SharedKind::CellRef),
        "$lib::cell::RefMut" => Shared(SharedKind::CellRefMut),
        "$lib::cmp::Ordering" => Ordering,
        _ => return None,
    })
}

fn error(message: impl Into<String>, span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(message, span)]
}

pub(super) fn type_shape<T>(
    path: &syn::Path,
    names: &Names,
    mut lower: impl FnMut(&Type) -> Result<T>,
) -> Result<Option<Shape<T>>> {
    let Some(kind) = owner(path, names) else {
        return Ok(None);
    };
    let arguments = &path.segments.last().unwrap().arguments;
    let args = match (&kind, arguments) {
        (
            Builtin::Shared(SharedKind::CellRef | SharedKind::CellRefMut),
            syn::PathArguments::AngleBracketed(args),
        ) => match args.args.iter().collect::<Vec<_>>().as_slice() {
            [syn::GenericArgument::Lifetime(_), syn::GenericArgument::Type(ty)] => vec![ty],
            _ => type_arguments(arguments)?,
        },
        _ => type_arguments(arguments)?,
    };
    let shape = match (kind, args.as_slice()) {
        (Builtin::Table(TableKind::HashSet), [key]) => {
            Shape::Table(TableKind::HashSet, lower(key)?, None)
        }
        (Builtin::Table(kind), [key, value]) if kind != TableKind::HashSet => {
            Shape::Table(kind, lower(key)?, Some(lower(value)?))
        }
        (Builtin::Shared(kind), [value]) => Shape::Shared(kind, lower(value)?),
        (Builtin::Ordering, []) => Shape::Ordering,
        _ => {
            return Err(error(
                "wrong number of standard library type arguments",
                path.span(),
            ))
        }
    };
    Ok(Some(shape))
}

pub(super) fn ordering_variant(variant: &syn::Path, names: &Names) -> Option<usize> {
    if !variant.segments.last()?.arguments.is_empty() {
        return None;
    }
    match path(variant, names)?.as_str() {
        "$lib::cmp::Ordering::Less" => Some(0),
        "$lib::cmp::Ordering::Equal" => Some(1),
        "$lib::cmp::Ordering::Greater" => Some(2),
        _ => None,
    }
}

pub(super) fn bound(id: &str) -> Option<BuiltinTrait> {
    Some(match id {
        "$lib::cmp::PartialEq" => BuiltinTrait::PartialEq,
        "$lib::cmp::Eq" => BuiltinTrait::Eq,
        "$lib::cmp::PartialOrd" => BuiltinTrait::PartialOrd,
        "$lib::cmp::Ord" => BuiltinTrait::Ord,
        "$lib::hash::Hash" => BuiltinTrait::Hash,
        "$lib::marker::Copy" => BuiltinTrait::Copy,
        "$lib::clone::Clone" => BuiltinTrait::Clone,
        "$lib::default::Default" => BuiltinTrait::Default,
        _ => return None,
    })
}

pub(super) fn bound_path(path: &syn::Path, names: &Names) -> Option<String> {
    self::path(path, names)
        .filter(|id| bound(id).is_some())
        .or_else(|| {
            let ident = path.get_ident()?.to_string();
            ["cmp", "marker", "clone"]
                .into_iter()
                .map(|module| format!("$lib::{module}::{ident}"))
                .find(|id| bound(id).is_some())
        })
}

fn emit(operation: LibraryOp, args: Vec<Expr>, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    op(CollectionOp::Library(operation), args, ctx, span)
}

fn associated(path: &syn::Path) -> Option<(syn::Path, &syn::PathSegment)> {
    let mut parts = path.clone();
    parts.segments.pop()?;
    parts.segments.pop_punct();
    (!parts.segments.is_empty()).then(|| (parts, path.segments.last().unwrap()))
}

pub(super) fn call(
    callee: &syn::Path,
    args: &Args,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Option<Expr>> {
    let span = callee.span();
    let name = path_name(callee).ok();
    let resolved = path(callee, ctx.names);
    let comparison = match resolved.as_deref().or(name.as_deref()) {
        Some("$lib::cmp::Ord::cmp" | "Ord::cmp") => Some(LibraryOp::Compare),
        Some("$lib::cmp::PartialOrd::partial_cmp" | "PartialOrd::partial_cmp") => {
            Some(LibraryOp::PartialCompare)
        }
        _ => None,
    };
    if let Some(operation) = comparison {
        generics::check_arity("comparison", args.len(), 2, span)?;
        let (left, left_type) = comparison_arg(&args[0], ctx, None)?;
        let (right, right_type) = comparison_arg(&args[1], ctx, Some(left_type.referent()))?;
        return compare_call(operation, (left, left_type), (right, right_type), ctx, span)
            .map(Some);
    }
    if let Some(resolved) = resolved {
        let operation = match resolved.as_str() {
            "$lib::cmp::min" => Some(LibraryOp::MinMax { max: false }),
            "$lib::cmp::max" => Some(LibraryOp::MinMax { max: true }),
            "$lib::mem::swap" => Some(LibraryOp::Swap),
            "$lib::mem::replace" => Some(LibraryOp::Replace),
            _ => None,
        };
        if let Some(operation) = operation {
            if args.len() != 2 {
                return Err(error(
                    "standard library function requires two arguments",
                    span,
                ));
            }
            let explicit = type_arguments(&callee.segments.last().unwrap().arguments)?;
            let explicit = match explicit.as_slice() {
                [] => None,
                [ty] => Some(lower_type(ty, ctx.names)?),
                _ => return Err(error("expected at most one type argument", span)),
            };
            let comparison = matches!(operation, LibraryOp::MinMax { .. });
            let hint = explicit.as_ref().or(expected.filter(|_| comparison));
            let first_hint = if comparison {
                hint.cloned()
            } else {
                explicit.clone().map(|ty| ValueType::reference(ty, true))
            };
            // Use a typed second literal to resolve an unsuffixed first literal.
            let (first, second) = if comparison
                && first_hint.is_none()
                && matches!(&args[0], SynExpr::Lit(syn::ExprLit { lit: Lit::Int(int), .. }) if int.suffix().is_empty())
            {
                let second = lower_expr(&args[1], ctx, None)?;
                let ty = ctx.type_of(&second, span)?;
                (lower_expr(&args[0], ctx, Some(&ty))?, second)
            } else {
                let first = lower_expr(&args[0], ctx, first_hint.as_ref())?;
                let ty = ctx.type_of(&first, span)?;
                let second_hint = if operation == LibraryOp::Replace {
                    ty.referent()
                } else {
                    &ty
                };
                (first, lower_expr(&args[1], ctx, Some(second_hint))?)
            };
            if let Some(ty) = first_hint {
                ctx.require_type(&ty, &first, span)?;
            }
            return emit(operation, vec![first, second], ctx, span).map(Some);
        }
    }

    let Some((receiver, method)) = associated(callee) else {
        return Ok(None);
    };
    let Some(kind) = owner(&receiver, ctx.names) else {
        return Ok(None);
    };
    if matches!(kind, Builtin::Ordering) {
        return Ok(None);
    }
    let type_args = &receiver.segments.last().unwrap().arguments;
    let explicit = if type_args.is_empty() {
        None
    } else {
        let ty = lower_type(
            &Type::Path(syn::TypePath {
                qself: None,
                path: receiver.clone(),
            }),
            ctx.names,
        )?;
        ctx.load_layout(&ty, span)?;
        Some(ty)
    };
    let method_name = method.ident.to_string();
    if !method.arguments.is_empty() {
        return Err(error("unexpected associated function type arguments", span));
    }
    match (kind, method_name.as_str(), args.len()) {
        (Builtin::Table(kind), "new", 0) => {
            let known = explicit.as_ref().or(expected).filter(|ty| matches!(ty, ValueType::Table(actual, ..) if *actual == kind));
            let ty = known.ok_or_else(|| error("table constructor requires known key and value types", span))?;
            emit(LibraryOp::TableNew(ty.clone()), vec![], ctx, span).map(Some)
        }
        (Builtin::Shared(kind), "new", 1) if kind.lock_owner().is_none() => {
            let hint = match explicit.as_ref().or(expected) {
                Some(ValueType::Shared(expected, inner)) if *expected == kind => Some(inner.as_ref()),
                _ => None,
            };
            let value = lower_expr(&args[0], ctx, hint)?;
            if let Some(ty) = hint {
                ctx.require_type(ty, &value, span)?;
            }
            emit(LibraryOp::SharedNew(kind), vec![value], ctx, span).map(Some)
        }
        (Builtin::Shared(SharedKind::Arc), "clone", 1) => {
            let hint = explicit.map(|ty| ValueType::reference(ty, false));
            let value = lower_expr(&args[0], ctx, hint.as_ref())?;
            let ty = ctx.type_of(&value, span)?;
            if !matches!(&ty, ValueType::Ref { target, .. } if matches!(target.as_ref(), ValueType::Shared(SharedKind::Arc, _) | ValueType::Dyn(crate::types::DynKind::Arc, _))) {
                return Err(error("Arc::clone requires a borrowed Arc", span));
            }
            if let Some(hint) = hint {
                ctx.require_type(&hint, &value, span)?;
            }
            derives::operation(CollectionOp::CloneValue, vec![Expr::Deref(Box::new(value), ctx.prov(span))], ctx, span).map(Some)
        }
        _ => Err(error(format!("unsupported standard library associated function '{method_name}' or wrong arguments"), span)),
    }
}

pub(super) fn infer_binding(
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
    let (receiver, method) = associated(&path.path)?;
    if method.ident != "new" || !receiver.segments.last()?.arguments.is_empty() {
        return None;
    }
    let Builtin::Table(kind) = owner(&receiver, ctx.names)? else {
        return None;
    };
    let name = binding.ident.to_string();
    for statement in rest {
        let expression = match statement {
            SynStmt::Local(local) if binding_name(&local.pat).ok().as_deref() == Some(&name) => {
                break
            }
            SynStmt::Local(local) => local.init.as_ref().map(|init| init.expr.as_ref()),
            SynStmt::Expr(expr, _) => Some(expr),
            _ => None,
        };
        match expression {
            Some(SynExpr::MethodCall(call))
                if call.method == "insert"
                    && call.args.len() == if kind == TableKind::HashSet { 1 } else { 2 }
                    && matches!(call.receiver.as_ref(), SynExpr::Path(path) if path.path.is_ident(&binding.ident)) =>
            {
                let mut types = call.args.iter().map(|arg| {
                    let value = lower_expr(arg, ctx, None).ok()?;
                    ctx.type_of(&value, arg.span()).ok()
                });
                let key = types.next()??;
                let value = types.next().unwrap_or(Some(ValueType::Unit))?;
                return Some(ValueType::Table(kind, Box::new(key), Box::new(value)));
            }
            Some(SynExpr::Path(path)) if path.path.is_ident(&binding.ident) => {
                return expected
                    .filter(|ty| matches!(ty, ValueType::Table(actual, ..) if *actual == kind))
                    .cloned();
            }
            _ => {}
        }
    }
    None
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let span = call.span();
    let method = call.method.to_string();
    let base = ty.referent();
    let recv = || receiver.clone();
    let (operation, params, mutable) = match (base, method.as_str()) {
        (ValueType::Table(..), "len" | "is_empty")
            if call.args.is_empty() && call.turbofish.is_none() =>
        {
            let len = derives::operation(CollectionOp::Len, vec![recv()], ctx, span)?;
            let p = ctx.prov(span);
            return Ok(Some(if method == "len" {
                len
            } else {
                Expr::BoolNot(Box::new(Expr::NotEqZero(Box::new(len), p.clone())), p)
            }));
        }
        (ValueType::Table(kind, key, value), name) => {
            let (op, params) = match (name, *kind == TableKind::HashSet) {
                ("insert", true) => (TableOp::Insert, vec![(**key).clone()]),
                ("insert", false) => (TableOp::Insert, vec![(**key).clone(), (**value).clone()]),
                ("get", false) => (
                    TableOp::Get,
                    vec![ValueType::reference((**key).clone(), false)],
                ),
                ("contains_key", false) | ("contains", true) => (
                    TableOp::Contains,
                    vec![ValueType::reference((**key).clone(), false)],
                ),
                ("remove", _) => (
                    TableOp::Remove,
                    vec![ValueType::reference((**key).clone(), false)],
                ),
                _ => return Ok(None),
            };
            (
                LibraryOp::Table(op),
                params,
                matches!(op, TableOp::Insert | TableOp::Remove),
            )
        }
        (ValueType::Shared(kind, inner), name) => {
            if kind.is_cell() {
                let (operation, params) = match (kind, name) {
                    (SharedKind::Cell, "get") => (CellOp::Get, vec![]),
                    (SharedKind::Cell, "set" | "replace") => (
                        CellOp::Replace {
                            return_old: name == "replace",
                        },
                        vec![(**inner).clone()],
                    ),
                    (SharedKind::UnsafeCell, "get") => (CellOp::AsPtr((**inner).clone()), vec![]),
                    (SharedKind::RefCell, "borrow" | "borrow_mut") => (
                        CellOp::Borrow {
                            mutable: name == "borrow_mut",
                        },
                        vec![],
                    ),
                    (_, "into_inner") => (CellOp::IntoInner, vec![]),
                    _ => return Ok(None),
                };
                if operation == CellOp::IntoInner {
                    generics::check_arity(&method, call.args.len(), 0, span)?;
                    if call.turbofish.is_some() {
                        return Err(error("unexpected type arguments for into_inner", span));
                    }
                    return emit(LibraryOp::Cell(operation), vec![recv()], ctx, span).map(Some);
                }
                (LibraryOp::Cell(operation), params, false)
            } else {
                let guard = match (kind, name) {
                    (SharedKind::Mutex, "lock") => SharedKind::MutexGuard,
                    (SharedKind::RwLock, "read") => SharedKind::ReadGuard,
                    (SharedKind::RwLock, "write") => SharedKind::WriteGuard,
                    _ => return Ok(None),
                };
                (LibraryOp::Lock(guard, (**inner).clone()), vec![], false)
            }
        }
        (
            ValueType::Option(_) | ValueType::Result(..),
            "unwrap" | "is_some" | "is_none" | "is_ok" | "is_err",
        ) => {
            if !call.args.is_empty() || call.turbofish.is_some() {
                return Err(error(format!("wrong arguments for '{method}'"), span));
            }
            let operation = match (base, method.as_str()) {
                (_, "unwrap") => LibraryOp::Unwrap,
                (ValueType::Option(_), "is_some") | (ValueType::Result(..), "is_ok") => {
                    LibraryOp::IsSuccess(true)
                }
                (ValueType::Option(_), "is_none") | (ValueType::Result(..), "is_err") => {
                    LibraryOp::IsSuccess(false)
                }
                _ => return Ok(None),
            };
            let value = if matches!(ty, ValueType::Ref { .. }) {
                Expr::Deref(Box::new(recv()), ctx.prov(span))
            } else {
                recv()
            };
            return (if matches!(operation, LibraryOp::Unwrap) {
                emit(operation, vec![value], ctx, span)
            } else {
                derives::operation(CollectionOp::Library(operation), vec![value], ctx, span)
            })
            .map(Some);
        }
        (_, "cmp" | "partial_cmp")
            if !base
                .named()
                .is_some_and(|id| ctx.names.methods.contains(&format!("{id}::{method}")))
                && ctx.types.layouts.supports(
                    base,
                    if method == "cmp" {
                        BuiltinTrait::Ord
                    } else {
                        BuiltinTrait::PartialOrd
                    },
                ) =>
        {
            generics::check_arity(&method, call.args.len(), 1, span)?;
            if call.turbofish.is_some() {
                return Err(error(format!("wrong arguments for '{method}'"), span));
            }
            let operation = if method == "cmp" {
                LibraryOp::Compare
            } else {
                LibraryOp::PartialCompare
            };
            let right = comparison_arg(&call.args[0], ctx, Some(base))?;
            return compare_call(operation, (recv(), ty.clone()), right, ctx, span).map(Some);
        }
        _ => return Ok(None),
    };
    if call.args.len() != params.len() || call.turbofish.is_some() {
        return Err(error(format!("wrong arguments for '{method}'"), span));
    }
    if matches!(
        operation,
        LibraryOp::Lock(..)
            | LibraryOp::Cell(CellOp::Get | CellOp::Replace { .. } | CellOp::Borrow { .. })
    ) && !matches!(ty, ValueType::Ref { .. })
        && ctx.place(receiver, false, span).is_err()
    {
        let local = ctx.fresh_local();
        let p = ctx.prov(span);
        let mut operands = vec![Expr::Borrow(
            Box::new(Expr::Local(local, p.clone())),
            false,
            p.clone(),
        )];
        operands.extend(lower_call_args(&call.args, &params, ctx)?);
        let result = Expr::Let {
            local,
            value: Box::new(recv()),
            body: Box::new(Expr::Collection(
                CollectionOp::Library(operation),
                operands,
                p.clone(),
            )),
            provenance: p,
        };
        ctx.type_of(&result, span)?;
        return Ok(Some(result));
    }
    // Keep the borrowed key temporary alive for the operation. A returned
    // entry reference uses the receiver's lifetime.
    if let [ValueType::Ref {
        target,
        mutable: false,
    }] = params.as_slice()
    {
        if let SynExpr::Reference(key) = &call.args[0] {
            if key.mutability.is_none() {
                let value = lower_expr(&key.expr, ctx, Some(target))?;
                if ctx.place(&value, false, span).is_err() {
                    ctx.require_type(target, &value, span)?;
                    let p = ctx.prov(span);
                    let recv = borrow(recv(), mutable, ctx, span)?;
                    let receiver_local = ctx.fresh_local();
                    let key_local = ctx.fresh_local();
                    let body = Expr::Collection(
                        CollectionOp::Library(operation),
                        vec![
                            Expr::Local(receiver_local, p.clone()),
                            Expr::Borrow(
                                Box::new(Expr::Local(key_local, p.clone())),
                                false,
                                p.clone(),
                            ),
                        ],
                        p.clone(),
                    );
                    let result = Expr::Let {
                        local: receiver_local,
                        value: Box::new(recv),
                        body: Box::new(Expr::Let {
                            local: key_local,
                            value: Box::new(value),
                            body: Box::new(body),
                            provenance: p.clone(),
                        }),
                        provenance: p,
                    };
                    ctx.type_of(&result, span)?;
                    return Ok(Some(result));
                }
            }
        }
    }
    let mut operands = vec![borrow(recv(), mutable, ctx, span)?];
    operands.extend(lower_call_args(&call.args, &params, ctx)?);
    emit(operation, operands, ctx, span).map(Some)
}

fn comparison_arg(
    arg: &SynExpr,
    ctx: &mut Ctx,
    target: Option<&ValueType>,
) -> Result<(Expr, ValueType)> {
    let value = match arg {
        SynExpr::Reference(reference) if reference.mutability.is_none() => {
            lower_expr(&reference.expr, ctx, target)?
        }
        _ => {
            let value = lower_expr(arg, ctx, None)?;
            if !matches!(ctx.type_of(&value, arg.span())?, ValueType::Ref { .. }) {
                return Err(error("comparison requires a borrowed argument", arg.span()));
            }
            value
        }
    };
    let ty = ctx.type_of(&value, arg.span())?;
    Ok((value, ty))
}

fn compare_call(
    operation: LibraryOp,
    left: (Expr, ValueType),
    right: (Expr, ValueType),
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    let p = ctx.prov(span);
    let mut bindings = Vec::new();
    let mut operands = Vec::new();
    for (value, ty) in [left, right] {
        let address =
            if matches!(ty, ValueType::Ref { .. }) || ctx.place(&value, false, span).is_ok() {
                borrow(value, false, ctx, span)?
            } else {
                let id = ctx.fresh_local();
                bindings.push((id, value));
                Expr::Borrow(Box::new(Expr::Local(id, p.clone())), false, p.clone())
            };
        let id = ctx.fresh_local();
        bindings.push((id, address));
        operands.push(Expr::Local(id, p.clone()));
    }
    let body = Expr::Collection(CollectionOp::Library(operation), operands, p.clone());
    let value = bindings
        .into_iter()
        .rev()
        .fold(body, |body, (local, value)| Expr::Let {
            local,
            value: Box::new(value),
            body: Box::new(body),
            provenance: p.clone(),
        });
    ctx.type_of(&value, span)?;
    Ok(value)
}
