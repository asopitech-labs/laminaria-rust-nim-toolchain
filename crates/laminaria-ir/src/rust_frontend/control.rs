use super::*;
use crate::types::IntOp;

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

pub(super) fn local(id: LocalId, p: &Provenance) -> Expr {
    Expr::Local(id, p.clone())
}

pub(super) fn bind(local: LocalId, value: Expr, body: Expr, p: &Provenance) -> Expr {
    Expr::Let {
        local,
        value: Box::new(value),
        body: Box::new(body),
        provenance: p.clone(),
    }
}

pub(super) fn evaluate(expr: Expr, body: Stmt, p: &Provenance) -> Stmt {
    Stmt::Eval {
        expr,
        body: Box::new(body),
        provenance: p.clone(),
    }
}

pub(super) struct Cursor {
    pub(super) item: LocalId,
    cursor: LocalId,
    end: LocalId,
    more: Option<LocalId>,
    width: IntWidth,
}

impl Cursor {
    pub(super) fn new(
        initial: Expr,
        bound: Expr,
        width: IntWidth,
        inclusive: bool,
        bindings: &mut Vec<(LocalId, Expr)>,
        ctx: &mut Ctx,
        p: &Provenance,
    ) -> Self {
        let cursor = Self {
            item: ctx.fresh_local(),
            cursor: ctx.fresh_local(),
            end: ctx.fresh_local(),
            more: inclusive.then(|| ctx.fresh_local()),
            width,
        };
        bindings.extend([(cursor.cursor, initial), (cursor.end, bound)]);
        if let Some(more) = cursor.more {
            bindings.push((more, cursor.compare(IntOp::Le, cursor.cursor, p)));
        }
        cursor
    }

    fn compare(&self, op: IntOp, at: LocalId, p: &Provenance) -> Expr {
        Expr::IntBinary(
            op,
            Box::new(local(at, p)),
            Box::new(local(self.end, p)),
            p.clone(),
        )
    }

    pub(super) fn lower(self, mut body: Stmt, p: &Provenance) -> Expr {
        let one = if self.width.bits() == 128 {
            Expr::WideIntLit(crate::types::WideInteger::new(1), self.width, p.clone())
        } else {
            Expr::IntLit(1, self.width, p.clone())
        };
        let next = Expr::WrappingAdd(Box::new(local(self.item, p)), Box::new(one), p.clone());
        // Advance before the body so filtering and continue paths advance once.
        // An inclusive upper endpoint can wrap, so remember completion separately.
        body = evaluate(
            Expr::Assign(Box::new(local(self.cursor, p)), Box::new(next), p.clone()),
            body,
            p,
        );
        if let Some(more) = self.more {
            body = evaluate(
                Expr::Assign(
                    Box::new(local(more, p)),
                    Box::new(self.compare(IntOp::Lt, self.item, p)),
                    p.clone(),
                ),
                body,
                p,
            );
        }
        let condition = self.more.map_or_else(
            || self.compare(IntOp::Lt, self.cursor, p),
            |id| local(id, p),
        );
        Expr::Loop {
            condition: Some(Box::new(condition)),
            body: Box::new(Stmt::Let {
                local: self.item,
                value: local(self.cursor, p),
                body: Box::new(body),
                provenance: p.clone(),
            }),
            result: ValueType::Unit,
            provenance: p.clone(),
        }
    }
}

pub(super) fn range_bounds(
    range: &syn::ExprRange,
    ctx: &mut Ctx,
) -> Result<(Expr, Expr, IntWidth, bool)> {
    let span = range.span();
    let (Some(start), Some(stop)) = (&range.start, &range.end) else {
        return Err(vec![unsupported("open-ended integer range", span)]);
    };
    let (first, last) =
        if generics::unsuffixed_integer(start) && !generics::unsuffixed_integer(stop) {
            let last = lower_expr(stop, ctx, None)?;
            let ty = ctx.type_of(&last, stop.span())?;
            (lower_expr(start, ctx, Some(&ty))?, last)
        } else {
            let first = lower_expr(start, ctx, None)?;
            let ty = ctx.type_of(&first, start.span())?;
            (first, lower_expr(stop, ctx, Some(&ty))?)
        };
    let ty = ctx.type_of(&first, start.span())?;
    ctx.require_type(&ty, &last, stop.span())?;
    let width = ty
        .integer()
        .ok_or_else(|| vec![unsupported("non-integer range", span)])?;
    Ok((
        first,
        last,
        width,
        matches!(range.limits, syn::RangeLimits::Closed(_)),
    ))
}

