use super::*;

/// Structural prelude values use the same formatting operations as a derived
/// record. Lower the recipe with the operand bound once for its whole lifetime.
pub(super) fn structural(
    value: Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Option<Expr>> {
    let p = ctx.prov(span);
    if *ty.referent() == ValueType::Unit {
        return Ok(Some(Expr::Let {
            local: ctx.fresh_local(),
            value: Box::new(value),
            body: Box::new(Expr::Collection(
                CollectionOp::Bytes(b"()".to_vec(), true),
                Vec::new(),
                p.clone(),
            )),
            provenance: p,
        }));
    }
    let id = ctx.fresh_local();
    let input = format_ident!("__laminaria_format_input_{}", id.0);
    let base = ty.referent();
    let recipe = match base {
        ValueType::Array(..) | ValueType::Slice(..) | ValueType::Vec(_) => quote!({
            let mut __debug_output = String::from("[");
            let mut __debug_index = 0usize;
            while __debug_index < #input.len() {
                if __debug_index != 0usize { __debug_output.push_str(", "); }
                let __debug_element = format!("{:?}", #input[__debug_index]);
                __debug_output.push_str(__debug_element.as_str());
                __debug_index += 1usize;
            }
            __debug_output.push_str("]");
            __debug_output
        }),
        ValueType::Tuple(elements) => {
            let template = format!("({})", vec!["{:?}"; elements.len()].join(", "));
            let indices = (0..elements.len()).map(syn::Index::from);
            quote!(format!(#template #(, #input.#indices)*))
        }
        ValueType::Option(_)
        | ValueType::Result(..)
        | ValueType::Ordering
        | ValueType::IoErrorKind => {
            let variants = ctx.types.layouts.variants(base).unwrap();
            let arms = variants.iter().enumerate().map(|(tag, variant)| {
                let name = &variant.name;
                let index = syn::Index::from(tag);
                if variant.payload.is_empty() {
                    quote!(#index => String::from(#name),)
                } else {
                    let template = format!("{name}({{:?}})");
                    quote!(#index => format!(#template, *__laminaria_enum_field!(#input, #index, 0)),)
                }
            });
            quote!(match __laminaria_enum_tag!(#input) { #(#arms)* _ => String::new() })
        }
        ValueType::Boxed(_) => quote!(format!("{:?}", **#input)),
        _ => return Ok(None),
    };
    let recipe = syn::parse2(recipe).map_err(syn_error)?;
    // Slice views already carry their storage address and length. Other
    // aggregate owners must stay alive while the recipe reads their fields.
    let (bound, bound_type, temporary) = match ty {
        ValueType::Ref { .. } | ValueType::Slice(..) => (value, ty.clone(), None),
        _ if ctx.place(&value, false, span).is_ok() => (
            collections::borrow(value, false, ctx, span)?,
            ValueType::reference(ty.clone(), false),
            None,
        ),
        _ => {
            let owner = ctx.fresh_local();
            (
                Expr::Borrow(Box::new(Expr::Local(owner, p.clone())), false, p.clone()),
                ValueType::reference(ty.clone(), false),
                Some((owner, value)),
            )
        }
    };
    ctx.types.locals.insert(id, bound_type);
    let name = input.to_string();
    let previous = ctx.locals.insert(name.clone(), id);
    let body = lower_expr(&recipe, ctx, Some(&ValueType::String));
    ctx.restore_local(name, id, previous);
    let result = Expr::Let {
        local: id,
        value: Box::new(bound),
        body: Box::new(body?),
        provenance: p.clone(),
    };
    Ok(Some(if let Some((local, value)) = temporary {
        Expr::Let {
            local,
            value: Box::new(value),
            body: Box::new(result),
            provenance: p,
        }
    } else {
        result
    }))
}
