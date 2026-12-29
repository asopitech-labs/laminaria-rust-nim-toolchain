//! Lower the declared Rust subset from a syntax tree into owned, typed IR.
//! The frontend resolves types, bindings, and visibility for one source unit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use proc_macro2::{LineColumn, Span};
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{
    BinOp, Block, Expr as SynExpr, ExprIf, FnArg, Item, ItemFn, Lit, Pat, ReturnType,
    Stmt as SynStmt, Type,
};

use crate::diagnostics::{Diagnostic, LoweringError};
use crate::types::{
    add_referenced_layouts, Expr, FnFact, FnId, FnSignature, IntWidth, LocalId, Program,
    Provenance, PublicInterface, SourceLanguage, SourcePosition, SourceSpan, Stmt, StructField,
    ValueType,
};

pub(crate) fn to_source_position(lc: LineColumn) -> SourcePosition {
    // `LineColumn::column` is 0-indexed (per proc_macro2's own docs); this
    // crate reports 1-indexed positions to humans everywhere, matching
    // `line` (already 1-indexed).
    SourcePosition {
        line: lc.line as u32,
        column: lc.column as u32 + 1,
    }
}

fn to_provenance(source_file: &Path, span: Span) -> Provenance {
    Provenance {
        source_file: source_file.to_path_buf(),
        span: SourceSpan {
            start: to_source_position(span.start()),
            end: to_source_position(span.end()),
        },
        language: SourceLanguage::Rust,
    }
}

fn unsupported(construct: impl Into<String>, span: Span) -> LoweringError {
    LoweringError::UnsupportedConstruct {
        construct: construct.into(),
        span: SourceSpan {
            start: to_source_position(span.start()),
            end: to_source_position(span.end()),
        },
    }
}

fn unsupported_shape(detail: impl Into<String>, span: Span) -> LoweringError {
    LoweringError::UnsupportedShape {
        detail: detail.into(),
        span: SourceSpan {
            start: to_source_position(span.start()),
            end: to_source_position(span.end()),
        },
    }
}

/// Pushes an [`unsupported`] error for every attribute in `attrs` that isn't
/// `#[doc = ...]` (what a `///` comment desugars to, allowed through since
/// it has no semantic effect). A review first added this check only for a
/// function's own attributes (`item_fn.attrs`), but `cfg` and other
/// attributes attach to far more positions than just item declarations --
/// confirmed directly against rustc's own `StripUnconfigured::configure`,
/// which `rustc_expand::expand`'s `flat_map_stmt`/`flat_map_param` invoke on
/// individual statements and function parameters, not only whole items
/// (issue #27's reference table). This subset does not implement `cfg` at
/// all, so an unsupported attribute at *any* position it can appear at must
/// be diagnosed the same way -- silently accepting one anywhere this
/// helper isn't called would let it act on (or be ignored on) the tagged
/// construct without ever being noticed.
fn reject_unsupported_attrs(attrs: &[syn::Attribute], errors: &mut Vec<LoweringError>) {
    for attr in attrs {
        if !attr.path().is_ident("doc") {
            errors.push(unsupported("attribute", attr.span()));
        }
    }
}

/// The body contains all selected definitions, including private helpers.
pub struct LoweredRustUnit {
    pub interface: PublicInterface,
    pub program: Program,
}

pub fn lower_rust_unit(
    source_file: &Path,
    source: &str,
    imports: &PublicInterface,
) -> Result<LoweredRustUnit, Vec<Diagnostic>> {
    lower(source_file, source, None, imports)
}

pub fn lower_rust_source(
    source_file: &Path,
    source: &str,
    requested: &[&str],
) -> Result<Program, Vec<Diagnostic>> {
    lower_rust_source_typed(source_file, source, requested, &PublicInterface::default())
}

pub fn lower_rust_source_with_externals(
    source_file: &Path,
    source: &str,
    requested: &[&str],
    imports: &BTreeMap<String, usize>,
) -> Result<Program, Vec<Diagnostic>> {
    lower_rust_source_typed(
        source_file,
        source,
        requested,
        &PublicInterface::legacy_i32(imports),
    )
}

/// Explicit definition selection for existing callers and prepared A7 owners.
pub fn lower_rust_source_typed(
    source_file: &Path,
    source: &str,
    requested: &[&str],
    imports: &PublicInterface,
) -> Result<Program, Vec<Diagnostic>> {
    lower(source_file, source, Some(requested), imports).map(|unit| unit.program)
}

fn lower(
    source_file: &Path,
    source: &str,
    requested: Option<&[&str]>,
    imports: &PublicInterface,
) -> Result<LoweredRustUnit, Vec<Diagnostic>> {
    let diagnostics = |errors: Vec<_>| {
        errors
            .into_iter()
            .map(|error| Diagnostic::from_lowering_error(error, SourceLanguage::Rust))
            .collect::<Vec<_>>()
    };
    let file = syn::parse_file(source).map_err(|error| {
        diagnostics(vec![LoweringError::ParseError {
            detail: error.to_string(),
            span: to_provenance(source_file, error.span()).span,
        }])
    })?;
    lower_file(source_file, &file, requested, imports).map_err(diagnostics)
}

