use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, Group, Span, TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};

use super::stringify::{token_len, Spacing};

#[derive(Clone)]
pub(super) struct Definition(Vec<Arm>);

#[derive(Clone)]
struct Arm {
    pattern: Vec<Pattern>,
    output: Group,
}

#[derive(Clone)]
enum Pattern {
    Token(TokenTree),
    Group(Delimiter, Vec<Pattern>),
    Capture(String, Fragment),
    Repeat(Vec<Pattern>, Vec<TokenTree>, Repetition),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Repetition {
    Many,
    Nonempty,
    Optional,
}

impl Repetition {
    fn parse(token: &TokenTree) -> Option<Self> {
        match token {
            TokenTree::Punct(op) => match op.as_char() {
                '*' => Some(Self::Many),
                '+' => Some(Self::Nonempty),
                '?' => Some(Self::Optional),
                _ => None,
            },
            _ => None,
        }
    }

    fn accepts(self, count: usize) -> bool {
        match self {
            Self::Many => true,
            Self::Nonempty => count != 0,
            Self::Optional => count <= 1,
        }
    }
}

#[derive(Clone, Copy)]
enum Fragment {
    Expr,
    Type,
    Path,
    Ident,
    TokenTree,
    Meta,
    Visibility,
    Literal,
    Lifetime,
    Item,
    Block,
    Pattern,
    PatternParam,
}

impl Fragment {
    fn accepts(self, tokens: &[TokenTree]) -> bool {
        use syn::parse::Parser;
        let stream = tokens.iter().cloned().collect();
        match self {
            Self::Expr => syn::parse2::<syn::Expr>(stream).is_ok(),
            Self::Type => syn::parse2::<syn::Type>(stream).is_ok(),
            Self::Path => syn::parse2::<syn::TypePath>(stream).is_ok(),
            Self::Ident => syn::Ident::parse_any.parse2(stream).is_ok(),
            Self::TokenTree => true,
            Self::Meta => syn::parse2::<syn::Meta>(stream).is_ok(),
            Self::Visibility => syn::parse2::<syn::Visibility>(stream).is_ok(),
            Self::Literal => (|input: ParseStream| {
                let negative = input.parse::<Option<syn::Token![-]>>()?.is_some();
                let lit = input.parse::<syn::Lit>()?;
                if negative && !matches!(lit, syn::Lit::Int(_) | syn::Lit::Float(_)) {
                    return Err(input.error("expected a numeric literal after '-'"));
                }
                Ok(())
            })
            .parse2(stream)
            .is_ok(),
            Self::Lifetime => syn::parse2::<syn::Lifetime>(stream).is_ok(),
            Self::Item => syn::parse2::<syn::Item>(stream).is_ok(),
            Self::Block => syn::parse2::<syn::Block>(stream).is_ok(),
            Self::Pattern => syn::Pat::parse_multi_with_leading_vert
                .parse2(stream)
                .is_ok(),
            Self::PatternParam => syn::Pat::parse_single.parse2(stream).is_ok(),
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
            let pattern = parse_pattern(left.stream(), &mut BTreeSet::new())?;
            arms.push(Arm {
                pattern,
                output: right,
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

fn repetition(tokens: &mut Tokens, group: &Group) -> syn::Result<(Vec<TokenTree>, Repetition)> {
    let error = || syn::Error::new(group.span(), "macro repetition requires '*', '+' or '?'");
    let first = tokens.next().ok_or_else(error)?;
    if let Some(op) = Repetition::parse(&first) {
        return Ok((Vec::new(), op));
    }
    // Like rustc's quoted MBE parser, read one logical token. proc_macro2
    // represents glued punctuation as separate trees, as does rust-analyzer.
    let lookahead = std::iter::once(first)
        .chain(tokens.clone().take(2))
        .collect::<Vec<_>>();
    let len = token_len(&lookahead, |_, _| true);
    let mut separator = lookahead;
    separator.truncate(len);
    for _ in 1..len {
        tokens.next();
    }
    let op = tokens
        .next()
        .as_ref()
        .and_then(Repetition::parse)
        .ok_or_else(error)?;
    if op == Repetition::Optional || matches!(separator[0], TokenTree::Group(_)) {
        return Err(syn::Error::new(
            separator[0].span(),
            "invalid macro repetition separator",
        ));
    }
    Ok((separator, op))
}

fn parse_pattern(stream: TokenStream, names: &mut BTreeSet<String>) -> syn::Result<Vec<Pattern>> {
    let mut tokens = stream.into_iter().peekable();
    let mut result = Vec::new();
    while let Some(token) = tokens.next() {
        let pattern = match token {
            TokenTree::Group(group) => {
                Pattern::Group(group.delimiter(), parse_pattern(group.stream(), names)?)
            }
            token if punct(&token, '$') => match tokens.next() {
                Some(TokenTree::Group(group)) => {
                    let (separator, op) = repetition(&mut tokens, &group)?;
                    let body = parse_pattern(group.stream(), names)?;
                    if body.is_empty() {
                        return Err(syn::Error::new(group.span(), "empty macro repetition"));
                    }
                    Pattern::Repeat(body, separator, op)
                }
                Some(TokenTree::Ident(name)) if tokens.next().is_some_and(|t| punct(&t, ':')) => {
                    let fragment = match tokens.next().map(|t| t.to_string()).as_deref() {
                        Some("expr") => Fragment::Expr,
                        Some("ty") => Fragment::Type,
                        Some("path") => Fragment::Path,
                        Some("ident") => Fragment::Ident,
                        Some("tt") => Fragment::TokenTree,
                        Some("meta") => Fragment::Meta,
                        Some("vis") => Fragment::Visibility,
                        Some("literal") => Fragment::Literal,
                        Some("lifetime") => Fragment::Lifetime,
                        Some("item") => Fragment::Item,
                        Some("block") => Fragment::Block,
                        Some("pat") => Fragment::Pattern,
                        Some("pat_param") => Fragment::PatternParam,
                        _ => {
                            return Err(syn::Error::new(name.span(), "unsupported macro fragment"))
                        }
                    };
                    let key = name.to_string();
                    if !names.insert(key.clone()) {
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

type Captures = BTreeMap<String, Capture>;

#[derive(Clone)]
enum Capture {
    Single(TokenStream, Fragment),
    Repeated(Vec<Capture>),
}

impl Capture {
    fn at(&self, indices: &[usize]) -> Option<&Self> {
        match (self, indices.split_first()) {
            (Self::Repeated(values), Some((&index, rest))) => values.get(index)?.at(rest),
            _ => Some(self),
        }
    }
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
                self.candidates(inner, &inner_input, captures)?
                    .into_iter()
                    .filter_map(|(count, captures)| {
                        (count == inner_input.len()).then_some((1, captures))
                    })
                    .collect()
            }
            Pattern::Capture(name, fragment) => {
                let mut heads = Vec::new();
                let (min, max) = match fragment {
                    // rustc lexes a lifetime as one token. Like RA's
                    // expect_tt/expect_lifetime, consume both pieces of it
                    // when using a token-tree representation that splits it.
                    Fragment::TokenTree
                        if input.first().is_some_and(|token| punct(token, '\'')) =>
                    {
                        if !input
                            .get(..2)
                            .is_some_and(|tokens| Fragment::Lifetime.accepts(tokens))
                        {
                            return Ok(Vec::new());
                        }
                        (2, 2)
                    }
                    Fragment::TokenTree | Fragment::Ident => (1, input.len().min(1)),
                    Fragment::Visibility => (0, input.len()),
                    _ => (1, input.len()),
                };
                for count in (min..=max).rev() {
                    if fragment.accepts(&input[..count]) {
                        let mut captures = captures.clone();
                        let value = input[..count].iter().cloned().collect();
                        let value = if matches!(fragment, Fragment::Expr) {
                            TokenTree::Group(Group::new(Delimiter::None, value)).into()
                        } else {
                            value
                        };
                        captures.insert(name.clone(), Capture::Single(value, *fragment));
                        heads.push((count, captures));
                    }
                }
                heads
            }
            Pattern::Repeat(inner, separator, op) => {
                let mut repeated = Captures::new();
                declare_repeated(inner, &mut repeated);
                let mut pending = vec![(0, repeated, 0)];
                let mut heads = Vec::new();
                while let Some((end, state, iterations)) = pending.pop() {
                    if op.accepts(iterations) {
                        let mut head = captures.clone();
                        head.extend(state.clone());
                        heads.push((end, head));
                    }
                    if *op == Repetition::Optional && iterations == 1 {
                        continue;
                    }
                    let mut start = end;
                    if iterations != 0 && !separator.is_empty() {
                        let rest = &input[end..];
                        let len = token_len(rest, |_, _| true);
                        if len != separator.len()
                            || !rest.get(..len).is_some_and(|actual| {
                                separator
                                    .iter()
                                    .zip(actual)
                                    .all(|(left, right)| same(left, right))
                            })
                        {
                            continue;
                        }
                        start += len;
                    }
                    for (count, captured) in
                        self.candidates(inner, &input[start..], Captures::new())?
                    {
                        if count == 0 {
                            continue;
                        }
                        let mut next = state.clone();
                        for (name, capture) in captured {
                            let Capture::Repeated(values) = next.get_mut(&name).unwrap() else {
                                unreachable!("repetition owns a sequence for each capture");
                            };
                            values.push(capture);
                        }
                        pending.push((start + count, next, iterations + 1));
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
            for (tail, captures) in self.candidates(rest, &input[count..], captures)? {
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
                captures.insert(name.clone(), Capture::Repeated(Vec::new()));
            }
            Pattern::Group(_, inner) | Pattern::Repeat(inner, ..) => {
                declare_repeated(inner, captures)
            }
            Pattern::Token(_) => {}
        }
    }
}

fn repetition_count(
    stream: TokenStream,
    captures: &Captures,
    indices: &[usize],
    count: &mut Option<usize>,
) -> syn::Result<()> {
    let mut tokens = stream.into_iter();
    while let Some(token) = tokens.next() {
        if let TokenTree::Group(group) = token {
            repetition_count(group.stream(), captures, indices, count)?;
        } else if punct(&token, '$') {
            match tokens.next() {
                Some(TokenTree::Group(group)) => {
                    repetition_count(group.stream(), captures, indices, count)?
                }
                Some(TokenTree::Ident(name)) => {
                    if let Some(Capture::Repeated(values)) = captures
                        .get(&name.to_string())
                        .and_then(|value| value.at(indices))
                    {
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
                _ => (),
            }
        }
    }
    Ok(())
}

fn transcribe(
    template: &Group,
    captures: &Captures,
    owner: &syn::Ident,
    indices: &mut Vec<usize>,
    spacing: &mut Spacing,
) -> syn::Result<TokenStream> {
    let mut tokens = template.stream().into_iter().peekable();
    let mut output = TokenStream::new();
    while let Some(token) = tokens.next() {
        let generated = match token {
            TokenTree::Group(group) => {
                // Preserve original delimiter spacing even when the
                // neighboring template token is replaced by a capture.
                if let Some(first) = group.stream().into_iter().next() {
                    let open = group.span_open();
                    spacing.set_after(open, spacing.joint(open, first.span()));
                }
                let next = tokens.peek().map_or(template.span_close(), TokenTree::span);
                let joint =
                    group.delimiter() != Delimiter::Bracket && spacing.joint(group.span(), next);
                spacing.set_after(group.span(), joint);
                let inner = transcribe(&group, captures, owner, indices, spacing)?;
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
                    match captures.get(&key) {
                        // Following rustc_expand::mbe::transcribe_metavar and
                        // mbe::expander::transcriber::expand_var, an unknown
                        // variable may belong to a macro defined by this output.
                        None => [token, TokenTree::Ident(name)].into_iter().collect(),
                        Some(capture) => match capture.at(indices) {
                            Some(Capture::Single(value, fragment)) => {
                                // rustc keeps TT spacing and uses Alone after
                                // other fragments, including invisible groups.
                                if !matches!(fragment, Fragment::TokenTree) {
                                    if let Some(last) = value.clone().into_iter().last() {
                                        spacing.set_after(last.span(), false);
                                    }
                                }
                                value.clone()
                            }
                            _ => {
                                return Err(syn::Error::new(
                                    name.span(),
                                    format!("macro variable '${name}' is still repeating"),
                                ))
                            }
                        },
                    }
                }
                Some(TokenTree::Group(group)) => {
                    let (separator, op) = repetition(&mut tokens, &group)?;
                    let mut count = None;
                    repetition_count(group.stream(), captures, indices, &mut count)?;
                    let count = count.filter(|count| op.accepts(*count)).ok_or_else(|| {
                        syn::Error::new(
                            group.span(),
                            "macro expansion repetition has no matching captures",
                        )
                    })?;
                    let mut repeated = TokenStream::new();
                    for i in 0..count {
                        if i != 0 {
                            for (index, token) in separator.iter().enumerate() {
                                spacing.set_after(token.span(), index + 1 < separator.len());
                            }
                            repeated.extend(separator.iter().cloned());
                        }
                        indices.push(i);
                        repeated.extend(transcribe(&group, captures, owner, indices, spacing)?);
                        indices.pop();
                    }
                    repeated
                }
                _ => return Err(syn::Error::new(token.span(), "unsupported macro expansion")),
            },
            token => {
                spacing.set_after(token.span(), false);
                token.into()
            }
        };
        output.extend(generated);
    }
    Ok(output)
}

impl Definition {
    pub(super) fn qualify_inner_macros(&mut self) {
        for arm in &mut self.0 {
            let mut output = Group::new(
                arm.output.delimiter(),
                qualify_inner_macros(arm.output.stream()),
            );
            output.set_span(arm.output.span());
            arm.output = output;
        }
    }

    pub(super) fn expand(
        &self,
        call: &syn::Macro,
        owner: syn::Ident,
        spacing: &mut Spacing,
    ) -> syn::Result<TokenStream> {
        let input = call.tokens.clone().into_iter().collect::<Vec<_>>();
        let mut matcher = Matcher {
            remaining: 8192,
            span: call.span(),
        };
        for arm in &self.0 {
            let matches = matcher.candidates(&arm.pattern, &input, Captures::new())?;
            if let Some((_, captures)) = matches.into_iter().find(|(len, _)| *len == input.len()) {
                let close: Span = call.delimiter.span().close();
                spacing.remember_input(call.tokens.clone(), close);
                return transcribe(&arm.output, &captures, &owner, &mut Vec::new(), spacing);
            }
        }
        Err(syn::Error::new(
            call.span(),
            "no macro_rules! arm matches this invocation",
        ))
    }
}

fn qualify_inner_macros(stream: TokenStream) -> TokenStream {
    let tokens: Vec<_> = stream.into_iter().collect();
    let mut output = TokenStream::new();
    for (index, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                let mut rebuilt =
                    Group::new(group.delimiter(), qualify_inner_macros(group.stream()));
                rebuilt.set_span(group.span());
                output.extend([TokenTree::Group(rebuilt)]);
            }
            _ => {
                if matches!(token, TokenTree::Ident(_))
                    && tokens.get(index + 1).is_some_and(|token| punct(token, '!'))
                    && matches!(tokens.get(index + 2), Some(TokenTree::Group(_)))
                    && !index
                        .checked_sub(1)
                        .is_some_and(|prev| punct(&tokens[prev], ':') || punct(&tokens[prev], '$'))
                {
                    output.extend(quote::quote_spanned!(token.span()=> $crate::));
                }
                output.extend([token.clone()]);
            }
        }
    }
    output
}

use syn::spanned::Spanned;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repetition_matches_one_glued_punctuation_token() {
        let definition =
            syn::parse_str::<Definition>("($($part:ident)::+) => { $($part)::+ };").unwrap();
        let mut spelling = Spacing::default();
        let expand = |input: &str, spacing: &mut Spacing| {
            definition.expand(
                &syn::parse_str(input).unwrap(),
                syn::parse_quote!(owner),
                spacing,
            )
        };
        let expanded = expand("path!(first::second::last)", &mut spelling).unwrap();
        let actual: syn::Path = syn::parse2(expanded).unwrap();
        assert_eq!(
            actual
                .segments
                .into_iter()
                .map(|part| part.ident.to_string())
                .collect::<Vec<_>>(),
            ["first", "second", "last"]
        );
        assert!(expand("path!(first : : second)", &mut spelling).is_err());
        assert!(expand("path!(first::)", &mut spelling).is_err());
        assert!(syn::parse_str::<Definition>("($($part:ident)::?) => { () };").is_err());
    }
}
