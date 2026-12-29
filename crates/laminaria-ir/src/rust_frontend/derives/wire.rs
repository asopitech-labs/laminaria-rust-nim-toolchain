use super::*;

type Args = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;

#[derive(Default)]
struct Attributes {
    rename: Option<LitStr>,
    rename_all: Option<LitStr>,
    default: bool,
    skip: bool,
}

fn attributes(attrs: &[syn::Attribute]) -> Result<Attributes> {
    let mut options = Attributes::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") && options.rename.is_none() {
                options.rename = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("rename_all") && options.rename_all.is_none() {
                options.rename_all = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("default") && !options.default {
                options.default = true;
            } else if meta.path.is_ident("skip") && !options.skip {
                options.skip = true;
            } else {
                return Err(meta.error("unsupported or duplicate native serde attribute"));
            }
            Ok(())
        })
        .map_err(syn_error)?;
    }
    Ok(options)
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(chars)
        .collect()
}

fn rename(name: &str, rule: Option<&LitStr>, variant: bool) -> Result<String> {
    let Some(rule) = rule else {
        return Ok(name.into());
    };
    // Serde's variant rules split PascalCase, while fields start in snake_case.
    let snake = if variant {
        let mut snake = String::new();
        for (index, ch) in name.char_indices() {
            if index > 0 && ch.is_ascii_uppercase() {
                snake.push('_');
            }
            snake.push(ch.to_ascii_lowercase());
        }
        snake
    } else {
        name.into()
    };
    let pascal = || {
        if variant {
            name.to_owned()
        } else {
            name.split('_').map(capitalized).collect()
        }
    };
    Ok(match rule.value().as_str() {
        "lowercase" if variant => name.to_ascii_lowercase(),
        "lowercase" | "snake_case" => snake,
        "UPPERCASE" => name.to_ascii_uppercase(),
        "PascalCase" => pascal(),
        "camelCase" => {
            let pascal = pascal();
            let mut chars = pascal.chars();
            chars
                .next()
                .into_iter()
                .flat_map(char::to_lowercase)
                .chain(chars)
                .collect()
        }
        "SCREAMING_SNAKE_CASE" => snake.to_ascii_uppercase(),
        "kebab-case" => snake.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => snake.to_ascii_uppercase().replace('_', "-"),
        _ => return Err(error("unsupported serde rename_all rule", rule.span())),
    })
}

struct Field<'a> {
    index: usize,
    ty: &'a Type,
    label: LitStr,
    skip: bool,
    default: bool,
}

fn fields<'a>(
    shape: Shape<'a>,
    opts: &Attributes,
    container: &Attributes,
) -> Result<Vec<Field<'a>>> {
    let mut labels = BTreeSet::new();
    shape
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let attrs = attributes(&field.attrs)?;
            if attrs.rename_all.is_some() {
                return Err(error(
                    "rename_all requires a container or variant",
                    field.span(),
                ));
            }
            let label = if let Some(label) = attrs.rename {
                label
            } else {
                let name = field_name(field, index);
                LitStr::new(
                    &rename(&name, opts.rename_all.as_ref(), false)?,
                    field.span(),
                )
            };
            if !attrs.skip && !labels.insert(label.value()) {
                return Err(error("duplicate serde field name", label.span()));
            }
            Ok(Field {
                index,
                ty: &field.ty,
                label,
                skip: attrs.skip,
                default: attrs.default || container.default || opts.default,
            })
        })
        .collect()
}

fn append(bytes: TokenStream, out: TokenStream) -> TokenStream {
    quote!({
        let __wire_bytes = #bytes;
        let mut __wire_index = 0usize;
        while __wire_index < __wire_bytes.len() {
            #out.push(__wire_bytes[__wire_index]);
            __wire_index += 1usize;
        }
    })
}

