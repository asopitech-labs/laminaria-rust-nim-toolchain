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
    Expr, FnId, IntWidth, LocalId, MatchArm, MatchPattern, Program, Stmt, ValueType,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    I32(i32),
    I64(i64),
    Bool(bool),
    Unit,
    Struct(String, BTreeMap<String, Value>),
    Enum(String, usize, Vec<Value>),
    Ref(Reference),
}

type Slot = std::rc::Rc<std::cell::RefCell<Value>>;

fn slot(value: Value) -> Slot {
    std::rc::Rc::new(std::cell::RefCell::new(value))
}

/// A reference shares its root storage and selects a path of named fields.
#[derive(Debug, Clone)]
pub struct Reference {
    root: Slot,
    fields: Vec<String>,
    mutable: bool,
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

    fn read(&self) -> Result<Value, EvalError> {
        let root = self.root.borrow();
        let mut value = &*root;
        for field in &self.fields {
            value = match value {
                Value::Struct(_, fields) => fields.get(field),
                _ => None,
            }
            .ok_or(EvalError::InvalidValue("unknown field"))?;
        }
        Ok(value.clone())
    }

    fn write(&self, value: Value) -> Result<(), EvalError> {
        if !self.mutable {
            return Err(EvalError::InvalidValue("write through shared reference"));
        }
        let mut root = self.root.borrow_mut();
        let mut place = &mut *root;
        for field in &self.fields {
            place = match place {
                Value::Struct(_, fields) => fields.get_mut(field),
                _ => None,
            }
            .ok_or(EvalError::InvalidValue("unknown field"))?;
        }
        *place = value;
        Ok(())
    }
}

impl Value {
    fn scalar(&self) -> Result<i64, EvalError> {
        match self {
            Self::I32(value) => Ok(i64::from(*value)),
            Self::I64(value) => Ok(*value),
            Self::Bool(value) => Ok(i64::from(*value)),
            Self::Unit => Ok(0),
            Self::Struct(..) | Self::Enum(..) | Self::Ref(..) => {
                Err(EvalError::InvalidValue("expected a scalar value"))
            }
        }
    }

