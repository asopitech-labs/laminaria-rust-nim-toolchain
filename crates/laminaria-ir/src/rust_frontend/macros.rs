use std::collections::BTreeMap;

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use syn::parse::{Parse, ParseStream};

#[derive(Clone)]
pub(super) struct Definition(Vec<Arm>);

#[derive(Clone)]
struct Arm {
    pattern: Vec<Pattern>,
    output: TokenStream,
}

#[derive(Clone)]
enum Pattern {
    Token(TokenTree),
    Group(Delimiter, Vec<Pattern>),
    Capture(String, Fragment),
    Repeat(Vec<Pattern>, Option<TokenTree>, bool),
}

#[derive(Clone, Copy)]
enum Fragment {
    Expr,
    Type,
    Ident,
}

impl Fragment {
    fn accepts(self, tokens: &[TokenTree]) -> bool {
        if matches!(self, Self::Ident) && tokens.len() != 1 {
            return false;
        }
        let stream = tokens.iter().cloned().collect();
        match self {
            Self::Expr => syn::parse2::<syn::Expr>(stream).is_ok(),
            Self::Type => syn::parse2::<syn::Type>(stream).is_ok(),
            Self::Ident => syn::parse2::<syn::Ident>(stream).is_ok(),
        }
    }
}

impl Parse for Definition {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut arms = Vec::new();
        while !input.is_empty() {
            let left: TokenTree = input.parse()?;
            input.parse::<syn::Token![=>]>()?;
            let right: TokenTree = input.parse()?;
            let (TokenTree::Group(left), TokenTree::Group(right)) = (left, right) else {
                return Err(
                    input.error("macro_rules! arm requires delimited matcher and expansion")
                );
            };
            let mut names = BTreeMap::new();
            let pattern = parse_pattern(left.stream(), false, &mut names)?;
            arms.push(Arm {
                pattern,
                output: right.stream(),
            });
            if input.is_empty() {
                break;
            }
            input.parse::<syn::Token![;]>()?;
        }
        if arms.is_empty() {
            return Err(input.error("macro_rules! requires at least one arm"));
        }
        Ok(Self(arms))
    }
}

type Tokens = std::iter::Peekable<proc_macro2::token_stream::IntoIter>;

fn punct(token: &TokenTree, ch: char) -> bool {
    matches!(token, TokenTree::Punct(p) if p.as_char() == ch)
}

fn same(left: &TokenTree, right: &TokenTree) -> bool {
    match (left, right) {
        (TokenTree::Punct(a), TokenTree::Punct(b)) => a.as_char() == b.as_char(),
        (TokenTree::Ident(a), TokenTree::Ident(b)) => a == b,
        (TokenTree::Literal(a), TokenTree::Literal(b)) => a.to_string() == b.to_string(),
        _ => false,
    }
}

fn repetition(tokens: &mut Tokens, group: &Group) -> syn::Result<(Option<TokenTree>, bool)> {
    let first = tokens
        .next()
        .ok_or_else(|| syn::Error::new(group.span(), "macro repetition requires '*' or '+'"))?;
    if punct(&first, '*') || punct(&first, '+') {
        return Ok((None, punct(&first, '+')));
    }
    let op = tokens.next().filter(|t| punct(t, '*') || punct(t, '+'));
    op.map(|op| (Some(first), punct(&op, '+')))
        .ok_or_else(|| syn::Error::new(group.span(), "macro repetition requires '*' or '+'"))
}

