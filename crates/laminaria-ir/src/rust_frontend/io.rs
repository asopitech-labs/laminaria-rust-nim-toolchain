use syn::parse::Parser;

use super::{control::ungroup, *};
use crate::types::{HexFormat, IoOp, LibraryOp, IO_ERROR_KINDS};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Args = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;

fn scoped(path: &syn::Path, names: &Names) -> Option<String> {
    let text = path_name(path).ok()?;
    names
        .scoped_path(&text, path.span())
        .ok()
        .map(Cow::into_owned)
}

pub(super) fn type_shape<T>(
    ty: &Type,
    names: &Names,
    mut lower: impl FnMut(&Type) -> Result<T>,
    concrete: impl FnOnce(ValueType) -> T,
    result: impl FnOnce(T) -> T,
) -> Result<Option<T>> {
    if let Type::Reference(reference) = ty {
        if let Type::Path(path) = reference.elem.as_ref() {
            if path.qself.is_none() && reference.mutability.is_none() {
                match scoped(&path.path, names).as_deref() {
                    Some("$lib::path::Path") => return Ok(Some(concrete(ValueType::Path))),
                    Some("$lib::ffi::OsStr") => return Ok(Some(concrete(ValueType::OsStr))),
                    _ => (),
                }
            }
        }
    }
    let Type::Path(path) = ty else {
        return Ok(None);
    };
    if path.qself.is_some() {
        return Ok(None);
    }
    let mut base = path.path.clone();
    let arguments = std::mem::replace(
        &mut base.segments.last_mut().unwrap().arguments,
        syn::PathArguments::None,
    );
    let name = scoped(&base, names);
    let ty = match name.as_deref() {
        Some("$lib::fmt::Formatter" | "$lib::fmt::Arguments") => {
            if !matches!(&arguments, syn::PathArguments::None)
                && !matches!(&arguments, syn::PathArguments::AngleBracketed(args)
                    if args.args.len() == 1 && matches!(args.args.first(), Some(syn::GenericArgument::Lifetime(_))))
            {
                return Err(vec![unsupported_shape(
                    "expected a formatting lifetime",
                    ty.span(),
                )]);
            }
            return Ok(Some(concrete(
                if name.as_deref() == Some("$lib::fmt::Arguments") {
                    ValueType::FormatArgs
                } else {
                    ValueType::String
                },
            )));
        }
        Some("$lib::fmt::Error") => ValueType::Unit,
        Some("$lib::fmt::Result") if arguments.is_empty() => {
            return Ok(Some(concrete(ValueType::Result(
                Box::new(ValueType::Unit),
                Box::new(ValueType::Unit),
            ))));
        }
        Some("$lib::path::PathBuf") => ValueType::PathBuf,
        Some("$lib::ffi::OsString") => ValueType::OsString,
        Some("$lib::fs::File") => ValueType::File,
        Some("$lib::io::Error" | "$lib::env::VarError") => ValueType::IoError,
        Some("$lib::io::ErrorKind") => ValueType::IoErrorKind,
        Some(name @ (IoOp::COMMAND | IoOp::EXIT_STATUS | IoOp::COMMAND_OUTPUT)) => {
            ValueType::Struct(name.into())
        }
        Some("$lib::io::Result") => {
            let args = collections::type_arguments(&arguments)?;
            let [ok] = args.as_slice() else {
                return Err(vec![unsupported_shape(
                    "io::Result requires one type argument",
                    ty.span(),
                )]);
            };
            return lower(ok).map(|ty| Some(result(ty)));
        }
        _ => return Ok(None),
    };
    if !arguments.is_empty() {
        return Err(vec![unsupported(
            "type arguments for a standard library type",
            arguments.span(),
        )]);
    }
    Ok(Some(concrete(ty)))
}

pub(super) fn error_kind(path: &syn::Path, names: &Names) -> Option<usize> {
    let resolved = scoped(path, names)?;
    let name = resolved.strip_prefix("$lib::io::ErrorKind::")?;
    IO_ERROR_KINDS
        .iter()
        .position(|(variant, _)| *variant == name)
}

fn emit(operation: IoOp, args: Vec<Expr>, ctx: &mut Ctx, span: Span) -> Result<Option<Expr>> {
    if let Some(ty) = operation.layout_type() {
        ctx.load_layout(&ty, span)?;
    }
    collections::op(
        CollectionOp::Library(LibraryOp::Io(operation)),
        args,
        ctx,
        span,
    )
    .map(Some)
}

