use super::*;
use crate::types::ConstantValue;
use quote::ToTokens;
use syn::parse::Parser;

type Result<T> = std::result::Result<T, Vec<LoweringError>>;
type Bindings = BTreeMap<String, (ValueType, bool, LocalId)>;

pub(super) fn expand_matches(call: &syn::Macro) -> syn::Result<proc_macro2::TokenStream> {
    let parse = |input: syn::parse::ParseStream<'_>| {
        let value: SynExpr = input.parse()?;
        input.parse::<syn::Token![,]>()?;
        let pattern = Pat::parse_multi_with_leading_vert(input)?;
        let guard = if input.peek(syn::Token![if]) {
            input.parse::<syn::Token![if]>()?;
            let expr: SynExpr = input.parse()?;
            quote::quote!(if #expr)
        } else {
            proc_macro2::TokenStream::new()
        };
        if input.peek(syn::Token![,]) {
            input.parse::<syn::Token![,]>()?;
        }
        Ok(
            quote::quote_spanned!(call.span()=> match #value { #pattern #guard => true, _ => false }),
        )
    };
    parse.parse2(call.tokens.clone())
}

fn pattern(
    pat: &Pat,
    ty: &ValueType,
    ctx: &mut Ctx,
    bindings: &mut Bindings,
) -> Result<MatchPattern> {
    let span = pat.span();
    let invalid = |detail| vec![unsupported_shape(detail, span)];
    let mut fields = |patterns: &syn::punctuated::Punctuated<Pat, syn::Token![,]>,
                      types: &[ValueType]| {
        if patterns.len() != types.len() {
            return Err(invalid("wrong pattern shape"));
        }
        patterns
            .iter()
            .zip(types)
            .map(|(pat, ty)| pattern(pat, ty, ctx, bindings))
            .collect()
    };
    match pat {
        Pat::Wild(_) => Ok(MatchPattern::Wildcard),
        Pat::Paren(pat) => pattern(&pat.pat, ty, ctx, bindings),
        Pat::Or(pat) => {
            let mut alternatives = Vec::new();
            let mut common: Option<Bindings> = None;
            for case in &pat.cases {
                let mut names = BTreeMap::new();
                let mut alternative = pattern(case, ty, ctx, &mut names)?;
                if let Some(common) = &common {
                    if names.len() != common.len()
                        || names.iter().any(|(name, (ty, mutable, _))| {
                            !common
                                .get(name)
                                .is_some_and(|(other, mode, _)| ty == other && mutable == mode)
                        })
                    {
                        return Err(invalid("OR alternatives must bind the same names with the same types and modes"));
                    }
                    let ids = names
                        .iter()
                        .map(|(name, (_, _, id))| (*id, common[name].2))
                        .collect::<BTreeMap<_, _>>();
                    alternative.visit_bindings(&mut |id| *id = ids[id]);
                } else {
                    common = Some(names);
                }
                alternatives.push(alternative);
            }
            for (name, binding) in common.unwrap_or_default() {
                if bindings.insert(name, binding).is_some() {
                    return Err(invalid("duplicate match binding"));
                }
            }
            Ok(MatchPattern::Or(alternatives))
        }
        Pat::Lit(lit) => {
            let value = declarations::evaluate(&SynExpr::Lit(lit.clone()), ctx.names, Some(ty))?;
            Ok(MatchPattern::Literal(value))
        }
        Pat::Tuple(pat) => match ty {
            ValueType::Unit => Ok(MatchPattern::Product(fields(&pat.elems, &[])?)),
            ValueType::Tuple(types) => Ok(MatchPattern::Product(fields(&pat.elems, types)?)),
            _ => Err(invalid("tuple pattern requires a tuple")),
        },
        Pat::Struct(pat) if pat.qself.is_none() && matches!(ty, ValueType::Enum(_)) => {
            let (owner, index, variant) = variant_path(&path_name(&pat.path)?, ctx, span)?;
            if *ty != ValueType::Enum(owner) {
                return Err(invalid("enum pattern type mismatch"));
            }
            let names = variant
                .field_names
                .ok_or_else(|| invalid("expected a record variant"))?;
            let mut slots = vec![MatchPattern::Wildcard; names.len()];
            let mut selected = BTreeSet::new();
            for field in &pat.fields {
                let name = field.member.to_token_stream().to_string();
                let field_index = names
                    .iter()
                    .position(|field| *field == name)
                    .ok_or_else(|| invalid("unknown enum pattern field"))?;
                if !selected.insert(field_index) {
                    return Err(invalid("duplicate enum pattern field"));
                }
                slots[field_index] =
                    pattern(&field.pat, &variant.payload[field_index], ctx, bindings)?;
            }
            if pat.rest.is_none() && selected.len() != names.len() {
                return Err(invalid("missing fields in enum pattern"));
            }
            Ok(MatchPattern::Variant {
                index,
                fields: slots,
            })
        }
        Pat::Struct(pat) if pat.qself.is_none() => {
            let (arity, fields) = named_fields(pat, ty, ctx)?;
            let mut slots = vec![MatchPattern::Wildcard; arity];
            for (index, field, ty) in fields {
                slots[index] = pattern(&field.pat, &ty, ctx, bindings)?;
            }
            Ok(MatchPattern::Product(slots))
        }
        Pat::Path(path) if path.qself.is_none() => variant(&path.path, None, ty, ctx, bindings),
        Pat::TupleStruct(pat) if pat.qself.is_none() => {
            variant(&pat.path, Some(&pat.elems), ty, ctx, bindings)
        }
        Pat::Ident(pat)
            if matches!(ty, ValueType::Option(_))
                && pat.ident == "None"
                && pat.by_ref.is_none()
                && pat.mutability.is_none()
                && pat.subpat.is_none() =>
        {
            variant(&syn::Path::from(pat.ident.clone()), None, ty, ctx, bindings)
        }
        Pat::Ident(ident) => {
            let name = binding_name(pat)?;
            if ident.mutability.is_none() {
                let path = syn::Path::from(ident.ident.clone());
                if *ty == ValueType::Ordering
                    && library::ordering_variant(&path, ctx.names).is_some()
                    || *ty == ValueType::IoErrorKind && io::error_kind(&path, ctx.names).is_some()
                {
                    return variant(&path, None, ty, ctx, bindings);
                }
                if ctx.names.ty(&name, span).is_ok_and(|ty| {
                    ty.named().is_some_and(|id| {
                        ctx.names.constructors.get(id) == Some(&StructConstructor::Unit)
                    })
                }) {
                    return variant(&path, None, ty, ctx, bindings);
                }
            }
            let id = ctx.fresh_local();
            if bindings
                .insert(name, (ty.clone(), ident.mutability.is_some(), id))
                .is_some()
            {
                return Err(invalid("duplicate match binding"));
            }
            Ok(MatchPattern::Binding(id))
        }
        _ => Err(vec![unsupported(
            "match pattern outside the owned subset",
            span,
        )]),
    }
}

type NamedFields<'a> = (usize, Vec<(usize, &'a syn::FieldPat, ValueType)>);

