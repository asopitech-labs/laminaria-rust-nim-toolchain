//! Reproject unchanged typed tail expressions with new scalar operands.
use ra_ap_syntax::{ast, AstNode};
use serde::{Deserialize, Serialize};

use super::incremental::{hash, position};
use super::reads::{source_tokens, Fingerprint};
use crate::types::{Expr, FnFact, IntWidth, SourceSpan, ValueType};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LiteralStamp {
    shape: Fingerprint,
    slots: Vec<(usize, usize)>,
    values: Vec<(SourceSpan, i32)>,
    pub tokens: Fingerprint,
}

impl LiteralStamp {
    pub(super) fn capture(text: &str, function: &ast::Fn, block: &ast::BlockExpr) -> Option<Self> {
        if function.ret_type()?.ty()?.syntax().text() != "i32" {
            return None;
        }
        let body_start = usize::from(block.syntax().text_range().start());
        let mut shape = block.syntax().text().to_string().into_bytes();
        let mut slots = Vec::new();
        let mut values = Vec::new();
        let mut pending = vec![block.tail_expr()?];
        while let Some(expr) = pending.pop() {
            match expr {
                ast::Expr::BlockExpr(block) if block.modifier().is_none() => {
                    pending.extend(block.tail_expr())
                }
                ast::Expr::IfExpr(branch) => {
                    if let Some(alternative) = branch.else_branch() {
                        pending.push(match alternative {
                            ast::ElseBranch::Block(block) => ast::Expr::BlockExpr(block),
                            ast::ElseBranch::IfExpr(branch) => ast::Expr::IfExpr(branch),
                        });
                    }
                    pending.extend(branch.then_branch().and_then(|block| block.tail_expr()));
                }
                ast::Expr::Literal(literal) => {
                    let range = literal.syntax().text_range();
                    let from = usize::from(range.start());
                    let to = usize::from(range.end());
                    let original = text.get(from..to)?;
                    if original.is_empty() || !original.bytes().all(|byte| byte.is_ascii_digit()) {
                        continue;
                    }
                    let value: i32 = original.parse().ok()?;
                    let slot = (from - body_start, to - body_start);
                    shape[slot.0..slot.1].fill(b'#');
                    slots.push(slot);
                    values.push((
                        SourceSpan {
                            start: position(text, from).ok()?,
                            end: position(text, to).ok()?,
                        },
                        value,
                    ));
                }
                _ => {}
            }
        }
        if slots.is_empty() {
            return None;
        }
        Some(Self {
            shape: hash(shape),
            slots,
            values,
            tokens: hash(source_tokens(function.syntax()).ok()?),
        })
    }

    pub(super) fn apply(&self, old: &Self, body: &mut FnFact) -> bool {
        if body.return_type != ValueType::I32 || self.shape != old.shape || self.slots != old.slots
        {
            return false;
        }
        let edits = self
            .values
            .iter()
            .zip(&old.values)
            .filter_map(|(&(span, next), &(_, prev))| {
                (next != prev).then_some((span.start, (span.end, prev, next)))
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        if edits.is_empty() {
            return false;
        }
        let source = &body.provenance.source_file;
        let mut consumed = std::collections::BTreeSet::new();
        let mut valid = true;
        body.body.walk_exprs_mut(&mut |expression| {
            let Expr::IntLit(value, IntWidth::I32, span) = expression else {
                return;
            };
            match edits.get(&span.span.start) {
                Some(&(end, previous, next)) if span.source_file == *source => {
                    if span.span.end == end
                        && *value == i64::from(previous)
                        && consumed.insert(span.span.start)
                    {
                        *value = i64::from(next);
                    } else {
                        valid = false;
                    }
                }
                _ => {}
            }
        });
        valid && consumed.len() == edits.len()
    }
}
