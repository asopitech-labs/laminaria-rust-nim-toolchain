use std::collections::HashMap;

use proc_macro2::{Delimiter, Spacing as PunctSpacing, Span, TokenStream, TokenTree};

/// Source adjacency recovers rustc's JointHidden spacing, which proc_macro2
/// does not expose. Macro transcription records spacing whose original
/// neighbors may have been replaced.
#[derive(Default)]
pub(super) struct Spacing {
    after: HashMap<(String, usize), bool>,
}

impl Spacing {
    pub(super) fn set_after(&mut self, span: Span, joint: bool) {
        if !span.byte_range().is_empty() {
            self.after.insert(key(span), joint);
        }
    }

    pub(super) fn joint(&self, left: Span, right: Span) -> bool {
        self.after
            .get(&key(left))
            .copied()
            .unwrap_or_else(|| adjacent(left, right))
    }

    pub(super) fn remember_input(&mut self, stream: TokenStream, close: Span) {
        let mut tokens = stream.into_iter().peekable();
        while let Some(token) = tokens.next() {
            let left = token.span();
            if !left.byte_range().is_empty() {
                let right = tokens.peek().map_or(close, TokenTree::span);
                self.after
                    .entry(key(left))
                    .or_insert_with(|| adjacent(left, right));
            }
            if let TokenTree::Group(group) = token {
                self.remember_input(group.stream(), group.span_close());
            }
        }
    }

    pub(super) fn render(&self, stream: TokenStream) -> String {
        let mut output = String::new();
        self.print(stream, &mut output);
        output
    }

    fn print(&self, stream: TokenStream, output: &mut String) {
        let tokens: Vec<_> = stream.into_iter().collect();
        let mut previous: Option<(&[TokenTree], Span)> = None;
        let mut rest = tokens.as_slice();
        while !rest.is_empty() {
            let (token, next) = rest.split_at(token_len(rest, adjacent));
            let first = &token[0];
            if let Some((last, end)) = previous {
                if !self.joint(end, first.span()) && space_between(last, token) {
                    output.push(' ');
                }
            }
            if let TokenTree::Group(group) = first {
                let inner = group.stream();
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::None => ("", ""),
                };
                let pad = group.delimiter() == Delimiter::Brace
                    && inner
                        .clone()
                        .into_iter()
                        .next()
                        .is_some_and(|first| !self.joint(group.span_open(), first.span()));
                output.push_str(open);
                if pad {
                    output.push(' ');
                }
                self.print(inner, output);
                if pad {
                    output.push(' ');
                }
                output.push_str(close);
            } else {
                for tree in token {
                    output.push_str(&tree.to_string());
                }
            }
            previous = Some((token, token.last().unwrap().span()));
            rest = next;
        }
    }
}

fn key(span: Span) -> (String, usize) {
    (span.file(), span.byte_range().end)
}

fn adjacent(left: Span, right: Span) -> bool {
    let start = left.byte_range();
    let end = right.byte_range();
    !start.is_empty() && !end.is_empty() && start.end == end.start && left.join(right).is_some()
}

// proc_macro2 splits punctuation that rustc's lexer glues before pretty
// printing. Treat those pieces as one token when applying spacing rules.
pub(super) fn token_len(tokens: &[TokenTree], adjacent: impl Fn(Span, Span) -> bool) -> usize {
    let [TokenTree::Punct(first), second, ..] = tokens else {
        return 1;
    };
    if first.spacing() != PunctSpacing::Joint || !adjacent(first.span(), second.span()) {
        return 1;
    }
    let TokenTree::Punct(second) = second else {
        return if first.as_char() == '\'' && matches!(second, TokenTree::Ident(_)) {
            2
        } else {
            1
        };
    };
    let pair = (first.as_char(), second.as_char());
    if matches!(pair, ('<', '<') | ('>', '>') | ('.', '.'))
        && second.spacing() == PunctSpacing::Joint
        && matches!(tokens.get(2), Some(TokenTree::Punct(third))
            if adjacent(second.span(), third.span())
                && (third.as_char() == '=' || (pair == ('.', '.') && third.as_char() == '.')))
    {
        return 3;
    }
    match pair {
        ('=' | '!' | '<' | '>' | '+' | '-' | '*' | '/' | '%' | '^' | '&' | '|', '=')
        | ('=' | '-', '>')
        | ('<', '<' | '-')
        | ('>', '>')
        | ('&', '&')
        | ('|', '|')
        | ('.', '.')
        | (':', ':') => 2,
        _ => 1,
    }
}

// rustc_ast_pretty::pprust::state::space_between (Rust 1.92.0).
fn space_between(left: &[TokenTree], right: &[TokenTree]) -> bool {
    let punct = |trees: &[TokenTree]| match trees {
        [TokenTree::Punct(punct)] => Some(punct.as_char()),
        _ => None,
    };
    let is_punct =
        |trees: &[TokenTree]| matches!(&trees[0], TokenTree::Punct(p) if p.as_char() != '\'');
    let paren = matches!(&right[0], TokenTree::Group(group)
        if group.delimiter() == Delimiter::Parenthesis);
    let bracket = matches!(&right[0], TokenTree::Group(group)
        if group.delimiter() == Delimiter::Bracket);
    if (punct(left) == Some('.') && !is_punct(right))
        || (!is_punct(left) && matches!(punct(right), Some(',' | ';' | '.')))
        || (punct(left) == Some('$') && matches!(&right[0], TokenTree::Ident(_)))
        || (punct(left) == Some('#') && bracket)
    {
        return false;
    }
    if let [TokenTree::Ident(ident)] = left {
        if paren || punct(right) == Some('!') {
            let name = ident.to_string();
            // Use syn's identifier classification for the ordinary keywords.
            let ordinary = syn::parse2::<syn::Ident>(left[0].clone().into()).is_ok()
                && !matches!(name.as_str(), "gen" | "try");
            return !(ordinary || paren && matches!(name.as_str(), "fn" | "Self" | "pub"));
        }
    }
    true
}
