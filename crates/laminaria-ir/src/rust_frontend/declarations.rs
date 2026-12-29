use std::cell::RefCell;

use super::*;
use crate::types::TypePattern;

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

struct Constant {
    location: Location,
    visibility: syn::Visibility,
    ty: Box<Type>,
    expr: Box<SynExpr>,
}

#[derive(Default)]
struct Evaluated {
    constants: BTreeMap<String, ConstantValue>,
    aliases: BTreeMap<String, TypeAlias>,
    active: BTreeSet<String>,
}

pub(super) struct Declarations {
    constants: BTreeMap<String, Constant>,
    aliases: BTreeMap<String, (Location, syn::ItemType)>,
    statics: BTreeSet<String>,
    evaluated: RefCell<Evaluated>,
}

impl Declarations {
    pub fn new(imports: &PublicInterface) -> Self {
        Self {
            constants: BTreeMap::new(),
            aliases: BTreeMap::new(),
            statics: imports.statics.clone(),
            evaluated: RefCell::new(Evaluated {
                constants: imports.constants.clone(),
                aliases: imports.aliases.clone(),
                ..Evaluated::default()
            }),
        }
    }

    pub fn constant(&mut self, unit: &str, location: &Location, item: &Item) -> Result<()> {
        let (ident, visibility, attrs, ty, expr) = match item {
            Item::Const(item) => (&item.ident, &item.vis, &item.attrs, &item.ty, &item.expr),
            Item::Static(item) if matches!(item.mutability, syn::StaticMutability::None) => {
                (&item.ident, &item.vis, &item.attrs, &item.ty, &item.expr)
            }
            Item::Static(item) => return Err(vec![unsupported("mutable static", item.span())]),
            _ => unreachable!(),
        };
        check_attrs(attrs)?;
        let name = owned_name(&location.module, &ident.to_string());
        if matches!(item, Item::Static(_)) {
            self.statics.insert(owned_name(unit, &name));
        }
        if self
            .constants
            .insert(
                name.clone(),
                Constant {
                    location: location.clone(),
                    visibility: visibility.clone(),
                    ty: ty.clone(),
                    expr: expr.clone(),
                },
            )
            .is_some()
        {
            return Err(vec![unsupported_shape(
                format!("duplicate constant or static '{name}'"),
                ident.span(),
            )]);
        }
        Ok(())
    }

    pub fn alias(&mut self, location: &Location, item: &syn::ItemType) -> Result<()> {
        check_attrs(&item.attrs)?;
        let name = owned_name(&location.module, &item.ident.to_string());
        if self
            .aliases
            .insert(name.clone(), (location.clone(), item.clone()))
            .is_some()
        {
            return Err(vec![unsupported_shape(
                format!("duplicate type alias '{name}'"),
                item.span(),
            )]);
        }
        Ok(())
    }

    fn resolve<T>(&self, id: &str, span: Span, read: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.evaluated.borrow_mut().active.insert(id.into()) {
            return Err(vec![unsupported_shape(
                format!("cyclic declaration '{id}'"),
                span,
            )]);
        }
        let result = read();
        self.evaluated.borrow_mut().active.remove(id);
        result
    }

    fn value(&self, id: &str, names: &Names, span: Span) -> Result<Option<ConstantValue>> {
        if let Some(value) = self.evaluated.borrow().constants.get(id) {
            return Ok(Some(value.clone()));
        }
        let Some(item) = local(&self.constants, id, names) else {
            return Ok(None);
        };
        let value = self.resolve(id, span, || {
            let mut names = names.clone();
            names.module.clone_from(&item.location.module);
            names.type_args.clear();
            names.self_type = None;
            let ty = lower_type(&item.ty, &names)?;
            let value = evaluate(&item.expr, &names, Some(&ty))?;
            require_type(&value, &ty, item.expr.span())?;
            Ok(value)
        })?;
        self.evaluated
            .borrow_mut()
            .constants
            .insert(id.into(), value.clone());
        Ok(Some(value))
    }