pub(super) fn call(path: &syn::Path, args: &Args, ctx: &mut Ctx) -> Result<Option<Expr>> {
    let span = path.span();
    let mut owner = path.clone();
    let member = owner.segments.pop().unwrap().into_value();
    owner.segments.pop_punct();
    let name = member.ident.to_string();
    let resolved = scoped(path, ctx.names);
    match resolved.as_deref() {
        Some("$lib::str::from_utf8") => {
            generics::check_arity(&name, args.len(), 1, span)?;
            let input = lower_expr(&args[0], ctx, None)?;
            let bytes = collections::coerce_slice(input, Some(&ValueType::U8), false, ctx, span)?;
            return emit(IoOp::StrFromUtf8, vec![bytes], ctx, span);
        }
        Some(
            "$lib::fmt::Write::write_str"
            | "$lib::fmt::Write::write_fmt"
            | "$lib::io::Write::write_fmt",
        ) => {
            generics::check_arity(&name, args.len(), 2, span)?;
            let destination = lower_expr(&args[0], ctx, None)?;
            let text = write_argument(&args[1], &name, ctx, span)?;
            let ty = ctx.type_of(&destination, span)?;
            if name == "write_fmt"
                && (resolved.as_deref() == Some("$lib::io::Write::write_fmt")) != byte_writer(&ty)
            {
                return Err(vec![unsupported_shape(
                    "write_fmt receiver has the wrong Write trait",
                    span,
                )]);
            }
            return write_text(destination, &ty, text, ctx, span).map(Some);
        }
        Some("$lib::fmt::format") => {
            generics::check_arity(&name, args.len(), 1, span)?;
            let value = lower_expr(&args[0], ctx, Some(&ValueType::FormatArgs))?;
            return format_args_into_string(value, ctx, span).map(Some);
        }
        _ => (),
    }
    let operation = match resolved.as_deref() {
        Some("$lib::process::exit") => IoOp::Exit,
        Some("$lib::env::var") => IoOp::EnvVar { os: false },
        Some("$lib::env::var_os") => IoOp::EnvVar { os: true },
        Some("$lib::fs::read") => IoOp::Read,
        Some("$lib::fs::write") => IoOp::Write,
        Some("$lib::fs::remove_file") => IoOp::Remove,
        _ => {
            if owner.segments.is_empty() {
                return Ok(None);
            }
            match (scoped(&owner, ctx.names).as_deref(), name.as_str()) {
                (Some(IoOp::COMMAND), "new") => IoOp::CommandNew,
                (Some("$lib::path::Path"), "new") => IoOp::PathView,
                (Some("$lib::path::PathBuf"), "from") => IoOp::PathOwned,
                (Some("$lib::ffi::OsStr"), "new") => IoOp::OsView,
                (Some("$lib::ffi::OsString"), "from") => IoOp::OsOwned,
                (Some("$lib::ffi::OsString"), "new") if member.arguments.is_empty() => {
                    generics::check_arity(&name, args.len(), 0, span)?;
                    let empty = lower_expr(&syn::parse_quote_spanned!(span=> ""), ctx, None)?;
                    return emit(IoOp::OsOwned, vec![empty], ctx, span);
                }
                (Some("$lib::fs::File"), "create") => IoOp::FileOpen { create: true },
                (Some("$lib::fs::File"), "open") => IoOp::FileOpen { create: false },
                (Some("$lib::io::Error"), "from_raw_os_error") => IoOp::ErrorFromCode,
                (Some("$lib::io::Read"), "read_to_end") => IoOp::FileRead,
                (Some("$lib::io::Write"), "write_all") => IoOp::FileWrite,
                _ => return Ok(None),
            }
        }
    };
    if !member.arguments.is_empty() {
        return Err(vec![unsupported(
            "explicit type arguments for an I/O operation",
            span,
        )]);
    }
    let arity = if matches!(operation, IoOp::Write | IoOp::FileRead | IoOp::FileWrite) {
        2
    } else {
        1
    };
    generics::check_arity(&name, args.len(), arity, span)?;
    let hint = matches!(operation, IoOp::ErrorFromCode | IoOp::Exit).then_some(ValueType::I32);
    let mut values = vec![lower_expr(&args[0], ctx, hint.as_ref())?];
    if arity == 2 {
        values.push(lower_expr(&args[1], ctx, None)?);
    }
    emit(operation, values, ctx, span)
}

pub(super) fn command_method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    if ty.referent() != &IoOp::command_type() {
        return Ok(None);
    }
    let operation = match call.method.to_string().as_str() {
        "arg" => IoOp::CommandArg,
        "output" => IoOp::CompilerQuery,
        _ => return Ok(None),
    };
    let span = call.span();
    let arity = usize::from(operation == IoOp::CommandArg);
    generics::check_arity(&call.method.to_string(), call.args.len(), arity, span)?;
    if call.turbofish.is_some() {
        return Err(vec![unsupported(
            "explicit Command method type arguments",
            span,
        )]);
    }
    let mut args = Vec::new();
    args.push(collections::borrow(receiver.clone(), true, ctx, span)?);
    if arity == 1 {
        args.push(lower_expr(&call.args[0], ctx, None)?);
    }
    emit(operation, args, ctx, span)
}

