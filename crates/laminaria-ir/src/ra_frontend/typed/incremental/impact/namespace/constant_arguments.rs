//! Check the source inputs of the native constant-argument projection.
use std::collections::{BTreeMap, BTreeSet};

use ra_ap_syntax::{
    ast::{self, HasArgList, HasName},
    AstNode, SyntaxToken, TextRange, TextSize,
};

use super::{matches_old_tokens, CachedItem};
use crate::ra_frontend::canonical_identifier;
use crate::types::{Expr, IntWidth};

#[derive(Clone, Copy)]
pub(in super::super) struct Argument {
    pub width: Option<IntWidth>,
    pub value: u128,
}

pub(super) fn argument(call: &ast::CallExpr) -> Option<(TextRange, Argument)> {
    let mut args = call.arg_list()?.args();
    let ast::Expr::Literal(literal) = args.next()? else {
        return None;
    };
    if args.next().is_some() {
        return None;
    }
    let ast::LiteralKind::IntNumber(number) = literal.kind() else {
        return None;
    };
    let width = match number.suffix() {
        Some(suffix) => Some(IntWidth::from_name(suffix)?),
        None => None,
    };
    Some((
        literal.syntax().text_range(),
        Argument {
            width,
            value: number.value().ok()?,
        },
    ))
}

pub(super) fn caller_arguments(
    old: &CachedItem,
    source: &ast::Fn,
    arguments: BTreeMap<String, Vec<(TextRange, Argument)>>,
) -> BTreeMap<String, Vec<Argument>> {
    let mut verified = BTreeMap::new();
    for (target, edits) in arguments {
        if rewritten_tokens(old, source, |token| {
            (!edits
                .iter()
                .any(|(span, _)| span.contains_range(token.text_range())))
            .then(|| token.text().to_owned())
        }) {
            verified.insert(
                target,
                edits.into_iter().map(|(_, argument)| argument).collect(),
            );
        }
    }
    verified
}

pub(super) fn lifted_literal(
    old: &CachedItem,
    source: &ast::Fn,
    param: &ast::Param,
    width: IntWidth,
) -> Option<i64> {
    let ast::Pat::IdentPat(pattern) = param.pat()? else {
        return None;
    };
    if pattern.mut_token().is_some() || pattern.ref_token().is_some() || pattern.pat().is_some() {
        return None;
    }
    let name = pattern.name()?;
    let name = canonical_identifier(name.text());
    let block = source.body()?;
    if block.syntax().descendants().any(|node| {
        ast::Item::can_cast(node.kind())
            || ast::Attr::can_cast(node.kind())
            || ast::MacroCall::can_cast(node.kind())
            || ast::IdentPat::cast(node)
                .and_then(|pat| pat.name())
                .is_some_and(|binding| canonical_identifier(binding.text()) == name)
    }) {
        return None;
    }
    let references: BTreeSet<TextSize> = block
        .syntax()
        .descendants()
        .filter_map(ast::PathExpr::cast)
        .filter_map(|expr| {
            let path = expr.path()?;
            if path.qualifier().is_some() {
                return None;
            }
            let reference = path.segment()?.name_ref()?;
            (canonical_identifier(reference.text()) == name)
                .then(|| reference.syntax().text_range().start())
        })
        .collect();
    if references.is_empty() {
        return None;
    }
    let mut integers = BTreeSet::new();
    let mut observes_places = false;
    old.body.body.walk_exprs(&mut |expr| match expr {
        Expr::IntLit(value, found, _) if *found == width && *value >= 0 => {
            integers.insert(*value);
        }
        Expr::Borrow(..) | Expr::Assign(..) | Expr::Deref(..) => observes_places = true,
        _ => {}
    });
    if observes_places {
        return None;
    }
    let parameter = param.syntax().text_range();
    integers.into_iter().find(|value| {
        let literal = value.to_string();
        rewritten_tokens(old, source, |token| {
            if parameter.contains_range(token.text_range()) {
                None
            } else if references.contains(&token.text_range().start()) {
                Some(literal.clone())
            } else {
                Some(token.text().to_owned())
            }
        })
    })
}

pub(super) fn rewritten_tokens(
    old: &CachedItem,
    source: &ast::Fn,
    edit: impl FnMut(SyntaxToken) -> Option<String>,
) -> bool {
    let tokens = source
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia())
        .filter_map(edit)
        .collect::<Vec<_>>();
    matches_old_tokens(
        old,
        super::super::hash(serde_json::to_vec(&tokens).expect("source tokens are serializable")),
    )
}