    fn scheme(&self, id: &str, names: &Names, span: Span) -> Result<Option<TypeAlias>> {
        if let Some(scheme) = self.evaluated.borrow().aliases.get(id) {
            return Ok(Some(scheme.clone()));
        }
        let Some((location, item)) = local(&self.aliases, id, names) else {
            return Ok(None);
        };
        let scheme = self.resolve(id, span, || {
            if item.generics.where_clause.is_some()
                || item
                    .generics
                    .type_params()
                    .any(|param| !param.bounds.is_empty())
            {
                return Err(vec![unsupported("type alias bounds", item.span())]);
            }
            let mut names = names.clone();
            names.module.clone_from(&location.module);
            names.type_args.clear();
            names.self_type = None;
            names.resolving_alias = Some(id.into());
            let params = generics::parameters(&item.generics)?;
            let target = generics::pattern(&item.ty, &names, &params)?;
            Ok(TypeAlias {
                parameters: params.len(),
                target,
            })
        })?;
        self.evaluated
            .borrow_mut()
            .aliases
            .insert(id.into(), scheme.clone());
        Ok(Some(scheme))
    }

    pub fn is_alias(&self, id: &str, names: &Names) -> bool {
        local(&self.aliases, id, names).is_some()
            || self.evaluated.borrow().aliases.contains_key(id)
    }

    pub fn publish(
        &self,
        names: &Names,
        interface: &mut PublicInterface,
        span: Span,
    ) -> Result<()> {
        let mut scope = names.clone();
        for (name, item) in &self.constants {
            scope.module.clone_from(&item.location.module);
            let id = owned_name(&scope.unit, name);
            let value = self.value(&id, &scope, item.expr.span())?.unwrap();
            if scope.published(name, &item.visibility) {
                interface.constants.insert(id, value);
            }
        }
        for (name, (location, item)) in &self.aliases {
            scope.module.clone_from(&location.module);
            let id = owned_name(&scope.unit, name);
            let scheme = self.scheme(&id, &scope, item.span())?.unwrap();
            if scope.published(name, &item.vis) {
                interface.aliases.insert(id, scheme);
            }
        }
        for id in names.exposed.iter() {
            if let Some(value) = self.value(id, names, span)? {
                interface.constants.insert(id.clone(), value);
            }
            if let Some(scheme) = self.scheme(id, names, span)? {
                interface.aliases.insert(id.clone(), scheme);
            }
        }
        interface.statics.extend(
            interface
                .constants
                .keys()
                .filter(|id| self.statics.contains(*id))
                .cloned(),
        );
        Ok(())
    }
}

fn local<'a, T>(map: &'a BTreeMap<String, T>, id: &str, names: &Names) -> Option<&'a T> {
    let local = names.local_key(id);
    if names.unit.is_empty() || local != id || (names.scopes.is_none() && !id.contains("::")) {
        map.get(local)
    } else {
        None
    }
}