    fn matches(&self, ty: &ValueType, program: &Program) -> bool {
        match (self, ty) {
            (Self::I32(_), ValueType::I32)
            | (Self::I64(_), ValueType::I64)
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
            (Self::Enum(name, index, values), ValueType::Enum(expected)) if name == expected => {
                program
                    .layouts
                    .enums
                    .get(name)
                    .and_then(|variants| variants.get(*index))
                    .is_some_and(|variant| {
                        values.len() == variant.payload.len()
                            && values
                                .iter()
                                .zip(&variant.payload)
                                .all(|(value, ty)| value.matches(ty, program))
                    })
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedCallEvent {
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
    UnknownFunction(String),
    ArityMismatch {
        function: String,
        expected: usize,
        got: usize,
    },
    UnboundLocal(LocalId),
    InvalidValue(&'static str),
}

struct EvalState<'a> {
    program: &'a Program,
    params: Vec<Slot>,
    locals: BTreeMap<LocalId, Slot>,
    effects: &'a mut Vec<TypedCallEvent>,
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
            ValueType::I32 => Ok(Value::I32(*value as i32)),
            ValueType::I64 => Ok(Value::I64(*value)),
            ValueType::Bool => Ok(Value::Bool(*value != 0)),
            ValueType::Unit => Ok(Value::Unit),
            ValueType::Struct(_) | ValueType::Enum(_) | ValueType::Ref { .. } => Err(
                EvalError::InvalidValue("use eval_typed_function for aggregate arguments"),
            ),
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
    let value = eval_call(program, function_name, args, &mut effects)?;
    Ok(TypedEvalOutcome { value, effects })
}

fn eval_call(
    program: &Program,
    function_name: &str,
    args: &[Value],
    effects: &mut Vec<TypedCallEvent>,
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
        params: args.iter().cloned().map(slot).collect(),
        locals: BTreeMap::new(),
        effects,
    };
    let value = state
        .stmt(&fact.body)?
        .ok_or(EvalError::InvalidValue("function fell through"))?;
    if !value.matches(&fact.return_type, program) {
        return Err(EvalError::InvalidValue(
            "return value does not match the declared type",
        ));
    }
    Ok(value)
}

impl EvalState<'_> {
    fn with_local<T>(
        &mut self,
        local: LocalId,
        value: Value,
        eval: impl FnOnce(&mut Self) -> Result<T, EvalError>,
    ) -> Result<T, EvalError> {
        let previous = self.locals.insert(local, slot(value));
        let result = eval(self);
        if let Some(previous) = previous {
            self.locals.insert(local, previous);
        } else {
            self.locals.remove(&local);
        }
        result
    }

    fn branch(&mut self, cond: &Expr, then: &Stmt, els: &Stmt) -> Result<Option<Value>, EvalError> {
        match self.expr(cond)? {
            Value::Bool(true) => self.stmt(then),
            Value::Bool(false) => self.stmt(els),
            _ => Err(EvalError::InvalidValue("condition requires a bool")),
        }
    }

    fn stmt(&mut self, stmt: &Stmt) -> Result<Option<Value>, EvalError> {
        match stmt {
            Stmt::Let {
                local, value, body, ..
            } => {
                let value = self.expr(value)?;
                self.with_local(*local, value, |state| state.stmt(body))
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
            } => match self.branch(cond, then, els)? {
                None => self.stmt(next),
                returned => Ok(returned),
            },
            Stmt::Eval { expr, body, .. } => {
                self.expr(expr)?;
                self.stmt(body)
            }
            Stmt::Fallthrough(_) => Ok(None),
            Stmt::Return(expr, _) => self.expr(expr).map(Some),
            Stmt::ReturnUnit(_) => Ok(Some(Value::Unit)),
        }
    }

    fn match_expr(&mut self, value: &Expr, arms: &[MatchArm]) -> Result<Value, EvalError> {
        let Value::Enum(_, tag, values) = self.expr(value)? else {
            return Err(EvalError::InvalidValue("match requires an enum"));
        };
        let arm = arms
            .iter()
            .find(|arm| match &arm.pattern {
                MatchPattern::Wildcard => true,
                MatchPattern::Variant { index, .. } => *index == tag,
            })
            .ok_or(EvalError::InvalidValue("non-exhaustive match"))?;
        let bound = arm
            .pattern
            .bindings()
            .iter()
            .zip(values)
            .filter_map(|(id, value)| id.map(|id| (id, self.locals.insert(id, slot(value)))))
            .collect::<Vec<_>>();
        let result = self.expr(&arm.body);
        for (id, old) in bound.into_iter().rev() {
            if let Some(old) = old {
                self.locals.insert(id, old);
            } else {
                self.locals.remove(&id);
            }
        }
        result
    }

    fn place(&mut self, expr: &Expr) -> Result<Reference, EvalError> {
        match expr {
            Expr::Param(index, _) => self
                .params
                .get(*index)
                .cloned()
                .map(Reference::root)
                .ok_or(EvalError::InvalidValue("parameter index out of range")),
            Expr::Local(id, _) => self
                .locals
                .get(id)
                .cloned()
                .map(Reference::root)
                .ok_or(EvalError::UnboundLocal(*id)),
            Expr::Deref(expr, _) => match self.expr(expr)? {
                Value::Ref(reference) => Ok(reference),
                _ => Err(EvalError::InvalidValue("dereference requires a reference")),
            },
            Expr::Field(base, field, _) => {
                let mut place = self.place(base)?;
                place.fields.push(field.clone());
                Ok(place)
            }
            _ => Err(EvalError::InvalidValue("expected an addressable place")),
        }
    }

    fn expr(&mut self, expr: &Expr) -> Result<Value, EvalError> {
        match expr {
            Expr::IntLit(value, IntWidth::I32, _) => Ok(Value::I32(*value as i32)),
            Expr::IntLit(value, IntWidth::I64, _) => Ok(Value::I64(*value)),
            Expr::BoolLit(value, _) => Ok(Value::Bool(*value)),
            Expr::Unit(_) => Ok(Value::Unit),
            Expr::Param(..) | Expr::Local(..) | Expr::Deref(..) => self.place(expr)?.read(),
            Expr::Borrow(place, mutable, _) => {
                let mut reference = self.place(place)?;
                if *mutable && !reference.mutable {
                    return Err(EvalError::InvalidValue(
                        "mutable borrow through shared reference",
                    ));
                }
                reference.mutable = *mutable;
                Ok(Value::Ref(reference))
            }
            Expr::Assign(place, value, _) => {
                let value = self.expr(value)?;
                self.place(place)?.write(value)?;
                Ok(Value::Unit)
            }
            Expr::WrappingAdd(a, b, _)
            | Expr::WrappingSub(a, b, _)
            | Expr::WrappingMul(a, b, _) => {
                let lhs = self.expr(a)?;
                let rhs = self.expr(b)?;
                match (lhs, rhs) {
                    (Value::I32(a), Value::I32(b)) => Ok(Value::I32(match expr {
                        Expr::WrappingAdd(..) => a.wrapping_add(b),
                        Expr::WrappingSub(..) => a.wrapping_sub(b),
                        _ => a.wrapping_mul(b),
                    })),
                    (Value::I64(a), Value::I64(b)) => Ok(Value::I64(match expr {
                        Expr::WrappingAdd(..) => a.wrapping_add(b),
                        Expr::WrappingSub(..) => a.wrapping_sub(b),
                        _ => a.wrapping_mul(b),
                    })),
                    _ => Err(EvalError::InvalidValue(
                        "arithmetic requires matching integer widths",
                    )),
                }
            }
            Expr::NotEqZero(inner, _) => match self.expr(inner)? {
                Value::I32(value) => Ok(Value::Bool(value != 0)),
                Value::I64(value) => Ok(Value::Bool(value != 0)),
                _ => Err(EvalError::InvalidValue("comparison requires an integer")),
            },
            Expr::BoolNot(inner, _) => match self.expr(inner)? {
                Value::Bool(value) => Ok(Value::Bool(!value)),
                _ => Err(EvalError::InvalidValue("boolean negation requires a bool")),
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
            Expr::Match(value, arms, _) => self.match_expr(value, arms),
            Expr::Field(base, field, _) => match self.expr(base)? {
                Value::Struct(_, mut fields) => fields
                    .remove(field)
                    .ok_or(EvalError::InvalidValue("unknown field")),
                _ => Err(EvalError::InvalidValue("field access requires a struct")),
            },
            Expr::Call(FnId(name), args, _) => {
                let args = args
                    .iter()
                    .map(|arg| self.expr(arg))
                    .collect::<Result<Vec<_>, _>>()?;
                self.effects.push(TypedCallEvent {
                    fn_name: name.clone(),
                    args: args.clone(),
                });
                eval_call(self.program, name, &args, self.effects)
            }
            Expr::Let {
                local, value, body, ..
            } => {
                let value = self.expr(value)?;
                self.with_local(*local, value, |state| state.expr(body))
            }
        }
    }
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