/// Rust permits a mutable Command temporary to live for the entire chained
/// call. Materialize its owner before lowering the ordinary method calls.
pub(super) fn command_temporary(call: &syn::ExprMethodCall, ctx: &mut Ctx) -> Result<Option<Expr>> {
    if call.method != "output" {
        return Ok(None);
    }
    let mut base = ungroup(&call.receiver);
    let mut methods = vec![call.clone()];
    while let SynExpr::MethodCall(method) = base {
        base = ungroup(&method.receiver);
        methods.push(method.clone());
    }
    let SynExpr::Call(constructor) = base else {
        return Ok(None);
    };
    let SynExpr::Path(path) = ungroup(&constructor.func) else {
        return Ok(None);
    };
    let mut owner = path.path.clone();
    let Some(member) = owner.segments.pop() else {
        return Ok(None);
    };
    owner.segments.pop_punct();
    if member.value().ident != "new"
        || owner.segments.is_empty()
        || scoped(&owner, ctx.names).as_deref() != Some(IoOp::COMMAND)
    {
        return Ok(None);
    }
    let arg = lower_expr(base, ctx, None)?;
    let span = call.span();
    let p = ctx.prov(span);
    let id = ctx.fresh_local();
    ctx.types.locals.insert(id, IoOp::command_type());
    ctx.mutable_locals.insert(id);
    let result = (|| {
        let mut value = Expr::Local(id, p.clone());
        let mut ty = IoOp::command_type();
        for method in methods.iter().rev() {
            if let Some(next) = command_method(method, &value, &ty, ctx)? {
                ty = ctx.type_of(&next, span)?;
                value = next;
            } else {
                return Err(vec![unsupported(
                    "Command method outside the query protocol",
                    method.span(),
                )]);
            }
        }
        Ok(Some(control::bind(id, arg, value, &p)))
    })();
    ctx.mutable_locals.remove(&id);
    ctx.types.locals.remove(&id);
    result
}

