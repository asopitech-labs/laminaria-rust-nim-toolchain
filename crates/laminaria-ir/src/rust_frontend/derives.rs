use super::*;
use crate::types::{BuiltinTrait, LibraryOp};
use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::{Fields, Ident, LitStr};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

pub(super) fn apply_native_expansions(
    unit: &str,
    source: &mut SourceTree,
    resolution: &modules::ResolvedCrates,
) -> Result<()> {
    use crate::ra_frontend::{DeriveItem, DeriveOutput};
    use syn::punctuated::Punctuated;

    let outputs = resolution.derive_outputs(unit);
    if let Some(error) = resolution
        .import_errors(unit)
        .next()
        .filter(|_| !outputs.is_empty())
    {
        return Err(vec![error]);
    }

    let mut by_item = BTreeMap::<_, BTreeMap<_, DeriveOutput>>::new();
    for (module, output) in outputs {
        by_item
            .entry((module, output.owner.clone()))
            .or_default()
            .insert((output.attribute, output.index as usize), output);
    }
    let mut generated = Vec::new();
    for module in &mut source.files {
        for item in &mut module.file.items {
            let span = item.span();
            let (ident, attrs, fields, variants) = match item {
                Item::Struct(item) => (&item.ident, &mut item.attrs, Some(&mut item.fields), None),
                Item::Enum(item) => (&item.ident, &mut item.attrs, None, Some(&mut item.variants)),
                Item::Union(item) => (&item.ident, &mut item.attrs, None, None),
                _ => continue,
            };
            if !attrs.iter().any(|attr| attr.path().is_ident("derive")) {
                continue;
            }
            let mut outputs = by_item
                .remove(&(module.name.clone(), ident.to_string()))
                .unwrap_or_default();
            let mut serde = false;
            let mut thiserror = false;
            for (attribute, attr) in std::mem::take(attrs).into_iter().enumerate() {
                if !attr.path().is_ident("derive") {
                    attrs.push(attr);
                    continue;
                }
                let paths = attr
                    .parse_args_with(Punctuated::<syn::Path, syn::Token![,]>::parse_terminated)
                    .map_err(syn_error)?;
                let mut remaining = Punctuated::<syn::Path, syn::Token![,]>::new();
                for (index, path) in paths.into_iter().enumerate() {
                    if let Some(output) = outputs.remove(&(attribute, index)) {
                        match output.provider {
                            RustDeriveCrate::Serde => serde = true,
                            RustDeriveCrate::Thiserror => thiserror = true,
                        }
                        generated.push((module.name.clone(), module.path.clone(), span, output));
                        continue;
                    }
                    let spelling = path_name(&path)?;
                    if resolution
                        .native_derive(unit, &module.name, &spelling, path.span())?
                        .is_some()
                    {
                        return Err(error(
                            format!("resolved derive '{spelling}' has no expansion"),
                            path.span(),
                        ));
                    }
                    if matches!(
                        spelling.rsplit("::").next(),
                        Some("Serialize" | "Deserialize" | "Error")
                    ) {
                        return Err(error(
                            format!("unresolved procedural derive '{spelling}'"),
                            path.span(),
                        ));
                    }
                    remaining.push(path);
                }
                if !remaining.is_empty() {
                    attrs.push(syn::parse_quote_spanned!(attr.span()=> #[derive(#remaining)]));
                }
            }
            if !outputs.is_empty() {
                return Err(error(
                    "derive expansion has no matching attribute entry",
                    span,
                ));
            }
            if !(serde || thiserror) {
                continue;
            }
            let strip_helpers = |attrs: &mut Vec<syn::Attribute>| {
                attrs.retain(|attr| {
                    !((serde && attr.path().is_ident("serde"))
                        || (thiserror
                            && ["error", "from", "source", "backtrace"]
                                .iter()
                                .any(|name| attr.path().is_ident(name))))
                });
            };
            strip_helpers(attrs);
            for field in fields.into_iter().flatten() {
                strip_helpers(&mut field.attrs);
            }
            for variant in variants.into_iter().flatten() {
                strip_helpers(&mut variant.attrs);
                for field in &mut variant.fields {
                    strip_helpers(&mut field.attrs);
                }
            }
        }
    }

    if !by_item.is_empty() {
        return Err(error(
            "derive expansion has no owning item",
            Span::call_site(),
        ));
    }
    for (module, path, span, output) in generated {
        for item in output.items {
            let (name, items) = match item {
                DeriveItem::Item(text) => {
                    (module.clone(), vec![parse_generated::<Item>(&text, span)?])
                }
                DeriveItem::Block { module, text } => {
                    let block = parse_generated::<syn::Block>(&text, span)?;
                    let items = block
                        .stmts
                        .into_iter()
                        .map(|statement| match statement {
                            // The corresponding RA block resolves extern aliases.
                            syn::Stmt::Item(Item::ExternCrate(_)) => Ok(None),
                            syn::Stmt::Item(item) => Ok(Some(item)),
                            syn::Stmt::Macro(mac) => Ok(Some(Item::Macro(syn::ItemMacro {
                                attrs: mac.attrs,
                                ident: None,
                                mac: mac.mac,
                                semi_token: mac.semi_token,
                            }))),
                            _ => Err(error(
                                "executable statement in generated anonymous const",
                                span,
                            )),
                        })
                        .filter_map(std::result::Result::transpose)
                        .collect::<Result<Vec<_>>>()?;
                    (module, items)
                }
            };
            source.files.push(modules::SourceModule {
                name,
                path: path.clone(),
                file: syn::File {
                    shebang: None,
                    attrs: Vec::new(),
                    items,
                },
            });
        }
    }
    Ok(())
}

fn parse_generated<T: syn::parse::Parse>(text: &str, span: Span) -> Result<T> {
    fn anchor(tokens: TokenStream, span: Span) -> TokenStream {
        tokens
            .into_iter()
            .map(|mut token| {
                if let proc_macro2::TokenTree::Group(group) = &mut token {
                    *group =
                        proc_macro2::Group::new(group.delimiter(), anchor(group.stream(), span));
                }
                token.set_span(span);
                token
            })
            .collect()
    }

    let tokens = text
        .parse()
        .map_err(|detail| error(format!("invalid derive output: {detail}"), span))?;
    syn::parse2(anchor(tokens, span)).map_err(syn_error)
}

#[derive(Default)]
struct Derives {
    traits: BTreeSet<BuiltinTrait>,
    error: bool,
    serialize: bool,
    deserialize: bool,
}

fn error(message: impl Into<String>, span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(message, span)]
}

fn syn_error(error: syn::Error) -> Vec<LoweringError> {
    vec![unsupported_shape(error.to_string(), error.span())]
}

pub(super) fn reject_other_attrs(attrs: &[syn::Attribute], errors: &mut Vec<LoweringError>) {
    for attr in attrs {
        if !["error", "from", "source", "default", "serde"]
            .iter()
            .any(|name| attr.path().is_ident(name))
        {
            reject_unsupported_attrs(std::slice::from_ref(attr), errors);
        }
    }
}

fn parse(attrs: &[syn::Attribute]) -> Result<Derives> {
    use BuiltinTrait::*;
    let mut errors = Vec::new();
    let mut result = Derives::default();
    let mut seen = BTreeSet::new();
    for attr in attrs {
        if !attr.path().is_ident("derive") {
            reject_other_attrs(std::slice::from_ref(attr), &mut errors);
            continue;
        }
        let paths = attr
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            )
            .map_err(syn_error)?;
        for path in paths {
            let full = path_name(&path)?;
            let (prefix, name) = full.rsplit_once("::").unwrap_or(("", full.as_str()));
            let standard = prefix.is_empty()
                || matches!(prefix.split("::").next(), Some("std" | "core"))
                    && matches!(
                        prefix.rsplit("::").next(),
                        Some("clone" | "marker" | "cmp" | "hash" | "fmt" | "default")
                    );
            let capability = match (standard, name) {
                (true, "Clone") => Clone,
                (true, "Copy") => Copy,
                (true, "PartialEq") => PartialEq,
                (true, "Eq") => Eq,
                (true, "PartialOrd") => PartialOrd,
                (true, "Ord") => Ord,
                (true, "Hash") => Hash,
                (true, "Debug") => Debug,
                (true, "Default") => Default,
                _ if matches!(
                    (prefix, name),
                    ("" | "thiserror", "Error") | ("" | "serde", "Serialize" | "Deserialize")
                ) =>
                {
                    if !seen.insert(name.to_owned()) {
                        return Err(error(format!("duplicate derive({name})"), path.span()));
                    }
                    match name {
                        "Error" => result.error = true,
                        "Serialize" => result.serialize = true,
                        "Deserialize" => result.deserialize = true,
                        _ => unreachable!(),
                    }
                    continue;
                }
                _ => return Err(vec![unsupported(format!("derive({full})"), path.span())]),
            };
            if !result.traits.insert(capability) {
                return Err(error(format!("duplicate derive({name})"), path.span()));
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
        if result.traits.contains(&capability) && !result.traits.contains(&prerequisite) {
            errors.push(unsupported_shape(
                format!("derive({capability:?}) requires {prerequisite:?}"),
                attrs[0].span(),
            ));
        }
    }
    if errors.is_empty() {
        Ok(result)
    } else {
        Err(errors)
    }
}

pub(super) fn declarations(attrs: &[syn::Attribute]) -> Result<BTreeSet<BuiltinTrait>> {
    Ok(parse(attrs)?.traits)
}

pub(super) fn generic_declarations(item: &syn::ItemStruct) -> Result<BTreeSet<BuiltinTrait>> {
    let derived = parse(&item.attrs)?;
    if derived.error || derived.serialize || derived.deserialize {
        return Err(error(
            "native ecosystem derives require a concrete type",
            item.span(),
        ));
    }
    Ok(derived.traits)
}

#[derive(Clone, Copy)]
struct Shape<'a> {
    name: &'a Ident,
    variant: Option<(&'a Ident, usize)>,
    attrs: &'a [syn::Attribute],
    fields: &'a Fields,
}

impl Shape<'_> {
    fn path(self) -> TokenStream {
        let name = self.name;
        match self.variant {
            Some((variant, _)) => quote!(#name::#variant),
            None => quote!(#name),
        }
    }

    fn construct(self, values: impl IntoIterator<Item = TokenStream>) -> TokenStream {
        let path = self.path();
        let values = values.into_iter().collect::<Vec<_>>();
        match self.fields {
            Fields::Unit => path,
            Fields::Unnamed(_) => quote!(#path(#(#values),*)),
            Fields::Named(_) => {
                let fields = self
                    .fields
                    .iter()
                    .map(|field| field.ident.as_ref().unwrap());
                quote!(#path { #(#fields: #values),* })
            }
        }
    }

    fn access(self, index: usize) -> TokenStream {
        if let Some((_, tag)) = self.variant {
            let tag = syn::Index::from(tag);
            let index = syn::Index::from(index);
            quote!((*__laminaria_enum_field!(self, #tag, #index)))
        } else {
            let member = self
                .fields
                .iter()
                .nth(index)
                .unwrap()
                .ident
                .as_ref()
                .map_or_else(
                    || syn::Member::Unnamed(index.into()),
                    |ident| syn::Member::Named(ident.clone()),
                );
            quote!(self.#member)
        }
    }

    fn label(self) -> String {
        self.variant.map_or(self.name, |(name, _)| name).to_string()
    }
}

fn dispatch(
    shapes: &[Shape<'_>],
    body: impl Fn(Shape<'_>) -> Result<TokenStream>,
) -> Result<TokenStream> {
    if let [shape @ Shape { variant: None, .. }] = shapes {
        return body(*shape);
    }
    let (last, shapes) = shapes.split_last().ok_or_else(|| {
        error(
            "cannot generate a method for an empty enum",
            Span::call_site(),
        )
    })?;
    let arms = shapes
        .iter()
        .map(|shape| {
            let tag = syn::LitInt::new(&shape.variant.unwrap().1.to_string(), shape.name.span());
            let expr = body(*shape)?;
            Ok(quote!(#tag => #expr,))
        })
        .collect::<Result<Vec<_>>>()?;
    let last = body(*last)?;
    Ok(quote!(match __laminaria_enum_tag!(self) {
        #(#arms)*
        _ => #last,
    }))
}

fn debug(shape: Shape<'_>) -> Result<TokenStream> {
    let mut template = shape.label();
    let values = (0..shape.fields.len()).map(|index| shape.access(index));
    if !shape.fields.is_empty() {
        let (open, close) = match shape.fields {
            Fields::Named(_) => (" {{ ", " }}"),
            _ => ("(", ")"),
        };
        template.push_str(open);
        for (index, field) in shape.fields.iter().enumerate() {
            if index > 0 {
                template.push_str(", ");
            }
            if let Some(field) = &field.ident {
                template.push_str(&field.to_string());
                template.push_str(": ");
            }
            template.push_str("{:?}");
        }
        template.push_str(close);
    }
    Ok(quote!(format!(#template #(, #values)*)))
}

fn marker(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident(name))
}

fn display(shape: Shape<'_>) -> Result<TokenStream> {
    let mut attrs = shape.attrs.iter().filter(|a| a.path().is_ident("error"));
    let attr = attrs
        .next()
        .ok_or_else(|| error("Error derive requires #[error(...)]", shape.name.span()))?;
    if attrs.next().is_some() {
        return Err(error("duplicate #[error(...)]", attr.span()));
    }
    if attr
        .parse_args::<Ident>()
        .is_ok_and(|ident| ident == "transparent")
    {
        if shape.fields.len() != 1 {
            return Err(error("transparent error requires one field", attr.span()));
        }
        let value = shape.access(0);
        return Ok(quote!(format!("{}", #value)));
    }
    let text = attr.parse_args::<LitStr>().map_err(syn_error)?;
    let (template, names) = io::format_placeholders(&text.value(), attr.span())?;
    let mut implicit = 0;
    let values = names
        .iter()
        .map(|(name, _)| {
            let index = if name.is_empty() {
                let index = implicit;
                implicit += 1;
                Some(index)
            } else {
                name.parse::<usize>().ok().or_else(|| {
                    shape
                        .fields
                        .iter()
                        .position(|field| field.ident.as_ref().is_some_and(|ident| ident == name))
                })
            };
            index
                .filter(|&index| index < shape.fields.len())
                .map(|index| shape.access(index))
                .ok_or_else(|| error(format!("unknown error field '{name}'"), text.span()))
        })
        .collect::<Result<Vec<_>>>()?;
    let format = io::format_template(&template, &names);
    Ok(quote!(format!(#format #(, #values)*)))
}

fn conversions(shapes: &[Shape<'_>]) -> Result<Vec<syn::ItemImpl>> {
    let mut result = Vec::new();
    for shape in shapes {
        let from = shape
            .fields
            .iter()
            .filter(|field| marker(&field.attrs, "from"))
            .collect::<Vec<_>>();
        let [field] = from.as_slice() else {
            if from.is_empty() {
                continue;
            }
            return Err(error("multiple #[from] fields", shape.name.span()));
        };
        if shape.fields.len() != 1 {
            return Err(error(
                "#[from] requires an error with one field",
                field.span(),
            ));
        }
        let ty = &field.ty;
        let name = shape.name;
        let value = shape.construct([quote!(__laminaria_source)]);
        result.push(
            syn::parse2(quote_spanned!(field.span()=>
                impl std::convert::From<#ty> for #name {
                    fn from(__laminaria_source: #ty) -> Self { #value }
                }
            ))
            .map_err(syn_error)?,
        );
    }
    Ok(result)
}

pub(super) fn expand(item: &TypeItem<'_>) -> Result<Vec<syn::ItemImpl>> {
    let (name, attrs, shapes) = match item {
        TypeItem::Struct(item) => (
            &item.ident,
            &item.attrs,
            vec![Shape {
                name: &item.ident,
                variant: None,
                attrs: &item.attrs,
                fields: &item.fields,
            }],
        ),
        TypeItem::Enum(item) => (
            &item.ident,
            &item.attrs,
            item.variants
                .iter()
                .enumerate()
                .map(|(index, variant)| Shape {
                    name: &item.ident,
                    variant: Some((&variant.ident, index)),
                    attrs: &variant.attrs,
                    fields: &variant.fields,
                })
                .collect(),
        ),
    };
    let derived = parse(attrs)?;
    let mut methods = TokenStream::new();
    let mut impls = Vec::new();
    if derived.traits.contains(&BuiltinTrait::Default) {
        let value = if let [shape @ Shape { variant: None, .. }] = shapes.as_slice() {
            shape.construct(
                shape
                    .fields
                    .iter()
                    .map(|_| quote!(std::default::Default::default())),
            )
        } else {
            let defaults = shapes
                .iter()
                .filter(|shape| marker(shape.attrs, "default"))
                .collect::<Vec<_>>();
            let [shape] = defaults.as_slice() else {
                return Err(error(
                    "enum Default derive requires one #[default] variant",
                    name.span(),
                ));
            };
            if !matches!(shape.fields, Fields::Unit) {
                return Err(error("#[default] requires a unit variant", name.span()));
            }
            shape.construct([])
        };
        methods.extend(quote!(pub fn __laminaria_default() -> Self { #value }));
    }
    if derived.traits.contains(&BuiltinTrait::Debug) {
        let value = dispatch(&shapes, debug)?;
        methods.extend(quote!(pub fn __laminaria_debug(&self) -> String { #value }));
    }
    if derived.error {
        let value = dispatch(&shapes, display)?;
        methods.extend(quote!(pub fn __laminaria_display(&self) -> String { #value }));
        impls.extend(conversions(&shapes)?);
    }
    methods.extend(wire::methods(
        attrs,
        &shapes,
        derived.serialize,
        derived.deserialize,
    )?);
    if !methods.is_empty() {
        impls.push(
            syn::parse2(quote_spanned!(name.span()=> impl #name { #methods }))
                .map_err(syn_error)?,
        );
    }
    Ok(impls)
}

fn associated(
    ty: &ValueType,
    name: &str,
    args: Vec<Expr>,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Option<Expr>> {
    let Some(id) = ty.named() else {
        return Ok(None);
    };
    let symbol = format!("{id}::{name}");
    if !ctx.types.signatures.contains_key(&symbol) {
        return Ok(None);
    }
    let signature = ctx.signature(&symbol, span)?;
    if args.len() != signature.params.len() {
        return Err(error(format!("wrong arity for '{name}'"), span));
    }
    Ok(Some(Expr::Call(FnId(symbol), args, ctx.prov(span))))
}

pub(super) fn borrowed_call(
    value: Expr,
    name: &str,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Option<Expr>> {
    let ty = ctx.type_of(&value, span)?;
    let base = ty.referent();
    let p = ctx.prov(span);
    if matches!(ty, ValueType::Ref { .. }) {
        return associated(base, name, vec![value], ctx, span);
    }
    let place = ctx.place(&value, false, span).is_ok();
    let local = (!place).then(|| ctx.fresh_local());
    let address = Expr::Borrow(
        Box::new(local.map_or_else(|| value.clone(), |id| Expr::Local(id, p.clone()))),
        false,
        p.clone(),
    );
    Ok(
        associated(base, name, vec![address], ctx, span)?.map(|call| {
            if let Some(local) = local {
                Expr::Let {
                    local,
                    value: Box::new(value),
                    body: Box::new(call),
                    provenance: p,
                }
            } else {
                call
            }
        }),
    )
}

pub(super) fn render(value: Expr, debug: bool, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    let method = if debug {
        "__laminaria_debug"
    } else {
        "__laminaria_display"
    };
    if let Some(rendered) = borrowed_call(value.clone(), method, ctx, span)? {
        return Ok(rendered);
    }
    let ty = ctx.type_of(&value, span)?;
    let base = ty.referent();
    if debug && matches!(base, ValueType::Char | ValueType::Str | ValueType::String) {
        return operation(
            CollectionOp::Library(LibraryOp::QuoteDebug),
            vec![value],
            ctx,
            span,
        );
    }
    if debug {
        if let Some(rendered) = format::structural(value.clone(), &ty, ctx, span)? {
            return Ok(rendered);
        }
    }
    if matches!(ty, ValueType::String | ValueType::FormatArgs)
        && ctx.place(&value, false, span).is_ok()
    {
        collections::borrow(value, false, ctx, span)
    } else {
        Ok(value)
    }
}

pub(super) const DEFAULT_METHOD: &str = "__laminaria_default";

pub(super) fn explicit_default(names: &Names, item: &syn::ItemImpl) -> Result<Option<ItemFn>> {
    let Some((None, path, _)) = &item.trait_ else {
        return Ok(None);
    };
    if library::path(path, names).as_deref() != Some("$lib::default::Default") {
        return Ok(None);
    }
    let invalid = || {
        error(
            "Default requires a single safe default function returning the implementing type",
            item.span(),
        )
    };
    let [syn::ImplItem::Fn(method)] = item.items.as_slice() else {
        return Err(invalid());
    };
    let sig = &method.sig;
    if path
        .segments
        .iter()
        .any(|segment| !segment.arguments.is_empty())
        || sig.ident != "default"
        || !sig.inputs.is_empty()
        || sig.unsafety.is_some()
        || !sig.generics.params.is_empty()
        || sig.generics.where_clause.is_some()
        || method.defaultness.is_some()
        || !matches!(method.vis, syn::Visibility::Inherited)
        || !matches!(sig.output, ReturnType::Type(..))
    {
        return Err(invalid());
    }
    let mut function = traits::impl_function(method);
    function.sig.ident = syn::Ident::new(DEFAULT_METHOD, sig.ident.span());
    function.vis = syn::parse_quote!(pub);
    Ok(Some(function))
}

fn default_value(ty: &ValueType, ctx: &mut Ctx, span: Span) -> Result<Expr> {
    let p = ctx.prov(span);
    if let Some(value) = generics::default_call(ty, ctx, span)? {
        return Ok(value);
    }
    if let Some(value) = associated(ty, DEFAULT_METHOD, Vec::new(), ctx, span)? {
        return Ok(value);
    }
    if let Some(width) = ty.integer() {
        return Ok(Expr::IntLit(0, width, p));
    }
    Ok(match ty {
        ValueType::Bool => Expr::BoolLit(false, p),
        ValueType::Char => Expr::CharLit('\0', p),
        ValueType::F32 => Expr::FloatLit(crate::types::FloatValue::F32(0), p),
        ValueType::F64 => Expr::FloatLit(crate::types::FloatValue::F64(0), p),
        ValueType::Unit => Expr::Unit(p),
        ValueType::Str => Expr::Collection(CollectionOp::Bytes(Vec::new(), true), Vec::new(), p),
        ValueType::String => Expr::Collection(CollectionOp::StringNew, Vec::new(), p),
        ValueType::Vec(inner) => {
            Expr::Collection(CollectionOp::VecNew((**inner).clone()), Vec::new(), p)
        }
        ValueType::Option(_) => Expr::PreludeVariant(ty.clone(), 1, Vec::new(), p),
        ValueType::Tuple(types) => Expr::Tuple(
            types
                .iter()
                .map(|ty| default_value(ty, ctx, span))
                .collect::<Result<_>>()?,
            p,
        ),
        ValueType::Array(inner, count) => Expr::Collection(
            CollectionOp::Array((**inner).clone()),
            (0..*count)
                .map(|_| default_value(inner, ctx, span))
                .collect::<Result<_>>()?,
            p,
        ),
        ValueType::Boxed(inner) => Expr::Collection(
            CollectionOp::BoxNew,
            vec![default_value(inner, ctx, span)?],
            p,
        ),
        ValueType::Table(..) => Expr::Collection(
            CollectionOp::Library(LibraryOp::TableNew(ty.clone())),
            Vec::new(),
            p,
        ),
        _ => {
            return Err(error(
                format!("missing Default implementation for {ty:?}"),
                span,
            ))
        }
    })
}

pub(super) fn associated_call(
    path: &syn::Path,
    args: &syn::punctuated::Punctuated<SynExpr, syn::Token![,]>,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Option<Expr>> {
    let span = path.span();
    if let Some(value) = wire::call(path, args, ctx, expected)? {
        return Ok(Some(value));
    }
    let mut receiver = path.clone();
    let member = receiver.segments.pop().unwrap().into_value();
    receiver.segments.pop_punct();
    if member.ident != "default" || !member.arguments.is_empty() || receiver.segments.is_empty() {
        return Ok(None);
    }
    let Ok((owner, applied)) = generics::split_path(&receiver) else {
        return Ok(None);
    };
    let ty = if ctx.names.scoped_path(&owner, span).ok().as_deref()
        == Some("$lib::default::Default")
    {
        expected
            .cloned()
            .ok_or_else(|| error("cannot infer Default result type", span))?
    } else if let Some(ty) = generics::concrete_type_path(&receiver, ctx.names)
        .ok()
        .flatten()
        .or_else(|| {
            applied
                .is_none()
                .then(|| ValueType::primitive(&owner).or_else(|| ctx.names.ty(&owner, span).ok()))
                .flatten()
        })
    {
        let symbol = ty.named().map(|name| format!("{name}::default"));
        if symbol.is_some_and(|symbol| ctx.types.signatures.contains_key(&symbol)) {
            return Ok(None);
        }
        ty
    } else {
        return Ok(None);
    };
    generics::check_arity("Default::default", args.len(), 0, span)?;
    default_value(&ty, ctx, span).map(Some)
}

pub(super) fn intrinsic(mac: &syn::Macro, ctx: &mut Ctx) -> Result<Option<Expr>> {
    use syn::parse::Parser;
    let span = mac.span();
    let op = if mac.path.is_ident("__laminaria_enum_tag") {
        LibraryOp::EnumTag
    } else if mac.path.is_ident("__laminaria_enum_field") {
        LibraryOp::EnumField(0, 0)
    } else if mac.path.is_ident("__laminaria_string_from_utf8") {
        LibraryOp::StringFromUtf8
    } else if mac.path.is_ident("__laminaria_char_from_code") {
        LibraryOp::CharFromCode
    } else {
        return Ok(None);
    };
    let args = syn::punctuated::Punctuated::<SynExpr, syn::Token![,]>::parse_terminated
        .parse2(mac.tokens.clone())
        .map_err(syn_error)?;
    let projection = matches!(op, LibraryOp::EnumField(..));
    generics::check_arity(
        "derive intrinsic",
        args.len(),
        if projection { 3 } else { 1 },
        span,
    )?;
    let op = if projection {
        let index = |arg: &SynExpr| match arg {
            SynExpr::Lit(syn::ExprLit {
                lit: Lit::Int(number),
                ..
            }) => number.base10_parse().map_err(syn_error),
            _ => Err(error("expected projection index", span)),
        };
        LibraryOp::EnumField(index(&args[1])?, index(&args[2])?)
    } else {
        op
    };
    let value = lower_expr(&args[0], ctx, None)?;
    operation(CollectionOp::Library(op), vec![value], ctx, span).map(Some)
}

mod format;
mod wire;

pub(super) fn operation(
    op: CollectionOp,
    args: Vec<Expr>,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Expr> {
    let p = ctx.prov(span);
    let mut temporaries = Vec::new();
    let mut operands = Vec::new();
    let types = args
        .iter()
        .map(|operand| ctx.type_of(operand, span))
        .collect::<Result<Vec<_>>>()?;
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