pub(super) fn for_loop(expr: &syn::ExprForLoop, ctx: &mut Ctx) -> Result<Expr> {
    let span = expr.span();
    let p = ctx.prov(span);
    if expr.label.is_some() {
        return Err(vec![unsupported("labeled for loop", span)]);
    }
    let mut bindings = Vec::new();
    let (cursor, item, item_ty, origin) = match ungroup(&expr.expr) {
        SynExpr::Range(range) => {
            let (initial, bound, width, inclusive) = range_bounds(range, ctx)?;
            let cursor = Cursor::new(initial, bound, width, inclusive, &mut bindings, ctx, &p);
            let item = local(cursor.item, &p);
            (cursor, item, width.into(), None)
        }
        iterable => {
            let value = lower_expr(iterable, ctx, None)?;
            let ty = ctx.type_of(&value, iterable.span())?;
            let (element, mutable) = match &ty {
                ValueType::Slice(element, mutable) => (element.as_ref().clone(), *mutable),
                ValueType::Ref { target, mutable } if target.element().is_some() => {
                    (target.element().unwrap().clone(), *mutable)
                }
                _ => {
                    return Err(vec![unsupported(
                        "for iterable outside integer ranges and borrowed collections",
                        span,
                    )])
                }
            };
            let origin = ctx.type_parameter(&value).map(str::to_owned);
            let base = ctx.fresh_local();
            bindings.push((base, value));
            let cursor = collection_cursor(base, &mut bindings, ctx, &p);
            let item = Expr::Collection(
                CollectionOp::Index,
                vec![local(base, &p), local(cursor.item, &p)],
                p.clone(),
            );
            (
                cursor,
                Expr::Borrow(Box::new(item), mutable, p.clone()),
                ValueType::reference(element, mutable),
                origin,
            )
        }
    };
    let mut prefixes = Vec::new();
    lower_binding(
        &expr.pat,
        item,
        item_ty,
        origin,
        &mut prefixes,
        &mut BTreeSet::new(),
        ctx,
    )?;
    ctx.loops.push(LoopContext {
        conditional: true,
        result: Some(ValueType::Unit),
    });
    let body = lower_block(&expr.body, ctx, BlockEnd::Branch);
    ctx.loops.pop();
    let body = finish_prefixes(body?, prefixes, ctx);
    Ok(bindings
        .into_iter()
        .rev()
        .fold(cursor.lower(body, &p), |body, (id, value)| {
            bind(id, value, body, &p)
        }))
}

pub(super) fn collection_cursor(
    base: LocalId,
    bindings: &mut Vec<(LocalId, Expr)>,
    ctx: &mut Ctx,
    p: &Provenance,
) -> Cursor {
    Cursor::new(
        Expr::IntLit(0, IntWidth::Usize, p.clone()),
        Expr::Collection(CollectionOp::Len, vec![local(base, p)], p.clone()),
        IntWidth::Usize,
        false,
        bindings,
        ctx,
        p,
    )
}

pub(super) fn ungroup(mut expr: &SynExpr) -> &SynExpr {
    loop {
        expr = match expr {
            SynExpr::Paren(expr) => &expr.expr,
            SynExpr::Group(expr) => &expr.expr,
            _ => return expr,
        };
    }
}

pub(super) fn closure(expr: &SynExpr) -> Option<&syn::ExprClosure> {
    match ungroup(expr) {
        SynExpr::Closure(closure) => Some(closure),
        _ => None,
    }
}

#[derive(Default)]
struct CaptureUses {
    used: Vec<String>,
    seen: BTreeSet<String>,
    shadowed: BTreeSet<String>,
    propagation: bool,
}

impl CaptureUses {
    fn shadow(&mut self, pat: &Pat) {
        struct Bindings<'a>(&'a mut BTreeSet<String>);
        impl<'ast> Visit<'ast> for Bindings<'_> {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.0.insert(pat.ident.to_string());
                syn::visit::visit_pat_ident(self, pat);
            }
        }
        Bindings(&mut self.shadowed).visit_pat(pat);
    }
}