fn scalar_bytes(ty: &str, value: TokenStream) -> Option<TokenStream> {
    if IntWidth::from_name(ty).is_some() {
        return Some(quote!((#value).to_le_bytes()));
    }
    Some(match ty {
        "bool" => quote!([if #value { 1u8 } else { 0u8 }]),
        "char" => quote!((#value as u32).to_le_bytes()),
        "f32" | "f64" => quote!((#value).to_bits().to_le_bytes()),
        _ => return None,
    })
}

// A frame is a little-endian u64 length and its bytes. The same framing is
// used for names, fields, strings and sequence items.
fn write_frame(bytes: TokenStream, out: TokenStream) -> TokenStream {
    let size = append(
        quote!((__wire_frame.len() as u64).to_le_bytes()),
        out.clone(),
    );
    let content = append(quote!(__wire_frame), out);
    quote!({ let __wire_frame = #bytes; #size #content })
}

fn take(count: TokenStream) -> TokenStream {
    quote!({
        let __wire_count: usize = #count;
        let __wire_start = *__wire_pos;
        if __wire_count > __wire_input.len() - __wire_start {
            return Err(());
        }
        *__wire_pos = __wire_start + __wire_count;
        &__wire_input[__wire_start..*__wire_pos]
    })
}

fn integer(ty: &Ident, width: IntWidth) -> TokenStream {
    let count = syn::Index::from((width.bits() / 8) as usize);
    let take = take_bytes(&count);
    let indices = (0..count.index as usize).map(syn::Index::from);
    quote!({
        let __wire_immediate = #take;
        #ty::from_le_bytes([#(__wire_immediate[#indices]),*])
    })
}

fn take_bytes(count: &syn::Index) -> TokenStream {
    take(quote!(#count))
}

fn count() -> TokenStream {
    let count = integer(&format_ident!("u64"), IntWidth::U64);
    quote!((#count as usize))
}

fn read_frame() -> TokenStream {
    take(count())
}

fn args(path: &syn::TypePath) -> Result<(&Ident, Vec<&Type>)> {
    let segment = path.path.segments.last().unwrap();
    Ok((
        &segment.ident,
        collections::type_arguments(&segment.arguments)?,
    ))
}

fn array_len(array: &syn::TypeArray) -> Result<usize> {
    if let SynExpr::Lit(syn::ExprLit {
        lit: Lit::Int(len), ..
    }) = &array.len
    {
        return len.base10_parse().map_err(syn_error);
    }
    Err(error(
        "native serde requires a literal array length",
        array.len.span(),
    ))
}

fn write_value(
    ty: &Type,
    value: TokenStream,
    out: TokenStream,
    depth: usize,
) -> Result<TokenStream> {
    match ty {
        Type::Array(array) => {
            let len = array_len(array)?;
            let parts = (0..len)
                .map(syn::Index::from)
                .map(|index| {
                    write_value(
                        &array.elem,
                        quote!((#value)[#index]),
                        out.clone(),
                        depth + 1,
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(quote!(#(#parts)*))
        }
        Type::Tuple(tuple) => {
            let parts = tuple
                .elems
                .iter()
                .enumerate()
                .map(|(index, ty)| {
                    let index = syn::Index::from(index);
                    write_value(ty, quote!((#value).#index), out.clone(), depth + 1)
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(quote!(#(#parts)*))
        }
        Type::Path(path) if path.qself.is_none() => {
            let (name, types) = args(path)?;
            if let Some(bytes) = scalar_bytes(&name.to_string(), value.clone()) {
                return Ok(append(bytes, out));
            }
            Ok(match (name.to_string().as_str(), types.as_slice()) {
                ("String", []) => write_frame(quote!((#value).as_bytes()), out),
                ("Box", [inner]) => write_value(inner, quote!(*(#value)), out, depth + 1)?,
                ("Vec", [inner]) => {
                    let sequence = format_ident!("__wire_sequence_{depth}");
                    let index = format_ident!("__wire_index_{depth}");
                    let item = format_ident!("__wire_item_{depth}");
                    let payload = format_ident!("__wire_items_{depth}");
                    let len = append(quote!((#sequence.len() as u64).to_le_bytes()), out.clone());
                    let write = write_value(
                        inner,
                        quote!((*#sequence)[#index]),
                        quote!(#payload),
                        depth + 1,
                    )?;
                    let frame = write_frame(quote!(#item.as_slice()), out);
                    quote!({
                        let #sequence = &(#value);
                        #len
                        let mut #index = 0usize;
                        while #index < #sequence.len() {
                            let mut #item = Vec::<u8>::new();
                            let #payload = &mut #item;
                            #write
                            #frame
                            #index += 1usize;
                        }
                    })
                }
                ("Option", [inner]) => {
                    let option = format_ident!("__wire_option_{depth}");
                    let byte = append(quote!([__wire_tag as u8]), out.clone());
                    let write = write_value(
                        inner,
                        quote!(*__laminaria_enum_field!(#option, 0, 0)),
                        out,
                        depth + 1,
                    )?;
                    quote!({
                        let #option = &(#value);
                        let __wire_tag = __laminaria_enum_tag!(#option);
                        #byte
                        if __wire_tag == 0 { #write }
                    })
                }
                (_, []) => quote!((#value).__laminaria_encode(&mut *#out)?;),
                _ => return Err(error("type is outside the native serde subset", ty.span())),
            })
        }
        _ => Err(error("type is outside the native serde subset", ty.span())),
    }
}

fn read_value(ty: &Type) -> Result<TokenStream> {
    Ok(match ty {
        Type::Array(array) => {
            let len = array_len(array)?;
            let read = read_value(&array.elem)?;
            let parts = (0..len).map(|_| &read);
            quote!([#(#parts),*])
        }
        Type::Tuple(tuple) => {
            let parts = tuple
                .elems
                .iter()
                .map(read_value)
                .collect::<Result<Vec<_>>>()?;
            quote!((#(#parts,)*))
        }
        Type::Path(path) if path.qself.is_none() => {
            let (name, types) = args(path)?;
            if let Some(width) = IntWidth::from_name(&name.to_string()) {
                return Ok(integer(name, width));
            }
            let byte = integer(&format_ident!("u8"), IntWidth::U8);
            let word = integer(&format_ident!("u32"), IntWidth::U32);
            let wide = integer(&format_ident!("u64"), IntWidth::U64);
            match (name.to_string().as_str(), types.as_slice()) {
                ("bool", []) => quote!({
                    let __wire_bool = #byte;
                    if __wire_bool > 1u8 { return Err(()); }
                    __wire_bool == 1u8
                }),
                ("char", []) => quote!(__laminaria_char_from_code!(#word)?),
                ("f32", []) => quote!(f32::from_bits(#word)),
                ("f64", []) => quote!(f64::from_bits(#wide)),
                ("String", []) => {
                    let frame = read_frame();
                    quote!(__laminaria_string_from_utf8!(#frame)?)
                }
                ("Box", [inner]) => {
                    let read = read_value(inner)?;
                    quote!(Box::new(#read))
                }
                ("Option", [inner]) => {
                    let read = read_value(inner)?;
                    quote!({
                        let __wire_tag = #byte;
                        if __wire_tag > 1u8 { return Err(()); }
                        if __wire_tag == 0u8 { Some(#read) } else { None }
                    })
                }
                ("Vec", [inner]) => {
                    let count = count();
                    let frame = read_frame();
                    let read = read_value(inner)?;
                    quote!({
                        let mut __wire_remaining = #count;
                        let mut __wire_values = Vec::<#inner>::new();
                        while __wire_remaining > 0usize {
                            let __wire_item = #frame;
                            let mut __wire_offset = 0usize;
                            let __wire_value: #inner = {
                                let __wire_input = __wire_item;
                                let __wire_pos = &mut __wire_offset;
                                #read
                            };
                            if __wire_offset != __wire_item.len() { return Err(()); }
                            __wire_values.push(__wire_value);
                            __wire_remaining -= 1usize;
                        }
                        __wire_values
                    })
                }
                (_, []) => {
                    let path = &path.path;
                    quote!(#path::__laminaria_decode(__wire_input, &mut *__wire_pos)?)
                }
                _ => return Err(error("type is outside the native serde subset", ty.span())),
            }
        }
        _ => return Err(error("type is outside the native serde subset", ty.span())),
    })
}

fn encode_record(shape: Shape<'_>, fields: &[Field<'_>]) -> Result<TokenStream> {
    let fields = fields
        .iter()
        .filter(|field| !field.skip)
        .collect::<Vec<_>>();
    let count = syn::Index::from(fields.len());
    let count = append(quote!((#count as u64).to_le_bytes()), quote!(__wire_out));
    let entries = fields
        .iter()
        .map(|field| {
            let label = &field.label;
            let name = write_frame(quote!(#label.as_bytes()), quote!(__wire_out));
            let write = write_value(
                field.ty,
                shape.access(field.index),
                quote!(__wire_payload),
                0,
            )?;
            let frame = write_frame(quote!(__wire_field.as_slice()), quote!(__wire_out));
            Ok(quote!({
                #name
                let mut __wire_field = Vec::<u8>::new();
                let __wire_payload = &mut __wire_field;
                #write
                #frame
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(quote!({ #count #(#entries)* }))
}

fn decode_record(shape: Shape<'_>, fields: &[Field<'_>]) -> Result<TokenStream> {
    let active = fields
        .iter()
        .filter(|field| !field.skip)
        .collect::<Vec<_>>();
    let locals = active
        .iter()
        .map(|field| format_ident!("__wire_field_{}", field.index))
        .collect::<Vec<_>>();
    let types = active.iter().map(|field| field.ty);
    let count = count();
    let read_frame = read_frame();
    let cases = active
        .iter()
        .zip(&locals)
        .map(|(field, local)| {
            let label = &field.label;
            let read = read_value(field.ty)?;
            Ok(quote!(if __wire_name == #label.as_bytes() {
                if #local.is_some() { return Err(()); }
                let mut __wire_offset = 0usize;
                let __wire_value = {
                    let __wire_input = __wire_item;
                    let __wire_pos = &mut __wire_offset;
                    #read
                };
                if __wire_item.len() != __wire_offset { return Err(()); }
                #local = Some(__wire_value);
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let result = shape.construct(fields.iter().map(|field| {
        if field.skip {
            return quote!(std::default::Default::default());
        }
        let local = format_ident!("__wire_field_{}", field.index);
        if field.default {
            quote!(match #local { Some(value) => value, None => std::default::Default::default() })
        } else {
            quote!({
                if #local.is_none() { return Err(()); }
                #local.unwrap()
            })
        }
    }));
    Ok(quote!({
        #(let mut #locals: Option<#types> = None;)*
        let mut __wire_remaining = #count;
        while __wire_remaining > 0usize {
            let __wire_name = #read_frame;
            let __wire_item = #read_frame;
            #(#cases)*
            __wire_remaining -= 1usize;
        }
        Ok(#result)
    }))
}

pub(super) fn methods(
    attrs: &[syn::Attribute],
    shapes: &[Shape<'_>],
    serialize: bool,
    deserialize: bool,
) -> Result<TokenStream> {
    if !serialize && !deserialize {
        return Ok(TokenStream::new());
    }
    let container = attributes(attrs)?;
    let mut tags = BTreeSet::new();
    let shapes = shapes
        .iter()
        .map(|&shape| {
            let options = attributes(shape.attrs)?;
            let tag = if shape.variant.is_some() {
                let name = match options.rename {
                    Some(ref name) => name.value(),
                    None => rename(&shape.label(), container.rename_all.as_ref(), true)?,
                };
                if !tags.insert(name.clone()) {
                    return Err(error("duplicate serde variant name", shape.name.span()));
                }
                Some(LitStr::new(&name, shape.name.span()))
            } else {
                container.rename.clone()
            };
            Ok((
                shape,
                tag,
                fields(shape, &options, &container)?,
                options.skip,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut methods = TokenStream::new();
    if serialize {
        let emit =
            |shape, tag: &Option<LitStr>, fields: &[Field<'_>], skip| -> Result<TokenStream> {
                if skip {
                    return Ok(quote!(Err(())));
                }
                let tag = tag
                    .as_ref()
                    .map(|tag| write_frame(quote!(#tag.as_bytes()), quote!(__wire_out)));
                let body = encode_record(shape, fields)?;
                Ok(quote!({ #tag #body Ok(()) }))
            };
        let body =
            if let [(shape @ Shape { variant: None, .. }, tag, fields, skip)] = shapes.as_slice() {
                emit(*shape, tag, fields, *skip)?
            } else {
                let arms = shapes
                    .iter()
                    .map(|(shape, tag, fields, skip)| {
                        let index = syn::Index::from(shape.variant.unwrap().1);
                        let body = emit(*shape, tag, fields, *skip)?;
                        Ok(quote!(#index => #body,))
                    })
                    .collect::<Result<Vec<_>>>()?;
                quote!(match __laminaria_enum_tag!(self) { #(#arms)* _ => Err(()) })
            };
        methods.extend(quote!(
            pub fn __laminaria_encode(&self, __wire_out: &mut Vec<u8>) -> Result<(), ()> {
                #body
            }
            pub fn serialize(&self) -> Result<Vec<u8>, ()> {
                let mut bytes = Vec::<u8>::new();
                self.__laminaria_encode(&mut bytes)?;
                Ok(bytes)
            }
        ));
    }
    if deserialize {
        let frame = read_frame();
        let body =
            if let [(shape @ Shape { variant: None, .. }, tag, fields, skip)] = shapes.as_slice() {
                let check = tag
                    .as_ref()
                    .map(|tag| quote!(if #frame != #tag.as_bytes() { return Err(()); }));
                let body = if *skip {
                    quote!(Err(()))
                } else {
                    decode_record(*shape, fields)?
                };
                quote!({ #check #body })
            } else {
                let variants = shapes
                    .iter()
                    .filter(|(_, _, _, skip)| !skip)
                    .map(|(shape, tag, fields, _)| {
                        let body = decode_record(*shape, fields)?;
                        Ok(quote!(if __wire_tag == #tag.as_bytes() { #body } else))
                    })
                    .collect::<Result<Vec<_>>>()?;
                quote!({
                    let __wire_tag = #frame;
                    #(#variants)* { Err(()) }
                })
            };
        methods.extend(quote!(
            pub fn __laminaria_decode(__wire_input: &[u8], __wire_pos: &mut usize) -> Result<Self, ()> {
                #body
            }
            pub fn deserialize(bytes: &[u8]) -> Result<Self, ()> {
                let mut position = 0usize;
                let value = Self::__laminaria_decode(bytes, &mut position)?;
                if bytes.len() != position { return Err(()); }
                Ok(value)
            }
        ));
    }
    Ok(methods)
}

pub(super) fn call(
    path: &syn::Path,
    args: &Args,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Option<Expr>> {
    let span = path.span();
    let mut bare = path.clone();
    let parameters = std::mem::replace(
        &mut bare.segments.last_mut().unwrap().arguments,
        syn::PathArguments::None,
    );
    let name = path_name(&bare).ok();
    let resolved = name
        .as_deref()
        .and_then(|name| ctx.names.scoped_path(name, span).ok());
    match resolved.as_deref().or(name.as_deref()) {
        Some(
            "$lib::serde::to_vec"
            | "serde::to_vec"
            | "$lib::serde::Serialize::serialize"
            | "Serialize::serialize",
        ) => {
            generics::check_arity("serde::to_vec", args.len(), 1, span)?;
            let value = lower_expr(&args[0], ctx, None)?;
            borrowed_call(value, "serialize", ctx, span)?
                .map(Some)
                .ok_or_else(|| error("type does not derive Serialize", span))
        }
        Some(
            "$lib::serde::from_slice"
            | "serde::from_slice"
            | "$lib::serde::Deserialize::deserialize"
            | "Deserialize::deserialize",
        ) => {
            generics::check_arity("serde::from_slice", args.len(), 1, span)?;
            let explicit = collections::type_arguments(&parameters)?;
            let ty = match explicit.as_slice() {
                [ty] => lower_type(ty, ctx.names)?,
                [] => match expected {
                    Some(ValueType::Result(ty, _)) => (**ty).clone(),
                    _ => return Err(error("cannot infer Deserialize result type", span)),
                },
                _ => return Err(error("expected one Deserialize type argument", span)),
            };
            let input = lower_expr(
                &args[0],
                ctx,
                Some(&ValueType::Slice(Box::new(ValueType::U8), false)),
            )?;
            associated(&ty, "deserialize", vec![input], ctx, span)?
                .map(Some)
                .ok_or_else(|| error("type does not derive Deserialize", span))
        }
        _ => Ok(None),
    }
}
