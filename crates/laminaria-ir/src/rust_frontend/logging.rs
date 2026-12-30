use quote::quote;
use syn::parse::{ParseStream, Parser};
use syn::spanned::Spanned;
use syn::{Expr, Ident, LitStr, Macro, Token};

#[derive(Clone, Copy)]
pub(super) struct Logging {
    structured: bool,
    level: bool,
}

impl Logging {
    pub fn named(provider: &str, name: &str) -> Option<Self> {
        let structured = match provider {
            "log" => false,
            "tracing" => true,
            _ => return None,
        };
        let level = name == "log" && !structured;
        (level || matches!(name, "trace" | "debug" | "info" | "warn" | "error"))
            .then_some(Self { structured, level })
    }

    pub fn expand(self, invocation: &Macro) -> syn::Result<Expr> {
        (|input: ParseStream| {
            let mut checks = Vec::new();
            let mut target = false;
            let mut parent = false;
            while directive(input) {
                let name: Ident = input.parse()?;
                input.parse::<Token![:]>()?;
                let value: Expr = input.parse()?;
                input.parse::<Token![,]>()?;
                match name.to_string().as_str() {
                    "target" if !target => {
                        target = true;
                        checks.push(quote!(let _: &str = #value;));
                    }
                    "parent" if self.structured && !parent => {
                        parent = true;
                        checks.push(quote!(let _ = #value;));
                    }
                    _ => return Err(syn::Error::new(name.span(), "invalid logging directive")),
                }
            }
            if self.level {
                let level: Expr = input.parse()?;
                input.parse::<Token![,]>()?;
                if !standard_level(&level) {
                    checks.push(quote!(let _ = #level;));
                }
            }
            if self.structured {
                while let Some(field) = field(input)? {
                    checks.push(field);
                    if input.is_empty() {
                        break;
                    }
                    input.parse::<Token![,]>()?;
                }
            }
            if !input.is_empty() {
                let args = input.parse_terminated(|input| input.parse::<Expr>(), Token![,])?;
                checks.push(quote!(format!(#args);));
            } else if !self.structured || checks.len() == usize::from(target) + usize::from(parent)
            {
                return Err(input.error("logging macro requires a message or fields"));
            }
            // This lane has no installed logger. Type-check the expressions
            // using the ordinary frontend, without evaluating them at runtime.
            Ok(syn::parse_quote_spanned!(invocation.span()=> if false { #(#checks)* }))
        })
        .parse2(invocation.tokens.clone())
    }
}

fn directive(input: ParseStream) -> bool {
    let peek = input.fork();
    peek.parse::<Ident>().is_ok() && peek.peek(Token![:]) && !peek.peek(Token![::])
}

fn standard_level(expr: &Expr) -> bool {
    let Expr::Path(expr) = expr else { return false };
    if expr.qself.is_some()
        || expr
            .path
            .segments
            .iter()
            .any(|segment| !segment.arguments.is_empty())
    {
        return false;
    }
    let path = expr
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>();
    matches!(path.as_slice(), [provider, kind, level]
        if provider == "log" && kind == "Level"
            && matches!(level.as_str(), "Error" | "Warn" | "Info" | "Debug" | "Trace"))
}

fn field(input: ParseStream) -> syn::Result<Option<proc_macro2::TokenStream>> {
    let peek = input.fork();
    let prefix = style(&peek)?;
    if prefix.is_none() && !peek.peek(Ident) {
        return Ok(None);
    }
    if peek.parse::<syn::ExprPath>().is_err() {
        return Ok(None);
    }
    if prefix.is_none()
        && !(peek.is_empty()
            || peek.peek(Token![,])
            || peek.peek(Token![=])
            || peek.peek(Token![.]))
    {
        return Ok(None);
    }
    let prefix = style(input)?;
    let mut name = Expr::Path(input.parse::<syn::ExprPath>()?);
    while input.peek(Token![.]) {
        let dot_token = input.parse()?;
        let member = input.parse()?;
        name = Expr::Field(syn::ExprField {
            attrs: Vec::new(),
            base: Box::new(name),
            dot_token,
            member,
        });
    }
    let (format, value) = if prefix.is_none() && input.peek(Token![=]) {
        input.parse::<Token![=]>()?;
        (style(input)?, input.parse::<Expr>()?)
    } else {
        (prefix, name)
    };
    Ok(Some(match format {
        Some(template) => quote!(format!(#template, #value);),
        None => quote!(let _ = #value;),
    }))
}

fn style(input: ParseStream) -> syn::Result<Option<LitStr>> {
    let (template, span) = if input.peek(Token![%]) {
        ("{}", input.parse::<Token![%]>()?.span)
    } else if input.peek(Token![?]) {
        ("{:?}", input.parse::<Token![?]>()?.span)
    } else {
        return Ok(None);
    };
    Ok(Some(LitStr::new(template, span)))
}
