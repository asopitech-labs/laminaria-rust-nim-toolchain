//! Fuse a recognized source and its adapters into one ordinary IR loop.
use super::*;
use control::{bind, evaluate, local, Cursor};

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

#[derive(Clone, Copy)]
enum Terminal {
    Collect,
    Count,
    Sum,
    Any,
    All,
}

enum Stage {
    Map {
        output: LocalId,
        value: Expr,
    },
    Filter(Expr),
    Enumerate {
        output: LocalId,
        input: LocalId,
        counter: LocalId,
    },
}

struct Item {
    id: LocalId,
    ty: ValueType,
    origin: Option<String>,
}

fn int(value: i64, width: IntWidth, p: &Provenance) -> Expr {
    if width.bits() == 128 {
        Expr::WideIntLit(
            crate::types::WideInteger::new(value as u128),
            width,
            p.clone(),
        )
    } else {
        Expr::IntLit(value, width, p.clone())
    }
}

fn add(left: Expr, right: Expr, p: &Provenance) -> Expr {
    Expr::WrappingAdd(Box::new(left), Box::new(right), p.clone())
}

fn assign(place: LocalId, value: Expr, p: &Provenance) -> Expr {
    Expr::Assign(Box::new(local(place, p)), Box::new(value), p.clone())
}

fn let_stmt(id: LocalId, value: Expr, body: Stmt, p: &Provenance) -> Stmt {
    Stmt::Let {
        local: id,
        value,
        body: Box::new(body),
        provenance: p.clone(),
    }
}

fn choose(cond: Expr, then: Stmt, els: Stmt, p: &Provenance) -> Stmt {
    Stmt::If {
        cond,
        then: Box::new(then),
        els: Box::new(els),
        provenance: p.clone(),
    }
}

fn no_arguments(call: &syn::ExprMethodCall) -> Result<()> {
    if call.args.is_empty() && call.turbofish.is_none() {
        Ok(())
    } else {
        Err(vec![unsupported_shape(
            format!("'{}' takes no arguments", call.method),
            call.span(),
        )])
    }
}

impl Stage {
    fn lower(self, body: Stmt, p: &Provenance) -> Stmt {
        match self {
            Self::Map { output, value } => let_stmt(output, value, body, p),
            Self::Filter(predicate) => choose(predicate, body, Stmt::Continue(p.clone()), p),
            Self::Enumerate {
                output,
                input,
                counter,
            } => {
                let tuple = Expr::Tuple(vec![local(counter, p), local(input, p)], p.clone());
                let advance = assign(
                    counter,
                    add(local(counter, p), int(1, IntWidth::Usize, p), p),
                    p,
                );
                let_stmt(output, tuple, evaluate(advance, body, p), p)
            }
        }
    }
}

