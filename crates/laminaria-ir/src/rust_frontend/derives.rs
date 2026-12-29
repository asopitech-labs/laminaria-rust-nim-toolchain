use super::*;
use crate::types::BuiltinTrait::{self, Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd};

pub(super) fn declarations(
    attrs: &[syn::Attribute],
) -> Result<BTreeSet<BuiltinTrait>, Vec<LoweringError>> {
    let mut errors = Vec::new();
    let mut traits = BTreeSet::new();
    for attr in attrs {
        if !attr.path().is_ident("derive") {
            reject_unsupported_attrs(std::slice::from_ref(attr), &mut errors);
            continue;
        }
        let names = attr
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated,
            )
            .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
        for name in names {
            let capability = match name.to_string().as_str() {
                "Clone" => Clone,
                "Copy" => Copy,
                "PartialEq" => PartialEq,
                "Eq" => Eq,
                "PartialOrd" => PartialOrd,
                "Ord" => Ord,
                "Hash" => Hash,
                "Debug" => continue,
                _ => return Err(vec![unsupported(format!("derive({name})"), name.span())]),
            };
            if !traits.insert(capability) {
                return Err(vec![unsupported_shape(
                    format!("duplicate derive({name})"),
                    name.span(),
                )]);
            }
        }
    }
    for (capability, prerequisite) in [
        (Copy, Clone),
        (Eq, PartialEq),
        (PartialOrd, PartialEq),
        (Ord, Eq),
        (Ord, PartialOrd),
    ] {
        if traits.contains(&capability) && !traits.contains(&prerequisite) {
            errors.push(unsupported_shape(
                format!("derive({capability:?}) requires {prerequisite:?}"),
                attrs[0].span(),
            ));
        }
    }
    if errors.is_empty() {
        Ok(traits)
    } else {
        Err(errors)
    }
}

pub(super) fn operation(
    op: CollectionOp,
    args: Vec<Expr>,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    let p = ctx.prov(span);
    let mut temporaries = Vec::new();
    let mut operands = Vec::new();
    let types = args
        .iter()
        .map(|operand| ctx.type_of(operand, span))
        .collect::<Result<Vec<_>, _>>()?;
    let owns_temporary = args.iter().zip(&types).any(|(operand, ty)| {
        ctx.types.layouts.needs_drop(ty) && ctx.place(operand, false, span).is_err()
    });
    for (operand, ty) in args.into_iter().zip(types) {
        if owns_temporary {
            // Materialize values or their places in source order. The binding
            // owns any temporary, but an existing owner is only borrowed.
            let id = ctx.fresh_local();
            let reference = Expr::Local(id, p.clone());
            if ctx.types.layouts.needs_drop(&ty) && ctx.place(&operand, false, span).is_ok() {
                temporaries.push((id, Expr::Borrow(Box::new(operand), false, p.clone())));
                operands.push(Expr::Deref(Box::new(reference), p.clone()));
            } else {
                temporaries.push((id, operand));
                operands.push(reference);
            }
        } else {
            operands.push(operand);
        }
    }
    let value = Expr::Collection(op, operands, p.clone());
    let result = temporaries
        .into_iter()
        .rev()
        .fold(value, |body, (local, value)| Expr::Let {
            local,
            value: Box::new(value),
            body: Box::new(body),
            provenance: p.clone(),
        });
    ctx.type_of(&result, span)?;
    Ok(result)
}
