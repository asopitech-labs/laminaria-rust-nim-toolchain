use super::*;
use crate::types::{DynKind, LibraryOp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynValue {
    pub(super) ty: ValueType,
    owner: Box<Value>,
    methods: std::rc::Rc<[FnId]>,
}

impl DynValue {
    pub(super) fn owns_heap(&self) -> bool {
        matches!(self.ty, ValueType::Dyn(DynKind::Box | DynKind::Arc, _))
    }

    pub(super) fn release(&self) -> Result<(), EvalError> {
        collections::release(&self.owner)
    }

    pub(super) fn clone_owner(&self) -> Result<Self, EvalError> {
        if let Value::Shared(_, shared) = self.owner.as_ref() {
            shared.retain()?;
        }
        Ok(self.clone())
    }

    fn get(value: &Value) -> Result<Self, EvalError> {
        match value {
            Value::Dyn(value) => Ok(value.clone()),
            Value::Ref(reference) => reference.with(Self::get),
            _ => Err(EvalError::InvalidValue("expected a dyn object")),
        }
    }

    fn reference(&self, mutable: bool) -> Result<Reference, EvalError> {
        let mut reference = match self.owner.as_ref() {
            Value::Ref(reference) | Value::Boxed(reference) => reference.clone(),
            Value::Shared(_, shared) => shared.payload.clone(),
            _ => return Err(EvalError::InvalidValue("invalid dyn object owner")),
        };
        reference.mutable = mutable;
        Ok(reference)
    }
}

impl EvalState<'_> {
    pub(super) fn dyn_operation(
        &mut self,
        op: &LibraryOp,
        mut values: Vec<Value>,
    ) -> Result<Value, Flow> {
        match op {
            LibraryOp::DynUpcast {
                kind,
                trait_id,
                methods,
            } => Ok(Value::Dyn(DynValue {
                ty: ValueType::Dyn(*kind, trait_id.clone()),
                owner: Box::new(values.remove(0)),
                methods: methods.clone().into(),
            })),
            LibraryOp::DynBorrow(mutable) => {
                let value = DynValue::get(&values[0])?;
                let ValueType::Dyn(_, id) = value.ty.clone() else {
                    unreachable!("validated dyn object")
                };
                let reference = value.reference(*mutable)?;
                Ok(Value::Dyn(DynValue {
                    ty: ValueType::Dyn(if *mutable { DynKind::Mut } else { DynKind::Ref }, id),
                    owner: Box::new(Value::Ref(reference)),
                    methods: value.methods,
                }))
            }
            LibraryOp::DynCall { slot, mutable, .. } => {
                let value = DynValue::get(&values[0])?;
                let method = value
                    .methods
                    .get(*slot)
                    .ok_or(EvalError::InvalidValue("invalid dyn method slot"))?;
                values[0] = Value::Ref(value.reference(*mutable)?);
                self.invoke(&method.0, &values)
            }
            _ => unreachable!("dyn operation"),
        }
    }
}