fn check_attrs(attrs: &[syn::Attribute]) -> Result<()> {
    let mut errors = Vec::new();
    reject_unsupported_attrs(attrs, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn path_id(names: &Names, path: &str, span: Span) -> Result<String> {
    let resolved = names.scoped_path(path, span)?;
    Ok(if names.scopes.is_none() && !path.contains("::") {
        owned_name(&names.unit, &resolved)
    } else {
        resolved.into_owned()
    })
}

pub(super) fn alias_pattern(
    path: &syn::Path,
    names: &Names,
    params: &BTreeMap<String, usize>,
) -> Result<Option<TypePattern>> {
    let (base, args) = generics::split_path(path)?;
    let Ok(id) = path_id(names, &base, path.span()) else {
        return Ok(None);
    };
    let args = args.unwrap_or_default();
    // The leaf-workspace subset allows the prelude's two-argument Result
    // in the RHS of a same-named one-argument alias.
    if names.resolving_alias.as_deref() == Some(&id) && base == "Result" && args.len() == 2 {
        return Ok(None);
    }
    let Some(alias) = names.declarations.scheme(&id, names, path.span())? else {
        return Ok(None);
    };
    generics::check_arity(&id, args.len(), alias.parameters, path.span())?;
    let args = args
        .into_iter()
        .map(|arg| generics::pattern(arg, names, params))
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(alias.target.substitute(&args)))
}

pub(super) fn concrete_alias(path: &syn::Path, names: &Names) -> Result<Option<ValueType>> {
    let Some(pattern) = alias_pattern(path, names, &BTreeMap::new())? else {
        return Ok(None);
    };
    let fallback;
    let graph = if let Some(graph) = names.graph {
        graph
    } else {
        fallback = GenericGraph::default();
        &fallback
    };
    graph.apply(&pattern, &[], path.span(), &mut Vec::new())
}

pub(super) fn array_length(expr: &SynExpr, names: &Names) -> Result<usize> {
    let value = evaluate(expr, names, Some(&ValueType::Usize))?;
    require_type(&value, &ValueType::Usize, expr.span())?;
    let ConstantValue::Integer(n, _) = value else {
        unreachable!()
    };
    usize::try_from(n as u64).map_err(|_| {
        vec![unsupported_shape(
            "array length exceeds the host size",
            expr.span(),
        )]
    })
}

fn lookup(path: &str, names: &Names, span: Span) -> Result<Option<ConstantValue>> {
    let id = path_id(names, path, span)?;
    names.declarations.value(&id, names, span)
}

pub(super) fn expression(path: &str, ctx: &Ctx, span: Span) -> Result<Option<Expr>> {
    let Ok(id) = path_id(ctx.names, path, span) else {
        return Ok(None);
    };
    if ctx.names.declarations.statics.contains(&id) {
        return static_reference(id, ctx, span)
            .map(|reference| Some(Expr::Deref(Box::new(reference), ctx.prov(span))));
    }
    let Some(value) = ctx.names.declarations.value(&id, ctx.names, span)? else {
        return Ok(None);
    };
    let p = ctx.prov(span);
    Ok(Some(match value {
        ConstantValue::Integer(value, width) => Expr::IntLit(value, width, p),
        ConstantValue::Bool(value) => Expr::BoolLit(value, p),
        ConstantValue::Str(value) => {
            Expr::Collection(CollectionOp::Bytes(value.into_bytes(), false), vec![], p)
        }
        ConstantValue::Bytes(bytes) => Expr::Collection(
            CollectionOp::View {
                mutable: false,
                start: false,
                end: false,
            },
            vec![Expr::Collection(
                CollectionOp::Bytes(bytes, true),
                vec![],
                p.clone(),
            )],
            p,
        ),
    }))
}

fn static_reference(id: String, ctx: &Ctx, span: Span) -> Result<Expr> {
    let value = ctx
        .names
        .declarations
        .value(&id, ctx.names, span)?
        .ok_or_else(|| vec![unsupported_shape(format!("unknown static '{id}'"), span)])?;
    Ok(Expr::Collection(
        CollectionOp::StaticRef(id, value),
        vec![],
        ctx.prov(span),
    ))
}

fn require_type(value: &ConstantValue, expected: &ValueType, span: Span) -> Result<()> {
    let actual = value.ty();
    if actual == *expected {
        Ok(())
    } else {
        Err(vec![unsupported_shape(
            format!("constant expression has type {actual:?}, expected {expected:?}"),
            span,
        )])
    }
}

fn checked_int(value: Option<i128>, width: IntWidth, span: Span) -> Result<ConstantValue> {
    let (min, max) = width.bounds();
    let value = value
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| {
            vec![unsupported_shape(
                "constant arithmetic overflow or division by zero",
                span,
            )]
        })?;
    Ok(ConstantValue::Integer(value as i64, width))
}

fn int_value(value: i64, width: IntWidth) -> i128 {
    if width.signed() {
        value.into()
    } else {
        (value as u64).into()
    }
}

fn truncate(value: i128, width: IntWidth) -> ConstantValue {
    let bits = width.bits();
    let mask = (1i128 << bits) - 1;
    let value = value & mask;
    let value = if width.signed() && value >= 1i128 << (bits - 1) {
        value - (1i128 << bits)
    } else {
        value
    };
    ConstantValue::Integer(value as i64, width)
}