pub(super) fn lower(
    call: &syn::ExprMethodCall,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> Result<Option<Expr>> {
    let terminal = match call.method.to_string().as_str() {
        "collect" => Terminal::Collect,
        "count" => Terminal::Count,
        "sum" => Terminal::Sum,
        "any" => Terminal::Any,
        "all" => Terminal::All,
        _ => return Ok(None),
    };

    let mut adapters = Vec::new();
    let mut source = control::ungroup(&call.receiver);
    while let SynExpr::MethodCall(method) = source {
        match method.method.to_string().as_str() {
            "iter" | "into_iter" => break,
            "map" | "filter" | "enumerate" => adapters.push(method),
            _ => return Ok(None),
        }
        source = control::ungroup(&method.receiver);
    }
    if !matches!(source, SynExpr::Range(_) | SynExpr::MethodCall(_)) {
        return Ok(None);
    }
    adapters.reverse();
    let p = ctx.prov(call.span());
    let hint = result_hint(call, terminal, expected, ctx)?;
    let mut bindings = Vec::new();
    let (cursor, source_value, ty, origin) = source_item(source, &mut bindings, ctx, &p)?;
    let first = ctx.fresh_local();
    let mut item = Item {
        id: first,
        ty,
        origin,
    };
    let mut stages = Vec::new();
    let last_transform = adapters.iter().rposition(|call| call.method != "filter");

    for (index, adapter) in adapters.into_iter().enumerate() {
        if adapter.method == "enumerate" {
            no_arguments(adapter)?;
            let counter = ctx.fresh_local();
            bindings.push((counter, int(0, IntWidth::Usize, &p)));
            let output = ctx.fresh_local();
            stages.push(Stage::Enumerate {
                output,
                input: item.id,
                counter,
            });
            item = Item {
                id: output,
                ty: ValueType::Tuple(vec![ValueType::Usize, item.ty]),
                origin: None,
            };
            continue;
        }
        if adapter.method == "filter" {
            let filtered = callback(
                adapter,
                &item,
                true,
                Some(&ValueType::Bool),
                &mut bindings,
                ctx,
                &p,
            )?;
            stages.push(Stage::Filter(filtered.body));
        } else {
            let map_hint = (Some(index) == last_transform)
                .then_some(hint.as_ref())
                .flatten();
            let mapped = callback(adapter, &item, false, map_hint, &mut bindings, ctx, &p)?;
            let output = ctx.fresh_local();
            stages.push(Stage::Map {
                output,
                value: mapped.body,
            });
            item = Item {
                id: output,
                ty: mapped.ty,
                origin: None,
            };
        }
    }

    let result = ctx.fresh_local();
    let (initial, mut body) = finish(
        call,
        terminal,
        &item,
        result,
        hint.as_ref(),
        &mut bindings,
        ctx,
    )?;
    bindings.push((result, initial));
    for stage in stages.into_iter().rev() {
        body = stage.lower(body, &p);
    }
    body = let_stmt(first, source_value, body, &p);
    let loop_id = ctx.fresh_local();
    let value = bind(loop_id, cursor.lower(body, &p), local(result, &p), &p);
    let value = bindings
        .into_iter()
        .rev()
        .fold(value, |body, (id, init)| bind(id, init, body, &p));
    ctx.type_of(&value, call.span())?;
    Ok(Some(value))
}

fn source_item(
    source: &SynExpr,
    bindings: &mut Vec<(LocalId, Expr)>,
    ctx: &mut Ctx,
    p: &Provenance,
) -> Result<(Cursor, Expr, ValueType, Option<String>)> {
    let mut receiver = source;
    let mut borrowed = false;
    if let SynExpr::MethodCall(call) = source {
        no_arguments(call)?;
        borrowed = call.method == "iter";
        receiver = control::ungroup(&call.receiver);
    }
    if let SynExpr::Range(range) = receiver {
        if borrowed {
            return Err(vec![unsupported(
                "'iter' on an integer range",
                source.span(),
            )]);
        }
        let (start, end, width, inclusive) = control::range_bounds(range, ctx)?;
        let cursor = Cursor::new(start, end, width, inclusive, bindings, ctx, p);
        let item = local(cursor.item, p);
        return Ok((cursor, item, width.into(), None));
    }

    let span = receiver.span();
    let value = lower_expr(receiver, ctx, None)?;
    let ty = ctx.type_of(&value, span)?;
    let element = ty.element().cloned().ok_or_else(|| {
        vec![unsupported(
            "iterator source outside ranges, arrays, slices, and Vec",
            span,
        )]
    })?;
    let origin = ctx.element_type_parameter(&value).map(str::to_owned);
    let owned = matches!(ty, ValueType::Array(..) | ValueType::Vec(_));
    let moves = owned && !borrowed;
    let mutable = matches!(
        ty,
        ValueType::Slice(_, true) | ValueType::Ref { mutable: true, .. }
    ) && !borrowed;
    let value = if owned {
        let place = if borrowed && ctx.place(&value, false, span).is_ok() {
            value
        } else {
            let owner = ctx.fresh_local();
            bindings.push((owner, value));
            local(owner, p)
        };
        Expr::Borrow(Box::new(place), moves, p.clone())
    } else {
        value
    };
    let base = ctx.fresh_local();
    bindings.push((base, value));
    let cursor = control::collection_cursor(base, bindings, ctx, p);
    let op = if moves {
        CollectionOp::TakeIndex
    } else {
        CollectionOp::Index
    };
    let access = Expr::Collection(op, vec![local(base, p), local(cursor.item, p)], p.clone());
    let (value, ty) = if moves {
        (access, element)
    } else {
        (
            Expr::Borrow(Box::new(access), mutable, p.clone()),
            ValueType::reference(element, mutable),
        )
    };
    Ok((cursor, value, ty, origin))
}

fn explicit_type(call: &syn::ExprMethodCall) -> Result<Option<&Type>> {
    match &call.turbofish {
        None => Ok(None),
        Some(args) if args.args.len() == 1 => match args.args.first() {
            Some(syn::GenericArgument::Type(ty)) => Ok(Some(ty)),
            _ => Err(vec![unsupported_shape(
                "expected an iterator result type",
                args.span(),
            )]),
        },
        Some(args) => Err(vec![unsupported_shape(
            "expected one iterator result type",
            args.span(),
        )]),
    }
}

fn result_hint(
    call: &syn::ExprMethodCall,
    terminal: Terminal,
    expected: Option<&ValueType>,
    ctx: &Ctx,
) -> Result<Option<ValueType>> {
    match terminal {
        Terminal::Collect => {
            if !call.args.is_empty() {
                return Err(vec![unsupported_shape(
                    "'collect' takes no value arguments",
                    call.span(),
                )]);
            }
            let element = match expected {
                Some(ValueType::Vec(element)) => Some(element.as_ref().clone()),
                _ => None,
            };
            let Some(ty) = explicit_type(call)? else {
                return Ok(element);
            };
            if matches!(ty, Type::Infer(_)) {
                return Ok(element);
            }
            if let Type::Path(ty) = ty {
                let last = ty.path.segments.last().unwrap();
                if ty.qself.is_none()
                    && collections::builtin(&ty.path, ctx.names).as_deref() == Some("Vec")
                {
                    let args = generics::type_arguments(&last.arguments)?;
                    if let [ty] = args.as_slice() {
                        return if matches!(ty, Type::Infer(_)) {
                            Ok(element)
                        } else {
                            lower_type(ty, ctx.names).map(Some)
                        };
                    }
                }
            }
            if let ValueType::Vec(element) = lower_type(ty, ctx.names)? {
                Ok(Some(*element))
            } else {
                Err(vec![unsupported_shape(
                    "iterator collect requires Vec<T>",
                    call.span(),
                )])
            }
        }
        Terminal::Sum => {
            if !call.args.is_empty() {
                return Err(vec![unsupported_shape(
                    "'sum' takes no value arguments",
                    call.span(),
                )]);
            }
            match explicit_type(call)? {
                Some(ty) if !matches!(ty, Type::Infer(_)) => lower_type(ty, ctx.names).map(Some),
                _ => Ok(expected.cloned()),
            }
        }
        Terminal::Count => {
            no_arguments(call)?;
            Ok(None)
        }
        Terminal::Any | Terminal::All => Ok(None),
    }
}

fn callback(
    call: &syn::ExprMethodCall,
    item: &Item,
    borrowed: bool,
    expected: Option<&ValueType>,
    bindings: &mut Vec<(LocalId, Expr)>,
    ctx: &mut Ctx,
    p: &Provenance,
) -> Result<control::ClosureBody> {
    let span = call.span();
    let closure = call
        .args
        .first()
        .and_then(control::closure)
        .filter(|_| call.args.len() == 1 && call.turbofish.is_none())
        .ok_or_else(|| {
            vec![unsupported_shape(
                format!("'{}' requires a single inline closure", call.method),
                span,
            )]
        })?;
    let id = ctx.fresh_local();
    let value = local(item.id, p);
    let (value, ty) = if borrowed {
        (
            Expr::Borrow(Box::new(value), false, p.clone()),
            ValueType::reference(item.ty.clone(), false),
        )
    } else {
        (value, item.ty.clone())
    };
    if let Some(origin) = &item.origin {
        ctx.local_origins.insert(id, origin.clone());
    }
    let mut lowered = control::lower_closure(closure, &[(id, ty)], expected, ctx)?;
    ctx.local_origins.remove(&id);
    bindings.append(&mut lowered.captures);
    lowered.body = bind(id, value, lowered.body, p);
    Ok(lowered)
}

fn finish(
    call: &syn::ExprMethodCall,
    terminal: Terminal,
    item: &Item,
    result: LocalId,
    hint: Option<&ValueType>,
    bindings: &mut Vec<(LocalId, Expr)>,
    ctx: &mut Ctx,
) -> Result<(Expr, Stmt)> {
    let p = &ctx.prov(call.span());
    let mut value = local(item.id, p);
    let fallthrough = Stmt::Fallthrough(p.clone());
    let (initial, update) = match terminal {
        Terminal::Collect => {
            if hint.is_some_and(|ty| *ty != item.ty) || ctx.types.layouts.contains_borrow(&item.ty)
            {
                return Err(vec![unsupported_shape(
                    format!(
                        "iterator collect cannot store {:?} in Vec<{:?}>",
                        item.ty,
                        hint.unwrap_or(&item.ty)
                    ),
                    call.span(),
                )]);
            }
            (
                Expr::Collection(CollectionOp::VecNew(item.ty.clone()), vec![], p.clone()),
                Expr::Collection(
                    CollectionOp::Push,
                    vec![
                        Expr::Borrow(Box::new(local(result, p)), true, p.clone()),
                        value,
                    ],
                    p.clone(),
                ),
            )
        }
        Terminal::Count => {
            let one = int(1, IntWidth::Usize, p);
            (
                int(0, IntWidth::Usize, p),
                assign(result, add(local(result, p), one, p), p),
            )
        }
        Terminal::Sum => {
            let ty = item.ty.referent();
            if hint.is_some_and(|hint| hint != ty) {
                return Err(vec![unsupported_shape(
                    format!("iterator sum result must match item type {ty:?}"),
                    call.span(),
                )]);
            }
            if matches!(item.ty, ValueType::Ref { .. }) {
                value = Expr::Deref(Box::new(value), p.clone());
            }
            let zero = match ty {
                ValueType::F32 => Expr::FloatLit(
                    crate::types::FloatValue::F32((-0.0_f32).to_bits()),
                    p.clone(),
                ),
                ValueType::F64 => Expr::FloatLit(
                    crate::types::FloatValue::F64((-0.0_f64).to_bits()),
                    p.clone(),
                ),
                _ => {
                    let width = ty.integer().ok_or_else(|| {
                        vec![unsupported(
                            "sum of non-numeric iterator elements",
                            call.span(),
                        )]
                    })?;
                    int(0, width, p)
                }
            };
            (zero, assign(result, add(local(result, p), value, p), p))
        }
        Terminal::Any | Terminal::All => {
            let predicate =
                callback(call, item, false, Some(&ValueType::Bool), bindings, ctx, p)?.body;
            let all = matches!(terminal, Terminal::All);
            let stop = if all {
                Expr::BoolNot(Box::new(predicate), p.clone())
            } else {
                predicate
            };
            let initial = Expr::BoolLit(all, p.clone());
            let found = assign(result, Expr::BoolLit(!all, p.clone()), p);
            let exit = Stmt::Break(Expr::Unit(p.clone()), p.clone());
            return Ok((
                initial,
                choose(stop, evaluate(found, exit, p), fallthrough, p),
            ));
        }
    };
    Ok((initial, evaluate(update, fallthrough, p)))
}
