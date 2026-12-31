use super::*;
use crate::types::{IntOp, TypePattern};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Prelude {
    Option,
    Result,
}

impl Prelude {
    fn arity(self) -> usize {
        match self {
            Self::Option => 1,
            Self::Result => 2,
        }
    }

    pub(super) fn concrete(self, mut args: Vec<ValueType>) -> ValueType {
        match self {
            Self::Option => ValueType::Option(Box::new(args.pop().unwrap())),
            Self::Result => {
                let err = args.pop().unwrap();
                ValueType::Result(Box::new(args.pop().unwrap()), Box::new(err))
            }
        }
    }

    pub(super) fn pattern(self, mut args: Vec<TypePattern>) -> TypePattern {
        match self {
            Self::Option => TypePattern::Option(Box::new(args.pop().unwrap())),
            Self::Result => {
                let err = args.pop().unwrap();
                TypePattern::Result(Box::new(args.pop().unwrap()), Box::new(err))
            }
        }
    }

    fn variant(self, name: &str) -> Option<usize> {
        match (self, name) {
            (Self::Option, "Some") | (Self::Result, "Ok") => Some(0),
            (Self::Option, "None") | (Self::Result, "Err") => Some(1),
            _ => None,
        }
    }

    fn of(ty: &ValueType) -> Option<Self> {
        match ty {
            ValueType::Option(_) => Some(Self::Option),
            ValueType::Result(..) => Some(Self::Result),
            _ => None,
        }
    }
}

fn prelude_kind(path: &syn::Path, names: &Names) -> Result<Option<Prelude>, Vec<LoweringError>> {
    let mut base = path.clone();
    base.segments.last_mut().unwrap().arguments = syn::PathArguments::None;
    let name = path_name(&base)?;
    let kind = match name.as_str() {
        "Option" | "core::option::Option" | "std::option::Option" => Prelude::Option,
        "Result" | "core::result::Result" | "std::result::Result" => Prelude::Result,
        _ => return Ok(None),
    };
    let resolved_type = names.ty(&name, path.span()).is_ok();
    let resolved_generic = names
        .scoped_path(&name, path.span())
        .is_ok_and(|resolved| names.generic_types.contains_key(resolved.as_ref()));
    let resolved_alias = names.scoped_path(&name, path.span()).is_ok_and(|resolved| {
        names.resolving_alias.as_deref() != Some(resolved.as_ref())
            && names.declarations.is_alias(resolved.as_ref(), names)
    });
    Ok((!resolved_type && !resolved_generic && !resolved_alias).then_some(kind))
}

fn arguments(args: &syn::PathArguments, kind: Prelude) -> Result<Vec<&Type>, Vec<LoweringError>> {
    let types = generics::type_arguments(args)?;
    if types.len() != kind.arity() {
        return Err(vec![unsupported_shape(
            format!("prelude enum needs {} type argument(s)", kind.arity()),
            args.span(),
        )]);
    }
    Ok(types)
}

pub(super) fn prelude_type<'p>(
    path: &'p syn::Path,
    names: &Names,
) -> Result<Option<(Prelude, Vec<&'p Type>)>, Vec<LoweringError>> {
    let Some(kind) = prelude_kind(path, names)? else {
        return Ok(None);
    };
    Ok(Some((
        kind,
        arguments(&path.segments.last().unwrap().arguments, kind)?,
    )))
}

type Constructor<'a> = (Prelude, usize, Option<Vec<&'a Type>>);