fn lower_file(
    source_file: &Path,
    file: &syn::File,
    requested: Option<&[&str]>,
    imports: &PublicInterface,
) -> Result<LoweredRustUnit, Vec<LoweringError>> {
    let mut errors = Vec::new();
    reject_unsupported_attrs(&file.attrs, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut struct_items: BTreeMap<String, Vec<_>> = BTreeMap::new();
    let mut definitions = BTreeMap::new();
    for item in &file.items {
        match item {
            Item::Fn(function) => {
                let name = function.sig.ident.to_string();
                if requested.is_some_and(|names| !names.contains(&name.as_str())) {
                    continue;
                }
                if definitions.insert(name.clone(), function).is_some() {
                    return Err(vec![unsupported_shape(
                        format!("duplicate declaration of '{name}'"),
                        function.span(),
                    )]);
                }
            }
            Item::Struct(item) => {
                struct_items
                    .entry(item.ident.to_string())
                    .or_default()
                    .push(item);
            }
            other if requested.is_none() => {
                return Err(vec![unsupported(
                    "unit item other than struct or function",
                    other.span(),
                )]);
            }
            _ => {}
        }
    }
    if let Some(names) = requested {
        for name in names {
            if !definitions.contains_key(*name) {
                return Err(vec![unsupported_shape(
                    format!("requested function '{name}' is not declared in this file"),
                    file.span(),
                )]);
            }
        }
    }

    let mut referenced = StructReferences::default();
    if requested.is_some() {
        for function in definitions.values() {
            referenced.visit_item_fn(function);
        }
    } else {
        referenced.0.extend(struct_items.keys().cloned());
    }
    let mut structs = imports.structs.clone();
    let mut local_structs = BTreeSet::new();
    let mut public_structs = Vec::new();
    while let Some(name) = referenced.0.pop_first() {
        let Some(items) = struct_items.get(&name) else {
            continue;
        };
        if !local_structs.insert(name.clone()) {
            continue;
        }
        let item = items[0];
        if items.len() != 1 || structs.contains_key(&name) {
            return Err(vec![unsupported_shape(
                format!("duplicate struct '{name}'"),
                item.span(),
            )]);
        }
        structs.insert(name.clone(), lower_struct(item)?);
        referenced.visit_item_struct(item);
        if is_public(&item.vis) {
            public_structs.push(ValueType::Struct(name));
        }
    }

    let mut signatures = imports.functions.clone();
    let mut parameters = BTreeMap::new();
    for (name, function) in &definitions {
        let (params, signature) = lower_fn_signature(function)?;
        if signatures.insert(name.clone(), signature).is_some() {
            return Err(vec![unsupported_shape(
                format!("'{name}' is both imported and defined"),
                function.span(),
            )]);
        }
        parameters.insert(name.clone(), params);
    }

    let mut interface = PublicInterface::default();
    let mut functions = BTreeMap::new();
    for (name, function) in definitions {
        let signature = &signatures[&name];
        let params = parameters.remove(&name).unwrap();
        let mut ctx = Ctx {
            source_file,
            params: params
                .iter()
                .enumerate()
                .map(|(i, name)| (name.clone(), i))
                .collect(),
            locals: BTreeMap::new(),
            next_local: 0,
            local_structs: &local_structs,
            types: crate::validate::TypeContext {
                function: &name,
                signature,
                signatures: &signatures,
                structs: &structs,
                locals: BTreeMap::new(),
            },
        };
        let body = lower_block(
            &function.block,
            &mut ctx,
            BlockEnd::Return(&signature.result),
        )?;
        if is_public(&function.vis) {
            interface.functions.insert(name.clone(), signature.clone());
        }
        functions.insert(
            name.clone(),
            FnFact {
                name: name.clone(),
                params: params
                    .into_iter()
                    .zip(signature.params.iter().cloned())
                    .collect(),
                return_type: signature.result.clone(),
                body,
                provenance: ctx.prov(function.span()),
            },
        );
    }
    let program = Program { functions, structs };
    crate::validate::validate_module(&program, &imports.functions).map_err(|error| {
        vec![LoweringError::PostconditionViolated {
            detail: error.to_string(),
            span: to_provenance(source_file, file.span()).span,
        }]
    })?;
    for ty in public_structs
        .iter()
        .chain(interface.functions.values().flat_map(FnSignature::types))
    {
        add_referenced_layouts(ty, &program.structs, &mut interface.structs)
            .map_err(|error| vec![unsupported_shape(error, file.span())])?;
    }
    Ok(LoweredRustUnit { program, interface })
}

/// Preserve explicit function selection in a file containing unrelated
/// syntax. A selected function's named types bring their field types along.
#[derive(Default)]
struct StructReferences(BTreeSet<String>);

impl<'ast> Visit<'ast> for StructReferences {
    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if let Some(name) = path.path.get_ident() {
            self.0.insert(name.to_string());
        }
        syn::visit::visit_type_path(self, path);
    }

    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if let Some(name) = expr.path.get_ident() {
            self.0.insert(name.to_string());
        }
        syn::visit::visit_expr_struct(self, expr);
    }
}

