//! Checks bindings, control flow, and the types of owned IR and imported symbols.

use std::collections::{BTreeMap, BTreeSet};

use crate::types::{
    BuiltinTrait, CellOp, CollectionOp, DynKind, Expr, FnFact, FnId, FnSignature, IntOp, IntWidth,
    IoOp, LibraryOp, LocalId, MatchArm, MatchPattern, Program, SharedKind, Stmt, TableKind,
    TableOp, TypeLayouts, ValueType,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramValidationError {
    /// An `Expr::Local` reference to an id not bound at that position --
    /// either never introduced, or referenced outside the `Let` that
    /// introduced it (after its scope closed). Source-level shadowing is
    /// unaffected: each `let` gets its own distinct `LocalId`, so a
    /// shadowing binding is never confused with the one it shadows.
    UnboundLocal {
        function: String,
        local: LocalId,
    },
    /// An `Expr::Param` index beyond the function's own declared
    /// parameter count.
    ParamOutOfRange {
        function: String,
        index: usize,
        param_count: usize,
    },
    /// A `Call` names a function this `Program` does not declare.
    UnknownCallee {
        function: String,
        callee: String,
    },
    /// A `Call`'s argument count does not match the callee's own declared
    /// parameter count.
    ArityMismatch {
        function: String,
        callee: String,
        expected: usize,
        got: usize,
    },
    /// An `IntLit` value does not fit its own declared `IntWidth`.
    ValueOutOfRange {
        function: String,
        value: i64,
        width: IntWidth,
    },
    /// A boolean was used as an operand of integer arithmetic.
    ConditionUsedAsValue {
        function: String,
    },
    ValueUsedAsCondition {
        function: String,
    },
    TypeMismatch {
        function: String,
        expected: ValueType,
        actual: ValueType,
    },
    InvalidType {
        function: String,
        detail: String,
    },
}

impl std::fmt::Display for ProgramValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProgramValidationError::UnboundLocal { function, local } => write!(
                f,
                "function {function:?} references {local:?} outside any binding that \
                 introduces it"
            ),
            ProgramValidationError::ParamOutOfRange {
                function,
                index,
                param_count,
            } => write!(
                f,
                "function {function:?} references parameter {index}, but only declares \
                 {param_count} parameter(s)"
            ),
            ProgramValidationError::UnknownCallee { function, callee } => write!(
                f,
                "function {function:?} calls {callee:?}, which this Program does not declare"
            ),
            ProgramValidationError::ArityMismatch {
                function,
                callee,
                expected,
                got,
            } => write!(
                f,
                "function {function:?} calls {callee:?} with {got} argument(s), but {callee:?} \
                 declares {expected}"
            ),
            ProgramValidationError::ValueOutOfRange {
                function,
                value,
                width,
            } => write!(
                f,
                "function {function:?} has a literal {value} that does not fit {width:?}"
            ),
            ProgramValidationError::ConditionUsedAsValue { function } => write!(
                f,
                "function {function:?} uses a bool operand in integer arithmetic"
            ),
            ProgramValidationError::ValueUsedAsCondition { function } => {
                write!(f, "function {function:?} requires a bool condition")
            }
            ProgramValidationError::TypeMismatch {
                function,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "function {function:?}: expected {expected:?}, got {actual:?}"
                )
            }
            ProgramValidationError::InvalidType { function, detail } => {
                write!(f, "{function}: {detail}")
            }
        }
    }
}

impl std::error::Error for ProgramValidationError {}

/// A `Program` whose bindings, calls, argument counts, and literal ranges
/// have all been checked by [`validate_program`]. The only way to obtain
/// one is that function -- there is no public constructor, so a caller
/// cannot manufacture a `ValidatedProgram` without the checks actually
/// having run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedProgram(Program);

impl ValidatedProgram {
    pub fn program(&self) -> &Program {
        &self.0
    }

    pub fn into_program(self) -> Program {
        self.0
    }
}

pub fn validate_program(program: &Program) -> Result<ValidatedProgram, ProgramValidationError> {
    validate_module(program, &BTreeMap::new())?;
    Ok(ValidatedProgram(program.clone()))
}

pub(crate) fn validate_module(
    program: &Program,
    imports: &BTreeMap<String, FnSignature>,
) -> Result<(), ProgramValidationError> {
    let signatures = module_signatures(program, imports)?;
    check_layouts(&program.layouts, &signatures)?;
    for fact in program.functions.values() {
        validate_fn(fact, &signatures, &program.layouts)?;
    }
    Ok(())
}

fn module_signatures(
    program: &Program,
    imports: &BTreeMap<String, FnSignature>,
) -> Result<BTreeMap<String, FnSignature>, ProgramValidationError> {
    let mut signatures = imports.clone();
    for (name, fact) in &program.functions {
        if signatures.insert(name.clone(), fact.signature()).is_some() {
            return Err(ProgramValidationError::InvalidType {
                function: name.clone(),
                detail: "symbol is both imported and defined".into(),
            });
        }
    }
    Ok(signatures)
}

fn check_layouts(
    layouts: &TypeLayouts,
    signatures: &BTreeMap<String, FnSignature>,
) -> Result<(), ProgramValidationError> {
    fn visit(
        ty: &ValueType,
        layouts: &TypeLayouts,
        visiting: &mut BTreeSet<ValueType>,
        complete: &mut BTreeSet<ValueType>,
    ) -> Result<(), ProgramValidationError> {
        let children = ty.structural_children();
        if matches!(ty, ValueType::Ref { target, .. } if matches!(**target, ValueType::Ref { .. }))
        {
            return Err(ProgramValidationError::InvalidType {
                function: format!("{ty:?}"),
                detail: "nested references are outside the subset".into(),
            });
        }
        let invalid_borrow = children.iter().any(|child| {
            child.is_borrowed()
                && !matches!(
                    (ty, *child),
                    (
                        ValueType::Tuple(_) | ValueType::Slice(_, false),
                        ValueType::Str | ValueType::Slice(_, false)
                    ) | (ValueType::Option(_), ValueType::Ref { mutable: false, .. })
                )
        });
        if matches!(ty, ValueType::Tuple(fields) if fields.len() < 2)
            || invalid_borrow
            || matches!(ty, ValueType::Table(TableKind::HashSet, _, value) if **value != ValueType::Unit)
        {
            return Err(ProgramValidationError::InvalidType {
                function: format!("{ty:?}"),
                detail: "invalid tuple arity or reference stored in an aggregate".into(),
            });
        }
        if !matches!(ty, ValueType::RawPtr(..)) {
            for child in children {
                visit(child, layouts, visiting, complete)?;
            }
        }
        let Some(name) = ty.named() else {
            return Ok(());
        };
        if complete.contains(ty) {
            return Ok(());
        }
        let invalid = |detail: &str| ProgramValidationError::InvalidType {
            function: name.into(),
            detail: detail.into(),
        };
        if !visiting.insert(ty.clone()) {
            return Err(invalid("recursive by-value layout"));
        }
        let mut names = BTreeSet::new();
        match ty {
            ValueType::Struct(name) => {
                let fields = layouts
                    .structs
                    .get(name)
                    .ok_or_else(|| invalid("unknown struct layout"))?;
                for field in fields {
                    if !names.insert(&field.name) {
                        return Err(invalid("duplicate struct field"));
                    }
                    visit(&field.ty, layouts, visiting, complete)?;
                }
            }
            ValueType::Enum(name) => {
                let variants = layouts
                    .enums
                    .get(name)
                    .ok_or_else(|| invalid("unknown enum layout"))?;
                if variants.is_empty() {
                    return Err(invalid("enum has no variants"));
                }
                for variant in variants {
                    if !names.insert(&variant.name) {
                        return Err(invalid("duplicate enum variant"));
                    }
                    for ty in &variant.payload {
                        visit(ty, layouts, visiting, complete)?;
                    }
                }
            }
            _ => unreachable!("named type"),
        }
        visiting.remove(ty);
        complete.insert(ty.clone());
        Ok(())
    }

    let mut complete = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    for (function, signature) in signatures {
        if signature.types().any(|ty| {
            matches!(ty, ValueType::Ref { target, .. } if matches!(**target, ValueType::Ref { .. }))
        }) {
            return Err(ProgramValidationError::InvalidType {
                function: function.clone(),
                detail: "nested references are outside the subset".into(),
            });
        }
    }
    for ty in layouts
        .types()
        .chain(signatures.values().flat_map(FnSignature::types).cloned())
    {
        visit(ty.referent(), layouts, &mut visiting, &mut complete)?;
    }
    Ok(())
}

