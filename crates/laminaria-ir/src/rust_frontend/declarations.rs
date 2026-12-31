use std::cell::RefCell;

use super::*;
use crate::interpreter::{eval_float, FloatOp, Value};
use crate::types::TypePattern;

type Result<T> = std::result::Result<T, Vec<LoweringError>>;

struct Constant {
    location: Location,
    visibility: syn::Visibility,
    ty: Box<Type>,
    expr: Box<SynExpr>,
    attrs: Vec<syn::Attribute>,
}

struct InherentConstant {
    receiver: ValueType,
    scope: String,
    declaration: syn::ImplItemConst,
}

#[derive(Default)]
struct Evaluated {
    constants: BTreeMap<String, ConstantValue>,
    aliases: BTreeMap<String, TypeAlias>,
    active: BTreeSet<String>,
}

pub(super) struct Declarations {
    pub(super) const_functions: BTreeMap<String, (Location, ItemFn)>,
    inherent: RefCell<BTreeMap<String, InherentConstant>>,
    constants: BTreeMap<String, Constant>,
    aliases: BTreeMap<String, (Location, syn::ItemType)>,
    statics: BTreeSet<String>,
    evaluated: RefCell<Evaluated>,
}

impl Declarations {
    pub fn new(imports: &PublicInterface) -> Self {
        Self {
            const_functions: BTreeMap::new(),
            inherent: RefCell::default(),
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
        let name = if ident == "_" {
            owned_name(&location.module, &format!("_#{}", self.constants.len()))
        } else {
            owned_name(&location.module, &ident.to_string())
        };
        if matches!(item, Item::Static(_)) {
            self.statics.insert(owned_name(unit, &name));
        }
        if self
            .constants
            .insert(
                name.clone(),
                Constant {
                    location: location.clone(),
                    visibility: if ident == "_" {
                        syn::Visibility::Inherited
                    } else {
                        visibility.clone()
                    },
                    ty: ty.clone(),
                    expr: expr.clone(),
                    attrs: Vec::new(),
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

    pub fn selected_constant(&mut self, location: &Location, item: &syn::ItemConst) {
        let name = owned_name(&location.module, &item.ident.to_string());
        self.constants.insert(
            name,
            Constant {
                location: location.clone(),
                visibility: item.vis.clone(),
                ty: item.ty.clone(),
                expr: item.expr.clone(),
                attrs: item.attrs.clone(),
            },
        );
    }

    pub fn inherent(&self, ty: &ValueType, names: &Names, item: &syn::ImplItemConst) -> Result<()> {
        check_attrs(&item.attrs)?;
        if item.defaultness.is_some()
            || !item.generics.params.is_empty()
            || item.generics.where_clause.is_some()
        {
            return Err(vec![unsupported(
                "generic or default inherent constant",
                item.span(),
            )]);
        }
        let id = format!("{}::{}", ty.named().unwrap(), item.ident);
        if self
            .inherent
            .borrow_mut()
            .insert(
                id.clone(),
                InherentConstant {
                    receiver: ty.clone(),
                    scope: names.module.clone(),
                    declaration: item.clone(),
                },
            )
            .is_some()
        {
            return Err(vec![unsupported_shape(
                format!("duplicate constant '{id}'"),
                item.span(),
            )]);
        }
        Ok(())
    }

    pub fn inherent_value(
        &self,
        receiver: &str,
        item: &str,
        names: &Names,
        span: Span,
    ) -> Result<Option<ConstantValue>> {
        let id = format!("{receiver}::{item}");
        // The visibility check also applies when the local value was cached.
        if let Some(entry) = self.inherent.borrow().get(&id) {
            let access = modules::access(&entry.declaration.vis, &entry.scope)?;
            if !access.allows(&names.module) {
                return Err(vec![unsupported_shape(
                    format!("private associated constant '{id}'"),
                    span,
                )]);
            }
        }
        self.associated_value(&id, names, span)
    }

    fn associated_value(
        &self,
        id: &str,
        names: &Names,
        span: Span,
    ) -> Result<Option<ConstantValue>> {
        if let Some(value) = self.evaluated.borrow().constants.get(id).cloned() {
            return Ok(Some(value));
        }
        let (receiver, module, item) = {
            let constants = self.inherent.borrow();
            let Some(entry) = constants.get(id) else {
                return Ok(None);
            };
            (
                entry.receiver.clone(),
                entry.scope.clone(),
                entry.declaration.clone(),
            )
        };
        let value = self.resolve(id, span, || {
            let scope = names
                .in_definition(&names.unit, &module)
                .with_receiver(receiver, None);
            let ty = lower_type(&item.ty, &scope)?;
            let value = evaluate(&item.expr, &scope, Some(&ty))?;
            require_type(&value, &ty, item.expr.span())?;
            Ok(value)
        })?;
        self.evaluated
            .borrow_mut()
            .constants
            .insert(id.into(), value.clone());
        Ok(Some(value))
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
            check_attrs(&item.attrs)?;
            let mut names = names.clone();
            names.module.clone_from(&item.location.module);
            names.type_args.clear();
            names.const_args.clear();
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
            names.const_args.clear();
            names.self_type = None;
            names.resolving_alias = Some(id.into());
            if item.generics.const_params().next().is_some() {
                return Err(vec![unsupported("const generic type alias", item.span())]);
            }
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
        for (id, entry) in self.inherent.borrow().iter() {
            let value = self
                .associated_value(id, names, entry.declaration.span())?
                .unwrap();
            if is_public(&entry.declaration.vis)
                && (names.scopes.is_none()
                    || names.exposed.contains(entry.receiver.named().unwrap()))
            {
                interface.constants.insert(id.clone(), value);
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

fn path_id(names: &Names, path: &str, span: Span, namespace: Namespace) -> Result<String> {
    let resolved = names.resolve_path(path, span, namespace)?;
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
    let Ok(id) = path_id(names, &base, path.span(), Namespace::Type) else {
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
        .map(|arg| match arg {
            syn::GenericArgument::Type(ty) => generics::pattern(ty, names, params),
            _ => Err(vec![unsupported("non-type alias argument", arg.span())]),
        })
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
    if let Some(value) = names.const_args.get(path) {
        return Ok(Some(value.clone()));
    }
    let id = path_id(names, path, span, Namespace::Value)?;
    names.declarations.value(&id, names, span)
}

pub(super) fn expression(path: &str, ctx: &Ctx, span: Span) -> Result<Option<Expr>> {
    if let Some(value) = ctx.names.const_args.get(path) {
        return Ok(Some(constant_expr(value.clone(), ctx.prov(span))));
    }
    let Ok(id) = path_id(ctx.names, path, span, Namespace::Value) else {
        return Ok(None);
    };
    if ctx.names.declarations.statics.contains(&id) {
        return static_reference(id, ctx, span)
            .map(|reference| Some(Expr::Deref(Box::new(reference), ctx.prov(span))));
    }
    let Some(value) = ctx.names.declarations.value(&id, ctx.names, span)? else {
        return Ok(None);
    };
    Ok(Some(constant_expr(value, ctx.prov(span))))
}

pub(super) fn constant_expr(value: ConstantValue, p: Provenance) -> Expr {
    match value {
        ConstantValue::Integer(value, width) => Expr::IntLit(value, width, p),
        ConstantValue::WideInteger(value, width) => Expr::WideIntLit(value, width, p),
        ConstantValue::Float(value) => Expr::FloatLit(value, p),
        ConstantValue::Char(value) => Expr::CharLit(value, p),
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
        ConstantValue::Array(element, values) => Expr::Collection(
            CollectionOp::Array(element),
            values
                .into_iter()
                .map(|value| constant_expr(value, p.clone()))
                .collect(),
            p,
        ),
        ConstantValue::Tuple(values) => Expr::Tuple(
            values
                .into_iter()
                .map(|value| constant_expr(value, p.clone()))
                .collect(),
            p,
        ),
        value @ ConstantValue::Slice(..) => {
            use sha2::Digest as _;
            // An unsized reference retains the promoted array, including
            // when the constant is returned or shared across source units.
            let digest = sha2::Sha256::digest(serde_json::to_vec(&value).unwrap());
            let reference = Expr::Collection(
                CollectionOp::StaticRef(format!("$const-slice::{digest:x}"), value),
                vec![],
                p.clone(),
            );
            Expr::Deref(Box::new(reference), p)
        }
    }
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

pub(super) fn require_type(value: &ConstantValue, expected: &ValueType, span: Span) -> Result<()> {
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

fn const_overflow(span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(
        "constant arithmetic overflow or division by zero",
        span,
    )]
}

fn checked_int(value: Option<i128>, width: IntWidth, span: Span) -> Result<ConstantValue> {
    let value = value
        .filter(|value| *value >= width.min() && (*value < 0 || *value as u128 <= width.max()))
        .ok_or_else(|| const_overflow(span))?;
    Ok(truncate(value as u128, width))
}

fn int_value(value: &ConstantValue) -> Option<(u128, IntWidth)> {
    Some(match value {
        ConstantValue::Integer(value, width) if width.signed() => (*value as i128 as u128, *width),
        ConstantValue::Integer(value, width) => (*value as u64 as u128, *width),
        ConstantValue::WideInteger(value, width) => (value.bits(), *width),
        _ => return None,
    })
}

fn truncate(value: u128, width: IntWidth) -> ConstantValue {
    if width.bits() == 128 {
        return ConstantValue::WideInteger(crate::types::WideInteger::new(value), width);
    }
    let mask = (1u128 << width.bits()) - 1;
    let mut value = value & mask;
    if width.signed() && value >= 1u128 << (width.bits() - 1) {
        value |= !mask;
    }
    ConstantValue::Integer(value as i64, width)
}

pub(super) fn concat(mac: &syn::Macro, names: &Names) -> Result<ConstantValue> {
    use syn::parse::Parser;
    let args = syn::punctuated::Punctuated::<SynExpr, syn::Token![,]>::parse_terminated
        .parse2(mac.tokens.clone())
        .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
    let mut text = String::new();
    for arg in args {
        if let Some(literal) = preprocess::concat_literal(&arg)
            .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?
        {
            text.push_str(&literal);
            continue;
        }
        let value = evaluate(&arg, names, None)?;
        let piece = match value {
            ConstantValue::Str(value) => value,
            ConstantValue::Bool(value) => value.to_string(),
            ConstantValue::Char(value) => value.to_string(),
            ConstantValue::Float(crate::types::FloatValue::F32(bits)) => {
                f32::from_bits(bits).to_string()
            }
            ConstantValue::Float(crate::types::FloatValue::F64(bits)) => {
                f64::from_bits(bits).to_string()
            }
            _ => {
                let (bits, width) = int_value(&value).ok_or_else(|| {
                    vec![unsupported_shape(
                        "concat! requires scalar or string constants",
                        arg.span(),
                    )]
                })?;
                if width.signed() {
                    (bits as i128).to_string()
                } else {
                    bits.to_string()
                }
            }
        };
        text.push_str(&piece);
    }
    Ok(ConstantValue::Str(text))
}

pub(super) fn evaluate(
    expr: &SynExpr,
    names: &Names,
    hint: Option<&ValueType>,
) -> Result<ConstantValue> {
    use ConstantValue::*;
    let span = expr.span();
    let unsupported_expr = || vec![unsupported("constant expression", span)];
    match expr {
        SynExpr::Macro(mac) if mac.mac.path.is_ident("concat") => concat(&mac.mac, names),
        SynExpr::Paren(value) => evaluate(&value.expr, names, hint),
        SynExpr::Group(value) => evaluate(&value.expr, names, hint),
        SynExpr::Lit(value) => match &value.lit {
            Lit::Int(literal) => literal_int(literal, false, names, hint),
            Lit::Bool(value) => Ok(Bool(value.value)),
            Lit::Float(value) => Ok(Float(float_literal(value, hint)?)),
            Lit::Char(value) => Ok(Char(value.value())),
            Lit::Byte(value) => Ok(Integer(value.value().into(), IntWidth::U8)),
            Lit::Str(value) => Ok(Str(value.value())),
            Lit::ByteStr(value) => Ok(Bytes(value.value())),
            _ => Err(unsupported_expr()),
        },
        SynExpr::Path(path) => {
            if let Some(value) = traits::constant(path, names)? {
                return Ok(value);
            }
            let path = path_name(&path.path)?;
            lookup(&path, names, span)?.ok_or_else(|| {
                vec![unsupported_shape(
                    format!("unknown or private constant '{path}'"),
                    span,
                )]
            })
        }
        SynExpr::Tuple(tuple) if matches!(hint, Some(ValueType::Tuple(_))) => {
            let Some(ValueType::Tuple(types)) = hint else {
                unreachable!()
            };
            if tuple.elems.len() != types.len() {
                return Err(unsupported_expr());
            }
            let fields = tuple
                .elems
                .iter()
                .zip(types)
                .map(|(expr, ty)| {
                    let value = evaluate(expr, names, Some(ty))?;
                    require_type(&value, ty, expr.span())?;
                    Ok(value)
                })
                .collect::<Result<_>>()?;
            Ok(Tuple(fields))
        }
        SynExpr::Array(_) | SynExpr::Repeat(_) if matches!(hint, Some(ValueType::Array(..))) => {
            let Some(ValueType::Array(element, length)) = hint else {
                unreachable!()
            };
            let values = constant_array(expr, names, element)?;
            if values.len() != *length {
                return Err(unsupported_expr());
            }
            Ok(Array((**element).clone(), values))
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
                (syn::UnOp::Not(_), value) if int_value(&value).is_some() => {
                    let (bits, width) = int_value(&value).unwrap();
                    Ok(truncate(!bits, width))
                }
                (syn::UnOp::Neg(_), Float(crate::types::FloatValue::F32(bits))) => {
                    Ok(Float(crate::types::FloatValue::F32(bits ^ (1 << 31))))
                }
                (syn::UnOp::Neg(_), Float(crate::types::FloatValue::F64(bits))) => {
                    Ok(Float(crate::types::FloatValue::F64(bits ^ (1 << 63))))
                }
                (syn::UnOp::Neg(_), value)
                    if int_value(&value).is_some_and(|(_, width)| width.signed()) =>
                {
                    let (bits, width) = int_value(&value).unwrap();
                    checked_int((bits as i128).checked_neg(), width, span)
                }
                _ => Err(unsupported_expr()),
            }
        }
        SynExpr::Cast(cast) => {
            let target = lower_type(&cast.ty, names)?;
            let value = evaluate(&cast.expr, names, None)?;
            if !value.ty().casts_to(&target) {
                return Err(unsupported_expr());
            }
            let cast = match value {
                Float(value) => Value::Float(value),
                Char(value) => Value::Char(value),
                Bool(value) => Value::Bool(value),
                value => {
                    let (bits, width) = int_value(&value).ok_or_else(unsupported_expr)?;
                    Value::from_integer(width, bits as i128)
                }
            };
            Ok(match cast.cast(&target).map_err(|_| unsupported_expr())? {
                Value::Float(value) => Float(value),
                Value::Char(value) => Char(value),
                value => {
                    let (width, bits) = value.integer().map_err(|_| unsupported_expr())?;
                    truncate(bits as u128, width)
                }
            })
        }
        SynExpr::Binary(binary) => binary_value(binary, names, hint),
        SynExpr::Call(call) => const_call(call, names),
        SynExpr::Const(block) => const_block(&block.block, names, hint),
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
            let element = match hint {
                Some(ValueType::Slice(element, false)) => element.as_ref(),
                None => &ValueType::U8,
                _ => return Err(unsupported_expr()),
            };
            let values = constant_array(&reference.expr, names, element)?;
            if *element == ValueType::U8 {
                return Ok(Bytes(
                    values
                        .into_iter()
                        .map(|value| {
                            let Integer(byte, _) = value else {
                                unreachable!()
                            };
                            byte as u8
                        })
                        .collect(),
                ));
            }
            Ok(Slice(element.clone(), values))
        }
        _ => Err(unsupported_expr()),
    }
}

fn constant_array(
    expr: &SynExpr,
    names: &Names,
    element: &ValueType,
) -> Result<Vec<ConstantValue>> {
    let evaluate_element = |expr: &SynExpr| {
        let value = evaluate(expr, names, Some(element))?;
        require_type(&value, element, expr.span())?;
        Ok(value)
    };
    match expr {
        SynExpr::Paren(expr) => constant_array(&expr.expr, names, element),
        SynExpr::Group(expr) => constant_array(&expr.expr, names, element),
        SynExpr::Array(array) => array.elems.iter().map(evaluate_element).collect(),
        SynExpr::Repeat(repeat) => {
            let len = array_length(&repeat.len, names)?;
            let value = evaluate_element(&repeat.expr)?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(len)
                .map_err(|err| vec![unsupported_shape(err.to_string(), expr.span())])?;
            values.resize(len, value);
            Ok(values)
        }
        SynExpr::Path(_) => match evaluate(expr, names, None)? {
            ConstantValue::Array(actual, values) if actual == *element => Ok(values),
            _ => Err(vec![unsupported("constant array borrow", expr.span())]),
        },
        _ => Err(vec![unsupported("constant array borrow", expr.span())]),
    }
}

fn const_call(call: &syn::ExprCall, names: &Names) -> Result<ConstantValue> {
    let span = call.span();
    let unknown = || {
        vec![unsupported_shape(
            "constant evaluation requires a supported const fn",
            span,
        )]
    };
    if names.const_depth >= 128 {
        return Err(vec![unsupported_shape(
            "const fn evaluation exceeded its recursion limit",
            span,
        )]);
    }
    let SynExpr::Path(path) = call.func.as_ref() else {
        return Err(unknown());
    };
    if path.qself.is_some() {
        return Err(unknown());
    }
    let spelling = path_name(&path.path)?;
    let id = names
        .function(&spelling, span)?
        .or_else(|| names.local_const_function(&spelling))
        .ok_or_else(unknown)?;
    let local = names.local_key(&id);
    let (source, key) = if names.unit.is_empty() || local != id {
        (names.clone(), local)
    } else {
        let (unit, key) = id.split_once("::").ok_or_else(unknown)?;
        let scopes = names.definition_scopes.upgrade().ok_or_else(unknown)?;
        let source = scopes.borrow().get(unit).cloned().ok_or_else(unknown)?;
        (source, key)
    };
    let (location, function) = source
        .declarations
        .const_functions
        .get(key)
        .ok_or_else(unknown)?;
    if function.sig.unsafety.is_some() || !function.sig.generics.params.is_empty() {
        return Err(unknown());
    }
    let mut scope = source.in_definition(&source.unit, &location.module);
    scope.const_depth = names.const_depth + 1;
    let (params, signature) = lower_fn_signature(function, &scope)?;
    generics::check_arity(&spelling, call.args.len(), params.len(), span)?;
    for ((name, ty), argument) in params.into_iter().zip(signature.params).zip(&call.args) {
        let value = evaluate(argument, names, Some(&ty))?;
        require_type(&value, &ty, argument.span())?;
        scope.const_args.insert(name, value);
    }
    let value = const_block(&function.block, &scope, Some(&signature.result))?;
    require_type(&value, &signature.result, span)?;
    Ok(value)
}

fn const_block(block: &Block, names: &Names, hint: Option<&ValueType>) -> Result<ConstantValue> {
    let mut scope = names.clone();
    for (index, stmt) in block.stmts.iter().enumerate() {
        match stmt {
            SynStmt::Local(local) => {
                let (pat, ty) = match &local.pat {
                    Pat::Type(typed) => (typed.pat.as_ref(), Some(lower_type(&typed.ty, &scope)?)),
                    pat => (pat, None),
                };
                let name = binding_name(pat)?;
                let init = local
                    .init
                    .as_ref()
                    .filter(|init| init.diverge.is_none())
                    .ok_or_else(|| {
                        vec![unsupported(
                            "constant binding without an initializer",
                            local.span(),
                        )]
                    })?;
                let value = evaluate(&init.expr, &scope, ty.as_ref())?;
                if let Some(ty) = &ty {
                    require_type(&value, ty, local.span())?;
                }
                scope.const_args.insert(name, value);
            }
            SynStmt::Expr(SynExpr::Return(ret), _) if index + 1 == block.stmts.len() => {
                if let Some(value) = &ret.expr {
                    return evaluate(value, &scope, hint);
                }
                break;
            }
            SynStmt::Expr(expr, None) if index + 1 == block.stmts.len() => {
                return evaluate(expr, &scope, hint);
            }
            _ => break,
        }
    }
    Err(vec![unsupported(
        "constant block without a supported result expression",
        block.span(),
    )])
}

fn literal_int(
    literal: &syn::LitInt,
    negate: bool,
    names: &Names,
    hint: Option<&ValueType>,
) -> Result<ConstantValue> {
    let span = literal.span();
    match integer_literal(
        literal,
        negate,
        hint,
        to_provenance(Path::new(&names.module), span),
        span,
    )? {
        Expr::IntLit(value, width, _) => Ok(ConstantValue::Integer(value, width)),
        Expr::WideIntLit(value, width, _) => Ok(ConstantValue::WideInteger(value, width)),
        _ => unreachable!(),
    }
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
        && generics::unsuffixed_number(&expr.left)
        && !generics::unsuffixed_number(&expr.right)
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
        (Float(a), Float(b)) => {
            use crate::types::IntOp;
            let op = match expr.op {
                BinOp::Add(_) => FloatOp::Add,
                BinOp::Sub(_) => FloatOp::Sub,
                BinOp::Mul(_) => FloatOp::Mul,
                BinOp::Div(_) => FloatOp::Binary(IntOp::Div),
                BinOp::Eq(_) => FloatOp::Binary(IntOp::Eq),
                BinOp::Ne(_) => FloatOp::Binary(IntOp::Ne),
                BinOp::Lt(_) => FloatOp::Binary(IntOp::Lt),
                BinOp::Le(_) => FloatOp::Binary(IntOp::Le),
                BinOp::Gt(_) => FloatOp::Binary(IntOp::Gt),
                BinOp::Ge(_) => FloatOp::Binary(IntOp::Ge),
                _ => return Err(invalid()),
            };
            match eval_float(a, b, op).map_err(|_| invalid())? {
                Value::Float(value) => Ok(Float(value)),
                Value::Bool(value) => Ok(Bool(value)),
                _ => unreachable!(),
            }
        }
        (Char(a), Char(b)) => Ok(Bool(match expr.op {
            BinOp::Eq(_) => a == b,
            BinOp::Ne(_) => a != b,
            BinOp::Lt(_) => a < b,
            BinOp::Le(_) => a <= b,
            BinOp::Gt(_) => a > b,
            BinOp::Ge(_) => a >= b,
            _ => return Err(invalid()),
        })),
        (a, b) if int_value(&a).is_some() && int_value(&b).is_some() => {
            let (a, width) = int_value(&a).unwrap();
            let (b, _) = int_value(&b).unwrap();
            if !width.signed() {
                let value = match expr.op {
                    BinOp::Add(_) => a.checked_add(b),
                    BinOp::Sub(_) => a.checked_sub(b),
                    BinOp::Mul(_) => a.checked_mul(b),
                    BinOp::Div(_) => a.checked_div(b),
                    BinOp::Rem(_) => a.checked_rem(b),
                    BinOp::BitAnd(_) => Some(a & b),
                    BinOp::BitOr(_) => Some(a | b),
                    BinOp::BitXor(_) => Some(a ^ b),
                    BinOp::Shl(_) if b < u128::from(width.bits()) => {
                        return Ok(truncate(a << b, width))
                    }
                    BinOp::Shr(_) if b < u128::from(width.bits()) => {
                        return Ok(truncate(a >> b, width))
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
                return value
                    .filter(|n| *n <= width.max())
                    .map(|n| truncate(n, width))
                    .ok_or_else(|| const_overflow(span));
            }
            let (a, b) = (a as i128, b as i128);
            let checked = match expr.op {
                BinOp::Add(_) => a.checked_add(b),
                BinOp::Sub(_) => a.checked_sub(b),
                BinOp::Mul(_) => a.checked_mul(b),
                BinOp::Div(_) => a.checked_div(b),
                BinOp::Rem(_) if width.signed() && (a, b) == (width.min(), -1) => None,
                BinOp::Rem(_) => a.checked_rem(b),
                BinOp::BitAnd(_) => Some(a & b),
                BinOp::BitOr(_) => Some(a | b),
                BinOp::BitXor(_) => Some(a ^ b),
                BinOp::Shl(_) | BinOp::Shr(_) if (0..i128::from(width.bits())).contains(&b) => {
                    return Ok(truncate(
                        (if matches!(expr.op, BinOp::Shl(_)) {
                            a << b
                        } else {
                            a >> b
                        }) as u128,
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