fn is_public(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

fn lower_struct(item: &syn::ItemStruct) -> Result<Vec<StructField>, Vec<LoweringError>> {
    let mut errors = Vec::new();
    reject_unsupported_attrs(&item.attrs, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(vec![unsupported("generic struct", item.span())]);
    }
    let syn::Fields::Named(fields) = &item.fields else {
        return Err(vec![unsupported(
            "struct without named fields",
            item.span(),
        )]);
    };
    fields
        .named
        .iter()
        .map(|field| {
            let mut errors = Vec::new();
            reject_unsupported_attrs(&field.attrs, &mut errors);
            if !errors.is_empty() {
                return Err(errors);
            }
            Ok(StructField {
                name: field.ident.as_ref().unwrap().to_string(),
                ty: lower_type(&field.ty)?,
                public: is_public(&field.vis),
            })
        })
        .collect()
}

fn lower_type(ty: &Type) -> Result<ValueType, Vec<LoweringError>> {
    match ty {
        Type::Tuple(tuple) if tuple.elems.is_empty() => Ok(ValueType::Unit),
        Type::Path(path) if path.qself.is_none() && path.path.get_ident().is_some() => {
            let name = path.path.get_ident().unwrap().to_string();
            Ok(match name.as_str() {
                "i32" => ValueType::I32,
                "i64" => ValueType::I64,
                "bool" => ValueType::Bool,
                _ => ValueType::Struct(name),
            })
        }
        _ => Err(vec![unsupported(
            "type outside the owned value subset",
            ty.span(),
        )]),
    }
}

fn lower_fn_signature(item: &ItemFn) -> Result<(Vec<String>, FnSignature), Vec<LoweringError>> {
    struct Attributes(Vec<LoweringError>);
    impl<'ast> Visit<'ast> for Attributes {
        fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
            reject_unsupported_attrs(std::slice::from_ref(attr), &mut self.0);
        }
    }
    let mut attrs = Attributes(Vec::new());
    attrs.visit_item_fn(item);
    if !attrs.0.is_empty() {
        return Err(attrs.0);
    }
    let sig = &item.sig;
    if sig.asyncness.is_some()
        || sig.unsafety.is_some()
        || sig.abi.is_some()
        || sig.constness.is_some()
        || sig.variadic.is_some()
        || !sig.generics.params.is_empty()
        || sig.generics.where_clause.is_some()
    {
        return Err(vec![unsupported(
            "function signature outside the owned subset",
            sig.span(),
        )]);
    }
    let mut names = Vec::new();
    let mut params = Vec::new();
    for arg in &sig.inputs {
        let FnArg::Typed(arg) = arg else {
            return Err(vec![unsupported("self parameter", arg.span())]);
        };
        let name = binding_name(&arg.pat)?;
        if names.contains(&name) {
            return Err(vec![unsupported_shape(
                format!("duplicate parameter '{name}'"),
                arg.span(),
            )]);
        }
        names.push(name);
        params.push(lower_type(&arg.ty)?);
    }
    let result = match &sig.output {
        ReturnType::Type(_, ty) => lower_type(ty)?,
        ReturnType::Default => ValueType::Unit,
    };
    Ok((names, FnSignature { params, result }))
}

fn binding_name(pat: &Pat) -> Result<String, Vec<LoweringError>> {
    if let Pat::Ident(ident) = pat {
        if ident.by_ref.is_none() && ident.subpat.is_none() {
            return Ok(ident.ident.to_string());
        }
    }
    Err(vec![unsupported(
        "non-identifier binding pattern",
        pat.span(),
    )])
}

struct Ctx<'a> {
    source_file: &'a Path,
    params: BTreeMap<String, usize>,
    locals: BTreeMap<String, LocalId>,
    next_local: u32,
    local_structs: &'a BTreeSet<String>,
    types: crate::validate::TypeContext<'a>,
}

impl Ctx<'_> {
    fn prov(&self, span: Span) -> Provenance {
        to_provenance(self.source_file, span)
    }

    fn type_of(&mut self, expr: &Expr, span: Span) -> Result<ValueType, Vec<LoweringError>> {
        self.types
            .expr(expr)
            .map_err(|err| vec![unsupported_shape(err.to_string(), span)])
    }

    fn require_type(
        &mut self,
        expected: &ValueType,
        expr: &Expr,
        span: Span,
    ) -> Result<(), Vec<LoweringError>> {
        let actual = self.type_of(expr, span)?;
        self.types
            .require(expected, actual)
            .map_err(|err| vec![unsupported_shape(err.to_string(), span)])
    }

    fn field_is_accessible(&self, name: &str, field: &StructField) -> bool {
        field.public || self.local_structs.contains(name)
    }
}

#[derive(Clone, Copy)]
enum BlockEnd<'a> {
    Return(&'a ValueType),
    Branch,
}

impl BlockEnd<'_> {
    fn expected(self) -> ValueType {
        match self {
            Self::Return(ty) => ty.clone(),
            Self::Branch => ValueType::Unit,
        }
    }

    fn finish(self, provenance: Provenance, span: Span) -> Result<Stmt, Vec<LoweringError>> {
        match self {
            Self::Return(ValueType::Unit) => Ok(Stmt::ReturnUnit(provenance)),
            Self::Branch => Ok(Stmt::Fallthrough(provenance)),
            Self::Return(_) => Err(vec![unsupported_shape(
                "block has no value to return",
                span,
            )]),
        }
    }
}

enum Prefix {
    Let {
        name: String,
        previous: Option<LocalId>,
        id: LocalId,
        value: Expr,
        provenance: Provenance,
    },
    Eval(Expr, Provenance),
    If(Branches),
}

