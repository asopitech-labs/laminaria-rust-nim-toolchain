use super::*;
use crate::types::{ForeignFunction, LibraryOp, PointerOffset, PointerOp};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Arguments = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;
pub(super) type ForeignDeclarations = BTreeMap<String, (Location, syn::ForeignItemFn)>;

pub(super) fn collect_foreign(
    item: &syn::ItemForeignMod,
    location: &Location,
    declarations: &mut ForeignDeclarations,
) -> Result<()> {
    if item.abi.name.as_ref().map(syn::LitStr::value).as_deref() != Some("C") {
        return Err(vec![unsupported(
            "foreign ABI other than extern \"C\"",
            item.abi.span(),
        )]);
    }
    let mut errors = Vec::new();
    reject_unsupported_attrs(&item.attrs, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    for member in &item.items {
        let syn::ForeignItem::Fn(function) = member else {
            return Err(vec![unsupported(
                "foreign item other than a function",
                member.span(),
            )]);
        };
        let name = owned_name(&location.module, &function.sig.ident.to_string());
        if declarations
            .insert(name.clone(), (location.clone(), function.clone()))
            .is_some()
        {
            return Err(vec![unsupported_shape(
                format!("duplicate declaration of '{name}'"),
                function.span(),
            )]);
        }
    }
    Ok(())
}

pub(super) fn c_type(ty: &Type, names: &Names) -> Result<Option<ValueType>> {
    let Type::Path(path) = ty else {
        return Ok(None);
    };
    if path.qself.is_some()
        || path
            .path
            .segments
            .iter()
            .any(|part| !part.arguments.is_empty())
    {
        return Ok(None);
    }
    let name = path_name(&path.path)?;
    let Ok(resolved) = names.scoped_path(&name, ty.span()) else {
        return Ok(None);
    };
    // The subset uses byte-addressed void pointers on LLVM's typed-pointer ABI.
    Ok(Some(match resolved.strip_prefix("$lib::ffi::") {
        Some("c_void" | "c_uchar") => ValueType::U8,
        Some("c_char" | "c_schar") => ValueType::I8,
        Some("c_short") => ValueType::I16,
        Some("c_ushort") => ValueType::U16,
        Some("c_int") => ValueType::I32,
        Some("c_uint") => ValueType::U32,
        Some("c_long" | "c_longlong") => ValueType::I64,
        Some("c_ulong" | "c_ulonglong") => ValueType::U64,
        Some("c_float") => ValueType::F32,
        Some("c_double") => ValueType::F64,
        _ => return Ok(None),
    }))
}

pub(super) fn foreign_signature(
    item: &syn::ForeignItemFn,
    names: &Names,
) -> Result<ForeignFunction> {
    let mut symbol = item.sig.ident.to_string();
    let mut errors = Vec::new();
    for attr in &item.attrs {
        if attr.path().is_ident("link_name") {
            let syn::Meta::NameValue(meta) = &attr.meta else {
                return Err(vec![unsupported("extern link_name attribute", attr.span())]);
            };
            let SynExpr::Lit(syn::ExprLit {
                lit: Lit::Str(name),
                ..
            }) = &meta.value
            else {
                return Err(vec![unsupported("extern link_name attribute", attr.span())]);
            };
            symbol = name.value();
        } else {
            reject_unsupported_attrs(std::slice::from_ref(attr), &mut errors);
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    if item.sig.asyncness.is_some()
        || item.sig.constness.is_some()
        || item.sig.variadic.is_some()
        || !item.sig.generics.params.is_empty()
        || item.sig.generics.where_clause.is_some()
    {
        return Err(vec![unsupported(
            "extern C function signature",
            item.sig.span(),
        )]);
    }
    let params = item
        .sig
        .inputs
        .iter()
        .map(|arg| match arg {
            FnArg::Typed(arg) => lower_type(&arg.ty, names),
            _ => Err(vec![unsupported("extern C parameter", arg.span())]),
        })
        .collect::<Result<Vec<_>>>()?;
    let result = match &item.sig.output {
        ReturnType::Type(_, ty) => lower_type(ty, names)?,
        ReturnType::Default => ValueType::Unit,
    };
    if symbol.is_empty()
        || symbol.contains('\0')
        || !params
            .iter()
            .chain((result != ValueType::Unit).then_some(&result))
            .all(ValueType::c_abi_scalar)
    {
        return Err(vec![unsupported(
            "extern C symbol or ABI type",
            item.span(),
        )]);
    }
    Ok(ForeignFunction {
        symbol,
        signature: FnSignature { params, result },
    })
}

fn operation(op: PointerOp, values: Vec<Expr>, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    collections::op(
        CollectionOp::Library(LibraryOp::Pointer(op)),
        values,
        ctx,
        span,
    )
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let span = call.span();
    let method = call.method.to_string();
    let mut receiver = receiver.clone();
    let (op, inputs) = match (ty, method.as_str()) {
        (ValueType::RawPtr(target, mutable), "cast" | "cast_mut" | "cast_const") => {
            generics::check_arity(&method, call.args.len(), 0, span)?;
            let output = match (method.as_str(), &call.turbofish) {
                ("cast", Some(args)) => {
                    let args = generics::type_arguments(&syn::PathArguments::AngleBracketed(
                        args.clone(),
                    ))?
                    .into_iter()
                    .map(|arg| lower_type(arg, ctx.names))
                    .collect::<Result<Vec<_>>>()?;
                    generics::check_arity(&method, args.len(), 1, span)?;
                    ValueType::RawPtr(Box::new(args.into_iter().next().unwrap()), *mutable)
                }
                ("cast_mut" | "cast_const", None) => {
                    ValueType::RawPtr(target.clone(), method == "cast_mut")
                }
                _ => return Err(vec![unsupported("raw pointer cast arguments", span)]),
            };
            ctx.load_layout(&output, span)?;
            return Ok(Some(Expr::Cast(Box::new(receiver), output, ctx.prov(span))));
        }
        (ValueType::RawPtr(..), "is_null") => (PointerOp::IsNull, vec![]),
        (ValueType::RawPtr(..), "add" | "sub" | "offset") => {
            ctx.require_unsafe(&format!("raw pointer {method}"), span)?;
            let (offset, ty) = match method.as_str() {
                "add" => (PointerOffset::Add, ValueType::Usize),
                "sub" => (PointerOffset::Sub, ValueType::Usize),
                _ => (PointerOffset::Offset, ValueType::Isize),
            };
            (PointerOp::Offset(offset), vec![ty])
        }
        (ValueType::RawPtr(..), "read") => {
            ctx.require_unsafe("raw pointer read", span)?;
            (PointerOp::Read, vec![])
        }
        (ValueType::RawPtr(target, _), "write") => {
            ctx.require_unsafe("raw pointer write", span)?;
            (PointerOp::Write, vec![(**target).clone()])
        }
        (_, "as_ptr" | "as_mut_ptr")
            if ty.element().is_some()
                || matches!(ty.referent(), ValueType::Str | ValueType::String) =>
        {
            let mutable = method == "as_mut_ptr";
            if matches!(
                ty,
                ValueType::Array(..) | ValueType::Vec(..) | ValueType::String
            ) && (mutable || ctx.place(&receiver, false, span).is_ok())
            {
                ctx.place(&receiver, mutable, span)?;
                receiver = Expr::Borrow(Box::new(receiver), mutable, ctx.prov(span));
            }
            (
                PointerOp::Data {
                    mutable,
                    element: ty.element().cloned().unwrap_or(ValueType::U8),
                },
                vec![],
            )
        }
        _ => return Ok(None),
    };
    if call.turbofish.is_some() {
        return Err(vec![unsupported(
            "type arguments to a pointer method",
            span,
        )]);
    }
    let mut values = vec![receiver];
    values.extend(lower_call_args(&call.args, &inputs, ctx)?);
    operation(op, values, ctx, span).map(Some)
}

pub(super) fn address(address: &syn::ExprRawAddr, ctx: &mut Ctx) -> Result<Expr> {
    let span = address.span();
    let provenance = ctx.prov(span);
    let place = lower_expr(&address.expr, ctx, None)?;
    let mutable = matches!(address.mutability, syn::PointerMutability::Mut(_));
    ctx.place(&place, mutable, span)?;
    let pointee = ctx.type_of(&place, span)?;
    let pointer = ValueType::RawPtr(Box::new(pointee), mutable);
    let borrowed = Expr::Borrow(Box::new(place), mutable, provenance.clone());
    let address = Expr::Cast(Box::new(borrowed), pointer, provenance);
    ctx.type_of(&address, span)?;
    Ok(address)
}

pub(super) fn call(
    path: &syn::Path,
    args: &Arguments,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Option<Expr>> {
    let span = path.span();
    let mut base = path.clone();
    let generic_args = std::mem::take(&mut base.segments.last_mut().unwrap().arguments);
    if base
        .segments
        .iter()
        .any(|segment| !segment.arguments.is_empty())
    {
        return Ok(None);
    }
    let spelling = path_name(&base)?;
    let Ok(name) = ctx.names.scoped_path(&spelling, span) else {
        return Ok(None);
    };
    let (arity, op) = match name.as_ref() {
        "$lib::ptr::null" | "$lib::ptr::null_mut" => (0, None),
        "$lib::ptr::copy_nonoverlapping" => (3, Some(PointerOp::CopyNonoverlapping)),
        "$lib::slice::from_raw_parts" => (2, Some(PointerOp::Slice(false))),
        "$lib::slice::from_raw_parts_mut" => (2, Some(PointerOp::Slice(true))),
        _ => return Ok(None),
    };
    if op.is_some() {
        ctx.require_unsafe(&spelling, span)?;
    }
    generics::check_arity(&spelling, args.len(), arity, span)?;
    let types = collections::type_arguments(&generic_args)?;
    if !types.is_empty() {
        generics::check_arity(&spelling, types.len(), 1, span)?;
    }
    let element = types
        .first()
        .map(|ty| lower_type(ty, ctx.names))
        .transpose()?;
    if let Some(ty) = &element {
        ctx.load_layout(ty, span)?;
    }
    let Some(op) = op else {
        let mutable = name.ends_with("null_mut");
        let target = element
            .or_else(|| match expected {
                Some(ValueType::RawPtr(target, _)) => Some((**target).clone()),
                _ => None,
            })
            .ok_or_else(|| {
                vec![unsupported_shape(
                    "cannot infer null pointer target type",
                    span,
                )]
            })?;
        return operation(
            PointerOp::Null(ValueType::RawPtr(Box::new(target), mutable)),
            vec![],
            ctx,
            span,
        )
        .map(Some);
    };

    let mutable = matches!(op, PointerOp::Slice(true));
    let hint = element.map(|ty| ValueType::RawPtr(Box::new(ty), mutable));
    let source = lower_expr(&args[0], ctx, hint.as_ref())?;
    let ty = ctx.type_of(&source, span)?;
    if let (Some(ValueType::RawPtr(expected, _)), ValueType::RawPtr(actual, _)) = (&hint, &ty) {
        if expected != actual {
            return Err(vec![unsupported_shape(
                "pointer argument does not match explicit element type",
                span,
            )]);
        }
    }
    let mut values = vec![source];
    if matches!(op, PointerOp::CopyNonoverlapping) {
        let hint = match ty {
            ValueType::RawPtr(target, _) => Some(ValueType::RawPtr(target, true)),
            _ => None,
        };
        values.push(lower_expr(&args[1], ctx, hint.as_ref())?);
    }
    values.push(lower_expr(&args[arity - 1], ctx, Some(&ValueType::Usize))?);
    operation(op, values, ctx, span).map(Some)
}