pub(super) fn constructor_path<'p>(
    path: &'p syn::Path,
    names: &Names,
) -> Result<Option<Constructor<'p>>, Vec<LoweringError>> {
    let last = path.segments.last().unwrap();
    let name = last.ident.to_string();
    if path.segments.len() == 1 && path.leading_colon.is_none() {
        let kind = match name.as_str() {
            "Some" | "None" => Prelude::Option,
            "Ok" | "Err" => Prelude::Result,
            _ => return Ok(None),
        };
        let args = (!last.arguments.is_empty())
            .then(|| arguments(&last.arguments, kind))
            .transpose()?;
        return Ok(Some((kind, kind.variant(&name).unwrap(), args)));
    }
    if !last.arguments.is_empty() {
        return Ok(None);
    }
    let mut owner = path.clone();
    owner.segments = path
        .segments
        .iter()
        .take(path.segments.len() - 1)
        .cloned()
        .collect();
    let Some(kind) = prelude_kind(&owner, names)? else {
        return Ok(None);
    };
    let index = kind.variant(&name).ok_or_else(|| {
        vec![unsupported_shape(
            format!("unknown prelude enum variant '{name}'"),
            path.span(),
        )]
    })?;
    let args = &path.segments.iter().rev().nth(1).unwrap().arguments;
    let args = (!args.is_empty())
        .then(|| arguments(args, kind))
        .transpose()?;
    Ok(Some((kind, index, args)))
}

pub(super) fn constructor(
    path: &syn::Path,
    args: Option<&syn::punctuated::Punctuated<SynExpr, syn::Token![,]>>,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    provenance: &Provenance,
) -> Result<Option<Expr>, Vec<LoweringError>> {
    let span = path.span();
    if path.segments.len() == 1 {
        let name = path.segments[0].ident.to_string();
        if ctx.locals.contains_key(&name) || ctx.params.contains_key(&name) {
            return Ok(None);
        }
        if matches!(name.as_str(), "Some" | "None" | "Ok" | "Err") {
            let concrete = ctx.names.function(&name, span).is_ok_and(|id| id.is_some());
            let generic = ctx
                .names
                .scoped_path(&name, span)
                .is_ok_and(|resolved| ctx.names.generic_functions.contains_key(resolved.as_ref()));
            if concrete || generic {
                return Ok(None);
            }
        }
    }
    let Some((kind, index, explicit)) = constructor_path(path, ctx.names)? else {
        return Ok(None);
    };
    let has_payload = kind != Prelude::Option || index == 0;
    let arg = match args {
        Some(args) if has_payload && args.len() == 1 => args.first(),
        None if !has_payload => None,
        _ => {
            return Err(vec![unsupported_shape(
                "wrong prelude constructor shape",
                span,
            )])
        }
    };
    let known = if let Some(explicit) = explicit {
        let types = explicit
            .into_iter()
            .map(|ty| lower_type(ty, ctx.names))
            .collect::<Result<_, _>>()?;
        Some(kind.concrete(types))
    } else {
        expected.filter(|ty| Prelude::of(ty) == Some(kind)).cloned()
    };
    let payload_hint = match &known {
        Some(ValueType::Option(inner)) | Some(ValueType::Result(inner, _)) if index == 0 => {
            Some(inner.as_ref())
        }
        Some(ValueType::Result(_, err)) => Some(err.as_ref()),
        _ => None,
    };
    let value = arg
        .map(|arg| lower_expr(arg, ctx, payload_hint))
        .transpose()?;
    let ty = match (known, &value) {
        (Some(ty), _) => ty,
        (None, Some(value)) if kind == Prelude::Option => {
            ValueType::Option(Box::new(ctx.type_of(value, span)?))
        }
        _ => {
            return Err(vec![unsupported_shape(
                "cannot infer all prelude enum type arguments, supply a type annotation",
                span,
            )])
        }
    };
    ctx.load_layout(&ty, span)?;
    let value = Expr::PreludeVariant(ty, index, value.into_iter().collect(), provenance.clone());
    ctx.type_of(&value, span)?;
    Ok(Some(value))
}

pub(super) fn pattern_variant(
    path: &syn::Path,
    ty: &ValueType,
    ctx: &Ctx,
) -> Result<Option<usize>, Vec<LoweringError>> {
    let Some(expected) = Prelude::of(ty) else {
        return Ok(None);
    };
    let Some((kind, index, args)) = constructor_path(path, ctx.names)? else {
        return Err(vec![unsupported_shape(
            "expected a prelude enum variant",
            path.span(),
        )]);
    };
    if expected != kind || args.is_some() {
        return Err(vec![unsupported_shape(
            "pattern does not name a variant of the matched prelude enum",
            path.span(),
        )]);
    }
    Ok(Some(index))
}