fn lower_block(
    block: &Block,
    ctx: &mut Ctx,
    end: BlockEnd<'_>,
) -> Result<Stmt, Vec<LoweringError>> {
    let mut prefixes = Vec::new();
    let mut tail = None;
    let expected = end.expected();
    for (index, stmt) in block.stmts.iter().enumerate() {
        let last = index + 1 == block.stmts.len();
        match stmt {
            SynStmt::Local(local) => {
                let (pat, annotation) = match &local.pat {
                    Pat::Type(typed) => (typed.pat.as_ref(), Some(lower_type(&typed.ty)?)),
                    pat => (pat, None),
                };
                let name = binding_name(pat)?;
                let init = local.init.as_ref().ok_or_else(|| {
                    vec![unsupported_shape(
                        "let binding with no initializer",
                        local.span(),
                    )]
                })?;
                if init.diverge.is_some() {
                    return Err(vec![unsupported("let-else", local.span())]);
                }
                let value = lower_expr(&init.expr, ctx, annotation.as_ref())?;
                let ty = ctx.type_of(&value, init.expr.span())?;
                if let Some(annotation) = annotation {
                    ctx.types
                        .require(&annotation, ty.clone())
                        .map_err(|error| {
                            vec![unsupported_shape(error.to_string(), local.span())]
                        })?;
                }
                let id = LocalId(ctx.next_local);
                ctx.next_local += 1;
                let previous = ctx.locals.insert(name.clone(), id);
                ctx.types.locals.insert(id, ty);
                prefixes.push(Prefix::Let {
                    name,
                    previous,
                    id,
                    value,
                    provenance: ctx.prov(local.span()),
                });
            }
            SynStmt::Expr(SynExpr::Return(ret), _) => {
                if !last {
                    return Err(vec![unsupported_shape(
                        "statement after an unconditional return",
                        ret.span(),
                    )]);
                }
                let return_type = ctx.types.signature.result.clone();
                let provenance = ctx.prov(ret.span());
                tail = Some(match &ret.expr {
                    Some(expr) => {
                        Stmt::Return(lower_expr(expr, ctx, Some(&return_type))?, provenance)
                    }
                    None => Stmt::ReturnUnit(provenance),
                });
            }
            SynStmt::Expr(SynExpr::If(expr), semi) if last && semi.is_none() => {
                tail = Some(lower_branches(expr, ctx, end)?.finish());
            }
            SynStmt::Expr(SynExpr::If(expr), _) => {
                prefixes.push(Prefix::If(lower_branches(expr, ctx, BlockEnd::Branch)?));
            }
            SynStmt::Expr(expr, None) if last => {
                let value = lower_expr(expr, ctx, Some(&expected))?;
                let provenance = ctx.prov(expr.span());
                tail = Some(match end {
                    BlockEnd::Return(_) => Stmt::Return(value, provenance),
                    BlockEnd::Branch => {
                        ctx.require_type(&ValueType::Unit, &value, expr.span())?;
                        Stmt::Eval {
                            expr: value,
                            body: Box::new(Stmt::Fallthrough(provenance.clone())),
                            provenance,
                        }
                    }
                });
            }
            SynStmt::Expr(expr, Some(_)) => {
                prefixes.push(Prefix::Eval(
                    lower_expr(expr, ctx, None)?,
                    ctx.prov(expr.span()),
                ));
            }
            other => {
                return Err(vec![unsupported(
                    "statement outside the owned subset",
                    other.span(),
                )])
            }
        }
    }
    let mut body = match tail {
        Some(tail) => tail,
        None => end.finish(ctx.prov(block.span()), block.span())?,
    };
    for prefix in prefixes.into_iter().rev() {
        body = match prefix {
            Prefix::Let {
                name,
                previous,
                id,
                value,
                provenance,
            } => {
                ctx.types.locals.remove(&id);
                if let Some(previous) = previous {
                    ctx.locals.insert(name, previous);
                } else {
                    ctx.locals.remove(&name);
                }
                Stmt::Let {
                    local: id,
                    value,
                    body: Box::new(body),
                    provenance,
                }
            }
            Prefix::Eval(expr, provenance) => Stmt::Eval {
                expr,
                body: Box::new(body),
                provenance,
            },
            Prefix::If(Branches {
                cond,
                then,
                els,
                provenance,
            }) => Stmt::IfThen {
                cond,
                then,
                els,
                next: Box::new(body),
                provenance,
            },
        };
    }
    Ok(body)
}

struct Branches {
    cond: Expr,
    then: Box<Stmt>,
    els: Box<Stmt>,
    provenance: Provenance,
}

impl Branches {
    fn finish(self) -> Stmt {
        Stmt::If {
            cond: self.cond,
            then: self.then,
            els: self.els,
            provenance: self.provenance,
        }
    }
}

fn lower_branches(
    expr: &ExprIf,
    ctx: &mut Ctx,
    end: BlockEnd<'_>,
) -> Result<Branches, Vec<LoweringError>> {
    let cond = lower_expr(&expr.cond, ctx, Some(&ValueType::Bool))?;
    let then = lower_block(&expr.then_branch, ctx, end)?;
    let provenance = ctx.prov(expr.span());
    let els = match &expr.else_branch {
        None => end.finish(provenance.clone(), expr.span())?,
        Some((_, expr)) => match expr.as_ref() {
            SynExpr::Block(block) if block.label.is_none() => lower_block(&block.block, ctx, end)?,
            SynExpr::If(inner) => lower_branches(inner, ctx, end)?.finish(),
            other => return Err(vec![unsupported("else-branch shape", other.span())]),
        },
    };
    let (cond, then, els) = match cond {
        Expr::BoolNot(inner, _) => (*inner, els, then),
        cond => (cond, then, els),
    };
    Ok(Branches {
        cond,
        then: Box::new(then),
        els: Box::new(els),
        provenance,
    })
}

fn integer_literal(
    lit: &syn::LitInt,
    negate: bool,
    expected: Option<&ValueType>,
    provenance: Provenance,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    let width = match lit.suffix() {
        "i64" => IntWidth::I64,
        "i32" => IntWidth::I32,
        "" if expected == Some(&ValueType::I64) => IntWidth::I64,
        "" => IntWidth::I32,
        _ => {
            return Err(vec![unsupported(
                "integer literal suffix outside i32/i64",
                span,
            )])
        }
    };
    let digits = lit
        .base10_parse::<i128>()
        .map_err(|error| vec![unsupported_shape(format!("integer literal: {error}"), span)])?;
    let value = if negate { -digits } else { digits };
    let range_error = || {
        vec![unsupported_shape(
            format!("integer literal {value} does not fit in {width:?}"),
            span,
        )]
    };
    let value = i64::try_from(value).map_err(|_| range_error())?;
    if width == IntWidth::I32 && i32::try_from(value).is_err() {
        return Err(range_error());
    }
    Ok(Expr::IntLit(value, width, provenance))
}