pub(super) fn named_fields<'a>(
    pat: &'a syn::PatStruct,
    ty: &ValueType,
    ctx: &mut Ctx,
) -> Result<NamedFields<'a>> {
    let span = pat.span();
    let invalid = |detail| vec![unsupported_shape(detail, span)];
    let name = path_name(&pat.path)?;
    let expected = ctx.names.ty(&name, span)?;
    if expected != *ty || !matches!(ty, ValueType::Struct(_)) {
        return Err(invalid("struct pattern type mismatch"));
    }
    ctx.load_layout(ty, span)?;
    let id = ty.named().unwrap();
    let layout = &ctx.types.layouts.structs[id];
    let mut selected = BTreeSet::new();
    let mut fields = Vec::new();
    for field in &pat.fields {
        let name = field.member.to_token_stream().to_string();
        let Some((index, field_type)) = layout
            .iter()
            .enumerate()
            .find(|(_, field)| field.name == name)
        else {
            return Err(invalid("unknown field in struct pattern"));
        };
        if !selected.insert(index) || !ctx.field_is_accessible(id, field_type) {
            return Err(invalid("duplicate or private field in struct pattern"));
        }
        fields.push((index, field, field_type.ty.clone()));
    }
    if pat.rest.is_none() && selected.len() != layout.len() {
        return Err(invalid("missing fields in struct pattern"));
    }
    Ok((layout.len(), fields))
}