pub(super) fn unsupported_operator(op: &impl ToTokens, ty: &str, span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(
        format!(
            "operator trait dispatch for '{}' on type '{ty}' is outside the owned subset",
            op.to_token_stream()
        ),
        span,
    )]
}

pub(super) fn binary(
    expr: &syn::ExprBinary,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr, Vec<LoweringError>> {
    let span = expr.span();
    let provenance = ctx.prov(span);
    let op = match expr.op {
        BinOp::And(_) | BinOp::Or(_) => {
            let ty = ValueType::Bool;
            let left = lower_expr(&expr.left, ctx, Some(&ty))?;
            let right = lower_expr(&expr.right, ctx, Some(&ty))?;
            ctx.require_type(&ty, &left, expr.left.span())?;
            ctx.require_type(&ty, &right, expr.right.span())?;
            let (yes, no) = if matches!(expr.op, BinOp::And(_)) {
                (right, Expr::BoolLit(false, provenance.clone()))
            } else {
                (Expr::BoolLit(true, provenance.clone()), right)
            };
            return Ok(patterns::choose(left, yes, no, provenance));
        }
        BinOp::Div(_) | BinOp::DivAssign(_) => Some(IntOp::Div),
        BinOp::Rem(_) | BinOp::RemAssign(_) => Some(IntOp::Rem),
        BinOp::Eq(_) => Some(IntOp::Eq),
        BinOp::Ne(_) => Some(IntOp::Ne),
        BinOp::Lt(_) => Some(IntOp::Lt),
        BinOp::Le(_) => Some(IntOp::Le),
        BinOp::Gt(_) => Some(IntOp::Gt),
        BinOp::Ge(_) => Some(IntOp::Ge),
        BinOp::BitAnd(_) | BinOp::BitAndAssign(_) => Some(IntOp::And),
        BinOp::BitOr(_) | BinOp::BitOrAssign(_) => Some(IntOp::Or),
        BinOp::BitXor(_) | BinOp::BitXorAssign(_) => Some(IntOp::Xor),
        BinOp::Shl(_) | BinOp::ShlAssign(_) => Some(IntOp::Shl),
        BinOp::Shr(_) | BinOp::ShrAssign(_) => Some(IntOp::Shr),
        BinOp::Add(_)
        | BinOp::Sub(_)
        | BinOp::Mul(_)
        | BinOp::AddAssign(_)
        | BinOp::SubAssign(_)
        | BinOp::MulAssign(_) => None,
        _ => return Err(vec![unsupported("binary operator", span)]),
    };
    let shift = op.is_some_and(IntOp::shift);
    let compound = matches!(
        expr.op,
        BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_)
    );
    let comparison = op.is_some_and(IntOp::comparison);
    let hint = expected.filter(|ty| (ty.is_integer() || ty.is_float()) && !comparison);
    let (left, right) = if !shift
        && hint.is_none()
        && generics::unsuffixed_number(&expr.left)
        && !generics::unsuffixed_number(&expr.right)
    {
        let right = lower_expr(&expr.right, ctx, None)?;
        let ty = ctx.type_of(&right, expr.right.span())?;
        (lower_expr(&expr.left, ctx, Some(&ty))?, right)
    } else {
        let left = lower_expr(&expr.left, ctx, hint)?;
        let ty = ctx.type_of(&left, expr.left.span())?;
        let right = lower_expr(&expr.right, ctx, (!shift).then_some(&ty))?;
        (left, right)
    };
    let left_type = ctx.type_of(&left, expr.left.span())?;
    if let Some(op @ (IntOp::Eq | IntOp::Ne)) = op {
        if !left_type.is_integer() && !left_type.is_float() && left_type != ValueType::Char {
            let right_type = ctx.type_of(&right, expr.right.span())?;
            let (left, right) = match (left_type.referent(), right_type.referent()) {
                (ValueType::String, ValueType::Str) => (
                    collections::op(CollectionOp::AsStr, vec![left], ctx, span)?,
                    right,
                ),
                (ValueType::Str, ValueType::String) => (
                    left,
                    collections::op(CollectionOp::AsStr, vec![right], ctx, span)?,
                ),
                _ => (left, right),
            };
            let equal = derives::operation(CollectionOp::Equal, vec![left, right], ctx, span)?;
            return Ok(if op == IntOp::Ne {
                Expr::BoolNot(Box::new(equal), provenance)
            } else {
                equal
            });
        }
    }
    if let Some(op @ (IntOp::Lt | IntOp::Le | IntOp::Gt | IntOp::Ge)) = op {
        if !left_type.is_integer() && !left_type.is_float() && left_type != ValueType::Char {
            return derives::operation(
                CollectionOp::Library(crate::types::LibraryOp::CompareTest(op)),
                vec![left, right],
                ctx,
                span,
            );
        }
    }
    if compound {
        ctx.place(&left, true, expr.left.span())?;
    }
    if !comparison {
        let right_type = ctx.type_of(&right, expr.right.span())?;
        if let Some(name) = left_type.named().or_else(|| right_type.named()) {
            return Err(unsupported_operator(&expr.op, name, span));
        }
    }
    let (left, right, assignment) = if compound {
        let rhs = ctx.fresh_local();
        let place = ctx.fresh_local();
        let address = Expr::Borrow(Box::new(left), true, provenance.clone());
        let left = Expr::Deref(
            Box::new(Expr::Local(place, provenance.clone())),
            provenance.clone(),
        );
        (
            left.clone(),
            Expr::Local(rhs, provenance.clone()),
            Some((rhs, right, place, address, left)),
        )
    } else {
        (left, right, None)
    };
    let lhs = Box::new(left);
    let rhs = Box::new(right);
    let p = provenance.clone();
    let value = match op {
        Some(op @ (IntOp::Eq | IntOp::Ne)) => {
            // Preserve the scalar backends' zero-test operation.
            let tested = match (&*lhs, &*rhs) {
                (Expr::IntLit(0, width @ (IntWidth::I32 | IntWidth::I64), _), other)
                | (other, Expr::IntLit(0, width @ (IntWidth::I32 | IntWidth::I64), _))
                    if ctx.type_of(other, span)? == (*width).into() =>
                {
                    Some(other.clone())
                }
                _ => None,
            };
            match tested {
                Some(tested) => {
                    let nonzero = Expr::NotEqZero(Box::new(tested), p.clone());
                    if op == IntOp::Eq {
                        Expr::BoolNot(Box::new(nonzero), p)
                    } else {
                        nonzero
                    }
                }
                None => Expr::IntBinary(op, lhs, rhs, p),
            }
        }
        Some(op) => Expr::IntBinary(op, lhs, rhs, p),
        None => match expr.op {
            BinOp::Add(_) | BinOp::AddAssign(_) => Expr::WrappingAdd(lhs, rhs, p),
            BinOp::Sub(_) | BinOp::SubAssign(_) => Expr::WrappingSub(lhs, rhs, p),
            _ => Expr::WrappingMul(lhs, rhs, p),
        },
    };
    Ok(
        if let Some((rhs, right, place, address, left)) = assignment {
            // A primitive compound assignment evaluates its right operand before
            // resolving the destination, and resolves that place once.
            Expr::Let {
                local: rhs,
                value: Box::new(right),
                body: Box::new(Expr::Let {
                    local: place,
                    value: Box::new(address),
                    body: Box::new(Expr::Assign(
                        Box::new(left),
                        Box::new(value),
                        provenance.clone(),
                    )),
                    provenance: provenance.clone(),
                }),
                provenance,
            }
        } else {
            value
        },
    )
}