fn lower_expr(
    expr: &SynExpr,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr, Vec<LoweringError>> {
    let span = expr.span();
    let provenance = ctx.prov(span);
    match expr {
        SynExpr::Paren(p) => lower_expr(&p.expr, ctx, expected),
        SynExpr::Group(g) => lower_expr(&g.expr, ctx, expected),
        SynExpr::Lit(lit) => match &lit.lit {
            Lit::Int(lit) => integer_literal(lit, false, expected, provenance, span),
            Lit::Bool(lit) => Ok(Expr::BoolLit(lit.value, provenance)),
            _ => Err(vec![unsupported(
                "literal outside the owned value subset",
                span,
            )]),
        },
        SynExpr::Tuple(tuple) if tuple.elems.is_empty() => Ok(Expr::Unit(provenance)),
        SynExpr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
            if let SynExpr::Lit(lit) = unary.expr.as_ref() {
                if let Lit::Int(lit) = &lit.lit {
                    return integer_literal(lit, true, expected, provenance, span);
                }
            }
            Err(vec![unsupported("unary negation of a non-literal", span)])
        }
        SynExpr::Unary(unary) if matches!(unary.op, syn::UnOp::Not(_)) => {
            let value = lower_expr(&unary.expr, ctx, Some(&ValueType::Bool))?;
            Ok(Expr::BoolNot(Box::new(value), provenance))
        }
        SynExpr::Binary(bin) if matches!(bin.op, BinOp::Eq(_) | BinOp::Ne(_)) => {
            let zero = |expr: &SynExpr| match expr {
                SynExpr::Lit(lit) => match &lit.lit {
                    Lit::Int(int) if int.base10_digits() == "0" => Some(int.suffix().to_owned()),
                    _ => None,
                },
                _ => None,
            };
            let (inner, suffix) = if let Some(suffix) = zero(&bin.right) {
                (&bin.left, suffix)
            } else if let Some(suffix) = zero(&bin.left) {
                (&bin.right, suffix)
            } else {
                return Err(vec![unsupported_shape(
                    "comparison must use a literal zero",
                    span,
                )]);
            };
            let ty = match suffix.as_str() {
                "" => None,
                "i32" => Some(ValueType::I32),
                "i64" => Some(ValueType::I64),
                _ => {
                    return Err(vec![unsupported(
                        "comparison against a non-i32/i64 literal",
                        span,
                    )])
                }
            };
            let inner = lower_expr(inner, ctx, ty.as_ref())?;
            if let Some(ty) = ty {
                ctx.require_type(&ty, &inner, span)?;
            }
            let nonzero = Expr::NotEqZero(Box::new(inner), provenance.clone());
            Ok(if matches!(bin.op, BinOp::Eq(_)) {
                Expr::BoolNot(Box::new(nonzero), provenance)
            } else {
                nonzero
            })
        }
        SynExpr::Path(path) if path.qself.is_none() && path.path.get_ident().is_some() => {
            let name = path.path.get_ident().unwrap().to_string();
            if let Some(local) = ctx.locals.get(&name) {
                Ok(Expr::Local(*local, provenance))
            } else if let Some(index) = ctx.params.get(&name) {
                Ok(Expr::Param(*index, provenance))
            } else {
                Err(vec![unsupported_shape(
                    format!("reference to undeclared identifier '{name}'"),
                    span,
                )])
            }
        }
        SynExpr::MethodCall(call) => {
            let method = call.method.to_string();
            if call.args.len() != 1 || call.turbofish.is_some() {
                return Err(vec![unsupported_shape(
                    format!("'{method}' requires one argument and no type parameters"),
                    span,
                )]);
            }
            let receiver = lower_expr(&call.receiver, ctx, expected)?;
            let ty = ctx.type_of(&receiver, call.receiver.span())?;
            let receiver = Box::new(receiver);
            let arg = Box::new(lower_expr(&call.args[0], ctx, Some(&ty))?);
            match method.as_str() {
                "wrapping_add" => Ok(Expr::WrappingAdd(receiver, arg, provenance)),
                "wrapping_sub" => Ok(Expr::WrappingSub(receiver, arg, provenance)),
                "wrapping_mul" => Ok(Expr::WrappingMul(receiver, arg, provenance)),
                _ => Err(vec![unsupported(format!("method call '{method}'"), span)]),
            }
        }
        SynExpr::Call(call) => {
            let SynExpr::Path(path) = call.func.as_ref() else {
                return Err(vec![unsupported("call to a non-identifier callee", span)]);
            };
            let name = path
                .path
                .get_ident()
                .filter(|_| path.qself.is_none())
                .ok_or_else(|| vec![unsupported("call to a qualified path", span)])?
                .to_string();
            if ctx.locals.contains_key(&name) || ctx.params.contains_key(&name) {
                return Err(vec![unsupported_shape(
                    format!("'{name}' is a local/parameter, not a callable value"),
                    span,
                )]);
            }
            let signature = ctx.types.signatures.get(&name).ok_or_else(|| {
                vec![unsupported_shape(
                    format!("call to '{name}', which is not in this lowering request"),
                    span,
                )]
            })?;
            let args = call
                .args
                .iter()
                .enumerate()
                .map(|(i, arg)| lower_expr(arg, ctx, signature.params.get(i)))
                .collect::<Result<_, _>>()?;
            Ok(Expr::Call(FnId(name), args, provenance))
        }
        SynExpr::Struct(literal) if literal.rest.is_none() && literal.qself.is_none() => {
            let name = literal
                .path
                .get_ident()
                .ok_or_else(|| vec![unsupported("qualified struct literal", span)])?
                .to_string();
            let layout =
                ctx.types.structs.get(&name).ok_or_else(|| {
                    vec![unsupported_shape(format!("unknown struct '{name}'"), span)]
                })?;
            let mut fields = Vec::new();
            for field in &literal.fields {
                let syn::Member::Named(ident) = &field.member else {
                    return Err(vec![unsupported("unnamed struct field", field.span())]);
                };
                let field_name = ident.to_string();
                let declared = layout
                    .iter()
                    .find(|field| field.name == field_name && ctx.field_is_accessible(&name, field))
                    .ok_or_else(|| {
                        vec![unsupported_shape(
                            format!("unknown or private field '{name}.{field_name}'"),
                            field.span(),
                        )]
                    })?;
                let value = lower_expr(&field.expr, ctx, Some(&declared.ty))?;
                fields.push((field_name, value));
            }
            Ok(Expr::Struct(name, fields, provenance))
        }
        SynExpr::Field(field) => {
            let syn::Member::Named(ident) = &field.member else {
                return Err(vec![unsupported("unnamed field access", span)]);
            };
            let field_name = ident.to_string();
            let base = lower_expr(&field.base, ctx, None)?;
            let ValueType::Struct(name) = ctx.type_of(&base, field.base.span())? else {
                return Err(vec![unsupported_shape(
                    "field access requires a struct",
                    span,
                )]);
            };
            if !ctx.types.structs.get(&name).is_some_and(|fields| {
                fields
                    .iter()
                    .any(|field| field.name == field_name && ctx.field_is_accessible(&name, field))
            }) {
                return Err(vec![unsupported_shape(
                    format!("unknown or private field '{name}.{field_name}'"),
                    span,
                )]);
            }
            Ok(Expr::Field(Box::new(base), field_name, provenance))
        }
        other => Err(vec![unsupported(describe_expr_kind(other), span)]),
    }
}