/// Recheck bodies whenever their visible signatures or layouts changed.
pub fn revalidate_program(
    program: &Program,
    previous: &ValidatedProgram,
) -> Result<(ValidatedProgram, Vec<String>), ProgramValidationError> {
    let old = &previous.0.functions;
    let signatures = module_signatures(program, &BTreeMap::new())?;
    let signatures_match = program.layouts == previous.0.layouts
        && old.len() == signatures.len()
        && old
            .iter()
            .all(|(name, fact)| signatures.get(name) == Some(&fact.signature()));
    if !signatures_match {
        check_layouts(&program.layouts, &signatures)?;
    }
    let mut retained = Vec::new();
    for (name, fact) in &program.functions {
        if signatures_match && fact.body == old[name].body {
            retained.push(name.clone());
        } else {
            validate_fn(fact, &signatures, &program.layouts)?;
        }
    }
    Ok((ValidatedProgram(program.clone()), retained))
}

fn validate_fn(
    fact: &FnFact,
    signatures: &BTreeMap<String, FnSignature>,
    layouts: &TypeLayouts,
) -> Result<(), ProgramValidationError> {
    let signature = fact.signature();
    TypeContext {
        function: &fact.name,
        signature: &signature,
        signatures: std::borrow::Cow::Borrowed(signatures),
        layouts: std::borrow::Cow::Borrowed(layouts),
        locals: BTreeMap::new(),
        returned_views: BTreeSet::new(),
        loops: Vec::new(),
    }
    .stmt(&fact.body, false)
}

pub(crate) struct TypeContext<'a> {
    pub function: &'a str,
    pub signature: &'a FnSignature,
    pub signatures: std::borrow::Cow<'a, BTreeMap<String, FnSignature>>,
    pub layouts: std::borrow::Cow<'a, TypeLayouts>,
    pub locals: BTreeMap<LocalId, ValueType>,
    pub returned_views: BTreeSet<LocalId>,
    pub loops: Vec<ValueType>,
}