fn parse_pattern(
    stream: TokenStream,
    repeated: bool,
    names: &mut BTreeMap<String, bool>,
) -> syn::Result<Vec<Pattern>> {
    let mut tokens = stream.into_iter().peekable();
    let mut result = Vec::new();
    while let Some(token) = tokens.next() {
        let pattern = match token {
            TokenTree::Group(group) => Pattern::Group(
                group.delimiter(),
                parse_pattern(group.stream(), repeated, names)?,
            ),
            token if punct(&token, '$') => match tokens.next() {
                Some(TokenTree::Group(group)) if !repeated => {
                    let (separator, required) = repetition(&mut tokens, &group)?;
                    let body = parse_pattern(group.stream(), true, names)?;
                    if body.is_empty() {
                        return Err(syn::Error::new(group.span(), "empty macro repetition"));
                    }
                    Pattern::Repeat(body, separator, required)
                }
                Some(TokenTree::Ident(name)) if tokens.next().is_some_and(|t| punct(&t, ':')) => {
                    let fragment = match tokens.next().map(|t| t.to_string()).as_deref() {
                        Some("expr") => Fragment::Expr,
                        Some("ty") => Fragment::Type,
                        Some("ident") => Fragment::Ident,
                        _ => {
                            return Err(syn::Error::new(name.span(), "unsupported macro fragment"))
                        }
                    };
                    let key = name.to_string();
                    if names.insert(key.clone(), repeated).is_some() {
                        return Err(syn::Error::new(name.span(), "duplicate macro capture"));
                    }
                    Pattern::Capture(key, fragment)
                }
                _ => return Err(syn::Error::new(token.span(), "unsupported macro matcher")),
            },
            token => Pattern::Token(token),
        };
        result.push(pattern);
    }
    Ok(result)
}

#[derive(Clone, Default)]
struct Captures {
    single: BTreeMap<String, TokenStream>,
    repeated: BTreeMap<String, Vec<TokenStream>>,
}

// Match candidates in priority order. The budget also bounds malformed or
// ambiguous patterns before any generated tokens reach the Rust frontend.
struct Matcher {
    remaining: usize,
    span: proc_macro2::Span,
}

impl Matcher {
    fn candidates(
        &mut self,
        pattern: &[Pattern],
        input: &[TokenTree],
        captures: Captures,
        repeated: bool,
    ) -> syn::Result<Vec<(usize, Captures)>> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| syn::Error::new(self.span, "macro matcher exceeded its search limit"))?;
        let Some((first, rest)) = pattern.split_first() else {
            return Ok(vec![(0, captures)]);
        };
        let mut heads = match first {
            Pattern::Token(token) => input
                .first()
                .filter(|actual| same(token, actual))
                .map(|_| (1, captures))
                .into_iter()
                .collect(),
            Pattern::Group(delimiter, inner) => {
                let Some(TokenTree::Group(group)) = input.first() else {
                    return Ok(Vec::new());
                };
                if group.delimiter() != *delimiter {
                    return Ok(Vec::new());
                }
                let inner_input = group.stream().into_iter().collect::<Vec<_>>();
                self.candidates(inner, &inner_input, captures, repeated)?
                    .into_iter()
                    .filter_map(|(count, captures)| {
                        (count == inner_input.len()).then_some((1, captures))
                    })
                    .collect()
            }
            Pattern::Capture(name, fragment) => {
                let mut heads = Vec::new();
                for count in (1..=input.len()).rev() {
                    if fragment.accepts(&input[..count]) {
                        let mut captures = captures.clone();
                        let value = input[..count].iter().cloned().collect();
                        let value = if matches!(fragment, Fragment::Expr) {
                            TokenTree::Group(Group::new(Delimiter::None, value)).into()
                        } else {
                            value
                        };
                        if repeated {
                            captures
                                .repeated
                                .entry(name.clone())
                                .or_default()
                                .push(value);
                        } else {
                            captures.single.insert(name.clone(), value);
                        }
                        heads.push((count, captures));
                    }
                }
                heads
            }
            Pattern::Repeat(inner, separator, required) => {
                let mut captures = captures;
                declare_repeated(inner, &mut captures);
                let mut pending = vec![(0, captures.clone(), false)];
                let mut heads = Vec::new();
                while let Some((end, state, matched)) = pending.pop() {
                    if matched || !required {
                        heads.push((end, state.clone()));
                    }
                    let mut start = end;
                    if let Some(separator) = separator.as_ref().filter(|_| matched) {
                        if !input.get(end).is_some_and(|actual| same(separator, actual)) {
                            continue;
                        }
                        start += 1;
                    }
                    for (count, state) in self.candidates(inner, &input[start..], state, true)? {
                        if count != 0 {
                            pending.push((start + count, state, true));
                        }
                    }
                }
                heads.sort_by_key(|(end, _)| std::cmp::Reverse(*end));
                heads
            }
        };
        if rest.is_empty() {
            return Ok(heads);
        }
        let mut results = Vec::new();
        for (count, captures) in heads.drain(..) {
            for (tail, captures) in self.candidates(rest, &input[count..], captures, repeated)? {
                results.push((count + tail, captures));
            }
        }
        Ok(results)
    }
}