pub(super) fn text_method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let name = call.method.to_string();
    let span = call.span();
    match (ty.referent(), name.as_str()) {
        (ValueType::Str | ValueType::String, "starts_with" | "replace" | "split") => {
            let (op, arity) = match name.as_str() {
                "starts_with" => (IoOp::StrStartsWith, 1),
                "replace" => (IoOp::StrReplace, 2),
                _ => (IoOp::StrSplit, 1),
            };
            generics::check_arity(&name, call.args.len(), arity, span)?;
            if call.turbofish.is_some() {
                return Err(vec![unsupported(
                    "explicit type arguments for a string pattern",
                    span,
                )]);
            }
            let pattern = if let SynExpr::Lit(syn::ExprLit {
                lit: Lit::Char(value),
                ..
            }) = &call.args[0]
            {
                let text = syn::LitStr::new(&value.value().to_string(), value.span());
                lower_expr(&syn::parse_quote_spanned!(value.span() => #text), ctx, None)?
            } else {
                lower_expr(&call.args[0], ctx, None)?
            };
            let mut args = vec![receiver.clone(), pattern];
            if arity == 2 {
                args.push(lower_expr(&call.args[1], ctx, None)?);
            }
            emit(op, args, ctx, span)
        }
        (ValueType::Struct(id), "next" | "nth") if id == IoOp::SPLIT => {
            let nth = name == "nth";
            generics::check_arity(&name, call.args.len(), usize::from(nth), span)?;
            let iterator = if ctx.place(receiver, true, span).is_ok() {
                collections::borrow(receiver.clone(), true, ctx, span)?
            } else if matches!(ungroup(&call.receiver), SynExpr::MethodCall(_)) {
                return emit(
                    IoOp::SplitNth,
                    vec![
                        receiver.clone(),
                        if nth {
                            lower_expr(&call.args[0], ctx, Some(&ValueType::Usize))?
                        } else {
                            Expr::IntLit(0, IntWidth::Usize, ctx.prov(span))
                        },
                    ],
                    ctx,
                    span,
                );
            } else {
                return Err(vec![unsupported("mutable split iterator", span)]);
            };
            let mut args = vec![iterator];
            if nth {
                args.push(lower_expr(&call.args[0], ctx, Some(&ValueType::Usize))?);
            }
            emit(
                if nth { IoOp::SplitNth } else { IoOp::SplitNext },
                args,
                ctx,
                span,
            )
        }
        (ValueType::Str | ValueType::String, "parse") => {
            generics::check_arity(&name, call.args.len(), 0, span)?;
            let target = if let Some(args) = &call.turbofish {
                let [syn::GenericArgument::Type(ty)] =
                    args.args.iter().collect::<Vec<_>>().as_slice()
                else {
                    return Err(vec![unsupported("expected one parse target type", span)]);
                };
                lower_type(ty, ctx.names)?
            } else if let Some(ValueType::Result(target, _)) = expected {
                target.as_ref().clone()
            } else {
                return Err(vec![unsupported("cannot infer parse target type", span)]);
            };
            if target != ValueType::U32 {
                return Err(vec![unsupported(
                    "string parse target other than u32",
                    span,
                )]);
            }
            emit(IoOp::ParseU32, vec![receiver.clone()], ctx, span)
        }
        _ => Ok(None),
    }
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let name = call.method.to_string();
    let span = call.span();
    if (name == "write_str" && *ty.referent() == ValueType::String)
        || (name == "write_fmt"
            && (*ty.referent() == ValueType::String
                || byte_writer(ty)
                || ty.referent().named().is_some_and(|owner| {
                    !ctx.names.methods.contains(&format!("{owner}::write_fmt"))
                        && ctx
                            .types
                            .signatures
                            .contains_key(&format!("{owner}::__laminaria_write_str"))
                })))
    {
        generics::check_arity(&name, call.args.len(), 1, call.span())?;
        let text = write_argument(&call.args[0], &name, ctx, span)?;
        return write_text(receiver.clone(), ty, text, ctx, span).map(Some);
    }
    if name == "to_string" && *ty.referent() == ValueType::FormatArgs {
        generics::check_arity(&name, call.args.len(), 0, span)?;
        let value = derives::render(receiver.clone(), false, ctx, span)?;
        return collections::op(
            CollectionOp::Library(LibraryOp::Format(vec![String::new(), String::new()])),
            vec![value],
            ctx,
            span,
        )
        .map(Some);
    }
    let (operation, args) = match (ty.referent(), name.as_str()) {
        (ValueType::Path | ValueType::PathBuf, "join") => (IoOp::PathJoin, 1),
        (
            ValueType::Path | ValueType::PathBuf | ValueType::OsStr | ValueType::OsString,
            "to_str",
        ) => (IoOp::PathToStr, 0),
        (ValueType::Path | ValueType::PathBuf | ValueType::OsString, "as_os_str") => {
            (IoOp::OsView, 0)
        }
        (ValueType::OsStr | ValueType::OsString, "as_encoded_bytes") => (IoOp::OsBytes, 0),
        (ValueType::OsStr | ValueType::OsString, "to_string_lossy") => (IoOp::OsLossy, 0),
        (ValueType::OsString, "into_string") => (IoOp::OsIntoString, 0),
        (ValueType::PathBuf, "as_path") => (IoOp::PathView, 0),
        (ValueType::Path | ValueType::PathBuf, "display") => (IoOp::PathDisplay, 0),
        (ValueType::Struct(id), "success") if id == IoOp::EXIT_STATUS => (IoOp::ExitSucceeded, 0),
        (ValueType::File, "read_to_end") => (IoOp::FileRead, 1),
        (ValueType::File, "write_all") => (IoOp::FileWrite, 1),
        (ValueType::IoError, "raw_os_error") => (IoOp::ErrorCode, 0),
        (ValueType::IoError, "kind") => (IoOp::ErrorKind, 0),
        _ => return Ok(None),
    };
    if call.turbofish.is_some() {
        return Err(vec![unsupported(
            "explicit type arguments for an I/O method",
            span,
        )]);
    }
    generics::check_arity(&name, call.args.len(), args, span)?;
    let receiver = if matches!(ty.referent(), ValueType::File) {
        collections::borrow(receiver.clone(), true, ctx, span)?
    } else {
        receiver.clone()
    };
    let mut values = vec![receiver];
    if args != 0 {
        values.push(lower_expr(&call.args[0], ctx, None)?);
    }
    emit(operation, values, ctx, span)
}

pub(super) fn format(mac: &syn::Macro, ctx: &mut Ctx) -> Result<Expr> {
    let print = mac.path.is_ident("println") || mac.path.is_ident("eprintln");
    let formatted = format_text(mac, print, ctx)?;
    if print {
        emit(
            IoOp::Print {
                stderr: mac.path.is_ident("eprintln"),
            },
            vec![formatted],
            ctx,
            mac.span(),
        )
        .map(Option::unwrap)
    } else if mac.path.is_ident("format_args") {
        collections::op(
            CollectionOp::Library(LibraryOp::MakeFormatArgs),
            vec![formatted],
            ctx,
            mac.span(),
        )
    } else {
        Ok(formatted)
    }
}

fn format_text(mac: &syn::Macro, newline: bool, ctx: &mut Ctx) -> Result<Expr> {
    let args = Args::parse_terminated
        .parse2(mac.tokens.clone())
        .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
    format_arguments(
        &args.into_iter().collect::<Vec<_>>(),
        newline,
        ctx,
        mac.span(),
    )
}

fn format_arguments(args: &[SynExpr], newline: bool, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    if let [arg] = args {
        if matches!(unparenthesized(arg), SynExpr::Macro(mac) if mac.mac.path.is_ident("format_args"))
        {
            let value = lower_expr(arg, ctx, Some(&ValueType::FormatArgs))?;
            return if newline {
                collections::op(
                    CollectionOp::Library(LibraryOp::Format(vec![String::new(), "\n".into()])),
                    vec![value],
                    ctx,
                    span,
                )
            } else {
                format_args_into_string(value, ctx, span)
            };
        }
    }
    if args.is_empty() && newline {
        return collections::op(
            CollectionOp::Library(LibraryOp::Format(vec!["\n".into()])),
            Vec::new(),
            ctx,
            span,
        );
    }
    let (template, template_span) = match args.first().map(unparenthesized) {
        Some(SynExpr::Lit(syn::ExprLit {
            lit: Lit::Str(template),
            ..
        })) => (template.value(), template.span()),
        Some(SynExpr::Macro(mac)) if mac.mac.path.is_ident("concat") => {
            let crate::types::ConstantValue::Str(template) =
                declarations::concat(&mac.mac, ctx.names)?
            else {
                unreachable!("concat! returns a string")
            };
            (template, mac.span())
        }
        _ => {
            return Err(vec![unsupported(
                "format! requires a literal format string",
                span,
            )])
        }
    };
    let (mut fragments, placeholders) = format_placeholders(&template, template_span)?;
    if newline {
        fragments.last_mut().unwrap().push('\n');
    }
    // Ordinary fields consume each argument in source order. Keep them
    // directly in the format operation, including nested derived formatting.
    if !args[1..]
        .iter()
        .any(|arg| matches!(arg, SynExpr::Assign(_)))
        && !placeholders
            .iter()
            .any(|(name, _)| name.parse::<usize>().is_ok())
    {
        let mut positional = args[1..].iter();
        let mut values = Vec::with_capacity(placeholders.len());
        for (name, style) in placeholders {
            let value = if name.is_empty() {
                let arg = positional
                    .next()
                    .ok_or_else(|| vec![unsupported_shape("missing format argument", span)])?;
                lower_expr(arg, ctx, None)?
            } else {
                format_capture(&name, ctx, span)?
            };
            values.push(render_field(value, style, ctx, span)?);
        }
        if positional.next().is_some() {
            return Err(vec![unsupported_shape("unused format argument", span)]);
        }
        return collections::op(
            CollectionOp::Library(LibraryOp::Format(fragments)),
            values,
            ctx,
            span,
        );
    }
    let mut named = BTreeMap::new();
    let mut bindings = Vec::new();
    let mut positional = 0;
    for arg in &args[1..] {
        let expr = if let SynExpr::Assign(assign) = arg {
            if let SynExpr::Path(path) = &*assign.left {
                if let Some(name) = path.path.get_ident() {
                    if named.insert(name.to_string(), bindings.len()).is_some() {
                        return Err(vec![unsupported_shape(
                            "duplicate named format argument",
                            name.span(),
                        )]);
                    }
                    &*assign.right
                } else {
                    return Err(vec![unsupported_shape(
                        "expected a named format argument",
                        arg.span(),
                    )]);
                }
            } else {
                return Err(vec![unsupported_shape(
                    "expected a named format argument",
                    arg.span(),
                )]);
            }
        } else {
            if !named.is_empty() {
                return Err(vec![unsupported_shape(
                    "positional argument follows a named format argument",
                    arg.span(),
                )]);
            }
            positional += 1;
            arg
        };
        let value = lower_expr(expr, ctx, None)?;
        let ty = ctx.type_of(&value, expr.span())?;
        let p = ctx.prov(expr.span());
        let bound =
            if ctx.types.layouts.needs_drop(&ty) && ctx.place(&value, false, expr.span()).is_ok() {
                collections::borrow(value, false, ctx, expr.span())?
            } else {
                value
            };
        let ty = ctx.type_of(&bound, expr.span())?;
        let id = ctx.fresh_local();
        ctx.types.locals.insert(id, ty);
        bindings.push((id, bound, p));
    }
    let mut used = BTreeSet::new();
    let mut next = 0;
    let values = placeholders
        .iter()
        .map(|(name, style)| {
            let index = if name.is_empty() {
                let index = next;
                next += 1;
                Some(index)
            } else {
                name.parse::<usize>().ok()
            };
            let value = if let Some(index) = index.or_else(|| named.get(name).copied()) {
                if !named.contains_key(name) && index >= positional {
                    return Err(vec![unsupported_shape("missing format argument", span)]);
                }
                used.insert(index);
                Expr::Local(bindings[index].0, bindings[index].2.clone())
            } else {
                format_capture(name, ctx, span)?
            };
            render_field(value, *style, ctx, span)
        })
        .collect::<Result<Vec<_>>>()?;
    if used.len() != bindings.len() {
        return Err(vec![unsupported_shape("unused format argument", span)]);
    }
    let formatted = collections::op(
        CollectionOp::Library(LibraryOp::Format(fragments)),
        values,
        ctx,
        span,
    )?;
    Ok(bindings
        .into_iter()
        .rev()
        .fold(formatted, |body, (local, value, provenance)| {
            ctx.types.locals.remove(&local);
            Expr::Let {
                local,
                value: Box::new(value),
                body: Box::new(body),
                provenance,
            }
        }))
}

fn unparenthesized(mut expr: &SynExpr) -> &SynExpr {
    loop {
        expr = match expr {
            SynExpr::Group(group) => &group.expr,
            SynExpr::Paren(paren) => &paren.expr,
            _ => return expr,
        };
    }
}

fn format_capture(name: &str, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    let ident = syn::parse_str::<syn::Ident>(name).map_err(|_| {
        vec![unsupported_shape(
            "expected a format argument index or capture name",
            span,
        )]
    })?;
    lower_expr(&syn::parse_quote_spanned!(span=> #ident), ctx, None)
}

fn render_field(value: Expr, style: FormatStyle, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    if matches!(style, FormatStyle::Display)
        && matches!(ctx.type_of(&value, span)?.referent(), ValueType::Struct(id) if id == IoOp::PATH_DISPLAY)
    {
        return Ok(Expr::Field(Box::new(value), "text".into(), ctx.prov(span)));
    }
    match style {
        FormatStyle::Hex(spec) => collections::op(
            CollectionOp::Library(LibraryOp::FormatHex(spec)),
            vec![value],
            ctx,
            span,
        ),
        _ => derives::render(value, style == FormatStyle::Debug, ctx, span),
    }
}

pub(super) fn write(mac: &syn::Macro, ctx: &mut Ctx) -> Result<Expr> {
    let span = mac.span();
    let args = macro_args(mac)?;
    let Some((destination, format)) = args.split_first() else {
        return Err(vec![unsupported_shape(
            "write macro requires a destination",
            span,
        )]);
    };
    let destination = lower_expr(destination, ctx, None)?;
    let ty = ctx.type_of(&destination, span)?;
    let text = format_arguments(format, mac.path.is_ident("writeln"), ctx, span)?;
    write_text(destination, &ty, text, ctx, span)
}

fn write_text(
    destination: Expr,
    ty: &ValueType,
    text: Expr,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    if *ty.referent() == ValueType::File {
        let destination = collections::borrow(destination, true, ctx, span)?;
        return emit(IoOp::FileWrite, vec![destination, text], ctx, span).map(Option::unwrap);
    }
    if matches!(ty.referent(), ValueType::String)
        || matches!(ty.referent(), ValueType::Vec(inner) if **inner == ValueType::U8)
    {
        let destination = collections::borrow(destination, true, ctx, span)?;
        return collections::op(
            CollectionOp::Library(LibraryOp::WriteText),
            vec![destination, text],
            ctx,
            span,
        );
    }
    custom_write(destination, ty, text, ctx, span)
}

fn write_argument(arg: &SynExpr, method: &str, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    if method == "write_fmt" {
        let value = lower_expr(arg, ctx, Some(&ValueType::FormatArgs))?;
        format_args_into_string(value, ctx, span)
    } else {
        lower_expr(arg, ctx, Some(&ValueType::Str))
    }
}

fn byte_writer(ty: &ValueType) -> bool {
    matches!(ty.referent(), ValueType::File)
        || matches!(ty.referent(), ValueType::Vec(inner) if **inner == ValueType::U8)
}

fn format_args_into_string(value: Expr, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    collections::op(
        CollectionOp::Library(LibraryOp::FormatArgsIntoString),
        vec![value],
        ctx,
        span,
    )
}

fn custom_write(
    destination: Expr,
    ty: &ValueType,
    text: Expr,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    let Some(owner) = ty.referent().named() else {
        return Err(vec![unsupported_shape(
            "write macro requires a writable buffer or write_str method",
            span,
        )]);
    };
    let inherent = format!("{owner}::write_str");
    let builtin = format!("{owner}::__laminaria_write_str");
    let symbol =
        if ctx.names.methods.contains(&inherent) && ctx.names.method_is_accessible(&inherent) {
            inherent
        } else {
            builtin
        };
    let (symbol, signature) = if ctx.types.signatures.contains_key(&symbol) {
        let signature = ctx.signature(&symbol, span)?;
        (symbol, signature)
    } else if let Some((symbol, signature, false)) = ctx
        .names
        .graph
        .map(|graph| {
            graph.traits.dispatch(
                ctx.names,
                None,
                ty.referent(),
                "write_str",
                ctx.types.function,
                span,
            )
        })
        .transpose()?
        .flatten()
    {
        (symbol, signature)
    } else {
        return Err(vec![unsupported_shape(
            "no accessible write_str method for the destination",
            span,
        )]);
    };
    let expected = ValueType::reference(ty.referent().clone(), true);
    if signature.params != [expected, ValueType::Str]
        || !matches!(&signature.result, ValueType::Result(ok, _) if **ok == ValueType::Unit)
    {
        return Err(vec![unsupported_shape(
            "write_str must take &mut self and &str and return Result<(), E>",
            span,
        )]);
    }
    ctx.check_call_safety(&symbol, span)?;
    for ty in signature.types() {
        ctx.load_layout(ty, span)?;
    }
    ctx.types
        .signatures
        .to_mut()
        .insert(symbol.clone(), signature);
    let p = ctx.prov(span);
    let receiver = ctx.fresh_local();
    let string = ctx.fresh_local();
    let view = if ctx.type_of(&text, span)? == ValueType::Str {
        Expr::Local(string, p.clone())
    } else {
        Expr::Collection(
            CollectionOp::AsStr,
            vec![Expr::Local(string, p.clone())],
            p.clone(),
        )
    };
    Ok(Expr::Let {
        local: receiver,
        value: Box::new(collections::borrow(destination, true, ctx, span)?),
        body: Box::new(Expr::Let {
            local: string,
            value: Box::new(text),
            body: Box::new(Expr::Call(
                FnId(symbol),
                vec![Expr::Local(receiver, p.clone()), view],
                p.clone(),
            )),
            provenance: p.clone(),
        }),
        provenance: p,
    })
}

pub(super) fn formatting_impl(
    names: &Names,
    path: &syn::Path,
    item: &syn::ItemImpl,
) -> Result<Option<Vec<ItemFn>>> {
    let (member, internal, wrapper) = match scoped(path, names).as_deref() {
        Some("$lib::fmt::Display") => (
            "fmt",
            "__laminaria_fmt_display",
            Some("__laminaria_display"),
        ),
        Some("$lib::fmt::Debug") => ("fmt", "__laminaria_fmt_debug", Some("__laminaria_debug")),
        Some("$lib::fmt::Write") => ("write_str", "__laminaria_write_str", None),
        _ => return Ok(None),
    };
    let [syn::ImplItem::Fn(method)] = item.items.as_slice() else {
        return Err(vec![unsupported_shape(
            format!("expected one {member} method"),
            item.span(),
        )]);
    };
    let span = method.span();
    if method.sig.ident != member
        || method.sig.inputs.len() != 2
        || method.sig.receiver().is_none()
        || method.sig.unsafety.is_some()
        || method.defaultness.is_some()
        || !matches!(method.vis, syn::Visibility::Inherited)
    {
        return Err(vec![unsupported_shape(
            format!("invalid {member} method signature"),
            span,
        )]);
    }
    let mut function = traits::impl_function(method);
    let internal = syn::Ident::new(internal, span);
    function.sig.ident = internal.clone();
    function.vis = syn::parse_quote_spanned!(span=> pub);
    let mut methods = vec![function];
    if let Some(wrapper) = wrapper {
        let wrapper = syn::Ident::new(wrapper, span);
        methods.push(syn::parse_quote_spanned!(span=>
            pub fn #wrapper(&self) -> String {
                let mut __output = String::new();
                if self.#internal(&mut __output).is_err() { (panic!()); }
                __output
            }
        ));
    }
    Ok(Some(methods))
}

fn macro_args(mac: &syn::Macro) -> Result<Vec<SynExpr>> {
    Args::parse_terminated
        .parse2(mac.tokens.clone())
        .map(|args| args.into_iter().collect())
        .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])
}