impl TypeContext<'_> {
    fn invalid(&self, detail: impl Into<String>) -> ProgramValidationError {
        ProgramValidationError::InvalidType {
            function: self.function.into(),
            detail: detail.into(),
        }
    }

    pub(crate) fn require(
        &self,
        expected: &ValueType,
        actual: ValueType,
    ) -> Result<(), ProgramValidationError> {
        if *expected == actual {
            Ok(())
        } else {
            Err(ProgramValidationError::TypeMismatch {
                function: self.function.into(),
                expected: expected.clone(),
                actual,
            })
        }
    }

    fn with_local<T>(
        &mut self,
        id: LocalId,
        ty: ValueType,
        persistent: bool,
        f: impl FnOnce(&mut Self) -> Result<T, ProgramValidationError>,
    ) -> Result<T, ProgramValidationError> {
        let previous = self.locals.insert(id, ty);
        let previous_view = self.returned_views.remove(&id);
        if persistent {
            self.returned_views.insert(id);
        }
        let result = f(self);
        self.returned_views.remove(&id);
        if previous_view {
            self.returned_views.insert(id);
        }
        if let Some(ty) = previous {
            self.locals.insert(id, ty);
        } else {
            self.locals.remove(&id);
        }
        result
    }

    fn branches(
        &mut self,
        cond: &Expr,
        then: &Stmt,
        els: &Stmt,
        can_fall_through: bool,
    ) -> Result<(), ProgramValidationError> {
        if self.expr(cond)? != ValueType::Bool {
            return Err(ProgramValidationError::ValueUsedAsCondition {
                function: self.function.into(),
            });
        }
        self.stmt(then, can_fall_through)?;
        self.stmt(els, can_fall_through)
    }

    fn stmt(&mut self, stmt: &Stmt, can_fall_through: bool) -> Result<(), ProgramValidationError> {
        match stmt {
            Stmt::Let {
                local, value, body, ..
            } => {
                let ty = self.consume(value)?;
                let persistent = self.layouts.contains_borrow(&ty) && self.view_origin(value);
                self.with_local(*local, ty, persistent, |ctx| {
                    ctx.stmt(body, can_fall_through)
                })
            }
            Stmt::If {
                cond, then, els, ..
            } => self.branches(cond, then, els, can_fall_through),
            Stmt::IfThen {
                cond,
                then,
                els,
                next,
                ..
            } => {
                self.branches(cond, then, els, true)?;
                self.stmt(next, can_fall_through)
            }
            Stmt::Eval { expr, body, .. } => {
                self.consume(expr)?;
                self.stmt(body, can_fall_through)
            }
            Stmt::Fallthrough(_) if can_fall_through => Ok(()),
            Stmt::Fallthrough(_) => Err(self.invalid("fallthrough outside a conditional branch")),
            Stmt::Return(expr, _) => {
                let ty = self.consume(expr)?;
                self.require(&self.signature.result, ty)?;
                if self.layouts.contains_borrow(&self.signature.result) && !self.view_origin(expr) {
                    return Err(
                        self.invalid("a returned view must borrow an input or a static literal")
                    );
                }
                Ok(())
            }
            Stmt::ReturnUnit(_) => self.require(&self.signature.result, ValueType::Unit),
            Stmt::Break(value, _) => {
                let expected = self
                    .loops
                    .last()
                    .cloned()
                    .ok_or_else(|| self.invalid("break outside a loop"))?;
                let actual = self.consume(value)?;
                self.require(&expected, actual)
            }
            Stmt::Continue(_) if !self.loops.is_empty() => Ok(()),
            Stmt::Continue(_) => Err(self.invalid("continue outside a loop")),
        }
    }

    /// A6 permits borrowed views as results. A view may outlive the frame
    /// when it forwards borrowed input storage or refers to static bytes.
    fn view_origin(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Param(index, _) => self
                .signature
                .params
                .get(*index)
                .is_some_and(|ty| self.layouts.contains_borrow(ty)),
            Expr::Local(id, _) => self.returned_views.contains(id),
            Expr::Collection(
                CollectionOp::Bytes(..)
                | CollectionOp::StaticRef(..)
                | CollectionOp::StaticAddress(..)
                | CollectionOp::Library(LibraryOp::Pointer(crate::types::PointerOp::Slice(_))),
                _,
                _,
            ) => true,
            Expr::Collection(
                CollectionOp::View { .. }
                | CollectionOp::AsStr
                | CollectionOp::CloneValue
                | CollectionOp::Library(
                    LibraryOp::EnumField(..)
                    | LibraryOp::Table(TableOp::Get)
                    | LibraryOp::Unwrap
                    | LibraryOp::DynUpcast { .. }
                    | LibraryOp::DynBorrow(_)
                    | LibraryOp::Io(IoOp::PathView | IoOp::PathToStr),
                ),
                args,
                _,
            ) => self.view_origin(&args[0]),
            Expr::Collection(
                CollectionOp::Library(LibraryOp::DynCall { signature, .. }),
                args,
                _,
            ) => {
                self.view_origin(&args[0])
                    && signature
                        .params
                        .iter()
                        .zip(&args[1..])
                        .all(|(ty, arg)| !self.layouts.contains_borrow(ty) || self.view_origin(arg))
            }
            Expr::Borrow(place, ..) => self.borrowed_place_origin(place),
            Expr::Field(base, ..) | Expr::TupleField(base, ..) | Expr::Try(base, ..) => {
                self.view_origin(base)
            }
            Expr::Deref(..) | Expr::Collection(CollectionOp::Index, ..) => {
                self.borrowed_place_origin(expr)
            }
            Expr::Struct(_, fields, _) => fields
                .iter()
                .all(|(_, value)| self.persistent_borrows(value)),
            Expr::Tuple(args, _)
            | Expr::Variant(_, _, args, _)
            | Expr::PreludeVariant(_, _, args, _)
            | Expr::Collection(CollectionOp::Array(_) | CollectionOp::Repeat(_), args, _) => {
                args.iter().all(|value| self.persistent_borrows(value))
            }
            Expr::Call(id, args, _) => {
                let borrowed = self.signatures[&id.0]
                    .params
                    .iter()
                    .map(|ty| self.layouts.contains_borrow(ty))
                    .collect::<Vec<_>>();
                args.iter()
                    .zip(borrowed)
                    .all(|(arg, borrowed)| !borrowed || self.view_origin(arg))
            }
            Expr::Match(value, arms, _) => {
                let persistent = self.view_origin(value);
                arms.iter().all(|arm| {
                    let ids = arm.pattern.binding_ids();
                    let previous = self.returned_views.clone();
                    for id in ids {
                        if persistent {
                            self.returned_views.insert(id);
                        } else {
                            self.returned_views.remove(&id);
                        }
                    }
                    let result = self.view_origin(&arm.body);
                    self.returned_views = previous;
                    result
                })
            }
            Expr::Let {
                local, value, body, ..
            } => {
                let Ok(ty) = self.expr(value) else {
                    return false;
                };
                let persistent = self.layouts.contains_borrow(&ty) && self.view_origin(value);
                self.with_local(*local, ty, persistent, |ctx| Ok(ctx.view_origin(body)))
                    .unwrap_or(false)
            }
            _ => false,
        }
    }

    fn persistent_borrows(&mut self, expr: &Expr) -> bool {
        self.expr(expr)
            .is_ok_and(|ty| !self.layouts.contains_borrow(&ty) || self.view_origin(expr))
    }

    fn borrowed_place_origin(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Deref(reference, _) => {
                matches!(self.expr(reference), Ok(ValueType::RawPtr(..)))
                    || self.view_origin(reference)
            }
            Expr::Field(base, ..) => self.borrowed_place_origin(base),
            Expr::Collection(CollectionOp::Index, args, _) => self.view_origin(&args[0]),
            _ => false,
        }
    }

    fn consume(&mut self, expr: &Expr) -> Result<ValueType, ProgramValidationError> {
        let ty = self.expr(expr)?;
        if ty != ValueType::FormatArgs && self.layouts.needs_drop(&ty) && !self.movable(expr)? {
            return Err(
                self.invalid("cannot move an owned element out of borrowed or indexed storage")
            );
        }
        Ok(ty)
    }

    fn movable(&mut self, expr: &Expr) -> Result<bool, ProgramValidationError> {
        match expr {
            Expr::Field(base, ..) | Expr::TupleField(base, ..) => self.movable(base),
            Expr::Deref(reference, _) => {
                Ok(matches!(self.expr(reference)?, ValueType::Boxed(_))
                    && self.movable(reference)?)
            }
            Expr::Collection(CollectionOp::Index, ..) => Ok(false),
            _ => Ok(true),
        }
    }

    fn integer(&mut self, expr: &Expr) -> Result<ValueType, ProgramValidationError> {
        let ty = self.expr(expr)?;
        match ty {
            ty if ty.is_integer() => Ok(ty),
            ValueType::Bool => Err(ProgramValidationError::ConditionUsedAsValue {
                function: self.function.into(),
            }),
            _ => Err(self.invalid(format!("expected integer, got {ty:?}"))),
        }
    }

    fn check_place(&mut self, place: &Expr, write: bool) -> Result<(), ProgramValidationError> {
        match place {
            Expr::Local(..) | Expr::Param(..) => Ok(()),
            Expr::Collection(CollectionOp::Index, args, _) if args.len() == 2 => {
                match self.expr(&args[0])? {
                    ValueType::Slice(_, mutable) | ValueType::Ref { mutable, .. }
                        if !write || mutable =>
                    {
                        Ok(())
                    }
                    ValueType::Vec(_) => self.check_place(&args[0], write),
                    _ => Err(self.invalid("index place requires compatible storage")),
                }
            }
            Expr::Field(base, ..) | Expr::TupleField(base, ..) => self.check_place(base, write),
            Expr::Deref(reference, _) => match self.expr(reference)? {
                ValueType::Ref { mutable, .. } | ValueType::RawPtr(_, mutable)
                    if !write || mutable =>
                {
                    Ok(())
                }
                ValueType::Boxed(_) => self.check_place(reference, write),
                ValueType::Shared(kind, _)
                    if kind
                        .deref_mutability()
                        .is_some_and(|mutable| !write || mutable) =>
                {
                    Ok(())
                }
                _ => Err(self.invalid("place requires a compatible reference")),
            },
            _ => Err(self.invalid("expected an addressable place")),
        }
    }

    pub(crate) fn expr(&mut self, expr: &Expr) -> Result<ValueType, ProgramValidationError> {
        match expr {
            Expr::IntLit(value, width, _) => {
                if width.bits() == 128
                    || (width.bits() < 64
                        && (i128::from(*value) < width.min()
                            || (*value >= 0 && *value as u128 > width.max())))
                {
                    return Err(ProgramValidationError::ValueOutOfRange {
                        function: self.function.into(),
                        value: *value,
                        width: *width,
                    });
                }
                Ok((*width).into())
            }
            Expr::WideIntLit(_, width, _) if width.bits() == 128 => Ok((*width).into()),
            Expr::WideIntLit(..) => Err(self.invalid("wide literal requires a 128-bit type")),
            Expr::FloatLit(value, _) => Ok(value.ty()),
            Expr::CharLit(..) => Ok(ValueType::Char),
            Expr::Neg(value, _) => {
                let ty = self.expr(value)?;
                if ty.is_float() || ty.integer().is_some_and(IntWidth::signed) {
                    Ok(ty)
                } else {
                    Err(self.invalid("negation requires a signed integer or float"))
                }
            }
            Expr::Branch(body, _) => {
                self.stmt(body, true)?;
                Ok(ValueType::Unit)
            }
            Expr::Unit(_) => Ok(ValueType::Unit),
            Expr::BoolLit(..) => Ok(ValueType::Bool),
            Expr::Param(index, _) => self.signature.params.get(*index).cloned().ok_or_else(|| {
                ProgramValidationError::ParamOutOfRange {
                    function: self.function.into(),
                    index: *index,
                    param_count: self.signature.params.len(),
                }
            }),
            Expr::Local(id, _) => {
                self.locals
                    .get(id)
                    .cloned()
                    .ok_or_else(|| ProgramValidationError::UnboundLocal {
                        function: self.function.into(),
                        local: *id,
                    })
            }
            Expr::WrappingAdd(a, b, _)
            | Expr::WrappingSub(a, b, _)
            | Expr::WrappingMul(a, b, _) => {
                let lhs = self.expr(a)?;
                if !lhs.is_float() && !lhs.is_integer() {
                    self.integer(a)?;
                }
                let rhs = self.expr(b)?;
                self.require(&lhs, rhs)?;
                Ok(lhs)
            }
            Expr::NotEqZero(inner, _) => {
                self.integer(inner)?;
                Ok(ValueType::Bool)
            }
            Expr::IntBinary(op, a, b, _) => {
                let lhs = self.expr(a)?;
                if (lhs.is_float() && (*op == crate::types::IntOp::Div || op.comparison()))
                    || (lhs == ValueType::Char && op.comparison())
                {
                    let rhs = self.expr(b)?;
                    self.require(&lhs, rhs)?;
                    return Ok(if op.comparison() {
                        ValueType::Bool
                    } else {
                        lhs
                    });
                }
                let lhs = self.integer(a)?;
                let rhs = self.integer(b)?;
                if !op.shift() {
                    self.require(&lhs, rhs)?;
                }
                Ok(if op.comparison() {
                    ValueType::Bool
                } else {
                    lhs
                })
            }
            Expr::Collection(op, args, _) => self.collection(op, args),
            Expr::Cast(value, target, _) => {
                let source = self.expr(value)?;
                if !source.casts_to(target) {
                    return Err(
                        self.invalid(format!("invalid as cast from {source:?} to {target:?}"))
                    );
                }
                Ok(target.clone())
            }
            Expr::Tuple(fields, _) => {
                let types = fields
                    .iter()
                    .map(|field| self.consume(field))
                    .collect::<Result<Vec<_>, _>>()?;
                if types.len() < 2 {
                    return Err(self.invalid("invalid tuple arity"));
                }
                Ok(ValueType::Tuple(types))
            }
            Expr::TupleField(base, index, _) => match self.expr(base)? {
                ValueType::Tuple(fields) => fields
                    .into_iter()
                    .nth(*index)
                    .ok_or_else(|| self.invalid(format!("tuple index {index} out of range"))),
                _ => Err(self.invalid("positional field access requires a tuple")),
            },
            Expr::Try(value, conversion, _) => {
                let ty = self.consume(value)?;
                if matches!(&self.signature.result, ValueType::Result(_, err) if self.layouts.contains_borrow(err))
                    && !self.view_origin(value)
                {
                    return Err(
                        self.invalid("a propagated error must borrow an input or a static literal")
                    );
                }
                let conversion = conversion
                    .as_ref()
                    .map(|id| {
                        self.signatures.get(&id.0).ok_or_else(|| {
                            self.invalid(format!("unknown From implementation '{}'", id.0))
                        })
                    })
                    .transpose()?;
                ty.try_success(&self.signature.result, conversion)
                    .cloned()
                    .ok_or_else(|| {
                        self.invalid(format!(
                            "'?' cannot propagate {ty:?} from a function returning {:?}",
                            self.signature.result
                        ))
                    })
            }
            Expr::Loop {
                condition,
                body,
                result,
                ..
            } => {
                if let Some(condition) = condition {
                    let condition = self.expr(condition)?;
                    self.require(&ValueType::Bool, condition)?;
                    self.require(&ValueType::Unit, result.clone())?;
                }
                self.loops.push(result.clone());
                let checked = self.stmt(body, true);
                self.loops.pop();
                checked?;
                Ok(result.clone())
            }
            Expr::BoolNot(inner, _) => {
                let ty = self.expr(inner)?;
                self.require(&ValueType::Bool, ty)?;
                Ok(ValueType::Bool)
            }
            Expr::Borrow(place, mutable, _) => {
                self.check_place(place, *mutable)?;
                let target = self.expr(place)?;
                Ok(ValueType::reference(target, *mutable))
            }
            Expr::Deref(reference, _) => match self.expr(reference)? {
                ty if ty.deref_target().is_some() => Ok(ty.deref_target().unwrap().0.clone()),
                _ => Err(self.invalid("dereference requires a reference")),
            },
            Expr::Assign(place, value, _) => {
                self.check_place(place, true)?;
                let expected = self.expr(place)?;
                if self.layouts.contains_borrow(&expected) {
                    return Err(self.invalid("reference rebinding is outside the subset"));
                }
                let value = self.consume(value)?;
                self.require(&expected, value)?;
                Ok(ValueType::Unit)
            }
            Expr::Call(FnId(name), args, _) => {
                let signature = self.signatures.get(name).cloned().ok_or_else(|| {
                    ProgramValidationError::UnknownCallee {
                        function: self.function.into(),
                        callee: name.clone(),
                    }
                })?;
                if signature.params.len() != args.len() {
                    return Err(ProgramValidationError::ArityMismatch {
                        function: self.function.into(),
                        callee: name.clone(),
                        expected: signature.params.len(),
                        got: args.len(),
                    });
                }
                for (expected, arg) in signature.params.iter().zip(args) {
                    let ty = self.consume(arg)?;
                    self.require(expected, ty)?;
                }
                Ok(signature.result.clone())
            }
            Expr::Struct(name, fields, _) => {
                let layout = self
                    .layouts
                    .structs
                    .get(name)
                    .cloned()
                    .ok_or_else(|| self.invalid(format!("unknown struct {name}")))?;
                let mut initialized = BTreeSet::new();
                for (field, value) in fields {
                    let ty = self.consume(value)?;
                    let declared = layout
                        .iter()
                        .find(|item| item.name == *field)
                        .ok_or_else(|| self.invalid(format!("unknown field {name}.{field}")))?;
                    self.require(&declared.ty, ty)?;
                    if !initialized.insert(field) {
                        return Err(
                            self.invalid(format!("duplicate initializer for {name}.{field}"))
                        );
                    }
                }
                if layout.len() != fields.len() {
                    return Err(self.invalid(format!("missing field initializer for {name}")));
                }
                Ok(ValueType::Struct(name.clone()))
            }
            Expr::Variant(name, index, args, _) => {
                self.variant(ValueType::Enum(name.clone()), *index, args)
            }
            Expr::PreludeVariant(
                ty @ (ValueType::Option(_)
                | ValueType::Result(..)
                | ValueType::Ordering
                | ValueType::IoErrorKind),
                index,
                args,
                _,
            ) => self.variant(ty.clone(), *index, args),
            Expr::PreludeVariant(..) => Err(self.invalid("constructor requires a prelude enum")),
            Expr::Match(value, arms, _) => self.match_expr(value, arms),
            Expr::Field(base, field, _) => {
                let ValueType::Struct(name) = self.expr(base)? else {
                    return Err(self.invalid(format!("field {field} requires a struct")));
                };
                self.layouts
                    .structs
                    .get(&name)
                    .ok_or_else(|| self.invalid(format!("unknown struct {name}")))?
                    .iter()
                    .find(|item| item.name == *field)
                    .map(|item| item.ty.clone())
                    .ok_or_else(|| self.invalid(format!("unknown field {name}.{field}")))
            }
            Expr::Let {
                local, value, body, ..
            } => {
                let ty = self.consume(value)?;
                let persistent = self.layouts.contains_borrow(&ty) && self.view_origin(value);
                self.with_local(*local, ty, persistent, |ctx| ctx.consume(body))
            }
        }
    }

    fn collection(
        &mut self,
        op: &CollectionOp,
        args: &[Expr],
    ) -> Result<ValueType, ProgramValidationError> {
        use CollectionOp::*;
        let types = args
            .iter()
            .enumerate()
            .map(|(index, arg)| {
                if op.reads_operand(index) {
                    self.expr(arg)
                } else {
                    self.consume(arg)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let byte_slice = |mutable| ValueType::Slice(Box::new(ValueType::U8), mutable);
        let storable = |ty: &ValueType| !ty.is_borrowed();
        let usize_type = ValueType::Usize;
        match (op, types.as_slice()) {
            (Array(element), values) if storable(element) => {
                for value in values {
                    self.require(element, value.clone())?;
                }
                Ok(ValueType::Array(Box::new(element.clone()), values.len()))
            }
            (Repeat(count), [element])
                if storable(element) && (*count <= 1 || !self.layouts.needs_drop(element)) =>
            {
                Ok(ValueType::Array(Box::new(element.clone()), *count))
            }
            (ArrayRef(mutable), [ty @ ValueType::Array(..)]) => {
                Ok(ValueType::reference(ty.clone(), *mutable))
            }
            (Bytes(bytes, true), []) => Ok(ValueType::reference(
                ValueType::Array(Box::new(ValueType::U8), bytes.len()),
                false,
            )),
            (Bytes(bytes, false), []) if std::str::from_utf8(bytes).is_ok() => Ok(ValueType::Str),
            (StaticRef(_, value), []) => Ok(ValueType::reference(value.ty(), false)),
            (StaticAddress(_, ty), []) => Ok(ValueType::reference(ty.clone(), false)),
            (
                TakeIndex,
                [ValueType::Ref {
                    target,
                    mutable: true,
                }, ValueType::Usize],
            ) if matches!(target.as_ref(), ValueType::Array(..) | ValueType::Vec(_)) => {
                Ok(target.element().unwrap().clone())
            }
            (Index, [base, ValueType::Usize]) => base
                .element()
                .cloned()
                .ok_or_else(|| self.invalid("index requires an array, slice, or Vec")),
            (
                View {
                    mutable,
                    start,
                    end,
                },
                [base, bounds @ ..],
            ) if bounds.len() == usize::from(*start) + usize::from(*end)
                && bounds.iter().all(|ty| *ty == usize_type) =>
            {
                let element = match base {
                    ValueType::Slice(inner, writable) if !mutable || *writable => (**inner).clone(),
                    ValueType::Ref {
                        target,
                        mutable: writable,
                    } if !mutable || *writable => match target.as_ref() {
                        ValueType::Array(inner, _) | ValueType::Vec(inner) => (**inner).clone(),
                        ValueType::String if !mutable && !start && !end => {
                            return Ok(byte_slice(false))
                        }
                        _ => return Err(self.invalid("view requires contiguous storage")),
                    },
                    ValueType::Vec(inner) if !mutable && !start && !end => (**inner).clone(),
                    ValueType::Str | ValueType::String if !mutable && !start && !end => {
                        return Ok(byte_slice(false));
                    }
                    _ => return Err(self.invalid("view requires compatible storage")),
                };
                Ok(ValueType::Slice(Box::new(element), *mutable))
            }
            (Len, [ty])
                if ty.element().is_some()
                    || matches!(
                        ty.referent(),
                        ValueType::Str | ValueType::String | ValueType::Table(..)
                    ) =>
            {
                Ok(usize_type)
            }
            (AsStr, [ty]) if matches!(ty.referent(), ValueType::String) => Ok(ValueType::Str),
            (BoxNew, [element]) if storable(element) => {
                Ok(ValueType::Boxed(Box::new(element.clone())))
            }
            (VecNew(element), []) if storable(element) => {
                Ok(ValueType::Vec(Box::new(element.clone())))
            }
            (StringNew, []) => Ok(ValueType::String),
            (
                Push | Pop | PushStr,
                [ValueType::Ref {
                    target,
                    mutable: true,
                }, rest @ ..],
            ) => match (op, target.as_ref(), rest) {
                (Push, ValueType::Vec(inner), [value]) => {
                    self.require(inner, value.clone())?;
                    Ok(ValueType::Unit)
                }
                (Pop, ValueType::Vec(inner), []) => Ok(ValueType::Option(inner.clone())),
                (PushStr, ValueType::String, [ValueType::Str]) => Ok(ValueType::Unit),
                _ => Err(self.invalid("invalid mutable collection operation")),
            },
            (Drop, [_]) => Ok(ValueType::Unit),
            (CloneValue, [value])
                if self
                    .layouts
                    .supports(value, crate::types::BuiltinTrait::Clone) =>
            {
                Ok(value.clone())
            }
            (Equal, [left, right])
                if self
                    .layouts
                    .supports(left, crate::types::BuiltinTrait::PartialEq) =>
            {
                self.require(left, right.clone())?;
                Ok(ValueType::Bool)
            }
            (Library(op), types) => self.library(op, types),
            (Numeric(op), types) => {
                let (params, result) = op.signature();
                if params != types {
                    return Err(self.invalid(format!(
                        "invalid numeric operation {op:?}: expected {params:?}, got {types:?}"
                    )));
                }
                Ok(result)
            }
            _ => Err(self.invalid(format!("invalid collection operation {op:?} for {types:?}"))),
        }
    }

    fn pointer(
        &self,
        op: &crate::types::PointerOp,
        types: &[ValueType],
    ) -> Result<ValueType, ProgramValidationError> {
        use crate::types::{PointerOffset, PointerOp::*};
        let plain =
            |ty: &ValueType| !self.layouts.needs_drop(ty) && !self.layouts.contains_borrow(ty);
        match (op, types) {
            (Null(ty @ ValueType::RawPtr(..)), []) => Ok(ty.clone()),
            (
                Data {
                    mutable,
                    element: declared,
                },
                [ty],
            ) => {
                let element = match ty {
                    ValueType::Ref {
                        target,
                        mutable: writable,
                    } if !mutable || *writable => match target.as_ref() {
                        ValueType::Array(inner, _) | ValueType::Vec(inner) => {
                            Some((**inner).clone())
                        }
                        ValueType::String | ValueType::Str if !mutable => Some(ValueType::U8),
                        _ => None,
                    },
                    ValueType::Slice(inner, writable) if !mutable || *writable => {
                        Some((**inner).clone())
                    }
                    ValueType::Array(inner, _) | ValueType::Vec(inner) if !mutable => {
                        Some((**inner).clone())
                    }
                    ValueType::Str | ValueType::String if !mutable => Some(ValueType::U8),
                    _ => None,
                };
                if let Some(element) = element.filter(|element| element == declared) {
                    return Ok(ValueType::RawPtr(Box::new(element), *mutable));
                }
                Err(self.invalid("pointer extraction requires compatible contiguous storage"))
            }
            (IsNull, [ValueType::RawPtr(..)]) => Ok(ValueType::Bool),
            (
                Offset(PointerOffset::Add | PointerOffset::Sub),
                [ty @ ValueType::RawPtr(..), ValueType::Usize],
            )
            | (Offset(PointerOffset::Offset), [ty @ ValueType::RawPtr(..), ValueType::Isize]) => {
                Ok(ty.clone())
            }
            (Read, [ValueType::RawPtr(inner, _)]) if plain(inner) => Ok((**inner).clone()),
            (Write, [ValueType::RawPtr(inner, true), value])
                if inner.as_ref() == value && plain(inner) =>
            {
                Ok(ValueType::Unit)
            }
            (
                CopyNonoverlapping,
                [ValueType::RawPtr(src, _), ValueType::RawPtr(dst, true), ValueType::Usize],
            ) if src == dst && plain(src) => Ok(ValueType::Unit),
            (Slice(mutable), [ValueType::RawPtr(inner, writable), ValueType::Usize])
                if !mutable || *writable =>
            {
                Ok(ValueType::Slice(inner.clone(), *mutable))
            }
            _ => Err(self.invalid(format!(
                "invalid raw pointer operation {op:?} for {types:?}"
            ))),
        }
    }

    fn library(
        &self,
        op: &LibraryOp,
        types: &[ValueType],
    ) -> Result<ValueType, ProgramValidationError> {
        use LibraryOp::*;
        let storable = |ty: &ValueType| !self.layouts.contains_borrow(ty);
        let is_key = |ty: &ValueType| self.layouts.supports(ty, BuiltinTrait::Eq);
        let wrong = || {
            self.invalid(format!(
                "invalid standard library operation {op:?} for {types:?}"
            ))
        };
        match (op, types) {
            (Pointer(op), types) => self.pointer(op, types),
            (ForeignCall(function), types)
                if !function.symbol.is_empty()
                    && function.signature.params == types
                    && types.iter().all(ValueType::c_abi_scalar)
                    && (function.signature.result == ValueType::Unit
                        || function.signature.result.c_abi_scalar()) =>
            {
                Ok(function.signature.result.clone())
            }
            (TableNew(ty @ ValueType::Table(kind, key, value)), [])
                if storable(key)
                    && storable(value)
                    && is_key(key)
                    && (*kind != TableKind::HashSet || **value == ValueType::Unit) =>
            {
                Ok(ty.clone())
            }
            (Table(operation), [ValueType::Ref { target, mutable }, rest @ ..]) => {
                let ValueType::Table(kind, key, value) = target.as_ref() else {
                    return Err(wrong());
                };
                if !is_key(key) {
                    return Err(self.invalid(format!("table key {key:?} requires structural Eq")));
                }
                let set = *kind == TableKind::HashSet;
                let owned_result = if set {
                    ValueType::Bool
                } else {
                    ValueType::Option(value.clone())
                };
                match (operation, rest) {
                    (TableOp::Insert, [input]) if set && *mutable => {
                        self.require(key, input.clone())?;
                        Ok(owned_result)
                    }
                    (TableOp::Insert, [input, item]) if !set && *mutable => {
                        self.require(key, input.clone())?;
                        self.require(value, item.clone())?;
                        Ok(owned_result)
                    }
                    (TableOp::Contains | TableOp::Get | TableOp::Remove, [input])
                        if (*operation != TableOp::Remove || *mutable)
                            && (*operation != TableOp::Get || !set) =>
                    {
                        self.require(&ValueType::reference((**key).clone(), false), input.clone())?;
                        Ok(match operation {
                            TableOp::Contains => ValueType::Bool,
                            TableOp::Get => {
                                ValueType::option(ValueType::reference((**value).clone(), false))
                            }
                            _ => owned_result,
                        })
                    }
                    _ => Err(wrong()),
                }
            }
            (SharedNew(kind), [inner]) if kind.lock_owner().is_none() && storable(inner) => {
                Ok(ValueType::Shared(*kind, Box::new(inner.clone())))
            }
            (Cell(CellOp::IntoInner), [ValueType::Shared(kind, inner)]) if kind.is_cell() => {
                Ok((**inner).clone())
            }
            (Cell(operation), [ValueType::Ref { target, .. }, rest @ ..]) => {
                let ValueType::Shared(kind, inner) = target.as_ref() else {
                    return Err(wrong());
                };
                match (operation, kind, rest) {
                    (CellOp::Get, SharedKind::Cell, [])
                        if self.layouts.supports(inner, BuiltinTrait::Copy) =>
                    {
                        Ok((**inner).clone())
                    }
                    (CellOp::Replace { return_old }, SharedKind::Cell, [value]) => {
                        self.require(inner, value.clone())?;
                        Ok(if *return_old {
                            (**inner).clone()
                        } else {
                            ValueType::Unit
                        })
                    }
                    (CellOp::AsPtr(pointee), SharedKind::UnsafeCell, [])
                        if pointee == inner.as_ref() =>
                    {
                        Ok(ValueType::RawPtr(inner.clone(), true))
                    }
                    (CellOp::Borrow { mutable }, SharedKind::RefCell, []) => Ok(ValueType::Shared(
                        CellOp::borrow_kind(*mutable),
                        inner.clone(),
                    )),
                    _ => Err(wrong()),
                }
            }
            (Lock(guard, ty), [ValueType::Ref { target, .. }]) => match target.as_ref() {
                ValueType::Shared(owner, inner)
                    if !owner.is_cell()
                        && guard.lock_owner() == Some(*owner)
                        && inner.as_ref() == ty =>
                {
                    Ok(ValueType::Result(
                        Box::new(ValueType::Shared(*guard, inner.clone())),
                        Box::new(ValueType::Unit),
                    ))
                }
                _ => Err(wrong()),
            },
            (Compare, [left @ ValueType::Ref { target, .. }, right])
                if self.layouts.supports(target, BuiltinTrait::Ord) =>
            {
                self.require(left, right.clone())?;
                Ok(ValueType::Ordering)
            }
            (PartialCompare, [left @ ValueType::Ref { target, .. }, right])
                if self.layouts.supports(target, BuiltinTrait::PartialOrd) =>
            {
                self.require(left, right.clone())?;
                Ok(ValueType::option(ValueType::Ordering))
            }
            (CompareTest(IntOp::Lt | IntOp::Le | IntOp::Gt | IntOp::Ge), [left, right])
                if self.layouts.supports(left, BuiltinTrait::PartialOrd) =>
            {
                self.require(left, right.clone())?;
                Ok(ValueType::Bool)
            }
            (MinMax { .. }, [left, right]) if is_key(left) => {
                self.require(left, right.clone())?;
                Ok(left.clone())
            }
            (Swap, [left @ ValueType::Ref { mutable: true, .. }, right]) => {
                self.require(left, right.clone())?;
                Ok(ValueType::Unit)
            }
            (
                Replace,
                [ValueType::Ref {
                    mutable: true,
                    target,
                }, value],
            ) => {
                self.require(target, value.clone())?;
                Ok((**target).clone())
            }
            (Unwrap, [ValueType::Option(value) | ValueType::Result(value, _)]) => {
                Ok((**value).clone())
            }
            (IsSuccess(_), [ValueType::Option(_) | ValueType::Result(..)]) => Ok(ValueType::Bool),
            (
                DynUpcast {
                    kind,
                    trait_id,
                    methods,
                },
                [value],
            ) => {
                let concrete = kind.concrete(value).ok_or_else(wrong)?;
                if !kind.borrowed() && self.layouts.contains_borrow(concrete) {
                    return Err(self.invalid(
                        "an owned dyn object requires a concrete value without borrowed fields",
                    ));
                }
                for FnId(method) in methods {
                    if !self.signatures.get(method).is_some_and(|signature| {
                        matches!(signature.params.first(), Some(ValueType::Ref { target, .. }) if target.as_ref() == concrete)
                    }) {
                        return Err(wrong());
                    }
                }
                Ok(ValueType::Dyn(*kind, trait_id.clone()))
            }
            (DynBorrow(mutable), [value]) => match value.referent() {
                ValueType::Dyn(kind, id) if !*mutable || kind.permits_mut(value) => {
                    Ok(ValueType::Dyn(
                        if *mutable { DynKind::Mut } else { DynKind::Ref },
                        id.clone(),
                    ))
                }
                _ => Err(wrong()),
            },
            (
                DynCall {
                    mutable, signature, ..
                },
                [receiver, args @ ..],
            ) => match receiver.referent() {
                ValueType::Dyn(kind, _)
                    if (!*mutable || kind.permits_mut(receiver)) && args == signature.params =>
                {
                    Ok(signature.result.clone())
                }
                _ => Err(wrong()),
            },
            (EnumTag, [ValueType::Ref { target, .. }])
                if self.layouts.variants(target).is_some() =>
            {
                Ok(ValueType::I32)
            }
            (EnumField(index, field), [ValueType::Ref { target, .. }]) => self
                .layouts
                .variants(target)
                .and_then(|variants| variants.get(*index)?.payload.get(*field).cloned())
                .map(|ty| ValueType::reference(ty, false))
                .ok_or_else(wrong),
            (StringFromUtf8, [ValueType::Slice(inner, false)]) if **inner == ValueType::U8 => Ok(
                ValueType::Result(Box::new(ValueType::String), Box::new(ValueType::Unit)),
            ),
            (CharFromCode, [ValueType::U32]) => Ok(ValueType::Result(
                Box::new(ValueType::Char),
                Box::new(ValueType::Unit),
            )),
            (QuoteDebug, [ty])
                if matches!(
                    ty.referent(),
                    ValueType::Char | ValueType::Str | ValueType::String
                ) =>
            {
                Ok(ValueType::String)
            }
            (Io(operation), args) => Self::io(*operation, args).ok_or_else(wrong),
            (Trap(ty), [] | [ValueType::String]) => Ok(ty.clone()),
            (
                WriteText,
                [ValueType::Ref {
                    target,
                    mutable: true,
                }, ValueType::String | ValueType::Str],
            ) => {
                let error = match target.as_ref() {
                    ValueType::String => ValueType::Unit,
                    ValueType::Vec(ty) if **ty == ValueType::U8 => ValueType::IoError,
                    _ => return Err(self.invalid("expected a writable text or byte buffer")),
                };
                Ok(ValueType::Result(
                    Box::new(ValueType::Unit),
                    Box::new(error),
                ))
            }
            (FormatHex(_), [ty]) if ty.referent().is_integer() => Ok(ValueType::String),
            (MakeFormatArgs, [ValueType::String]) => Ok(ValueType::FormatArgs),
            (X86Feature(_), []) => Ok(ValueType::Bool),
            (FormatArgsIntoString, [ValueType::FormatArgs]) => Ok(ValueType::String),
            (Format(fragments), args)
                if fragments.len() == args.len() + 1
                    && args.iter().all(|ty| {
                        ty.referent().is_integer()
                            || matches!(
                                ty.referent(),
                                ValueType::Bool
                                    | ValueType::Char
                                    | ValueType::Str
                                    | ValueType::String
                                    | ValueType::FormatArgs
                            )
                    }) =>
            {
                Ok(ValueType::String)
            }
            _ => Err(wrong()),
        }
    }

    fn io(op: IoOp, args: &[ValueType]) -> Option<ValueType> {
        use IoOp::*;
        let byte_vec = ValueType::Vec(Box::new(ValueType::U8));
        let file = ValueType::reference(ValueType::File, true);
        Some(match (op, args) {
            (PathView, [path]) if IoOp::path(path) => ValueType::Path,
            (PathDisplay, [path])
                if matches!(path.referent(), ValueType::Path | ValueType::PathBuf) =>
            {
                ValueType::Struct(IoOp::PATH_DISPLAY.into())
            }
            (ExitSucceeded, [status]) if matches!(status.referent(), ValueType::Struct(id) if id == IoOp::EXIT_STATUS) => {
                ValueType::Bool
            }
            (PathOwned, [path]) if IoOp::path(path) => ValueType::PathBuf,
            (PathJoin, [base, path])
                if matches!(base.referent(), ValueType::Path | ValueType::PathBuf)
                    && IoOp::path(path) =>
            {
                ValueType::PathBuf
            }
            (PathToStr, [path])
                if matches!(path.referent(), ValueType::Path | ValueType::PathBuf)
                    || IoOp::os(path) =>
            {
                ValueType::option(ValueType::Str)
            }
            (StrStartsWith | StrReplace | StrSplit, values)
                if values.len() == if op == StrReplace { 3 } else { 2 }
                    && values.iter().all(|value| {
                        matches!(value.referent(), ValueType::Str | ValueType::String)
                    }) =>
            {
                match op {
                    StrStartsWith => ValueType::Bool,
                    StrReplace => ValueType::String,
                    _ => IoOp::split_type(),
                }
            }
            (SplitNext, [receiver]) | (SplitNth, [receiver, ValueType::Usize])
                if receiver == &ValueType::reference(IoOp::split_type(), true)
                    || (op == SplitNth && *receiver == IoOp::split_type()) =>
            {
                ValueType::option(ValueType::Str)
            }
            (StrFromUtf8, [ValueType::Slice(element, false)]) if **element == ValueType::U8 => {
                IoOp::text_result(ValueType::Str, IoOp::UTF8_ERROR)
            }
            (ParseU32, [text]) if matches!(text.referent(), ValueType::Str | ValueType::String) => {
                IoOp::text_result(ValueType::U32, IoOp::PARSE_INT_ERROR)
            }
            (CommandNew, [program]) if IoOp::path(program) => IoOp::command_type(),
            (CommandArg, [receiver, value])
                if receiver == &ValueType::reference(IoOp::command_type(), true)
                    && IoOp::path(value) =>
            {
                receiver.clone()
            }
            (CompilerQuery, [receiver])
                if receiver == &ValueType::reference(IoOp::command_type(), true) =>
            {
                IoOp::query_result()
            }
            (OsView | OsOwned, [text]) if IoOp::path(text) => {
                if op == OsView {
                    ValueType::OsStr
                } else {
                    ValueType::OsString
                }
            }
            (OsBytes, [text]) if IoOp::os(text) => ValueType::Slice(Box::new(ValueType::U8), false),
            (OsLossy, [text]) if IoOp::os(text) => ValueType::String,
            (OsIntoString, [ValueType::OsString]) => {
                ValueType::Result(Box::new(ValueType::String), Box::new(ValueType::OsString))
            }
            (FileOpen { .. }, [path]) if IoOp::path(path) => IoOp::result(ValueType::File),
            (Read, [path]) if IoOp::path(path) => IoOp::result(byte_vec),
            (EnvVar { os }, [key]) if IoOp::path(key) => IoOp::env_result(os),
            (Print { .. }, [ValueType::String]) | (Exit, [ValueType::I32]) => ValueType::Unit,
            (Remove, [path]) if IoOp::path(path) => IoOp::result(ValueType::Unit),
            (Write, [path, bytes]) if IoOp::path(path) && IoOp::bytes(bytes) => {
                IoOp::result(ValueType::Unit)
            }
            (FileRead, [receiver, out])
                if receiver == &file && *out == ValueType::reference(byte_vec, true) =>
            {
                IoOp::result(ValueType::Usize)
            }
            (FileWrite, [receiver, bytes]) if receiver == &file && IoOp::bytes(bytes) => {
                IoOp::result(ValueType::Unit)
            }
            (ErrorFromCode, [ValueType::I32]) => ValueType::IoError,
            (ErrorCode, [ty]) if ty.referent() == &ValueType::IoError => {
                ValueType::option(ValueType::I32)
            }
            (ErrorKind, [ty]) if ty.referent() == &ValueType::IoError => ValueType::IoErrorKind,
            _ => return None,
        })
    }

    fn variant(
        &mut self,
        ty: ValueType,
        index: usize,
        args: &[Expr],
    ) -> Result<ValueType, ProgramValidationError> {
        let variant = self
            .layouts
            .variants(&ty)
            .and_then(|variants| variants.get(index).cloned())
            .ok_or_else(|| self.invalid(format!("unknown variant {index} of enum {ty:?}")))?;
        if args.len() != variant.payload.len() {
            return Err(self.invalid(format!("wrong payload arity for {ty:?}::{}", variant.name)));
        }
        for (expected, arg) in variant.payload.iter().zip(args) {
            let actual = self.consume(arg)?;
            self.require(expected, actual)?;
        }
        Ok(ty)
    }

    fn pattern_bindings(
        &self,
        pattern: &MatchPattern,
        ty: &ValueType,
        bound: &mut BTreeMap<LocalId, ValueType>,
    ) -> Result<(), ProgramValidationError> {
        let (fields, types) = match pattern {
            MatchPattern::Wildcard => return Ok(()),
            MatchPattern::Binding(id) => {
                return if bound.insert(*id, ty.clone()).is_none() {
                    Ok(())
                } else {
                    Err(self.invalid("duplicate match binding"))
                };
            }
            MatchPattern::Literal(value) => {
                if !ty.is_integer() && !matches!(ty, ValueType::Char | ValueType::Bool) {
                    return Err(self.invalid("invalid literal pattern type"));
                }
                return self.require(ty, value.ty());
            }
            MatchPattern::Or(_) => unreachable!("expanded pattern"),
            MatchPattern::Product(fields) => {
                let types = self
                    .product_fields(ty)
                    .ok_or_else(|| self.invalid("invalid product pattern type"))?;
                (fields, types)
            }
            MatchPattern::Variant { index, fields } => {
                let types = self
                    .layouts
                    .variants(ty)
                    .and_then(|variants| {
                        variants.get(*index).map(|variant| variant.payload.clone())
                    })
                    .ok_or_else(|| self.invalid(format!("unknown variant {index} of {ty:?}")))?;
                (fields, types)
            }
        };
        if fields.len() != types.len() {
            return Err(self.invalid("wrong pattern arity"));
        }
        for (field, ty) in fields.iter().zip(types) {
            self.pattern_bindings(field, &ty, bound)?;
        }
        Ok(())
    }

    fn product_fields(&self, ty: &ValueType) -> Option<Vec<ValueType>> {
        Some(match ty {
            ValueType::Unit => vec![],
            ValueType::Tuple(fields) => fields.clone(),
            ValueType::Struct(name) => self
                .layouts
                .structs
                .get(name)?
                .iter()
                .map(|field| field.ty.clone())
                .collect(),
            _ => return None,
        })
    }

    fn match_expr(
        &mut self,
        value: &Expr,
        arms: &[MatchArm],
    ) -> Result<ValueType, ProgramValidationError> {
        let ty = self.consume(value)?;
        let persistent = self.layouts.contains_borrow(&ty) && self.view_origin(value);
        let mut rows = Vec::new();
        let mut result = None;
        for arm in arms {
            if !matches!(arm.pattern, MatchPattern::Wildcard)
                && self.exhaustive(&rows, std::slice::from_ref(&ty))
            {
                return Err(self.invalid("unreachable match arm"));
            }
            let mut bindings = None;
            let alternatives = arm.pattern.alternatives();
            for pattern in &alternatives {
                if !matches!(pattern, MatchPattern::Wildcard | MatchPattern::Binding(_))
                    && rows.contains(&vec![pattern.clone()])
                {
                    return Err(self.invalid("duplicate match arm"));
                }
                let mut current = BTreeMap::new();
                self.pattern_bindings(pattern, &ty, &mut current)?;
                if bindings.as_ref().is_some_and(|bound| *bound != current) {
                    return Err(self.invalid("OR alternatives bind different locals or types"));
                }
                bindings = Some(current);
            }
            let bindings = bindings.ok_or_else(|| self.invalid("empty OR pattern"))?;
            let mut scope = Vec::new();
            for (id, ty) in &bindings {
                let view = self.returned_views.remove(id);
                if persistent {
                    self.returned_views.insert(*id);
                }
                scope.push((*id, self.locals.insert(*id, ty.clone()), view));
            }
            let arm_type = (|| {
                if let Some(guard) = &arm.guard {
                    // A failed guard leaves the scrutinee available to later arms.
                    // Owned bindings cannot be used from a guard in this subset.
                    let mut uses_owned = false;
                    guard.walk(&mut |expr| {
                        if let Expr::Local(id, _) = expr {
                            uses_owned |= bindings
                                .get(id)
                                .is_some_and(|ty| self.layouts.needs_drop(ty));
                        }
                    });
                    if uses_owned {
                        return Err(self.invalid("guard cannot access an owning pattern binding"));
                    }
                    let flag = self.expr(guard)?;
                    self.require(&ValueType::Bool, flag)?;
                }
                self.consume(&arm.body)
            })();
            for (id, old, view) in scope {
                self.locals.remove(&id);
                self.returned_views.remove(&id);
                if let Some(old) = old {
                    self.locals.insert(id, old);
                }
                if view {
                    self.returned_views.insert(id);
                }
            }
            let arm_type = arm_type?;
            match &result {
                Some(expected) => self.require(expected, arm_type)?,
                None => result = Some(arm_type),
            }
            if arm.guard.is_none() {
                rows.extend(alternatives.into_iter().map(|pat| vec![pat]));
            }
        }
        if !self.exhaustive(&rows, std::slice::from_ref(&ty)) {
            let missing = self
                .layouts
                .variants(&ty)
                .into_iter()
                .flat_map(|variants| variants.into_owned())
                .enumerate()
                .filter(|(index, variant)| {
                    !self.exhaustive(
                        &specialize(&rows, Constructor::Variant(*index), variant.payload.len()),
                        &variant.payload,
                    )
                })
                .map(|(_, variant)| variant.name.clone())
                .collect::<Vec<_>>();
            return Err(self.invalid(format!(
                "non-exhaustive match on {ty:?}; missing {}",
                if missing.is_empty() {
                    "a fallback arm".into()
                } else {
                    missing.join(", ")
                }
            )));
        }
        result.ok_or_else(|| self.invalid("match has no arms"))
    }

    // Specialize one column at a time so rows such as (true, _) and
    // (false, true | false) cover the full product.
    fn exhaustive(&self, rows: &[Vec<MatchPattern>], types: &[ValueType]) -> bool {
        if rows.is_empty() {
            return false;
        }
        let Some((ty, rest)) = types.split_first() else {
            return true;
        };
        let default = specialize(rows, Constructor::Default, 0);
        if self.exhaustive(&default, rest) {
            return true;
        }
        let cases = if let Some(variants) = self.layouts.variants(ty) {
            variants
                .iter()
                .enumerate()
                .map(|(i, variant)| (Constructor::Variant(i), variant.payload.clone()))
                .collect()
        } else if let Some(fields) = self.product_fields(ty) {
            vec![(Constructor::Product, fields)]
        } else if *ty == ValueType::Bool {
            vec![
                (Constructor::Bool(true), vec![]),
                (Constructor::Bool(false), vec![]),
            ]
        } else {
            return false;
        };
        cases.into_iter().all(|(constructor, mut fields)| {
            let specialized = specialize(rows, constructor, fields.len());
            fields.extend_from_slice(rest);
            self.exhaustive(&specialized, &fields)
        })
    }
}

#[derive(Clone, Copy)]
enum Constructor {
    Default,
    Variant(usize),
    Product,
    Bool(bool),
}

fn specialize(
    rows: &[Vec<MatchPattern>],
    constructor: Constructor,
    arity: usize,
) -> Vec<Vec<MatchPattern>> {
    rows.iter()
        .filter_map(|row| {
            let (first, rest) = row.split_first()?;
            let mut row = match (first, constructor) {
                (MatchPattern::Wildcard | MatchPattern::Binding(_), _) => {
                    vec![MatchPattern::Wildcard; arity]
                }
                (MatchPattern::Variant { index, fields }, Constructor::Variant(expected))
                    if *index == expected =>
                {
                    fields.clone()
                }
                (MatchPattern::Product(fields), Constructor::Product) => fields.clone(),
                (
                    MatchPattern::Literal(crate::types::ConstantValue::Bool(value)),
                    Constructor::Bool(expected),
                ) if *value == expected => vec![],
                _ => return None,
            };
            row.extend_from_slice(rest);
            Some(row)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Provenance, SourceLanguage, SourcePosition, SourceSpan};
    use std::path::PathBuf;

    fn prov() -> Provenance {
        Provenance {
            source_file: PathBuf::from("test"),
            span: SourceSpan {
                start: SourcePosition { line: 1, column: 1 },
                end: SourcePosition { line: 1, column: 1 },
            },
            language: SourceLanguage::Rust,
        }
    }

    fn fact(name: &str, params: usize, body: Stmt) -> FnFact {
        FnFact {
            name: name.to_string(),
            params: (0..params)
                .map(|i| (format!("p{i}"), ValueType::I32))
                .collect(),
            return_type: ValueType::I32,
            body,
            provenance: prov(),
        }
    }

    #[test]
    fn a_well_formed_program_validates() {
        let mut program = Program::default();
        program.insert(fact("id", 1, Stmt::Return(Expr::Param(0, prov()), prov())));
        assert!(validate_program(&program).is_ok());
    }

    #[test]
    fn a_program_produced_by_the_real_rust_frontend_validates() {
        let source = "fn add(x: i32, y: i32) -> i32 { x.wrapping_add(y) }\nfn f(a: i32) -> i32 { let b = add(a, 1); b }\n";
        let program = crate::rust_frontend::lower_rust_source(
            &PathBuf::from("test.rs"),
            source,
            &["add", "f"],
        )
        .unwrap();
        assert!(validate_program(&program).is_ok());
    }

    #[test]
    fn a_program_produced_by_the_real_nim_frontend_validates() {
        let source = "proc add(x, y: int32): int32 =\n  x +% y\n\nproc f(a: int32): int32 =\n  let b = add(a, 1'i32)\n  b\n";
        let program = crate::nim_frontend::lower_nim_source(
            &PathBuf::from("test.nim"),
            source,
            &["add", "f"],
        )
        .unwrap();
        assert!(validate_program(&program).is_ok());
    }

    #[test]
    fn a_program_produced_by_anf_insert_validates() {
        let source = "proc add(x, y: int32): int32 =\n  x +% y\n\nproc f(a: int32): int32 =\n  add(a, 1'i32)\n";
        let program = crate::nim_frontend::lower_nim_source(
            &PathBuf::from("test.nim"),
            source,
            &["add", "f"],
        )
        .unwrap();
        let transformed = crate::transform::anf_insert::anf_insert(&program, "f", "add").unwrap();
        assert!(validate_program(&transformed).is_ok());
    }

    #[test]
    fn a_program_produced_by_checked_inline_validates() {
        let source = "proc combine(x, y: int32): int32 =\n  x +% y\n\nproc f(a: int32): int32 =\n  combine(a, 1'i32)\n";
        let program = crate::nim_frontend::lower_nim_source(
            &PathBuf::from("test.nim"),
            source,
            &["combine", "f"],
        )
        .unwrap();
        let transformed =
            crate::transform::checked_inline::checked_inline(&program, "f", "combine").unwrap();
        assert!(validate_program(&transformed).is_ok());
    }

    #[test]
    fn a_local_referenced_outside_its_binding_scope_is_rejected() {
        let mut program = Program::default();
        // `f() = { let x = 1; 0 } +% x` -- `x` is bound only within the
        // Let's own body, not visible to the sibling operand outside it.
        program.insert(fact(
            "f",
            0,
            Stmt::Return(
                Expr::WrappingAdd(
                    Box::new(Expr::Let {
                        local: LocalId(0),
                        value: Box::new(Expr::IntLit(1, IntWidth::I32, prov())),
                        body: Box::new(Expr::IntLit(0, IntWidth::I32, prov())),
                        provenance: prov(),
                    }),
                    Box::new(Expr::Local(LocalId(0), prov())),
                    prov(),
                ),
                prov(),
            ),
        ));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::UnboundLocal {
                function: "f".to_string(),
                local: LocalId(0),
            })
        );
    }

    #[test]
    fn a_call_to_an_undeclared_function_is_rejected() {
        let mut program = Program::default();
        program.insert(fact(
            "f",
            0,
            Stmt::Return(
                Expr::Call(FnId("does_not_exist".to_string()), vec![], prov()),
                prov(),
            ),
        ));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::UnknownCallee {
                function: "f".to_string(),
                callee: "does_not_exist".to_string(),
            })
        );
    }

    #[test]
    fn a_call_with_the_wrong_argument_count_is_rejected() {
        let mut program = Program::default();
        program.insert(fact("g", 2, Stmt::Return(Expr::Param(0, prov()), prov())));
        program.insert(fact(
            "f",
            0,
            Stmt::Return(
                Expr::Call(
                    FnId("g".to_string()),
                    vec![Expr::IntLit(1, IntWidth::I32, prov())],
                    prov(),
                ),
                prov(),
            ),
        ));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::ArityMismatch {
                function: "f".to_string(),
                callee: "g".to_string(),
                expected: 2,
                got: 1,
            })
        );
    }

    #[test]
    fn a_param_index_beyond_the_functions_own_count_is_rejected() {
        let mut program = Program::default();
        program.insert(fact("f", 1, Stmt::Return(Expr::Param(5, prov()), prov())));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::ParamOutOfRange {
                function: "f".to_string(),
                index: 5,
                param_count: 1,
            })
        );
    }

    #[test]
    fn a_literal_outside_i32_range_is_rejected() {
        let mut program = Program::default();
        program.insert(fact(
            "f",
            0,
            Stmt::Return(
                Expr::IntLit(i32::MAX as i64 + 1, IntWidth::I32, prov()),
                prov(),
            ),
        ));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::ValueOutOfRange {
                function: "f".to_string(),
                value: i32::MAX as i64 + 1,
                width: IntWidth::I32,
            })
        );
    }

    /// A condition used as a general value -- this subset's own
    /// condition/value distinction, not producible by either real
    /// frontend but constructible directly at the IR level (exactly what
    /// this validator exists to catch for IR built outside a frontend).
    #[test]
    fn a_condition_used_as_a_value_is_rejected() {
        let mut program = Program::default();
        program.insert(fact(
            "f",
            1,
            Stmt::Return(
                Expr::WrappingAdd(
                    Box::new(Expr::NotEqZero(Box::new(Expr::Param(0, prov())), prov())),
                    Box::new(Expr::IntLit(1, IntWidth::I32, prov())),
                    prov(),
                ),
                prov(),
            ),
        ));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::ConditionUsedAsValue {
                function: "f".to_string(),
            })
        );
    }

    /// A `NotEqZero` correctly used as an `if`'s own condition validates.
    #[test]
    fn a_condition_used_in_an_ifs_own_cond_validates() {
        let mut program = Program::default();
        program.insert(fact(
            "f",
            1,
            Stmt::If {
                cond: Expr::NotEqZero(Box::new(Expr::Param(0, prov())), prov()),
                then: Box::new(Stmt::Return(Expr::IntLit(1, IntWidth::I32, prov()), prov())),
                els: Box::new(Stmt::Return(Expr::IntLit(0, IntWidth::I32, prov()), prov())),
                provenance: prov(),
            },
        ));
        assert!(validate_program(&program).is_ok());
    }

    /// A review caught the reverse direction of the condition/value
    /// distinction: a bare value (not a `NotEqZero`) used directly as an
    /// `If`'s own `cond` -- the interpreter's own `eval_stmt` would still
    /// treat it as an implicit `!= 0` test, so this previously validated
    /// successfully despite this subset's declared grammar having exactly
    /// one condition form.
    #[test]
    fn a_bare_value_used_directly_as_an_ifs_condition_is_rejected() {
        let mut program = Program::default();
        program.insert(fact(
            "f",
            1,
            Stmt::If {
                cond: Expr::Param(0, prov()),
                then: Box::new(Stmt::Return(Expr::IntLit(1, IntWidth::I32, prov()), prov())),
                els: Box::new(Stmt::Return(Expr::IntLit(0, IntWidth::I32, prov()), prov())),
                provenance: prov(),
            },
        ));
        assert_eq!(
            validate_program(&program),
            Err(ProgramValidationError::ValueUsedAsCondition {
                function: "f".to_string(),
            })
        );
    }

    /// Source-level shadowing: two distinct `Let`s (distinct `LocalId`s,
    /// as any real frontend assigns) referencing the same surface name
    /// must both validate -- the check is scoped by numeric id, never by
    /// name.
    #[test]
    fn shadowing_via_distinct_local_ids_validates() {
        let source = "proc f(): int32 =\n  let a = 1'i32\n  let a = 2'i32\n  a\n";
        let program =
            crate::nim_frontend::lower_nim_source(&PathBuf::from("test.nim"), source, &["f"])
                .unwrap();
        assert!(validate_program(&program).is_ok());
    }
}