fn evaluate(expr: &SynExpr, names: &Names, hint: Option<&ValueType>) -> Result<ConstantValue> {
    use ConstantValue::*;
    let span = expr.span();
    let unsupported_expr = || vec![unsupported("constant expression", span)];
    match expr {
        SynExpr::Paren(value) => evaluate(&value.expr, names, hint),
        SynExpr::Group(value) => evaluate(&value.expr, names, hint),
        SynExpr::Lit(value) => match &value.lit {
            Lit::Int(literal) => literal_int(literal, false, names, hint),
            Lit::Bool(value) => Ok(Bool(value.value)),
            Lit::Byte(value) => Ok(Integer(value.value().into(), IntWidth::U8)),
            Lit::Str(value) => Ok(Str(value.value())),
            Lit::ByteStr(value) => Ok(Bytes(value.value())),
            _ => Err(unsupported_expr()),
        },
        SynExpr::Path(path) if path.qself.is_none() => {
            let path = path_name(&path.path)?;
            lookup(&path, names, span)?.ok_or_else(|| {
                vec![unsupported_shape(
                    format!("unknown or private constant '{path}'"),
                    span,
                )]
            })
        }
        SynExpr::Unary(unary) => {
            if let syn::UnOp::Neg(_) = unary.op {
                if let SynExpr::Lit(syn::ExprLit {
                    lit: Lit::Int(literal),
                    ..
                }) = unary.expr.as_ref()
                {
                    return literal_int(literal, true, names, hint);
                }
            }
            match (&unary.op, evaluate(&unary.expr, names, hint)?) {
                (syn::UnOp::Not(_), Bool(flag)) => Ok(Bool(!flag)),
                (syn::UnOp::Not(_), Integer(value, width)) => {
                    Ok(truncate(!int_value(value, width), width))
                }
                (syn::UnOp::Neg(_), Integer(value, width)) if width.signed() => {
                    checked_int(int_value(value, width).checked_neg(), width, span)
                }
                _ => Err(unsupported_expr()),
            }
        }
        SynExpr::Cast(cast) => {
            let ty = lower_type(&cast.ty, names)?;
            let width = ty.integer().ok_or_else(unsupported_expr)?;
            match evaluate(&cast.expr, names, None)? {
                Integer(value, source) => Ok(truncate(int_value(value, source), width)),
                Bool(value) => Ok(Integer(i64::from(value), width)),
                _ => Err(unsupported_expr()),
            }
        }
        SynExpr::Binary(binary) => binary_value(binary, names, hint),
        SynExpr::Block(block) if block.label.is_none() => const_block(&block.block, names, hint),
        SynExpr::If(branch) => match evaluate(&branch.cond, names, Some(&ValueType::Bool))? {
            Bool(true) => const_block(&branch.then_branch, names, hint),
            Bool(false) => {
                let (_, otherwise) = branch.else_branch.as_ref().ok_or_else(unsupported_expr)?;
                evaluate(otherwise, names, hint)
            }
            _ => Err(unsupported_expr()),
        },
        SynExpr::Reference(reference) if reference.mutability.is_none() => {
            let byte = |expr: &SynExpr| {
                let value = evaluate(expr, names, Some(&ValueType::U8))?;
                require_type(&value, &ValueType::U8, expr.span())?;
                let Integer(value, _) = value else {
                    unreachable!()
                };
                Ok(value as u8)
            };
            match reference.expr.as_ref() {
                SynExpr::Array(array) => array
                    .elems
                    .iter()
                    .map(byte)
                    .collect::<Result<_>>()
                    .map(Bytes),
                SynExpr::Repeat(repeat) => {
                    let len = array_length(&repeat.len, names)?;
                    let mut bytes = Vec::new();
                    bytes
                        .try_reserve_exact(len)
                        .map_err(|err| vec![unsupported_shape(err.to_string(), span)])?;
                    bytes.resize(len, byte(&repeat.expr)?);
                    Ok(Bytes(bytes))
                }
                _ => Err(unsupported_expr()),
            }
        }
        _ => Err(unsupported_expr()),
    }
}

fn const_block(block: &Block, names: &Names, hint: Option<&ValueType>) -> Result<ConstantValue> {
    match block.stmts.as_slice() {
        [SynStmt::Expr(expr, None)] => evaluate(expr, names, hint),
        _ => Err(vec![unsupported(
            "constant block with statements",
            block.span(),
        )]),
    }
}

