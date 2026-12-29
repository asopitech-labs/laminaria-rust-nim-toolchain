use super::*;
use crate::types::{Arithmetic, NumericOp};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Args = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;

pub(super) fn receiver_hint<'a>(
    method: &str,
    expected: Option<&'a ValueType>,
) -> Option<&'a ValueType> {
    match (method, expected?) {
        ("checked_add" | "checked_sub" | "checked_mul", ValueType::Option(inner)) => Some(inner),
        (
            "saturating_add" | "saturating_sub" | "rotate_left" | "rotate_right" | "wrapping_add"
            | "wrapping_sub" | "wrapping_mul",
            ty,
        ) => Some(ty),
        _ => None,
    }
}

fn arguments(args: &Args, params: &[ValueType], ctx: &mut Ctx, span: Span) -> Result<Vec<Expr>> {
    if args.len() != params.len() {
        return Err(vec![unsupported_shape(
            format!(
                "numeric operation expects {} arguments, got {}",
                params.len(),
                args.len()
            ),
            span,
        )]);
    }
    args.iter()
        .zip(params)
        .map(|(arg, ty)| {
            let value = lower_expr(arg, ctx, Some(ty))?;
            ctx.require_type(ty, &value, arg.span())?;
            Ok(value)
        })
        .collect()
}

pub(super) fn call(path: &syn::Path, args: &Args, ctx: &mut Ctx) -> Result<Option<Expr>> {
    let names: Vec<_> = path.segments.iter().map(|s| s.ident.to_string()).collect();
    let (owner, method) = match names.as_slice() {
        [owner, method] if path.leading_colon.is_none() => (owner, method),
        [root, module, owner, method]
            if matches!(root.as_str(), "core" | "std") && module == "primitive" =>
        {
            (owner, method)
        }
        _ => return Ok(None),
    };
    let op = match (ValueType::primitive(owner), method.as_str()) {
        (Some(ty), "from_le_bytes" | "from_be_bytes") if ty.is_integer() => {
            NumericOp::FromBytes(ty.integer().unwrap(), method == "from_be_bytes")
        }
        (Some(ty @ (ValueType::F32 | ValueType::F64)), "from_bits") => NumericOp::FloatBits {
            wide: ty == ValueType::F64,
            from_bits: true,
        },
        _ => return Ok(None),
    };
    if path
        .segments
        .iter()
        .any(|segment| !segment.arguments.is_empty())
    {
        return Err(vec![unsupported_shape(
            "type arguments to a primitive conversion",
            path.span(),
        )]);
    }
    let values = arguments(args, &op.signature().0, ctx, path.span())?;
    collections::op(CollectionOp::Numeric(op), values, ctx, path.span()).map(Some)
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let span = call.span();
    let name = call.method.to_string();
    let primitive = ty.referent();
    let numeric = match (primitive.integer(), name.as_str()) {
        (Some(w), "to_le_bytes" | "to_be_bytes") => {
            Some(NumericOp::ToBytes(w, name == "to_be_bytes"))
        }
        (Some(w), "checked_add") => Some(NumericOp::Checked(w, Arithmetic::Add)),
        (Some(w), "checked_sub") => Some(NumericOp::Checked(w, Arithmetic::Sub)),
        (Some(w), "checked_mul") => Some(NumericOp::Checked(w, Arithmetic::Mul)),
        (Some(w), "saturating_add" | "saturating_sub") => {
            Some(NumericOp::Saturating(w, name == "saturating_sub"))
        }
        (Some(w), "rotate_left" | "rotate_right") => {
            Some(NumericOp::Rotate(w, name == "rotate_right"))
        }
        (_, "to_bits") if primitive.is_float() => Some(NumericOp::FloatBits {
            wide: *primitive == ValueType::F64,
            from_bits: false,
        }),
        _ => None,
    };
    let wrapping = primitive.is_integer()
        && matches!(
            name.as_str(),
            "wrapping_add" | "wrapping_sub" | "wrapping_mul"
        );
    if numeric.is_none() && !wrapping {
        return Ok(None);
    }
    if call.turbofish.is_some() {
        return Err(vec![unsupported_shape(
            "type arguments to a numeric method",
            span,
        )]);
    }
    let p = ctx.prov(span);
    let mut receiver = receiver.clone();
    if matches!(ty, ValueType::Ref { .. }) {
        receiver = Expr::Deref(Box::new(receiver), p.clone());
    }
    if let Some(op) = numeric {
        let mut values = vec![receiver];
        values.extend(arguments(&call.args, &op.signature().0[1..], ctx, span)?);
        return collections::op(CollectionOp::Numeric(op), values, ctx, span).map(Some);
    }
    let mut values = arguments(&call.args, std::slice::from_ref(primitive), ctx, span)?;
    let left = Box::new(receiver);
    let right = Box::new(values.pop().unwrap());
    Ok(Some(match name.as_str() {
        "wrapping_add" => Expr::WrappingAdd(left, right, p),
        "wrapping_sub" => Expr::WrappingSub(left, right, p),
        _ => Expr::WrappingMul(left, right, p),
    }))
}