fn variant(
    path: &syn::Path,
    subpatterns: Option<&syn::punctuated::Punctuated<Pat, syn::Token![,]>>,
    ty: &ValueType,
    ctx: &mut Ctx,
    bindings: &mut Bindings,
) -> Result<MatchPattern> {
    let span = path.span();
    let name = path_name(path)?;
    let (index, types) = if let Some(index) = io::error_kind(path, ctx.names) {
        ctx.types
            .require(&ValueType::IoErrorKind, ty.clone())
            .map_err(|error| vec![unsupported_shape(error.to_string(), span)])?;
        (Some(index), Vec::new())
    } else if let Some(index) = library::ordering_variant(path, ctx.names) {
        if *ty != ValueType::Ordering {
            return Err(vec![unsupported_shape(
                "expected an Ordering pattern",
                span,
            )]);
        }
        (Some(index), Vec::new())
    } else if let Some(index) = values::pattern_variant(path, ty, ctx)? {
        (
            Some(index),
            ctx.types.layouts.variants(ty).unwrap()[index]
                .payload
                .clone(),
        )
    } else if name.contains("::") && matches!(ty, ValueType::Enum(_)) {
        let (owner, index, declaration) = variant_path(&name, ctx, span)?;
        if *ty != ValueType::Enum(owner.clone()) {
            return Err(vec![unsupported_shape(
                format!("expected a variant of '{ty:?}', got '{owner}'"),
                span,
            )]);
        }
        if declaration.field_names.is_some() {
            return Err(vec![unsupported_shape(
                "expected named enum pattern fields",
                span,
            )]);
        }
        (Some(index), declaration.payload)
    } else {
        let constructor = if subpatterns.is_some() {
            StructConstructor::Tuple
        } else {
            StructConstructor::Unit
        };
        let types = struct_pattern_fields(&name, ty, constructor, ctx, span)?
            .into_iter()
            .map(|field| field.ty)
            .collect();
        (None, types)
    };
    if types.len() != subpatterns.map_or(0, |pats| pats.len())
        || (index.is_some() && subpatterns.is_some() && types.is_empty())
    {
        return Err(vec![unsupported_shape("wrong pattern shape", span)]);
    }
    let fields = subpatterns
        .into_iter()
        .flatten()
        .zip(&types)
        .map(|(pat, ty)| pattern(pat, ty, ctx, bindings))
        .collect::<Result<_>>()?;
    Ok(match index {
        Some(index) => MatchPattern::Variant { index, fields },
        None => MatchPattern::Product(fields),
    })
}

fn in_pattern<T>(
    pat: &Pat,
    ty: &ValueType,
    ctx: &mut Ctx,
    lower: impl FnOnce(&mut Ctx, &BTreeSet<LocalId>) -> Result<T>,
) -> Result<(MatchPattern, T)> {
    let mut bindings = BTreeMap::new();
    let pattern = pattern(pat, ty, ctx, &mut bindings)?;
    let mut scope = Vec::new();
    for (name, (ty, mutable, id)) in bindings {
        let old = ctx.locals.insert(name.clone(), id);
        ctx.types.locals.insert(id, ty);
        if mutable {
            ctx.mutable_locals.insert(id);
        }
        scope.push((name, id, old));
    }
    let result = lower(ctx, &pattern.binding_ids());
    for (name, id, old) in scope {
        ctx.restore_local(name, id, old);
    }
    Ok((pattern, result?))
}

fn arm(pattern: MatchPattern, body: Expr) -> MatchArm {
    MatchArm {
        pattern,
        guard: None,
        body,
    }
}

pub(super) fn choose(flag: Expr, yes: Expr, no: Expr, p: Provenance) -> Expr {
    Expr::Match(
        Box::new(flag),
        vec![
            arm(MatchPattern::Literal(ConstantValue::Bool(true)), yes),
            arm(MatchPattern::Wildcard, no),
        ],
        p,
    )
}