fn literal_int(
    literal: &syn::LitInt,
    negate: bool,
    names: &Names,
    hint: Option<&ValueType>,
) -> Result<ConstantValue> {
    let span = literal.span();
    let Expr::IntLit(value, width, _) = integer_literal(
        literal,
        negate,
        hint,
        to_provenance(Path::new(&names.module), span),
        span,
    )?
    else {
        unreachable!()
    };
    Ok(ConstantValue::Integer(value, width))
}

fn binary_value(
    expr: &syn::ExprBinary,
    names: &Names,
    hint: Option<&ValueType>,
) -> Result<ConstantValue> {
    use ConstantValue::*;
    let span = expr.span();
    let comparison = matches!(
        expr.op,
        BinOp::Eq(_) | BinOp::Ne(_) | BinOp::Lt(_) | BinOp::Le(_) | BinOp::Gt(_) | BinOp::Ge(_)
    );
    let shift = matches!(expr.op, BinOp::Shl(_) | BinOp::Shr(_));
    let hint = hint.filter(|_| !comparison);
    let (left, right) = if !shift
        && hint.is_none()
        && generics::unsuffixed_integer(&expr.left)
        && !generics::unsuffixed_integer(&expr.right)
    {
        let right = evaluate(&expr.right, names, None)?;
        let left = evaluate(&expr.left, names, Some(&right.ty()))?;
        (left, right)
    } else {
        let left = evaluate(&expr.left, names, hint)?;
        if matches!(
            (&expr.op, &left),
            (BinOp::And(_), Bool(false)) | (BinOp::Or(_), Bool(true))
        ) {
            return Ok(left);
        }
        let right = evaluate(&expr.right, names, (!shift).then(|| left.ty()).as_ref())?;
        (left, right)
    };
    if !shift {
        require_type(&right, &left.ty(), span)?;
    }
    let invalid = || {
        vec![unsupported(
            "constant binary operator for these operands",
            span,
        )]
    };
    match (left, right) {
        (Bool(a), Bool(b)) => Ok(Bool(match expr.op {
            BinOp::Eq(_) => a == b,
            BinOp::Ne(_) => a != b,
            BinOp::And(_) | BinOp::BitAnd(_) => a & b,
            BinOp::Or(_) | BinOp::BitOr(_) => a | b,
            BinOp::BitXor(_) => a ^ b,
            _ => return Err(invalid()),
        })),
        (Integer(a, width), Integer(b, rhs)) => {
            let a = int_value(a, width);
            let b = int_value(b, rhs);
            let checked = match expr.op {
                BinOp::Add(_) => a.checked_add(b),
                BinOp::Sub(_) => a.checked_sub(b),
                BinOp::Mul(_) => a.checked_mul(b),
                BinOp::Div(_) => a.checked_div(b),
                BinOp::Rem(_) if width.signed() && (a, b) == (width.bounds().0, -1) => None,
                BinOp::Rem(_) => a.checked_rem(b),
                BinOp::BitAnd(_) => Some(a & b),
                BinOp::BitOr(_) => Some(a | b),
                BinOp::BitXor(_) => Some(a ^ b),
                BinOp::Shl(_) | BinOp::Shr(_) if (0..i128::from(width.bits())).contains(&b) => {
                    return Ok(truncate(
                        if matches!(expr.op, BinOp::Shl(_)) {
                            a << b
                        } else {
                            a >> b
                        },
                        width,
                    ));
                }
                BinOp::Shl(_) | BinOp::Shr(_) => None,
                BinOp::Eq(_) => return Ok(Bool(a == b)),
                BinOp::Ne(_) => return Ok(Bool(a != b)),
                BinOp::Lt(_) => return Ok(Bool(a < b)),
                BinOp::Le(_) => return Ok(Bool(a <= b)),
                BinOp::Gt(_) => return Ok(Bool(a > b)),
                BinOp::Ge(_) => return Ok(Bool(a >= b)),
                _ => return Err(invalid()),
            };
            checked_int(checked, width, span)
        }
        _ => Err(invalid()),
    }
}