pub(super) fn is_panic(mac: &syn::Macro) -> bool {
    ["panic", "unreachable", "unimplemented", "todo"]
        .iter()
        .any(|name| mac.path.is_ident(name))
}

fn trap(message: &[SynExpr], ty: ValueType, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    let args = if message.is_empty() {
        Vec::new()
    } else {
        vec![format_arguments(message, false, ctx, span)?]
    };
    Ok(Expr::Collection(
        CollectionOp::Library(LibraryOp::Trap(ty)),
        args,
        ctx.prov(span),
    ))
}

pub(super) fn panic(mac: &syn::Macro, ctx: &mut Ctx, expected: Option<&ValueType>) -> Result<Expr> {
    trap(
        &macro_args(mac)?,
        expected.cloned().unwrap_or(ValueType::Unit),
        ctx,
        mac.span(),
    )
}

pub(super) fn diverges(expr: &Expr) -> bool {
    match expr {
        Expr::Collection(CollectionOp::Library(LibraryOp::Trap(_)), _, _) => true,
        Expr::Loop {
            condition: None,
            body,
            ..
        } => matches!(body.as_ref(), Stmt::Return(..) | Stmt::ReturnUnit(..)),
        Expr::Let { body, .. } => diverges(body),
        Expr::Match(_, arms, _) => arms.iter().all(|arm| diverges(&arm.body)),
        _ => false,
    }
}