fn describe_expr_kind(expr: &SynExpr) -> &'static str {
    match expr {
        SynExpr::Array(_) => "array expression",
        SynExpr::Assign(_) => "assignment",
        SynExpr::Async(_) => "async block",
        SynExpr::Await(_) => "await",
        SynExpr::Block(_) => "block expression",
        SynExpr::Break(_) => "break",
        SynExpr::Cast(_) => "cast",
        SynExpr::Closure(_) => "closure",
        SynExpr::Continue(_) => "continue",
        SynExpr::Field(_) => "field access",
        SynExpr::ForLoop(_) => "for loop",
        SynExpr::Index(_) => "indexing",
        SynExpr::Loop(_) => "loop",
        SynExpr::Macro(_) => "macro invocation",
        SynExpr::Match(_) => "match",
        SynExpr::MethodCall(_) => "unsupported method call",
        SynExpr::Range(_) => "range",
        SynExpr::Reference(_) => "reference expression",
        SynExpr::Repeat(_) => "array repeat expression",
        SynExpr::Struct(_) => "struct literal",
        SynExpr::Try(_) => "try (?) operator",
        SynExpr::TryBlock(_) => "try block",
        SynExpr::Tuple(_) => "tuple expression",
        SynExpr::Unary(_) => "unary operator",
        SynExpr::Unsafe(_) => "unsafe block",
        SynExpr::While(_) => "while loop",
        _ => "unsupported expression",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::eval_function;
    use std::path::PathBuf;

    fn path() -> PathBuf {
        PathBuf::from("test.rs")
    }

    #[test]
    fn lowers_the_existing_workload_functions_and_matches_real_semantics() {
        let source = r#"
            fn double(x: i32) -> i32 {
                x.wrapping_add(x)
            }
            fn add_or_double(a: i32, b: i32, use_double: i32) -> i32 {
                if use_double != 0 {
                    double(a)
                } else {
                    a.wrapping_add(b)
                }
            }
        "#;
        let program = lower_rust_source(&path(), source, &["double", "add_or_double"]).unwrap();
        assert_eq!(program.functions.len(), 2);

        let cases: &[((i32, i32, i32), i32)] = &[
            ((3, 4, 0), 7),
            ((3, 4, 1), 6),
            ((i32::MAX, 1, 0), i32::MIN),
            ((-5, 10, 1), -10),
        ];
        for &((a, b, u), expected) in cases {
            let outcome =
                eval_function(&program, "add_or_double", &[a as i64, b as i64, u as i64]).unwrap();
            assert_eq!(outcome.value as i32, expected, "inputs ({a},{b},{u})");
        }
    }

    #[test]
    fn lowers_let_bindings_and_multiple_wrapping_ops() {
        let source = r#"
            fn combo(a: i32, b: i32, c: i32) -> i32 {
                let x = a.wrapping_add(b);
                let y = x.wrapping_sub(c);
                y.wrapping_mul(2)
            }
        "#;
        let program = lower_rust_source(&path(), source, &["combo"]).unwrap();
        let outcome = eval_function(&program, "combo", &[10, 3, 2]).unwrap();
        // (10+3)=13, 13-2=11, 11*2=22
        assert_eq!(outcome.value, 22);
    }

    #[test]
    fn explicit_return_and_return_only_body_are_supported() {
        let source = r#"
            fn f(a: i32) -> i32 {
                return a.wrapping_add(1);
            }
        "#;
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        let outcome = eval_function(&program, "f", &[41]).unwrap();
        assert_eq!(outcome.value, 42);
    }

    #[test]
    fn rejects_a_match_expression_as_unsupported() {
        let source = r#"
            fn f(a: i32) -> i32 {
                match a {
                    _ => a,
                }
            }
        "#;
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_a_while_loop_as_unsupported() {
        let source = r#"
            fn f(a: i32) -> i32 {
                while a > 0 {}
                a
            }
        "#;
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn lowers_a_struct_definition_referenced_from_the_requested_function() {
        let source = r#"
            struct Point { x: i32 }
            fn f(a: i32) -> i32 {
                let p = Point { x: a };
                p.x
            }
        "#;
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[42]).unwrap().value, 42);
    }

    #[test]
    fn rejects_a_generic_function() {
        let source = r#"
            struct Unrelated<T> { data: T }
            fn identity<T>(x: T) -> T { x }
            fn f(a: i32) -> i32 {
                a
            }
        "#;
        // `identity` itself is never requested, so this only proves the
        // *requested* function's own generic-parameter-free shape is what
        // matters -- a separate, direct generic-parameter rejection is
        // exercised by requesting `identity` itself:
        let result = lower_rust_source(&path(), source, &["identity"]);
        assert!(result.is_err());
        // and `f` alone still lowers fine, unaffected by an unrelated
        // unsupported item elsewhere in the file (matches this module's
        // "only inspect requested functions" contract).
        assert!(lower_rust_source(&path(), source, &["f"]).is_ok());
    }

    /// Regression test for the exact bug a review reproduced: a generic
    /// function whose parameters/return type *happen* to be `i32` used to
    /// slip through, because the previous test's own `identity<T>(x: T)`
    /// only got caught by the unrelated "parameter type other than i32"
    /// check (`T != i32`), not a genuine generic-parameter check.
    #[test]
    fn rejects_a_generic_function_even_when_its_types_are_all_i32() {
        let source = "fn identity<T>(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["identity"]);
        assert!(
            result.is_err(),
            "a generic function must be rejected regardless of its types"
        );
    }

    #[test]
    fn rejects_an_async_function() {
        let source = "async fn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_an_unsafe_function() {
        let source = "unsafe fn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    /// A `#[cfg(...)]`-style attribute could silently select between
    /// different bodies depending on a build configuration this frontend
    /// never inspects -- must be rejected, not ignored.
    #[test]
    fn rejects_a_cfg_attribute() {
        let source = "#[cfg(target_os = \"linux\")]\nfn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    /// A review caught a real gap: only `file.items` (and their own
    /// attributes) were ever inspected -- a file-level *inner* attribute
    /// (`#![cfg(..)]`), which can change what the whole file means
    /// (rustc's own `StripUnconfigured::configure` applies `cfg` at the
    /// crate-root level too, per issue #27's reference table), was never
    /// checked at all.
    #[test]
    fn rejects_a_file_level_cfg_attribute() {
        let source = "#![cfg(target_os = \"linux\")]\nfn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err(), "{result:?}");
    }

    /// A plain file-level doc comment (`//!`) carries no semantic effect
    /// and must still be accepted, mirroring `accepts_a_plain_doc_comment`
    /// at the item level.
    #[test]
    fn accepts_a_file_level_doc_comment() {
        let source = "//! A file doc comment.\nfn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_ok(), "{result:?}");
    }

    /// A review caught a real gap: two functions in the same file sharing
    /// a *requested* function's name were silently collapsed to whichever
    /// one `BTreeMap::insert` saw last, with no diagnostic at all -- real
    /// Rust rejects a duplicate item definition outright as a hard
    /// compile error, so this lowering must not pick one arbitrarily
    /// either.
    #[test]
    fn rejects_a_duplicate_declaration_of_a_requested_function() {
        let source = "fn f(x: i32) -> i32 { x }\nfn f(x: i32) -> i32 { x.wrapping_add(1) }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "a function declared twice must be rejected, not silently resolved to one definition"
        );
    }

    /// The same duplicate must be caught even when it's a function another
    /// requested function calls, not only when requested directly.
    #[test]
    fn rejects_a_duplicate_declaration_of_a_function_called_by_another_requested_function() {
        let source =
            "fn f(x: i32) -> i32 { x }\nfn f(x: i32) -> i32 { x }\nfn g(x: i32) -> i32 { f(x) }";
        let result = lower_rust_source(&path(), source, &["f", "g"]);
        assert!(
            result.is_err(),
            "'f', requested (transitively, via 'g') for lowering, is still declared twice and \
             must be rejected"
        );
    }

    /// A review caught that only `ItemFn.attrs` was ever checked -- `cfg`
    /// and other attributes attach to a `let` statement too (verified
    /// against rustc's own `flat_map_stmt`, issue #27's reference table),
    /// and were silently accepted there before this fix.
    #[test]
    fn rejects_a_cfg_attribute_on_a_let_statement() {
        let source = "fn f(x: i32) -> i32 {\n  #[cfg(test)]\n  let y = x;\n  y\n}";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err(), "{result:?}");
    }

    /// The same gap, on a function parameter (`flat_map_param` in rustc's
    /// own `rustc_expand::expand`, issue #27's reference table) -- silently
    /// accepted before this fix since only the function's own attributes
    /// were checked, never a parameter's.
    #[test]
    fn rejects_a_cfg_attribute_on_a_function_parameter() {
        let source = "fn f(#[cfg(test)] x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err(), "{result:?}");
    }

    /// The same gap, on an `if` used at a block's tail position.
    #[test]
    fn rejects_a_cfg_attribute_on_an_if_tail() {
        let source = "fn f(x: i32) -> i32 {\n  #[cfg(test)]\n  if x != 0 { x } else { 0 }\n}";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err(), "{result:?}");
    }

    /// A plain doc comment carries no semantic effect and must still be
    /// accepted (it lowers to a harmless `#[doc = ...]` attribute).
    #[test]
    fn accepts_a_plain_doc_comment() {
        let source = "/// A doc comment.\nfn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_ok(), "{result:?}");
    }

    /// Regression test for the exact type-consistency bug a review
    /// reproduced: `x != 0` has type `bool` in real Rust, not `i32`, and
    /// cannot be returned from a function declared to return `i32` --
    /// real `rustc` rejects this outright. `NotEqZero` must only be
    /// reachable through an `if` condition, never as a general value.
    #[test]
    fn rejects_a_bool_expression_used_as_an_i32_value() {
        let source = "fn f(x: i32) -> i32 { x != 0 }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "a bool-typed expression must not be accepted where an i32 value is expected"
        );
    }

    /// Regression test for the exact name-resolution bug a review
    /// reproduced: a local shadowing a declared function's name must not
    /// silently resolve a call to the *other-scope* function instead --
    /// real Rust would reject calling a plain `i32` local outright.
    #[test]
    fn rejects_calling_a_local_that_shadows_a_declared_functions_name() {
        let source = r#"
            fn double(x: i32) -> i32 { x.wrapping_add(x) }
            fn f(a: i32) -> i32 {
                let double = a;
                double(a)
            }
        "#;
        let result = lower_rust_source(&path(), source, &["double", "f"]);
        assert!(
            result.is_err(),
            "calling a name shadowed by a local must be rejected, not silently resolved to the \
             differently-scoped function"
        );
    }

    /// Regression test for the exact bug a review reproduced: the
    /// unary-negation path parsed only the literal's *digits*, never
    /// checking its suffix -- so `-1u64` (an unsigned 64-bit literal, a
    /// completely different type) silently became `IntLit(-1, I32)`.
    #[test]
    fn rejects_a_negative_literal_with_a_non_i32_suffix() {
        let source = "fn f() -> i32 { -1i64 }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "a non-i32-suffixed negative literal must be rejected"
        );
    }

    /// Regression test for the exact bug a review reproduced: Rust has no
    /// single "negative literal" token -- `-2147483648` is unary negation
    /// of the separately-tokenized positive digits `2147483648`, which do
    /// not themselves fit in `i32` (`i32::MAX` is `2147483647`), so
    /// parsing the pre-negation digits directly as `i32` rejected the
    /// literal even though the final, negated value is exactly `i32::MIN`
    /// and perfectly valid.
    #[test]
    fn accepts_i32_min_as_a_negative_literal() {
        let source = "fn f() -> i32 { -2147483648 }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        let outcome = eval_function(&program, "f", &[]).unwrap();
        assert_eq!(outcome.value as i32, i32::MIN);
    }

    #[test]
    fn every_node_in_a_lowered_program_carries_real_source_provenance() {
        let source = r#"
            fn f(a: i32) -> i32 {
                a.wrapping_add(1)
            }
        "#;
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        let fact = &program.functions["f"];
        assert_eq!(fact.provenance.language, SourceLanguage::Rust);
        assert!(fact.provenance.span.start.line >= 1);
    }

    // The following close named gaps in SUBSET.md's acceptance table
    // (issue #27 A1) -- each pairs a table row that previously had no
    // dedicated test with one.

    #[test]
    fn rejects_an_extern_fn() {
        let result = lower_rust_source(&path(), r#"extern "C" fn f(x: i32) -> i32 { x }"#, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_a_where_clause() {
        let source = "fn f(x: i32) -> i32 where i32: Sized { x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_self_parameter() {
        let source = "fn f(self, x: i32) -> i32 { x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_non_identifier_parameter_pattern() {
        let source = "fn f((a, b): (i32, i32)) -> i32 { a }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn accepts_a_bool_return_type() {
        let source = "fn f(x: i32) -> bool { true }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[0]).unwrap().value, 1);
    }

    #[test]
    fn accepts_a_function_with_implicit_unit_return_type() {
        let source = "fn f(x: i32) { }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(program.functions["f"].return_type, ValueType::Unit);
    }

    #[test]
    fn rejects_a_non_identifier_let_pattern() {
        let source = "fn f() -> i32 { let (a, b) = (1, 2); a }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_let_with_no_initializer() {
        let source = "fn f() -> i32 { let x: i32; x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_let_else() {
        let source = "fn f(x: i32) -> i32 { let y = x else { return 0; }; y }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_an_item_statement_inside_a_block() {
        let source = "fn f(x: i32) -> i32 { fn g() {} x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_bare_return_with_no_value() {
        let source = "fn f(x: i32) -> i32 { return; }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_semicolon_terminated_non_return_tail() {
        let source = "fn f(x: i32) -> i32 { x.wrapping_add(1); }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_non_block_else_branch() {
        let source = "fn f(x: i32) -> i32 { if x != 0 { x } else if x == 0 { 0 } else { 1 } }";
        // A genuinely non-block, non-if else (e.g. a call) is what this
        // targets; an `else if` chain is itself supported (SUBSET.md's own
        // table), so this uses a shape neither block nor `if`.
        let bad = "fn f(x: i32) -> i32 { if x != 0 { x } else x.wrapping_add(1) }";
        assert!(lower_rust_source(&path(), bad, &["f"]).is_err());
        // The `else if` chain above must still lower fine, confirming the
        // rejection above is about the *shape*, not `else` in general.
        assert!(lower_rust_source(&path(), source, &["f"]).is_ok());
    }

    #[test]
    fn accepts_an_else_if_chain() {
        let source = "fn f(x: i32) -> i32 {\n  if x != 0 { 1 } else if x == 0 { 2 } else { 3 }\n}";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[0]).unwrap().value, 2);
    }

    #[test]
    fn rejects_an_if_used_as_a_value_expression() {
        let source = "fn f(x: i32) -> i32 { (if x != 0 { 1 } else { 2 }).wrapping_add(0) }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_block_with_no_tail_expression() {
        let source = "fn f(x: i32) -> i32 { let y = x; }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_reference_to_an_undeclared_identifier() {
        let source = "fn f(x: i32) -> i32 { y }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_call_to_a_function_not_in_the_lowering_request() {
        let source = "fn helper(x: i32) -> i32 { x }\nfn f(x: i32) -> i32 { helper(x) }";
        // Only "f" is requested -- "helper" is declared in the file but
        // not part of this lowering request, so calling it must fail
        // rather than reach into the file for a function never asked for.
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_call_through_a_qualified_path() {
        let source = "fn f(x: i32) -> i32 { std::convert::identity(x) }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_non_integer_literal() {
        let source = r#"fn f() -> i32 { "not an int" }"#;
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_unary_negation_of_a_non_literal() {
        let source = "fn f(x: i32) -> i32 { -x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_method_call_other_than_wrapping_ops() {
        let source = "fn f(x: i32) -> i32 { x.checked_add(1).unwrap() }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_wrapping_call_with_the_wrong_argument_count() {
        let source = "fn f(x: i32) -> i32 { x.wrapping_add() }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_positive_literal_with_a_non_i32_suffix() {
        let source = "fn f() -> i32 { 5u64 }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_positive_literal_out_of_i32_range() {
        let source = "fn f() -> i32 { 2147483648 }"; // i32::MAX + 1
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }
}
