//! A direct recursive reference evaluator, generalizing
//! `fixtures/laminaria-semantic-substrate-prototype/substrate/src/eval.rs`.
//! Beyond computing a function's return value, this also produces an
//! **effect trace**: the real, ordered sequence of function calls actually
//! executed. A call is this subset's only source of an effect an outside
//! observer could see (arithmetic/conditionals/bindings are pure by
//! construction), so recording the real executed call sequence -- which
//! function, with which evaluated arguments, in which order -- *is* the
//! effect model, replacing the old bare `has_side_effects: bool` fact with
//! something a transformation's before/after states can actually be
//! compared against (`transform`'s own tests do exactly this).

use std::collections::BTreeMap;

use crate::types::{
    CollectionOp, ConstantValue, Expr, FloatValue, FnId, IntOp, IntWidth, LocalId, MatchArm,
    MatchPattern, Program, Stmt, ValueType,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEvent {
    pub fn_name: String,
    pub args: Vec<i64>,
    pub order_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOutcome {
    pub value: i64,
    pub effects: Vec<CallEvent>,
}

/// The shared, explicit instrumentation contract this crate's regression
/// tests and generative fuzz batteries (`transform::composition_fuzz`)
/// compare a transform's before/after behavior against -- not an ad-hoc
/// per-test filter invented independently at each call site (issue #27
/// A3's own distinction: "このfixtureで用いるmark等の観測対象集合は
/// テストごとの場当たりなfilterではなく、共通の明示されたinstrumentation
/// 契約とする"). An "observed event" is a call to the function named
/// `observed_fn_name` (by this crate's own convention, `"mark"` -- a real
/// `Call`, so both the interpreter's own effect trace and
/// `types::expr_contains_call` see it, without this IR needing a
/// dedicated I/O primitive), compared by its own evaluated single
/// argument value, in occurrence order.
///
/// `order_index` is deliberately excluded from this comparison: it exists
/// so a callee's own effects splice correctly into a caller's trace at
/// evaluation time (see `eval_expr`'s own `Call` arm's doc comment), not
/// as part of what "the same observed behavior" means for a
/// before/after-transform comparison -- comparing the returned `Vec`'s
/// own order already captures relative sequencing, which is what
/// actually matters here.
///
/// This is *not* a claim to model real Rust/Nim I/O, exceptions, or a
/// general ownership/side-effect system -- A3's own explicit boundary:
/// "真のI/O/例外/所有権effect体系の完成はこのゲート外."
pub fn observed_calls(effects: &[CallEvent], observed_fn_name: &str) -> Vec<i64> {
    effects
        .iter()
        .filter(|e| e.fn_name == observed_fn_name)
        .map(|e| e.args[0])
        .collect()
}

mod collections;
mod library;
mod numeric;
mod pointers;
pub use collections::{Sequence, SliceValue};
pub use library::{SharedValue, TableValue};
pub use pointers::RawPointer;
mod objects;
pub use objects::DynValue;
mod io;
pub use io::OwnedFile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Float(FloatValue),
    Char(char),
    I8(i8),
    I16(i16),
    U16(u16),
    I128(i128),
    U128(u128),
    I32(i32),
    I64(i64),
    U8(u8),
    U32(u32),
    U64(u64),
    Usize(u64),
    Isize(i64),
    Tuple(Vec<Value>),
    Prelude(ValueType, usize, Vec<Value>),
    Bool(bool),
    Unit,
    Struct(String, BTreeMap<String, Value>),
    Enum(String, usize, Vec<Value>),
    Ref(Reference),
    RawPtr(RawPointer),
    Array(Vec<Value>),
    Slice(SliceValue),
    Str(SliceValue),
    Boxed(Reference),
    Vec(ValueType, Sequence),
    String(Sequence),
    Table(TableValue),
    Shared(crate::types::SharedKind, SharedValue),
    Dyn(DynValue),
    Path(SliceValue),
    PathBuf(Sequence),
    OsStr(SliceValue),
    OsString(Sequence),
    FormatArgs(Sequence),
    File(OwnedFile),
    IoError(i64),
    Released,
}

type Slot = std::rc::Rc<std::cell::RefCell<Value>>;

fn slot(value: Value) -> Slot {
    std::rc::Rc::new(std::cell::RefCell::new(value))
}

/// A reference shares its root storage and selects a path of named fields.
#[derive(Debug, Clone)]
pub struct Reference {
    root: Slot,
    fields: Vec<Projection>,
    mutable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Projection {
    Variant(usize, usize),
    Field(String),
    Index(usize),
    Tuple(usize),
    Raw(RawPointer),
}

impl PartialEq for Reference {
    fn eq(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.root, &other.root)
            && self.fields == other.fields
            && self.mutable == other.mutable
    }
}

impl Eq for Reference {}

impl Reference {
    fn root(root: Slot) -> Self {
        Self {
            root,
            fields: Vec::new(),
            mutable: true,
        }
    }

    fn with<T>(&self, read: impl FnOnce(&Value) -> Result<T, EvalError>) -> Result<T, EvalError> {
        if let [Projection::Raw(pointer)] = self.fields.as_slice() {
            return read(&pointer.read_bits()?);
        }
        let root = self.root.borrow();
        let mut value = &*root;
        for field in &self.fields {
            value = match (value, field) {
                (Value::Struct(_, fields), Projection::Field(field)) => fields.get(field),
                (
                    Value::Enum(_, tag, fields) | Value::Prelude(_, tag, fields),
                    Projection::Variant(index, field),
                ) if tag == index => fields.get(*field),
                (Value::Array(values), Projection::Index(index))
                | (Value::Tuple(values), Projection::Tuple(index)) => values.get(*index),
                _ => None,
            }
            .ok_or(EvalError::InvalidValue("invalid storage projection"))?;
        }
        if matches!(value, Value::Released) {
            return Err(EvalError::InvalidValue("value was released"));
        }
        read(value)
    }

    fn read(&self) -> Result<Value, EvalError> {
        self.with(|value| Ok(value.clone()))
    }

    fn read_value(&self, consume: bool) -> Result<Value, EvalError> {
        if !consume {
            return self.read();
        }
        let copied = self.with(|value| match value {
            Value::FormatArgs(_) => collections::clone_value(value).map(Some),
            value if value.owns_heap() => Ok(None),
            value => Ok(Some(value.clone())),
        })?;
        match copied {
            Some(value) => Ok(value),
            None => self.with_mut(|value| Ok(std::mem::replace(value, Value::Released))),
        }
    }

    fn with_mut<T>(
        &self,
        write: impl FnOnce(&mut Value) -> Result<T, EvalError>,
    ) -> Result<T, EvalError> {
        if !self.mutable {
            return Err(EvalError::InvalidValue("write through shared reference"));
        }
        if let [Projection::Raw(pointer)] = self.fields.as_slice() {
            let mut value = pointer.read_bits()?;
            let result = write(&mut value)?;
            pointer.write_bits(&value)?;
            return Ok(result);
        }
        let mut root = self.root.borrow_mut();
        let mut place = &mut *root;
        for field in &self.fields {
            place = match (place, field) {
                (Value::Struct(_, fields), Projection::Field(field)) => fields.get_mut(field),
                (Value::Array(values), Projection::Index(index))
                | (Value::Tuple(values), Projection::Tuple(index)) => values.get_mut(*index),
                _ => None,
            }
            .ok_or(EvalError::InvalidValue("invalid storage projection"))?;
        }
        write(place)
    }
}

impl Value {
    fn has_borrow(&self) -> bool {
        match self {
            Self::Ref(_) | Self::Slice(_) | Self::Str(_) | Self::Path(_) => true,
            Self::Dyn(value) => !value.owns_heap(),
            Self::Array(values)
            | Self::Tuple(values)
            | Self::Enum(_, _, values)
            | Self::Prelude(_, _, values) => values.iter().any(Self::has_borrow),
            Self::Struct(_, fields) => fields.values().any(Self::has_borrow),
            _ => false,
        }
    }

    fn owns_heap(&self) -> bool {
        match self {
            Self::Dyn(value) => value.owns_heap(),
            Self::Boxed(_)
            | Self::Vec(..)
            | Self::String(_)
            | Self::PathBuf(_)
            | Self::OsString(_)
            | Self::FormatArgs(_)
            | Self::File(_)
            | Self::Table(_)
            | Self::Shared(..) => true,
            Self::Array(values)
            | Self::Tuple(values)
            | Self::Enum(_, _, values)
            | Self::Prelude(_, _, values) => values.iter().any(Self::owns_heap),
            Self::Struct(_, fields) => fields.values().any(Self::owns_heap),
            _ => false,
        }
    }

    pub(crate) fn from_integer(width: IntWidth, value: i128) -> Self {
        match width {
            IntWidth::I8 => Self::I8(value as i8),
            IntWidth::I16 => Self::I16(value as i16),
            IntWidth::U16 => Self::U16(value as u16),
            IntWidth::I128 => Self::I128(value),
            IntWidth::U128 => Self::U128(value as u128),
            IntWidth::I32 => Self::I32(value as i32),
            IntWidth::I64 => Self::I64(value as i64),
            IntWidth::U8 => Self::U8(value as u8),
            IntWidth::U32 => Self::U32(value as u32),
            IntWidth::U64 => Self::U64(value as u64),
            IntWidth::Usize => Self::Usize(value as u64),
            IntWidth::Isize => Self::Isize(value as i64),
        }
    }

    pub(crate) fn integer(&self) -> Result<(IntWidth, i128), EvalError> {
        Ok(match self {
            Self::I8(n) => (IntWidth::I8, i128::from(*n)),
            Self::I16(n) => (IntWidth::I16, i128::from(*n)),
            Self::U16(n) => (IntWidth::U16, i128::from(*n)),
            Self::I128(n) => (IntWidth::I128, *n),
            Self::U128(n) => (IntWidth::U128, *n as i128),
            Self::I32(n) => (IntWidth::I32, i128::from(*n)),
            Self::I64(n) => (IntWidth::I64, i128::from(*n)),
            Self::U8(n) => (IntWidth::U8, i128::from(*n)),
            Self::U32(n) => (IntWidth::U32, i128::from(*n)),
            Self::U64(n) => (IntWidth::U64, i128::from(*n)),
            Self::Usize(n) => (IntWidth::Usize, i128::from(*n)),
            Self::Isize(n) => (IntWidth::Isize, i128::from(*n)),
            _ => return Err(EvalError::InvalidValue("expected an integer")),
        })
    }

    pub(crate) fn cast(&self, target: &ValueType) -> Result<Self, EvalError> {
        if let ValueType::RawPtr(ty, mutable) = target {
            return match self {
                Self::Ref(reference) => Ok(Self::RawPtr(RawPointer::from_reference(
                    reference.clone(),
                    ty,
                    *mutable,
                ))),
                Self::RawPtr(pointer) => Ok(Self::RawPtr(pointer.cast(ty, *mutable))),
                _ => Err(EvalError::InvalidValue(
                    "raw pointer cast requires a pointer or reference",
                )),
            };
        }
        if let Some(width) = target.integer() {
            let bits = match self {
                Self::Float(value) if width.signed() => {
                    let n = value.as_f64() as i128;
                    n.clamp(width.min(), width.max() as i128)
                }
                Self::Float(value) => (value.as_f64() as u128).min(width.max()) as i128,
                Self::Char(value) => i128::from(u32::from(*value)),
                Self::Bool(value) => i128::from(*value),
                _ => self.integer()?.1,
            };
            return Ok(Self::from_integer(width, bits));
        }
        if let (Self::U8(value), ValueType::Char) = (self, target) {
            return Ok(Self::Char(char::from(*value)));
        }
        if let Self::Float(value) = self {
            return Ok(Self::Float(match target {
                ValueType::F32 => FloatValue::F32((value.as_f64() as f32).to_bits()),
                _ => FloatValue::F64(value.as_f64().to_bits()),
            }));
        }
        let (width, bits) = self.integer()?;
        Ok(Self::Float(match target {
            ValueType::F32 if width.signed() => FloatValue::F32((bits as f32).to_bits()),
            ValueType::F32 => FloatValue::F32((bits as u128 as f32).to_bits()),
            ValueType::F64 if width.signed() => FloatValue::F64((bits as f64).to_bits()),
            ValueType::F64 => FloatValue::F64((bits as u128 as f64).to_bits()),
            _ => return Err(EvalError::InvalidValue("invalid cast")),
        }))
    }

    fn scalar(&self) -> Result<i64, EvalError> {
        match self {
            Self::Bool(value) => Ok(i64::from(*value)),
            Self::Unit => Ok(0),
            _ => self.integer().map(|(_, value)| value as i64),
        }
    }

    fn matches(&self, ty: &ValueType, program: &Program) -> bool {
        match (self, ty) {
            (Self::RawPtr(pointer), ValueType::RawPtr(target, mutable)) => {
                pointer.matches(target, *mutable)
            }
            (Self::Float(value), ty) => value.ty() == *ty,
            (Self::Char(_), ValueType::Char)
            | (Self::I8(_), ValueType::I8)
            | (Self::I16(_), ValueType::I16)
            | (Self::U16(_), ValueType::U16)
            | (Self::I128(_), ValueType::I128)
            | (Self::U128(_), ValueType::U128)
            | (Self::I32(_), ValueType::I32)
            | (Self::I64(_), ValueType::I64)
            | (Self::U8(_), ValueType::U8)
            | (Self::U32(_), ValueType::U32)
            | (Self::U64(_), ValueType::U64)
            | (Self::Usize(_), ValueType::Usize)
            | (Self::Isize(_), ValueType::Isize)
            | (Self::Bool(_), ValueType::Bool)
            | (Self::Unit, ValueType::Unit) => true,
            (Self::Ref(reference), ValueType::Ref { target, mutable }) => {
                reference.mutable == *mutable
                    && reference
                        .read()
                        .is_ok_and(|value| value.matches(target, program))
            }
            (Self::Struct(name, fields), ValueType::Struct(expected)) if name == expected => {
                program.layouts.structs.get(name).is_some_and(|layout| {
                    fields.len() == layout.len()
                        && layout.iter().all(|field| {
                            fields
                                .get(&field.name)
                                .is_some_and(|value| value.matches(&field.ty, program))
                        })
                })
            }
            (Self::Array(values), ValueType::Array(inner, len)) => {
                values.len() == *len && values.iter().all(|value| value.matches(inner, program))
            }
            (Self::Slice(slice), ValueType::Slice(inner, mutable)) => {
                slice.matches(inner, *mutable, program)
            }
            (Self::Str(slice), ValueType::Str) => slice.matches(&ValueType::U8, false, program),
            (Self::Vec(actual, _), ValueType::Vec(inner)) => actual == inner.as_ref(),
            (Self::String(_), ValueType::String) => true,
            (Self::Path(_), ValueType::Path)
            | (Self::PathBuf(_), ValueType::PathBuf)
            | (Self::OsStr(_), ValueType::OsStr)
            | (Self::OsString(_), ValueType::OsString)
            | (Self::FormatArgs(_), ValueType::FormatArgs)
            | (Self::File(_), ValueType::File)
            | (Self::IoError(_), ValueType::IoError) => true,
            (Self::Dyn(value), ValueType::Dyn(..)) => &value.ty == ty,
            (Self::Table(table), ValueType::Table(..)) => &table.ty == ty,
            (Self::Shared(kind, shared), ValueType::Shared(expected, inner)) => {
                kind == expected
                    && shared
                        .payload
                        .with(|value| Ok(value.matches(inner, program)))
                        .unwrap_or(false)
            }
            (Self::Boxed(reference), ValueType::Boxed(inner)) => reference
                .with(|value| Ok(value.matches(inner, program)))
                .unwrap_or(false),
            (Self::Tuple(values), ValueType::Tuple(types)) => {
                Self::matches_fields(values, types, program)
            }
            (Self::Enum(name, index, values), ValueType::Enum(expected)) if name == expected => {
                Self::matches_variant(ty, *index, values, program)
            }
            (
                Self::Prelude(actual, index, values),
                ValueType::Option(_)
                | ValueType::Result(..)
                | ValueType::Ordering
                | ValueType::IoErrorKind,
            ) if actual == ty => Self::matches_variant(ty, *index, values, program),
            _ => false,
        }
    }

    fn matches_fields(values: &[Self], types: &[ValueType], program: &Program) -> bool {
        values.len() == types.len()
            && values
                .iter()
                .zip(types)
                .all(|(value, ty)| value.matches(ty, program))
    }

    fn matches_variant(ty: &ValueType, index: usize, values: &[Self], program: &Program) -> bool {
        program.layouts.variants(ty).is_some_and(|variants| {
            variants
                .get(index)
                .is_some_and(|variant| Self::matches_fields(values, &variant.payload, program))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedCallEvent {
    /// Depth below the evaluation entry point, before any backend inlining.
    pub depth: usize,
    pub fn_name: String,
    pub args: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedEvalOutcome {
    pub value: Value,
    pub effects: Vec<TypedCallEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    Trap,
    UnknownFunction(String),
    ArityMismatch {
        function: String,
        expected: usize,
        got: usize,
    },
    UnboundLocal(LocalId),
    InvalidValue(&'static str),
    ProcessExit(i32),
}

enum Flow {
    Error(EvalError),
    Return(Value),
    Break(Value),
    Continue,
}

impl From<EvalError> for Flow {
    fn from(error: EvalError) -> Self {
        Self::Error(error)
    }
}

struct EvalState<'a> {
    program: &'a Program,
    return_type: &'a ValueType,
    params: Vec<Slot>,
    locals: BTreeMap<LocalId, Slot>,
    shared_temporaries: Vec<Value>,
    statics: &'a mut BTreeMap<String, Reference>,
    effects: &'a mut Vec<TypedCallEvent>,
    call_depth: usize,
}

/// Scalar compatibility API for the existing transform observations.
pub fn eval_function(
    program: &Program,
    function_name: &str,
    args: &[i64],
) -> Result<EvalOutcome, EvalError> {
    let fact = program
        .functions
        .get(function_name)
        .ok_or_else(|| EvalError::UnknownFunction(function_name.into()))?;
    if fact.params.len() != args.len() {
        return Err(EvalError::ArityMismatch {
            function: function_name.into(),
            expected: fact.params.len(),
            got: args.len(),
        });
    }
    let args = fact
        .params
        .iter()
        .zip(args)
        .map(|((_, ty), value)| match ty {
            ty if ty.is_integer() => Ok(Value::from_integer(
                ty.integer().unwrap(),
                i128::from(*value),
            )),
            ValueType::Bool => Ok(Value::Bool(*value != 0)),
            ValueType::Unit => Ok(Value::Unit),
            _ => Err(EvalError::InvalidValue(
                "use eval_typed_function for aggregate arguments",
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let outcome = eval_typed_function(program, function_name, &args)?;
    let effects = outcome
        .effects
        .into_iter()
        .enumerate()
        .map(|(order_index, event)| {
            Ok(CallEvent {
                fn_name: event.fn_name,
                args: event
                    .args
                    .iter()
                    .map(Value::scalar)
                    .collect::<Result<_, _>>()?,
                order_index,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(EvalOutcome {
        value: outcome.value.scalar()?,
        effects,
    })
}

pub fn eval_typed_function(
    program: &Program,
    function_name: &str,
    args: &[Value],
) -> Result<TypedEvalOutcome, EvalError> {
    let mut effects = Vec::new();
    let value = eval_call(
        program,
        function_name,
        args,
        &mut effects,
        &mut BTreeMap::new(),
        0,
    )?;
    Ok(TypedEvalOutcome { value, effects })
}

fn eval_call(
    program: &Program,
    function_name: &str,
    args: &[Value],
    effects: &mut Vec<TypedCallEvent>,
    statics: &mut BTreeMap<String, Reference>,
    call_depth: usize,
) -> Result<Value, EvalError> {
    let fact = program
        .functions
        .get(function_name)
        .ok_or_else(|| EvalError::UnknownFunction(function_name.into()))?;
    if fact.params.len() != args.len() {
        return Err(EvalError::ArityMismatch {
            function: function_name.into(),
            expected: fact.params.len(),
            got: args.len(),
        });
    }
    if !fact
        .params
        .iter()
        .zip(args)
        .all(|((_, ty), value)| value.matches(ty, program))
    {
        return Err(EvalError::InvalidValue(
            "call arguments do not match the declared types",
        ));
    }
    let mut state = EvalState {
        program,
        return_type: &fact.return_type,
        params: args.iter().cloned().map(slot).collect(),
        locals: BTreeMap::new(),
        shared_temporaries: Vec::new(),
        statics,
        effects,
        call_depth,
    };
    let outcome = state.stmt(&fact.body);
    state.release_shared_temporaries(0)?;
    let value = match outcome {
        Err(Flow::Return(value)) => value,
        Err(Flow::Error(error)) => return Err(error),
        Err(Flow::Break(_) | Flow::Continue) => {
            return Err(EvalError::InvalidValue("loop exit outside a loop"))
        }
        Ok(()) => return Err(EvalError::InvalidValue("function fell through")),
    };
    for param in state.params.iter().rev() {
        collections::release(&param.borrow())?;
    }
    if !value.matches(&fact.return_type, program) {
        return Err(EvalError::InvalidValue(
            "return value does not match the declared type",
        ));
    }
    Ok(value)
}

impl EvalState<'_> {
    fn release_shared_temporaries(&mut self, depth: usize) -> Result<(), EvalError> {
        for value in self.shared_temporaries.drain(depth..).rev() {
            collections::release(&value)?;
        }
        Ok(())
    }

    fn scoped_expr(&mut self, expr: &Expr) -> Result<Value, Flow> {
        let depth = self.shared_temporaries.len();
        let result = self.expr(expr);
        if !result.as_ref().is_ok_and(Value::has_borrow) {
            self.release_shared_temporaries(depth)?;
        }
        result
    }

    fn with_local<T>(
        &mut self,
        local: LocalId,
        value: Value,
        eval: impl FnOnce(&mut Self) -> Result<T, Flow>,
    ) -> Result<T, Flow> {
        let previous = self.locals.insert(local, slot(value));
        let result = eval(self);
        let current = self.locals.remove(&local).expect("active local");
        if let Some(previous) = previous {
            self.locals.insert(local, previous);
        }
        collections::release(&current.borrow())?;
        result
    }

    fn branch(&mut self, cond: &Expr, then: &Stmt, els: &Stmt) -> Result<(), Flow> {
        match self.scoped_expr(cond)? {
            Value::Bool(true) => self.stmt(then),
            Value::Bool(false) => self.stmt(els),
            _ => Err(EvalError::InvalidValue("condition requires a bool").into()),
        }
    }

    fn stmt(&mut self, stmt: &Stmt) -> Result<(), Flow> {
        match stmt {
            Stmt::Let {
                local, value, body, ..
            } => {
                let depth = self.shared_temporaries.len();
                let value = self.scoped_expr(value)?;
                let outcome = self.with_local(*local, value, |state| state.stmt(body));
                self.release_shared_temporaries(depth)?;
                outcome
            }
            Stmt::If {
                cond, then, els, ..
            } => self.branch(cond, then, els),
            Stmt::IfThen {
                cond,
                then,
                els,
                next,
                ..
            } => {
                self.branch(cond, then, els)?;
                self.stmt(next)
            }
            Stmt::Eval { expr, body, .. } => {
                let depth = self.shared_temporaries.len();
                collections::release(&self.expr(expr)?)?;
                self.release_shared_temporaries(depth)?;
                self.stmt(body)
            }
            Stmt::Fallthrough(_) => Ok(()),
            Stmt::Return(expr, _) => Err(Flow::Return(self.expr(expr)?)),
            Stmt::ReturnUnit(_) => Err(Flow::Return(Value::Unit)),
            Stmt::Break(expr, _) => Err(Flow::Break(self.expr(expr)?)),
            Stmt::Continue(_) => Err(Flow::Continue),
        }
    }

    fn match_expr(&mut self, value: &Expr, arms: &[MatchArm]) -> Result<Value, Flow> {
        let value = self.expr(value)?;
        for arm in arms {
            for pattern in arm.pattern.alternatives() {
                let mut bindings = Vec::new();
                let mut ignored = Vec::new();
                if !self.pattern(&pattern, &value, &mut bindings, &mut ignored) {
                    continue;
                }
                let mut active = Vec::new();
                for (id, value) in bindings.iter().filter(|(_, value)| !value.owns_heap()) {
                    active.push((*id, self.locals.insert(*id, slot((*value).clone()))));
                }
                let guard = match &arm.guard {
                    Some(expr) => self.scoped_expr(expr).and_then(|value| match value {
                        Value::Bool(flag) => Ok(flag),
                        _ => Err(EvalError::InvalidValue("guard requires a bool").into()),
                    }),
                    None => Ok(true),
                };
                if matches!(guard, Ok(true)) {
                    for (id, value) in bindings.into_iter().filter(|(_, value)| value.owns_heap()) {
                        active.push((id, self.locals.insert(id, slot(value.clone()))));
                    }
                    for value in ignored {
                        collections::release(value)?;
                    }
                    let result = self.expr(&arm.body);
                    self.end_match_bindings(active)?;
                    return result;
                }
                self.end_match_bindings(active)?;
                if let Err(flow) = guard {
                    collections::release(&value)?;
                    return Err(flow);
                }
            }
        }
        collections::release(&value)?;
        Err(EvalError::InvalidValue("non-exhaustive match").into())
    }

    fn end_match_bindings(
        &mut self,
        bindings: Vec<(LocalId, Option<Slot>)>,
    ) -> Result<(), EvalError> {
        for (id, old) in bindings.into_iter().rev() {
            let current = self.locals.remove(&id).expect("active match binding");
            if let Some(old) = old {
                self.locals.insert(id, old);
            }
            collections::release(&current.borrow())?;
        }
        Ok(())
    }

    fn pattern<'a>(
        &self,
        pat: &MatchPattern,
        value: &'a Value,
        bindings: &mut Vec<(LocalId, &'a Value)>,
        ignored: &mut Vec<&'a Value>,
    ) -> bool {
        let (patterns, values) = match (pat, value) {
            (MatchPattern::Wildcard, value) => {
                ignored.push(value);
                return true;
            }
            (MatchPattern::Binding(id), value) => {
                bindings.push((*id, value));
                return true;
            }
            (MatchPattern::Literal(literal), value) => {
                return match literal {
                    ConstantValue::Integer(bits, width) => {
                        *value == Value::from_integer(*width, i128::from(*bits))
                    }
                    ConstantValue::WideInteger(bits, width) => {
                        *value == Value::from_integer(*width, bits.bits() as i128)
                    }
                    ConstantValue::Bool(flag) => *value == Value::Bool(*flag),
                    ConstantValue::Char(ch) => *value == Value::Char(*ch),
                    _ => false,
                };
            }
            (
                MatchPattern::Variant { index, fields },
                Value::Enum(_, tag, values) | Value::Prelude(_, tag, values),
            ) if index == tag => (fields, values.iter().collect::<Vec<_>>()),
            (MatchPattern::Product(patterns), Value::Tuple(values)) => {
                (patterns, values.iter().collect())
            }
            (MatchPattern::Product(patterns), Value::Struct(name, values)) => (
                patterns,
                self.program.layouts.structs[name]
                    .iter()
                    .map(|field| &values[&field.name])
                    .collect(),
            ),
            (MatchPattern::Product(patterns), Value::Unit) => return patterns.is_empty(),
            _ => return false,
        };
        patterns.len() == values.len()
            && patterns
                .iter()
                .zip(values)
                .all(|(pat, value)| self.pattern(pat, value, bindings, ignored))
    }

    fn place(&mut self, expr: &Expr) -> Result<Reference, Flow> {
        match expr {
            Expr::Param(index, _) => self
                .params
                .get(*index)
                .cloned()
                .map(Reference::root)
                .ok_or_else(|| EvalError::InvalidValue("parameter index out of range").into()),
            Expr::Local(id, _) => self
                .locals
                .get(id)
                .cloned()
                .map(Reference::root)
                .ok_or_else(|| EvalError::UnboundLocal(*id).into()),
            Expr::Deref(expr, _) => match self.value(expr, false)? {
                Value::Ref(reference) | Value::Boxed(reference) => Ok(reference),
                Value::RawPtr(pointer) => Ok(pointer.place()?),
                Value::Shared(kind, owner) => {
                    let mut reference = owner.payload.clone();
                    reference.mutable = kind.deref_mutability().ok_or(EvalError::InvalidValue(
                        "shared value cannot be dereferenced",
                    ))?;
                    Ok(reference)
                }
                _ => Err(EvalError::InvalidValue("dereference requires a reference").into()),
            },
            Expr::Field(base, field, _) => {
                let mut place = self.place(base)?;
                place.fields.push(Projection::Field(field.clone()));
                Ok(place)
            }
            Expr::TupleField(base, index, _) => {
                let mut place = self.place(base)?;
                place.fields.push(Projection::Tuple(*index));
                Ok(place)
            }
            Expr::Collection(CollectionOp::Index, args, _) => self.index_place(&args[0], &args[1]),
            _ => Err(EvalError::InvalidValue("expected an addressable place").into()),
        }
    }

    fn expr(&mut self, expr: &Expr) -> Result<Value, Flow> {
        self.value(expr, true)
    }

    fn can_address(expr: &Expr) -> bool {
        match expr {
            Expr::Param(..)
            | Expr::Local(..)
            | Expr::Deref(..)
            | Expr::Collection(CollectionOp::Index, ..) => true,
            Expr::Field(base, ..) | Expr::TupleField(base, ..) => Self::can_address(base),
            _ => false,
        }
    }

    fn value(&mut self, expr: &Expr, consume: bool) -> Result<Value, Flow> {
        let value = self.value_inner(expr, consume)?;
        if !consume && !Self::can_address(expr) && value.owns_heap() {
            self.shared_temporaries.push(value.clone());
        }
        Ok(value)
    }

    fn value_inner(&mut self, expr: &Expr, consume: bool) -> Result<Value, Flow> {
        match expr {
            Expr::Collection(op, args, _) => self.collection(op, args, consume),
            Expr::IntLit(value, width, _) => Ok(Value::from_integer(*width, i128::from(*value))),
            Expr::WideIntLit(value, width, _) => {
                Ok(Value::from_integer(*width, value.bits() as i128))
            }
            Expr::FloatLit(value, _) => Ok(Value::Float(*value)),
            Expr::CharLit(value, _) => Ok(Value::Char(*value)),
            Expr::Neg(value, _) => {
                let value = self.expr(value)?;
                Ok(match value {
                    Value::Float(FloatValue::F32(bits)) => {
                        Value::Float(FloatValue::F32(bits ^ (1 << 31)))
                    }
                    Value::Float(FloatValue::F64(bits)) => {
                        Value::Float(FloatValue::F64(bits ^ (1 << 63)))
                    }
                    _ => {
                        let (width, bits) = value.integer()?;
                        Value::from_integer(width, bits.wrapping_neg())
                    }
                })
            }
            Expr::BoolLit(value, _) => Ok(Value::Bool(*value)),
            Expr::Branch(body, _) => {
                self.stmt(body)?;
                Ok(Value::Unit)
            }
            Expr::Unit(_) => Ok(Value::Unit),
            Expr::Param(..) | Expr::Local(..) | Expr::Deref(..) => {
                Ok(self.place(expr)?.read_value(consume)?)
            }
            Expr::Field(..) | Expr::TupleField(..) if Self::can_address(expr) => {
                Ok(self.place(expr)?.read_value(consume)?)
            }
            Expr::Borrow(place, mutable, _) => {
                let mut reference = self.place(place)?;
                if *mutable && !reference.mutable {
                    return Err(
                        EvalError::InvalidValue("mutable borrow through shared reference").into(),
                    );
                }
                reference.mutable = *mutable;
                Ok(Value::Ref(reference))
            }
            Expr::Assign(place, value, _) => {
                let value = self.expr(value)?;
                self.place(place)?.with_mut(|old| {
                    collections::release(old)?;
                    *old = value;
                    Ok(())
                })?;
                Ok(Value::Unit)
            }
            Expr::WrappingAdd(a, b, _)
            | Expr::WrappingSub(a, b, _)
            | Expr::WrappingMul(a, b, _) => {
                let left = self.expr(a)?;
                let right = self.expr(b)?;
                if let (Value::Float(lhs), Value::Float(rhs)) = (&left, &right) {
                    return Ok(eval_float(
                        *lhs,
                        *rhs,
                        match expr {
                            Expr::WrappingAdd(..) => FloatOp::Add,
                            Expr::WrappingSub(..) => FloatOp::Sub,
                            _ => FloatOp::Mul,
                        },
                    )?);
                }
                let (width, lhs) = left.integer()?;
                let (other, rhs) = right.integer()?;
                if width != other {
                    return Err(EvalError::InvalidValue(
                        "arithmetic requires matching integer types",
                    )
                    .into());
                }
                let result = match expr {
                    Expr::WrappingAdd(..) => lhs.wrapping_add(rhs),
                    Expr::WrappingSub(..) => lhs.wrapping_sub(rhs),
                    _ => lhs.wrapping_mul(rhs),
                };
                Ok(Value::from_integer(width, result))
            }
            Expr::IntBinary(op, a, b, _) => {
                let lhs = self.expr(a)?;
                let rhs = self.expr(b)?;
                Ok(match (&lhs, &rhs) {
                    (Value::Float(a), Value::Float(b)) => eval_float(*a, *b, FloatOp::Binary(*op))?,
                    (Value::Char(a), Value::Char(b)) => {
                        eval_int_op(*op, &Value::U32(u32::from(*a)), &Value::U32(u32::from(*b)))?
                    }
                    _ => eval_int_op(*op, &lhs, &rhs)?,
                })
            }
            Expr::Cast(value, target, _) => Ok(self.expr(value)?.cast(target)?),
            Expr::NotEqZero(inner, _) => Ok(Value::Bool(self.expr(inner)?.integer()?.1 != 0)),
            Expr::BoolNot(inner, _) => match self.expr(inner)? {
                Value::Bool(value) => Ok(Value::Bool(!value)),
                _ => Err(EvalError::InvalidValue("boolean negation requires a bool").into()),
            },
            Expr::Struct(name, fields, _) => {
                let mut values = BTreeMap::new();
                for (field, expr) in fields {
                    values.insert(field.clone(), self.expr(expr)?);
                }
                Ok(Value::Struct(name.clone(), values))
            }
            Expr::Variant(name, index, args, _) => {
                let payload = args
                    .iter()
                    .map(|arg| self.expr(arg))
                    .collect::<Result<_, _>>()?;
                Ok(Value::Enum(name.clone(), *index, payload))
            }
            Expr::PreludeVariant(ty, index, args, _) => {
                let payload = args
                    .iter()
                    .map(|arg| self.expr(arg))
                    .collect::<Result<_, _>>()?;
                Ok(Value::Prelude(ty.clone(), *index, payload))
            }
            Expr::Tuple(fields, _) => fields
                .iter()
                .map(|field| self.expr(field))
                .collect::<Result<_, _>>()
                .map(Value::Tuple),
            Expr::TupleField(base, index, _) => match self.expr(base)? {
                Value::Tuple(fields) => fields
                    .into_iter()
                    .nth(*index)
                    .ok_or_else(|| EvalError::InvalidValue("tuple index out of range").into()),
                _ => {
                    Err(EvalError::InvalidValue("positional field access requires a tuple").into())
                }
            },
            Expr::Try(value, conversion, _) => {
                let Value::Prelude(_, index, mut values) = self.expr(value)? else {
                    return Err(EvalError::InvalidValue("'?' requires a prelude enum").into());
                };
                if index == 0 {
                    values
                        .into_iter()
                        .next()
                        .ok_or_else(|| EvalError::InvalidValue("missing success payload").into())
                } else {
                    if let Some(FnId(name)) = conversion {
                        values = vec![self.invoke(name, &values)?];
                    }
                    Err(Flow::Return(Value::Prelude(
                        self.return_type.clone(),
                        index,
                        values,
                    )))
                }
            }
            Expr::Loop {
                condition, body, ..
            } => loop {
                if let Some(condition) = condition {
                    match self.scoped_expr(condition)? {
                        Value::Bool(false) => break Ok(Value::Unit),
                        Value::Bool(true) => {}
                        _ => {
                            break Err(
                                EvalError::InvalidValue("while condition requires a bool").into()
                            )
                        }
                    }
                }
                match self.stmt(body) {
                    Ok(()) | Err(Flow::Continue) => {}
                    Err(Flow::Break(value)) => break Ok(value),
                    Err(flow) => break Err(flow),
                }
            },
            Expr::Match(value, arms, _) => self.match_expr(value, arms),
            Expr::Field(base, field, _) => match self.expr(base)? {
                Value::Struct(_, mut fields) => {
                    let selected = fields
                        .remove(field)
                        .ok_or(EvalError::InvalidValue("unknown field"))?;
                    for value in fields.values() {
                        collections::release(value)?;
                    }
                    Ok(selected)
                }
                _ => Err(EvalError::InvalidValue("field access requires a struct").into()),
            },
            Expr::Call(FnId(name), args, _) => {
                let args = args
                    .iter()
                    .map(|arg| self.expr(arg))
                    .collect::<Result<Vec<_>, _>>()?;
                self.invoke(name, &args)
            }
            Expr::Let {
                local, value, body, ..
            } => {
                let depth = self.shared_temporaries.len();
                let value = self.scoped_expr(value)?;
                let outcome = self.with_local(*local, value, |state| state.expr(body));
                self.release_shared_temporaries(depth)?;
                outcome
            }
        }
    }

    fn invoke(&mut self, name: &str, args: &[Value]) -> Result<Value, Flow> {
        let depth = self.call_depth + 1;
        self.effects.push(TypedCallEvent {
            depth,
            fn_name: name.into(),
            args: args.to_vec(),
        });
        Ok(eval_call(
            self.program,
            name,
            args,
            self.effects,
            self.statics,
            depth,
        )?)
    }
}

pub(crate) enum FloatOp {
    Add,
    Sub,
    Mul,
    Binary(IntOp),
}

pub(crate) fn eval_float(
    lhs: FloatValue,
    rhs: FloatValue,
    op: FloatOp,
) -> Result<Value, EvalError> {
    macro_rules! apply {
        ($a:expr, $b:expr, $variant:ident) => {{
            let (a, b) = ($a, $b);
            let value = match op {
                FloatOp::Add => a + b,
                FloatOp::Sub => a - b,
                FloatOp::Mul => a * b,
                FloatOp::Binary(IntOp::Div) => a / b,
                FloatOp::Binary(IntOp::Eq) => return Ok(Value::Bool(a == b)),
                FloatOp::Binary(IntOp::Ne) => return Ok(Value::Bool(a != b)),
                FloatOp::Binary(IntOp::Lt) => return Ok(Value::Bool(a < b)),
                FloatOp::Binary(IntOp::Le) => return Ok(Value::Bool(a <= b)),
                FloatOp::Binary(IntOp::Gt) => return Ok(Value::Bool(a > b)),
                FloatOp::Binary(IntOp::Ge) => return Ok(Value::Bool(a >= b)),
                _ => return Err(EvalError::InvalidValue("invalid float operator")),
            };
            Ok(Value::Float(FloatValue::$variant(value.to_bits())))
        }};
    }
    match (lhs, rhs) {
        (FloatValue::F32(a), FloatValue::F32(b)) => {
            apply!(f32::from_bits(a), f32::from_bits(b), F32)
        }
        (FloatValue::F64(a), FloatValue::F64(b)) => {
            apply!(f64::from_bits(a), f64::from_bits(b), F64)
        }
        _ => Err(EvalError::InvalidValue(
            "operator requires matching floating-point types",
        )),
    }
}

fn eval_int_op(op: IntOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    let (width, lhs) = left.integer()?;
    let (other, rhs) = right.integer()?;
    if op.shift() {
        if !(0..i128::from(width.bits())).contains(&rhs) {
            return Err(EvalError::InvalidValue("shift amount out of range"));
        }
    } else if width != other {
        return Err(EvalError::InvalidValue(
            "operator requires matching integer types",
        ));
    }
    if matches!(op, IntOp::Div | IntOp::Rem)
        && (rhs == 0 || (width.signed() && lhs == width.min() && rhs == -1))
    {
        return Err(EvalError::InvalidValue(
            "integer division or remainder overflow",
        ));
    }
    if width == IntWidth::U128 {
        let (lhs, rhs) = (lhs as u128, rhs as u128);
        let result = match op {
            IntOp::Div => lhs / rhs,
            IntOp::Rem => lhs % rhs,
            IntOp::Shr => lhs >> rhs,
            IntOp::Lt => return Ok(Value::Bool(lhs < rhs)),
            IntOp::Le => return Ok(Value::Bool(lhs <= rhs)),
            IntOp::Gt => return Ok(Value::Bool(lhs > rhs)),
            IntOp::Ge => return Ok(Value::Bool(lhs >= rhs)),
            _ => return eval_integer_bits(op, width, lhs as i128, rhs as i128),
        };
        return Ok(Value::U128(result));
    }
    eval_integer_bits(op, width, lhs, rhs)
}

fn eval_integer_bits(op: IntOp, width: IntWidth, lhs: i128, rhs: i128) -> Result<Value, EvalError> {
    let result = match op {
        IntOp::Div => lhs / rhs,
        IntOp::Rem => lhs % rhs,
        IntOp::And => lhs & rhs,
        IntOp::Or => lhs | rhs,
        IntOp::Xor => lhs ^ rhs,
        IntOp::Shl => lhs << rhs,
        IntOp::Shr => lhs >> rhs,
        IntOp::Eq => return Ok(Value::Bool(lhs == rhs)),
        IntOp::Ne => return Ok(Value::Bool(lhs != rhs)),
        IntOp::Lt => return Ok(Value::Bool(lhs < rhs)),
        IntOp::Le => return Ok(Value::Bool(lhs <= rhs)),
        IntOp::Gt => return Ok(Value::Bool(lhs > rhs)),
        IntOp::Ge => return Ok(Value::Bool(lhs >= rhs)),
    };
    Ok(Value::from_integer(width, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FnFact, Program, Provenance, SourceLanguage, SourcePosition, SourceSpan};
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

    fn simple_program() -> Program {
        let mut program = Program::default();
        // double(x) = x +% x
        program.insert(FnFact {
            name: "double".to_string(),
            params: vec![("x".to_string(), crate::types::ValueType::I32)],
            return_type: crate::types::ValueType::I32,
            provenance: prov(),
            body: Stmt::Return(
                Expr::WrappingAdd(
                    Box::new(Expr::Param(0, prov())),
                    Box::new(Expr::Param(0, prov())),
                    prov(),
                ),
                prov(),
            ),
        });
        program
    }

    #[test]
    fn a_call_produces_exactly_one_effect_event_with_its_evaluated_arguments() {
        let mut program = simple_program();
        // caller(a) = double(a)
        program.insert(FnFact {
            name: "caller".to_string(),
            params: vec![("a".to_string(), crate::types::ValueType::I32)],
            return_type: crate::types::ValueType::I32,
            provenance: prov(),
            body: Stmt::Return(
                Expr::Call(
                    FnId("double".to_string()),
                    vec![Expr::Param(0, prov())],
                    prov(),
                ),
                prov(),
            ),
        });
        let outcome = eval_function(&program, "caller", &[21]).unwrap();
        assert_eq!(outcome.value, 42);
        assert_eq!(
            outcome.effects,
            vec![CallEvent {
                fn_name: "double".to_string(),
                args: vec![21],
                order_index: 0,
            }]
        );
    }

    #[test]
    fn nested_effects_are_recorded_in_real_execution_order() {
        let mut program = simple_program();
        // caller() = double(double(1))  -- the inner double() must be
        // recorded before the outer one, since it's evaluated first as
        // the outer call's own argument.
        program.insert(FnFact {
            name: "caller".to_string(),
            params: vec![],
            return_type: crate::types::ValueType::I32,
            provenance: prov(),
            body: Stmt::Return(
                Expr::Call(
                    FnId("double".to_string()),
                    vec![Expr::Call(
                        FnId("double".to_string()),
                        vec![Expr::IntLit(1, crate::types::IntWidth::I32, prov())],
                        prov(),
                    )],
                    prov(),
                ),
                prov(),
            ),
        });
        let outcome = eval_function(&program, "caller", &[]).unwrap();
        assert_eq!(outcome.value, 4); // double(double(1)) = double(2) = 4
        assert_eq!(outcome.effects.len(), 2);
        assert_eq!(outcome.effects[0].args, vec![1]); // inner double(1) first
        assert_eq!(outcome.effects[1].args, vec![2]); // outer double(2) second
        assert_eq!(outcome.effects[0].order_index, 0);
        assert_eq!(outcome.effects[1].order_index, 1);
    }

    #[test]
    fn a_let_bound_value_is_evaluated_exactly_once_even_when_referenced_twice() {
        let mut program = simple_program();
        // caller() = let x = double(3); x +% x
        // If `double(3)` were re-evaluated per reference to `x`, this
        // would record two effect events instead of one.
        program.insert(FnFact {
            name: "caller".to_string(),
            params: vec![],
            return_type: crate::types::ValueType::I32,
            provenance: prov(),
            body: Stmt::Let {
                local: LocalId(0),
                value: Expr::Call(
                    FnId("double".to_string()),
                    vec![Expr::IntLit(3, crate::types::IntWidth::I32, prov())],
                    prov(),
                ),
                body: Box::new(Stmt::Return(
                    Expr::WrappingAdd(
                        Box::new(Expr::Local(LocalId(0), prov())),
                        Box::new(Expr::Local(LocalId(0), prov())),
                        prov(),
                    ),
                    prov(),
                )),
                provenance: prov(),
            },
        });
        let outcome = eval_function(&program, "caller", &[]).unwrap();
        assert_eq!(outcome.value, 12); // double(3)=6, 6+6=12
        assert_eq!(
            outcome.effects.len(),
            1,
            "expected exactly one effect event, got {:?}",
            outcome.effects
        );
    }

    /// Regression test for the exact bug a review reproduced: a callee's
    /// own internal effects are recorded via a *fresh* `EvalState`
    /// (`eval_function` creates one per call), whose `order_index`
    /// numbering starts at 0 for that call alone. Splicing those events
    /// into the caller's own trace without renumbering produced
    /// duplicate/out-of-order indices whenever the caller already had
    /// earlier effects recorded and the callee's own body made more than
    /// one call. `caller() = mark(0) +% inner(5)`, where `inner(x) =
    /// mark(x) +% mark(x +% 1)` makes two calls of its own inside its
    /// body (reached through `eval_function`'s fresh state, not as
    /// `inner`'s own arguments) -- exactly the shape the simpler
    /// `nested_effects_are_recorded_in_real_execution_order` test above
    /// does not exercise (there, the nested call is an *argument*,
    /// evaluated through the *same* shared state, never through a fresh
    /// one).
    #[test]
    fn effect_order_index_is_globally_monotonic_across_nested_function_bodies() {
        let mut program = Program::default();
        program.insert(mark_fact());
        // inner(x) = mark(x) +% mark(x +% 1)
        program.insert(FnFact {
            name: "inner".to_string(),
            params: vec![("x".to_string(), crate::types::ValueType::I32)],
            return_type: crate::types::ValueType::I32,
            provenance: prov(),
            body: Stmt::Return(
                Expr::WrappingAdd(
                    Box::new(Expr::Call(
                        FnId("mark".to_string()),
                        vec![Expr::Param(0, prov())],
                        prov(),
                    )),
                    Box::new(Expr::Call(
                        FnId("mark".to_string()),
                        vec![Expr::WrappingAdd(
                            Box::new(Expr::Param(0, prov())),
                            Box::new(Expr::IntLit(1, crate::types::IntWidth::I32, prov())),
                            prov(),
                        )],
                        prov(),
                    )),
                    prov(),
                ),
                prov(),
            ),
        });
        // caller() = mark(0) +% inner(5)
        program.insert(FnFact {
            name: "caller".to_string(),
            params: vec![],
            return_type: crate::types::ValueType::I32,
            provenance: prov(),
            body: Stmt::Return(
                Expr::WrappingAdd(
                    Box::new(Expr::Call(
                        FnId("mark".to_string()),
                        vec![Expr::IntLit(0, crate::types::IntWidth::I32, prov())],
                        prov(),
                    )),
                    Box::new(Expr::Call(
                        FnId("inner".to_string()),
                        vec![Expr::IntLit(5, crate::types::IntWidth::I32, prov())],
                        prov(),
                    )),
                    prov(),
                ),
                prov(),
            ),
        });

        fn mark_fact() -> FnFact {
            FnFact {
                name: "mark".to_string(),
                params: vec![("v".to_string(), crate::types::ValueType::I32)],
                return_type: crate::types::ValueType::I32,
                provenance: prov(),
                body: Stmt::Return(Expr::Param(0, prov()), prov()),
            }
        }

        let outcome = eval_function(&program, "caller", &[]).unwrap();
        let indices: Vec<usize> = outcome.effects.iter().map(|e| e.order_index).collect();
        let expected: Vec<usize> = (0..outcome.effects.len()).collect();
        assert_eq!(
            indices, expected,
            "order_index must be a globally monotonic 0..N sequence, got {indices:?} for \
             effects {:?}",
            outcome.effects
        );
    }

    /// The shared observation contract itself: filters by function name,
    /// ignores `order_index` (a different, non-"mark" call sitting
    /// between two `mark` calls must not appear, and must not shift which
    /// argument value is reported for either `mark`).
    #[test]
    fn observed_calls_filters_by_name_and_ignores_order_index() {
        let effects = vec![
            CallEvent {
                fn_name: "mark".to_string(),
                args: vec![1],
                order_index: 0,
            },
            CallEvent {
                fn_name: "helper".to_string(),
                args: vec![99],
                order_index: 1,
            },
            CallEvent {
                fn_name: "mark".to_string(),
                args: vec![2],
                order_index: 2,
            },
        ];
        assert_eq!(observed_calls(&effects, "mark"), vec![1, 2]);
    }
}