pub(super) fn coerce_never(expr: &mut Expr, ty: &ValueType) {
    match expr {
        Expr::Collection(CollectionOp::Library(LibraryOp::Trap(result)), _, _) => {
            result.clone_from(ty);
        }
        Expr::Loop {
            condition: None,
            body,
            result,
            ..
        } if matches!(body.as_ref(), Stmt::Return(..) | Stmt::ReturnUnit(..)) => {
            result.clone_from(ty);
        }
        Expr::Let { body, .. } => coerce_never(body, ty),
        Expr::Match(_, arms, _) if arms.iter().all(|arm| diverges(&arm.body)) => {
            for arm in arms {
                coerce_never(&mut arm.body, ty);
            }
        }
        _ => (),
    }
}

pub(super) fn is_assert(mac: &syn::Macro) -> bool {
    [
        "assert",
        "assert_eq",
        "assert_ne",
        "debug_assert",
        "debug_assert_eq",
        "debug_assert_ne",
    ]
    .iter()
    .any(|name| mac.path.is_ident(name))
}

pub(super) fn assertion(mac: &syn::Macro, ctx: &mut Ctx) -> Result<Expr> {
    let span = mac.span();
    let args = macro_args(mac)?;
    let name = mac.path.segments[0].ident.to_string();
    let (condition, message) = match args.as_slice() {
        [condition, rest @ ..] if matches!(name.as_str(), "assert" | "debug_assert") => {
            (condition.clone(), rest)
        }
        [left, right, rest @ ..] if name.ends_with("_eq") => {
            (syn::parse_quote_spanned!(span=> (#left) == (#right)), rest)
        }
        [left, right, rest @ ..] if name.ends_with("_ne") => {
            (syn::parse_quote_spanned!(span=> (#left) != (#right)), rest)
        }
        _ => {
            return Err(vec![unsupported_shape(
                format!("{name}! is missing an operand"),
                span,
            )])
        }
    };
    let flag = lower_expr(&condition, ctx, Some(&ValueType::Bool))?;
    ctx.require_type(&ValueType::Bool, &flag, condition.span())?;
    let p = ctx.prov(span);
    let no = trap(message, ValueType::Unit, ctx, span)?;
    Ok(patterns::choose(flag, Expr::Unit(p.clone()), no, p))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FormatStyle {
    Display,
    Debug,
    Hex(HexFormat),
}

type Placeholders = (Vec<String>, Vec<(String, FormatStyle)>);

fn format_style(input: &str) -> Option<FormatStyle> {
    match input {
        "" => Some(FormatStyle::Display),
        "?" => Some(FormatStyle::Debug),
        _ => {
            let suffix = input.chars().last()?;
            if !matches!(suffix, 'x' | 'X') {
                return None;
            }
            let mut width = &input[..input.len() - 1];
            let prefix = width.starts_with('#');
            if prefix {
                width = &width[1..];
            }
            Some(FormatStyle::Hex(HexFormat {
                upper: suffix == 'X',
                prefix,
                width: if width.is_empty() {
                    0
                } else {
                    width.parse().ok()?
                },
                zero: width.starts_with('0'),
            }))
        }
    }
}

pub(super) fn format_placeholders(template: &str, span: Span) -> Result<Placeholders> {
    let mut chars = template.chars().peekable();
    let mut fragments = Vec::new();
    let mut placeholders = Vec::new();
    let mut text = String::new();
    let invalid = || {
        vec![unsupported_shape(
            "expected a literal format with display, debug, hexadecimal fields or escaped braces",
            span,
        )]
    };
    while let Some(ch) = chars.next() {
        match ch {
            '{' | '}' if chars.peek() == Some(&ch) => {
                chars.next();
                text.push(ch);
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) if c.is_alphanumeric() || matches!(c, '_' | ':' | '?' | '#') => {
                            name.push(c)
                        }
                        _ => return Err(invalid()),
                    }
                }
                let (name, spec) = name.split_once(':').unwrap_or((&name, ""));
                let style = format_style(spec).ok_or_else(invalid)?;
                fragments.push(std::mem::take(&mut text));
                placeholders.push((name.to_owned(), style));
            }
            '}' => return Err(invalid()),
            _ => text.push(ch),
        }
    }
    fragments.push(text);
    Ok((fragments, placeholders))
}