pub(super) fn match_expr(
    expr: &syn::ExprMatch,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr> {
    let value = lower_expr(&expr.expr, ctx, None)?;
    let ty = ctx.type_of(&value, expr.expr.span())?;
    let mut arms = Vec::new();
    let mut arm_type = expected.cloned();
    for source in &expr.arms {
        let (pattern, (guard, body)) = in_pattern(&source.pat, &ty, ctx, |ctx, bindings| {
            let mutable = bindings
                .iter()
                .copied()
                .filter(|id| ctx.mutable_locals.remove(id))
                .collect::<Vec<_>>();
            let guard = source
                .guard
                .as_ref()
                .map(|(_, guard)| lower_expr(guard, ctx, Some(&ValueType::Bool)))
                .transpose();
            ctx.mutable_locals.extend(mutable);
            let guard = guard?;
            let body = lower_expr(&source.body, ctx, arm_type.as_ref())?;
            if arm_type.is_none() && !io::diverges(&body) {
                arm_type = Some(ctx.type_of(&body, source.body.span())?);
            }
            Ok((guard, body))
        })?;
        arms.push(MatchArm {
            pattern,
            guard,
            body,
        });
    }
    if let Some(ty) = arm_type {
        for arm in &mut arms {
            io::coerce_never(&mut arm.body, &ty);
        }
    }
    let result = Expr::Match(Box::new(value), arms, ctx.prov(expr.span()));
    ctx.type_of(&result, expr.span())?;
    Ok(result)
}

pub(super) fn if_let(
    expr: &ExprIf,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    statement: bool,
) -> Result<Expr> {
    let SynExpr::Let(test) = &*expr.cond else {
        unreachable!()
    };
    let value = lower_expr(&test.expr, ctx, None)?;
    let ty = ctx.type_of(&value, test.expr.span())?;
    let p = ctx.prov(expr.span());
    let end = if statement {
        BlockEnd::Branch
    } else {
        BlockEnd::Value(expected)
    };
    let (pattern, (mut yes, inferred)) = in_pattern(&test.pat, &ty, ctx, |ctx, _| {
        let body = lower_block(&expr.then_branch, ctx, end)?;
        if statement {
            Ok((
                Expr::Branch(Box::new(body), p.clone()),
                Some(ValueType::Unit),
            ))
        } else {
            let value = value_block(body, ctx, expr.then_branch.span())?;
            let ty = ctx.type_of(&value, expr.then_branch.span())?;
            if expr.else_branch.is_none() {
                ctx.require_type(&ValueType::Unit, &value, expr.then_branch.span())?;
            }
            let inferred = if io::diverges(&value) {
                expected.cloned()
            } else {
                Some(ty)
            };
            Ok((value, inferred))
        }
    })?;
    let mut no = match &expr.else_branch {
        Some((_, otherwise)) if statement => {
            let body = match &**otherwise {
                SynExpr::Block(block) if block.label.is_none() => {
                    lower_block(&block.block, ctx, BlockEnd::Branch)?
                }
                _ => lower_block(&syn::parse_quote!({ #otherwise }), ctx, BlockEnd::Branch)?,
            };
            Expr::Branch(Box::new(body), p.clone())
        }
        Some((_, otherwise)) => lower_expr(otherwise, ctx, inferred.as_ref())?,
        None => Expr::Unit(p.clone()),
    };
    if io::diverges(&yes) {
        io::coerce_never(&mut yes, &ctx.type_of(&no, expr.span())?);
    } else if io::diverges(&no) {
        io::coerce_never(&mut no, &ctx.type_of(&yes, expr.span())?);
    }
    Ok(Expr::Match(
        Box::new(value),
        vec![arm(pattern, yes), arm(MatchPattern::Wildcard, no)],
        p,
    ))
}

pub(super) fn while_let(expr: &syn::ExprWhile, ctx: &mut Ctx) -> Result<Expr> {
    if expr.label.is_some() {
        return Err(vec![unsupported("labeled loop", expr.span())]);
    }
    let SynExpr::Let(test) = &*expr.cond else {
        unreachable!()
    };
    let value = lower_expr(&test.expr, ctx, None)?;
    let ty = ctx.type_of(&value, test.expr.span())?;
    let p = ctx.prov(expr.span());
    ctx.loops.push(LoopContext {
        conditional: true,
        result: Some(ValueType::Unit),
    });
    let then = in_pattern(&test.pat, &ty, ctx, |ctx, _| {
        lower_block(&expr.body, ctx, BlockEnd::Branch)
    });
    ctx.loops.pop();
    let (pattern, then) = then?;
    let stop = Stmt::Break(Expr::Unit(p.clone()), p.clone());
    let select = Expr::Match(
        Box::new(value),
        vec![
            arm(pattern, Expr::Branch(Box::new(then), p.clone())),
            arm(
                MatchPattern::Wildcard,
                Expr::Branch(Box::new(stop), p.clone()),
            ),
        ],
        p.clone(),
    );
    Ok(Expr::Loop {
        condition: None,
        body: Box::new(Stmt::Eval {
            expr: select,
            body: Box::new(Stmt::Fallthrough(p.clone())),
            provenance: p.clone(),
        }),
        result: ValueType::Unit,
        provenance: p,
    })
}