fn declare_repeated(inner: &[Pattern], captures: &mut Captures) {
    for pattern in inner {
        match pattern {
            Pattern::Capture(name, _) => {
                captures.repeated.entry(name.clone()).or_default();
            }
            Pattern::Group(_, inner) => declare_repeated(inner, captures),
            _ => {}
        }
    }
}

fn repetition_count(
    stream: TokenStream,
    captures: &Captures,
    count: &mut Option<usize>,
) -> syn::Result<()> {
    let mut tokens = stream.into_iter();
    while let Some(token) = tokens.next() {
        if let TokenTree::Group(group) = token {
            repetition_count(group.stream(), captures, count)?;
        } else if punct(&token, '$') {
            if let Some(TokenTree::Ident(name)) = tokens.next() {
                if let Some(values) = captures.repeated.get(&name.to_string()) {
                    if count
                        .replace(values.len())
                        .is_some_and(|previous| previous != values.len())
                    {
                        return Err(syn::Error::new(
                            name.span(),
                            "macro repetition lengths differ",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn transcribe(
    stream: TokenStream,
    captures: &Captures,
    owner: &syn::Ident,
    index: Option<usize>,
) -> syn::Result<TokenStream> {
    let mut tokens = stream.into_iter().peekable();
    let mut output = TokenStream::new();
    while let Some(token) = tokens.next() {
        let generated = match token {
            TokenTree::Group(group) => {
                let inner = transcribe(group.stream(), captures, owner, index)?;
                let mut rebuilt = Group::new(group.delimiter(), inner);
                rebuilt.set_span(group.span());
                TokenTree::Group(rebuilt).into()
            }
            token if punct(&token, '$') => match tokens.next() {
                Some(TokenTree::Ident(name)) if name == "crate" => {
                    TokenTree::Ident(owner.clone()).into()
                }
                Some(TokenTree::Ident(name)) => {
                    let key = name.to_string();
                    captures
                        .single
                        .get(&key)
                        .or_else(|| captures.repeated.get(&key)?.get(index?))
                        .cloned()
                        .ok_or_else(|| {
                            syn::Error::new(name.span(), format!("unbound macro capture '${name}'"))
                        })?
                }
                Some(TokenTree::Group(group)) if index.is_none() => {
                    let (separator, required) = repetition(&mut tokens, &group)?;
                    let mut count = None;
                    repetition_count(group.stream(), captures, &mut count)?;
                    let count =
                        count
                            .filter(|count| !required || *count != 0)
                            .ok_or_else(|| {
                                syn::Error::new(
                                    group.span(),
                                    "macro expansion repetition has no matching captures",
                                )
                            })?;
                    let mut repeated = TokenStream::new();
                    for i in 0..count {
                        if i != 0 {
                            repeated.extend(separator.iter().cloned());
                        }
                        repeated.extend(transcribe(group.stream(), captures, owner, Some(i))?);
                    }
                    repeated
                }
                _ => return Err(syn::Error::new(token.span(), "unsupported macro expansion")),
            },
            token => token.into(),
        };
        output.extend(generated);
    }
    Ok(output)
}

impl Definition {
    pub(super) fn expand(&self, call: &syn::Macro, owner: syn::Ident) -> syn::Result<TokenStream> {
        let input = call.tokens.clone().into_iter().collect::<Vec<_>>();
        let mut matcher = Matcher {
            remaining: 8192,
            span: call.span(),
        };
        for arm in &self.0 {
            let matches = matcher.candidates(&arm.pattern, &input, Captures::default(), false)?;
            if let Some((_, captures)) = matches.into_iter().find(|(len, _)| *len == input.len()) {
                return transcribe(arm.output.clone(), &captures, &owner, None);
            }
        }
        Err(syn::Error::new(
            call.span(),
            "no macro_rules! arm matches this invocation",
        ))
    }
}

use syn::spanned::Spanned;