impl<'ast> Visit<'ast> for CaptureUses {
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.qself.is_none() {
            if let Some(name) = path.path.get_ident().map(ToString::to_string) {
                if !self.shadowed.contains(&name) && self.seen.insert(name.clone()) {
                    self.used.push(name);
                }
            }
        }
    }

    fn visit_expr_try(&mut self, _: &'ast syn::ExprTry) {
        self.propagation = true;
    }

    fn visit_block(&mut self, block: &'ast Block) {
        let outer = self.shadowed.clone();
        for stmt in &block.stmts {
            self.visit_stmt(stmt);
            if let SynStmt::Local(local) = stmt {
                self.shadow(&local.pat);
            }
        }
        self.shadowed = outer;
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let outer = self.shadowed.clone();
        self.shadow(&arm.pat);
        syn::visit::visit_arm(self, arm);
        self.shadowed = outer;
    }

    fn visit_expr_for_loop(&mut self, expr: &'ast syn::ExprForLoop) {
        self.visit_expr(&expr.expr);
        let outer = self.shadowed.clone();
        self.shadow(&expr.pat);
        self.visit_block(&expr.body);
        self.shadowed = outer;
    }

    fn visit_expr_closure(&mut self, expr: &'ast syn::ExprClosure) {
        let outer = self.shadowed.clone();
        for pat in &expr.inputs {
            self.shadow(pat);
        }
        self.visit_expr(&expr.body);
        self.shadowed = outer;
    }
}

pub(super) struct ClosureBody {
    pub(super) captures: Vec<(LocalId, Expr)>,
    pub(super) body: Expr,
    pub(super) ty: ValueType,
}

