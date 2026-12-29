use syn::parse::Parser;

use super::*;
use crate::types::{IoOp, LibraryOp, IO_ERROR_KINDS};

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
            if path.qself.is_none()
                && reference.mutability.is_none()
                && scoped(&path.path, names).as_deref() == Some("$lib::path::Path")
            {
                return Ok(Some(concrete(ValueType::Path)));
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
        Some("$lib::path::PathBuf" | "$lib::ffi::OsString") => ValueType::PathBuf,
        Some("$lib::fs::File") => ValueType::File,
        Some("$lib::io::Error" | "$lib::env::VarError") => ValueType::IoError,
        Some("$lib::io::ErrorKind") => ValueType::IoErrorKind,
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
    let operation = match scoped(path, ctx.names).as_deref() {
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
                (Some("$lib::path::Path"), "new") => IoOp::PathView,
                (Some("$lib::path::PathBuf"), "from") => IoOp::PathOwned,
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

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let name = call.method.to_string();
    let (operation, args) = match (ty.referent(), name.as_str()) {
        (ValueType::Path | ValueType::PathBuf, "join") => (IoOp::PathJoin, 1),
        (ValueType::Path | ValueType::PathBuf, "to_str") => (IoOp::PathToStr, 0),
        (ValueType::PathBuf, "as_path") => (IoOp::PathView, 0),
        (ValueType::File, "read_to_end") => (IoOp::FileRead, 1),
        (ValueType::File, "write_all") => (IoOp::FileWrite, 1),
        (ValueType::IoError, "raw_os_error") => (IoOp::ErrorCode, 0),
        (ValueType::IoError, "kind") => (IoOp::ErrorKind, 0),
        _ => return Ok(None),
    };
    let span = call.span();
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
    let print = !mac.path.is_ident("format");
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
    } else {
        Ok(formatted)
    }
}

fn format_text(mac: &syn::Macro, newline: bool, ctx: &mut Ctx) -> Result<Expr> {
    let args = Args::parse_terminated
        .parse2(mac.tokens.clone())
        .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
    if args.is_empty() && newline {
        return collections::op(
            CollectionOp::Library(LibraryOp::Format(vec!["\n".into()])),
            Vec::new(),
            ctx,
            mac.span(),
        );
    }
    let Some(SynExpr::Lit(syn::ExprLit {
        lit: Lit::Str(template),
        ..
    })) = args.first()
    else {
        return Err(vec![unsupported(
            "format! requires a literal format string",
            mac.span(),
        )]);
    };
    let template = template.value();
    let mut chars = template.chars().peekable();
    let mut fragments = Vec::new();
    let mut text = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '{' | '}' if chars.peek() == Some(&ch) => {
                chars.next();
                text.push(ch);
            }
            '{' if chars.peek() == Some(&'}') => {
                chars.next();
                fragments.push(std::mem::take(&mut text));
            }
            '{' | '}' => {
                return Err(vec![unsupported(
                    "format! supports {} and escaped braces",
                    mac.span(),
                )])
            }
            _ => text.push(ch),
        }
    }
    if newline {
        text.push('\n');
    }
    fragments.push(text);
    generics::check_arity("format!", args.len() - 1, fragments.len() - 1, mac.span())?;
    let values = args
        .iter()
        .skip(1)
        .map(|arg| {
            let value = lower_expr(arg, ctx, None)?;
            let ty = ctx.type_of(&value, arg.span())?;
            if ty == ValueType::String && ctx.place(&value, false, arg.span()).is_ok() {
                collections::borrow(value, false, ctx, arg.span())
            } else {
                Ok(value)
            }
        })
        .collect::<Result<_>>()?;
    collections::op(
        CollectionOp::Library(LibraryOp::Format(fragments)),
        values,
        ctx,
        mac.span(),
    )
}