pub(super) fn lower_closure(
    closure: &syn::ExprClosure,
    params: &[(LocalId, ValueType)],
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Result<ClosureBody> {
    let span = closure.span();
    let p = ctx.prov(span);
    if closure.asyncness.is_some()
        || closure.constness.is_some()
        || closure.movability.is_some()
        || closure.lifetimes.is_some()
        || closure.inputs.len() != params.len()
    {
        return Err(vec![unsupported_shape(
            "unsupported closure form or wrong closure arity",
            span,
        )]);
    }
    let mut uses = CaptureUses::default();
    uses.visit_expr_closure(closure);
    if uses.propagation {
        return Err(vec![unsupported("'?' inside a closure", span)]);
    }
    let annotated = match &closure.output {
        ReturnType::Default => None,
        ReturnType::Type(_, ty) => Some(lower_type(ty, ctx.names)?),
    };
    let result_hint = annotated.as_ref().or(expected);
    let mut captures = Vec::new();
    let mut scope = Vec::new();
    if closure.capture.is_some() {
        for name in uses.used {
            let (source, writable, origin) = if let Some(id) = ctx.locals.get(&name).copied() {
                (
                    local(id, &p),
                    ctx.mutable_locals.contains(&id),
                    ctx.local_origins.get(&id).cloned(),
                )
            } else if let Some(index) = ctx.params.get(&name).copied() {
                (
                    Expr::Param(index, p.clone()),
                    ctx.mutable_params.contains(&index),
                    ctx.param_origins.get(&index).cloned(),
                )
            } else {
                continue;
            };
            let ty = ctx.type_of(&source, span)?;
            let id = ctx.fresh_local();
            let old = ctx.locals.insert(name.clone(), id);
            scope.push((name, id, old));
            ctx.types.locals.insert(id, ty);
            if writable {
                ctx.mutable_locals.insert(id);
            }
            if let Some(origin) = origin {
                ctx.local_origins.insert(id, origin);
            }
            captures.push((id, source));
        }
    }
    let mut inputs = Vec::new();
    let mut seen = BTreeSet::new();
    for (input, (id, ty)) in closure.inputs.iter().zip(params) {
        let pat = if let Pat::Type(typed) = input {
            let declared = lower_type(&typed.ty, ctx.names)?;
            if declared != *ty {
                return Err(vec![unsupported_shape(
                    format!("closure parameter type {declared:?} does not match {ty:?}"),
                    input.span(),
                )]);
            }
            typed.pat.as_ref()
        } else {
            input
        };
        ctx.types.locals.insert(*id, ty.clone());
        let origin = ctx.local_origins.get(id).cloned();
        closure_pattern(pat, local(*id, &p), ty, origin, &mut inputs, &mut seen, ctx)?;
    }
    let outer_loops = std::mem::take(&mut ctx.loops);
    let outer_return = std::mem::replace(&mut ctx.function_return, false);
    let body = lower_expr(&closure.body, ctx, result_hint);
    ctx.function_return = outer_return;
    ctx.loops = outer_loops;
    let body = body?;
    let ty = ctx.type_of(&body, span)?;
    if let Some(expected) = result_hint {
        ctx.require_type(expected, &body, span)?;
    }
    let body = finish_prefixes(Stmt::Return(body, p), inputs, ctx);
    let body = value_block(body, ctx, span)?;
    for (name, id, old) in scope.into_iter().rev() {
        ctx.restore_local(name, id, old);
    }
    for (id, _) in params {
        ctx.types.locals.remove(id);
    }
    Ok(ClosureBody { captures, body, ty })
}

fn closure_pattern(
    pat: &Pat,
    value: Expr,
    ty: &ValueType,
    origin: Option<String>,
    prefixes: &mut Vec<Prefix>,
    seen: &mut BTreeSet<String>,
    ctx: &mut Ctx,
) -> Result<()> {
    let p = ctx.prov(pat.span());
    match (pat, ty) {
        (Pat::Wild(_), _) => Ok(()),
        (Pat::Paren(pat), _) => closure_pattern(&pat.pat, value, ty, origin, prefixes, seen, ctx),
        (Pat::Reference(pat), ValueType::Ref { target, mutable })
            if pat.mutability.is_some() == *mutable =>
        {
            closure_pattern(
                &pat.pat,
                Expr::Deref(Box::new(value), p),
                target,
                origin,
                prefixes,
                seen,
                ctx,
            )
        }
        (Pat::Tuple(pat), ValueType::Tuple(fields)) => {
            if fields.len() != pat.elems.len() {
                return Err(vec![unsupported_shape(
                    "closure tuple pattern arity mismatch",
                    pat.span(),
                )]);
            }
            for (index, (pat, ty)) in pat.elems.iter().zip(fields).enumerate() {
                let field = Expr::TupleField(Box::new(value.clone()), index, p.clone());
                closure_pattern(pat, field, ty, None, prefixes, seen, ctx)?;
            }
            Ok(())
        }
        (Pat::Tuple(pat), ValueType::Ref { target, .. })
            if matches!(target.as_ref(), ValueType::Tuple(_)) =>
        {
            let ValueType::Tuple(fields) = target.as_ref() else {
                unreachable!()
            };
            if fields.len() != pat.elems.len() {
                return Err(vec![unsupported_shape(
                    "closure tuple pattern arity mismatch",
                    pat.span(),
                )]);
            }
            let base = Expr::Deref(Box::new(value), p.clone());
            for (index, (pat, ty)) in pat.elems.iter().zip(fields).enumerate() {
                let field = Expr::TupleField(Box::new(base.clone()), index, p.clone());
                if matches!(pat, Pat::Reference(_)) {
                    closure_pattern(pat, field, ty, None, prefixes, seen, ctx)?;
                } else {
                    let borrowed = Expr::Borrow(Box::new(field), false, p.clone());
                    closure_pattern(
                        pat,
                        borrowed,
                        &ValueType::reference(ty.clone(), false),
                        None,
                        prefixes,
                        seen,
                        ctx,
                    )?;
                }
            }
            Ok(())
        }
        _ => lower_binding(pat, value, ty.clone(), origin, prefixes, seen, ctx),
    }
}

pub(super) fn closure_call(
    call: &syn::ExprCall,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let Some(closure) = closure(&call.func) else {
        return Ok(None);
    };
    if call.args.len() != closure.inputs.len() {
        return Err(vec![unsupported_shape(
            "wrong closure argument count",
            call.span(),
        )]);
    }
    let mut arguments = Vec::new();
    let mut params = Vec::new();
    for (arg, input) in call.args.iter().zip(&closure.inputs) {
        let hint = match input {
            Pat::Type(input) => Some(lower_type(&input.ty, ctx.names)?),
            _ => None,
        };
        let value = lower_expr(arg, ctx, hint.as_ref())?;
        let ty = ctx.type_of(&value, arg.span())?;
        let id = ctx.fresh_local();
        params.push((id, ty));
        arguments.push((id, value));
    }
    let ClosureBody { captures, body, .. } = lower_closure(closure, &params, expected, ctx)?;
    let p = ctx.prov(call.span());
    Ok(Some(
        captures
            .into_iter()
            .chain(arguments)
            .rev()
            .fold(body, |body, (id, value)| bind(id, value, body, &p)),
    ))
}

enum Combinator {
    Map,
    MapErr,
    AndThen,
    UnwrapOr,
    UnwrapOrElse,
}

fn combinator_kind(method: &syn::Ident, is_option: bool) -> Option<Combinator> {
    match method.to_string().as_str() {
        "map" => Some(Combinator::Map),
        "and_then" if is_option => Some(Combinator::AndThen),
        "map_err" if !is_option => Some(Combinator::MapErr),
        "unwrap_or" if is_option => Some(Combinator::UnwrapOr),
        "unwrap_or_else" => Some(Combinator::UnwrapOrElse),
        _ => None,
    }
}

pub(super) fn receiver_hint(
    call: &syn::ExprMethodCall,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Result<Option<ValueType>> {
    let (path, arg) = match ungroup(&call.receiver) {
        SynExpr::Path(path) if path.qself.is_none() => (&path.path, None),
        SynExpr::Call(receiver) if receiver.args.len() == 1 => match ungroup(&receiver.func) {
            SynExpr::Path(path) if path.qself.is_none() => (&path.path, receiver.args.first()),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    let Some((kind, tag, None)) = values::constructor_path(path, ctx.names)? else {
        return Ok(None);
    };
    let is_option = matches!(kind, values::Prelude::Option);
    let Some(op) = combinator_kind(&call.method, is_option) else {
        return Ok(None);
    };
    let fallback = call.args.first();
    let fallback_closure = fallback.and_then(closure);
    let annotated = fallback_closure
        .and_then(|closure| match closure.inputs.first() {
            Some(Pat::Type(typed)) => Some(typed.ty.as_ref()),
            _ => None,
        })
        .map(|ty| lower_type(ty, ctx.names))
        .transpose()?;
    let (mut ok, mut err) = match (&op, expected) {
        (Combinator::Map, Some(ValueType::Result(_, err))) => (annotated, Some((**err).clone())),
        (Combinator::MapErr, Some(ValueType::Result(ok, _))) => (Some((**ok).clone()), annotated),
        (Combinator::Map | Combinator::AndThen, _) => (annotated, None),
        (Combinator::MapErr, _) => (None, annotated),
        (Combinator::UnwrapOr | Combinator::UnwrapOrElse, _) => (expected.cloned(), annotated),
    };
    if is_option && tag == 0 && ok.is_none() {
        // Some can infer its payload without a hint. Avoid lowering it twice.
        return Ok(None);
    }
    let payload = if tag == 0 { &mut ok } else { &mut err };
    if payload.is_none() && !is_option {
        if let Some(arg) = arg {
            let value = lower_expr(arg, ctx, None)?;
            *payload = Some(ctx.type_of(&value, arg.span())?);
        }
    }
    if ok.is_none() {
        match op {
            Combinator::UnwrapOr if is_option => {
                if let Some(default) = fallback {
                    let value = lower_expr(default, ctx, None)?;
                    ok = Some(ctx.type_of(&value, default.span())?);
                }
            }
            Combinator::UnwrapOrElse if is_option || err.is_some() => {
                if let Some(closure) = fallback_closure {
                    let params = err
                        .as_ref()
                        .map(|ty| (ctx.fresh_local(), ty.clone()))
                        .into_iter()
                        .collect::<Vec<_>>();
                    ok = Some(lower_closure(closure, &params, None, ctx)?.ty);
                }
            }
            _ => {}
        }
    }
    Ok(if is_option {
        ok.map(|ok| ValueType::Option(Box::new(ok)))
    } else {
        ok.zip(err)
            .map(|(ok, err)| ValueType::Result(Box::new(ok), Box::new(err)))
    })
}

pub(super) fn combinator(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let (ok, err) = match ty {
        ValueType::Option(ok) => (ok.as_ref(), None),
        ValueType::Result(ok, err) => (ok.as_ref(), Some(err.as_ref())),
        _ => return Ok(None),
    };
    if call.method == "ok" && err.is_some() && call.args.is_empty() && call.turbofish.is_none() {
        let p = ctx.prov(call.span());
        let output = ValueType::option(ok.clone());
        let value = ctx.fresh_local();
        let success = MatchArm {
            pattern: MatchPattern::Variant {
                index: 0,
                fields: vec![MatchPattern::Binding(value)],
            },
            guard: None,
            body: Expr::PreludeVariant(output.clone(), 0, vec![local(value, &p)], p.clone()),
        };
        let failure = MatchArm {
            pattern: MatchPattern::Wildcard,
            guard: None,
            body: Expr::PreludeVariant(output, 1, Vec::new(), p.clone()),
        };
        return Ok(Some(Expr::Match(
            Box::new(receiver.clone()),
            vec![success, failure],
            p,
        )));
    }
    let Some(op) = combinator_kind(&call.method, err.is_none()) else {
        return Ok(None);
    };
    let span = call.span();
    let p = ctx.prov(span);
    if call.args.len() != 1 || call.turbofish.is_some() {
        return Err(vec![unsupported_shape(
            "combinator requires one argument without turbofish",
            span,
        )]);
    }
    let arg = &call.args[0];
    let receiver_id = ctx.fresh_local();
    let ids = [ctx.fresh_local(), ctx.fresh_local()];
    let mut bindings = vec![(receiver_id, receiver.clone())];
    let (output, mapped, mapped_tag) = match op {
        Combinator::UnwrapOr => {
            let default = lower_expr(arg, ctx, Some(ok))?;
            ctx.require_type(ok, &default, arg.span())?;
            let id = ctx.fresh_local();
            bindings.push((id, default));
            (None, local(id, &p), 1)
        }
        _ => {
            let Some(closure) = closure(arg) else {
                return Err(vec![unsupported(
                    "combinator requires an inline closure",
                    arg.span(),
                )]);
            };
            let (tag, input, output_hint) = match op {
                Combinator::Map => (
                    0,
                    Some(ok),
                    match expected {
                        Some(ValueType::Option(output) | ValueType::Result(output, _)) => {
                            Some(output.as_ref())
                        }
                        _ => None,
                    },
                ),
                Combinator::AndThen => (0, Some(ok), expected),
                Combinator::MapErr => (
                    1,
                    err,
                    match expected {
                        Some(ValueType::Result(_, output)) => Some(output.as_ref()),
                        _ => None,
                    },
                ),
                Combinator::UnwrapOrElse => (1, err, Some(ok)),
                Combinator::UnwrapOr => unreachable!(),
            };
            let params = input
                .map(|ty| (ids[tag], ty.clone()))
                .into_iter()
                .collect::<Vec<_>>();
            let lowered = lower_closure(closure, &params, output_hint, ctx)?;
            bindings.extend(lowered.captures);
            let output = match op {
                Combinator::Map => Some(match err {
                    Some(err) => ValueType::Result(Box::new(lowered.ty), Box::new(err.clone())),
                    None => ValueType::Option(Box::new(lowered.ty)),
                }),
                Combinator::AndThen if matches!(lowered.ty, ValueType::Option(_)) => {
                    Some(lowered.ty)
                }
                Combinator::AndThen => {
                    return Err(vec![unsupported_shape(
                        "and_then callback must return Option",
                        arg.span(),
                    )])
                }
                Combinator::MapErr => Some(ValueType::Result(
                    Box::new(ok.clone()),
                    Box::new(lowered.ty),
                )),
                _ => None,
            };
            (output, lowered.body, tag)
        }
    };
    let arms = (0..2)
        .map(|index| {
            let payload = (index == 0 || err.is_some()).then_some(ids[index]);
            let body = if index == mapped_tag {
                Some(mapped.clone())
            } else {
                payload.map(|id| local(id, &p))
            };
            let body = if matches!(op, Combinator::AndThen) && index == 0 {
                body.unwrap()
            } else if let Some(output) = &output {
                Expr::PreludeVariant(output.clone(), index, body.into_iter().collect(), p.clone())
            } else {
                body.unwrap()
            };
            MatchArm {
                pattern: MatchPattern::Variant {
                    index,
                    fields: payload.into_iter().map(MatchPattern::Binding).collect(),
                },
                guard: None,
                body,
            }
        })
        .collect();
    let matched = Expr::Match(Box::new(local(receiver_id, &p)), arms, p.clone());
    let result = bindings
        .into_iter()
        .rev()
        .fold(matched, |body, (id, value)| bind(id, value, body, &p));
    ctx.type_of(&result, span)?;
    Ok(Some(result))
}
