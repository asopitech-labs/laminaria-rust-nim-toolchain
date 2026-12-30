use std::cell::{Cell as StateCell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use super::collections::{equal_value, release};
use super::*;
use crate::types::{
    CellOp, LibraryOp, SharedKind, TableKind, TableOp, TypeLayouts, TABLE_HASH_FACTOR,
    TABLE_HASH_SEED,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableValue {
    pub(super) ty: ValueType,
    entries: Rc<RefCell<Vec<Entry>>>,
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    hash: u64,
    key: Value,
    value: Reference,
}

impl TableValue {
    pub(super) fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    pub(super) fn release(&self) -> Result<(), EvalError> {
        for entry in self.entries.take() {
            release(&entry.key)?;
            release(&take(&entry.value)?)?;
        }
        Ok(())
    }

    fn apply(
        &self,
        operation: TableOp,
        args: &[Value],
        layouts: &TypeLayouts,
    ) -> Result<Value, EvalError> {
        let ValueType::Table(kind, _, item) = &self.ty else {
            unreachable!()
        };
        let set = *kind == TableKind::HashSet;
        let key = match &args[0] {
            Value::Ref(reference) => reference.read()?,
            owned => owned.clone(),
        };
        let mut entries = self.entries.borrow_mut();
        let ordered = *kind == TableKind::BTreeMap;
        let hash = if ordered {
            0
        } else {
            hash_value(&key, TABLE_HASH_SEED, layouts)?
        };
        let (mut index, mut end) = (0, entries.len());
        while index < end {
            let mid = index + (end - index) / 2;
            let entry = &entries[mid];
            let order = if ordered {
                compare(&entry.key, &key, layouts)?
                    .ok_or(EvalError::InvalidValue("unordered BTreeMap key"))?
            } else {
                entry.hash.cmp(&hash)
            };
            if order == Ordering::Less {
                index = mid + 1;
            } else {
                end = mid;
            }
        }
        let mut found = false;
        while let Some(entry) = entries.get(index) {
            if entry.hash != hash {
                break;
            }
            found = equal_value(&entry.key, &key)?;
            if found || ordered {
                break;
            }
            index += 1;
        }
        let option = ValueType::Option(item.clone());
        let absent = || Value::Prelude(option.clone(), 1, vec![]);
        let present = |value| Value::Prelude(option.clone(), 0, vec![value]);
        Ok(match operation {
            TableOp::Contains => Value::Bool(found),
            TableOp::Get => {
                let ty = ValueType::option(ValueType::reference((**item).clone(), false));
                let mut payload = Vec::new();
                if found {
                    let mut value = entries[index].value.clone();
                    value.mutable = false;
                    payload.push(Value::Ref(value));
                }
                Value::Prelude(ty, usize::from(!found), payload)
            }
            TableOp::Insert if found => {
                release(&key)?;
                if set {
                    Value::Bool(false)
                } else {
                    present(replace(&entries[index].value, args[1].clone())?)
                }
            }
            TableOp::Insert => {
                entries.insert(
                    index,
                    Entry {
                        hash,
                        key,
                        value: Reference::root(slot(args.get(1).cloned().unwrap_or(Value::Unit))),
                    },
                );
                if set {
                    Value::Bool(true)
                } else {
                    absent()
                }
            }
            TableOp::Remove if found => {
                let entry = entries.remove(index);
                release(&entry.key)?;
                let value = take(&entry.value)?;
                if set {
                    Value::Bool(true)
                } else {
                    present(value)
                }
            }
            TableOp::Remove => {
                if set {
                    Value::Bool(false)
                } else {
                    absent()
                }
            }
        })
    }
}

#[derive(Debug, Clone)]
pub struct SharedValue {
    pub(super) payload: Reference,
    state: Rc<SharedState>,
}

#[derive(Debug)]
struct SharedState {
    owners: StateCell<usize>,
    lock: StateCell<isize>,
}

impl PartialEq for SharedValue {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.state, &other.state)
    }
}

impl Eq for SharedValue {}

impl SharedValue {
    fn new(value: Value) -> Self {
        Self {
            payload: Reference::root(slot(value)),
            state: Rc::new(SharedState {
                owners: StateCell::new(1),
                lock: StateCell::new(0),
            }),
        }
    }

    pub(super) fn retain(&self) -> Result<(), EvalError> {
        let owners = self
            .state
            .owners
            .get()
            .checked_add(1)
            .ok_or(EvalError::InvalidValue("shared owner count overflow"))?;
        self.state.owners.set(owners);
        Ok(())
    }

    fn lock(&self, guard: SharedKind) -> Result<(), EvalError> {
        let state = self.state.lock.get();
        let next = if guard.is_read_guard() && state >= 0 {
            state.checked_add(1)
        } else if state == 0 {
            Some(-1)
        } else {
            None
        }
        .ok_or(EvalError::InvalidValue(
            "lock would block the single-threaded interpreter",
        ))?;
        self.retain()?;
        self.state.lock.set(next);
        Ok(())
    }

    pub(super) fn release(&self, kind: SharedKind) -> Result<(), EvalError> {
        if kind.lock_owner().is_some() {
            if kind.is_read_guard() {
                self.state.lock.set(self.state.lock.get() - 1);
            } else {
                self.state.lock.set(0);
            }
        }
        let owners = self
            .state
            .owners
            .get()
            .checked_sub(1)
            .ok_or(EvalError::InvalidValue("shared value was released"))?;
        self.state.owners.set(owners);
        if owners == 0 {
            release(&take(&self.payload)?)?;
        }
        Ok(())
    }

    fn cell(operation: &CellOp, args: &[Value]) -> Result<Value, EvalError> {
        if let (CellOp::IntoInner, [Value::Shared(_, owner)]) = (operation, args) {
            if owner.state.owners.get() != 1 {
                return Err(EvalError::Trap);
            }
            owner.state.owners.set(0);
            return take(&owner.payload);
        }
        let [Value::Ref(reference), rest @ ..] = args else {
            return Err(EvalError::InvalidValue("expected borrowed cell"));
        };
        let Value::Shared(_, owner) = reference.read()? else {
            return Err(EvalError::InvalidValue("expected cell storage"));
        };
        match (operation, rest) {
            (CellOp::Get, []) => owner.payload.read(),
            (CellOp::Replace { return_old }, [value]) => {
                let old = replace(&owner.payload, value.clone())?;
                if *return_old {
                    Ok(old)
                } else {
                    release(&old)?;
                    Ok(Value::Unit)
                }
            }
            (CellOp::Borrow { mutable }, []) => {
                let guard = CellOp::borrow_kind(*mutable);
                owner.lock(guard).map_err(|_| EvalError::Trap)?;
                Ok(Value::Shared(guard, owner))
            }
            (CellOp::AsPtr(inner), []) => Ok(Value::RawPtr(
                super::pointers::RawPointer::from_reference(owner.payload, inner, true),
            )),
            _ => Err(EvalError::InvalidValue("invalid cell operation")),
        }
    }
}

fn replace(reference: &Reference, value: Value) -> Result<Value, EvalError> {
    reference.with_mut(|old| Ok(std::mem::replace(old, value)))
}

fn take(reference: &Reference) -> Result<Value, EvalError> {
    replace(reference, Value::Released)
}

fn compare_sequence(
    a: &[Value],
    b: &[Value],
    layouts: &TypeLayouts,
) -> Result<Option<Ordering>, EvalError> {
    for (a, b) in a.iter().zip(b) {
        let order = compare(a, b, layouts)?;
        if order != Some(Ordering::Equal) {
            return Ok(order);
        }
    }
    Ok(Some(a.len().cmp(&b.len())))
}

fn compare(a: &Value, b: &Value, layouts: &TypeLayouts) -> Result<Option<Ordering>, EvalError> {
    Ok(Some(match (a, b) {
        (Value::Float(a), Value::Float(b)) => return Ok(a.as_f64().partial_cmp(&b.as_f64())),
        (Value::Unit, Value::Unit) => Ordering::Equal,
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Char(a), Value::Char(b)) => a.cmp(b),
        (Value::Struct(name, a), Value::Struct(_, b)) => {
            let mut order = Some(Ordering::Equal);
            for field in &layouts.structs[name] {
                order = compare(&a[&field.name], &b[&field.name], layouts)?;
                if order != Some(Ordering::Equal) {
                    break;
                }
            }
            return Ok(order);
        }
        (Value::Prelude(ValueType::Option(_), tag, _), Value::Prelude(_, other_tag, _))
            if tag != other_tag =>
        {
            other_tag.cmp(tag)
        }
        (Value::Enum(_, tag, a), Value::Enum(_, other_tag, b))
        | (Value::Prelude(_, tag, a), Value::Prelude(_, other_tag, b)) => {
            if tag == other_tag {
                return compare_sequence(a, b, layouts);
            }
            tag.cmp(other_tag)
        }
        (Value::Ref(a), Value::Ref(b)) | (Value::Boxed(a), Value::Boxed(b)) => {
            return a.with(|a| b.with(|b| compare(a, b, layouts)));
        }
        (Value::Vec(_, a), Value::Vec(_, b)) | (Value::String(a), Value::String(b)) => {
            let a = a.0.read()?;
            let b = b.0.read()?;
            return compare(&a, &b, layouts);
        }
        (Value::Slice(a), Value::Slice(b)) | (Value::Str(a), Value::Str(b)) => {
            return compare_sequence(&a.copy()?, &b.copy()?, layouts);
        }
        (Value::Array(a), Value::Array(b)) | (Value::Tuple(a), Value::Tuple(b)) => {
            return compare_sequence(a, b, layouts);
        }
        _ => {
            let (width, a) = a.integer()?;
            let (_, b) = b.integer()?;
            if width.signed() {
                a.cmp(&b)
            } else {
                (a as u128).cmp(&(b as u128))
            }
        }
    }))
}

fn hash_mix(hash: u64, bits: u64) -> u64 {
    (hash ^ bits).wrapping_mul(TABLE_HASH_FACTOR)
}

fn hash_fields<'a>(
    values: impl IntoIterator<Item = &'a Value>,
    hash: u64,
    layouts: &TypeLayouts,
) -> Result<u64, EvalError> {
    values
        .into_iter()
        .try_fold(hash, |hash, value| hash_value(value, hash, layouts))
}

fn hash_value(value: &Value, hash: u64, layouts: &TypeLayouts) -> Result<u64, EvalError> {
    Ok(match value {
        Value::Unit => hash,
        Value::Bool(value) => hash_mix(hash, u64::from(*value)),
        Value::Char(value) => hash_mix(hash, u64::from(u32::from(*value))),
        Value::Ref(reference) | Value::Boxed(reference) => {
            reference.with(|value| hash_value(value, hash, layouts))?
        }
        Value::Vec(_, sequence) | Value::String(sequence) => {
            sequence.0.with(|value| hash_value(value, hash, layouts))?
        }
        Value::Array(values) => hash_fields(values, hash_mix(hash, values.len() as u64), layouts)?,
        Value::Slice(slice) | Value::Str(slice) => {
            let values = slice.copy()?;
            hash_fields(&values, hash_mix(hash, values.len() as u64), layouts)?
        }
        Value::Struct(name, fields) => hash_fields(
            layouts.structs[name]
                .iter()
                .map(|field| &fields[&field.name]),
            hash,
            layouts,
        )?,
        Value::Enum(_, tag, values) | Value::Prelude(_, tag, values) => {
            hash_fields(values, hash_mix(hash, *tag as u64), layouts)?
        }
        Value::Tuple(values) => hash_fields(values, hash, layouts)?,
        _ => {
            let (width, value) = value.integer()?;
            let bits = value as u128 & (u128::MAX >> (128 - width.bits()));
            let hash = hash_mix(hash, bits as u64);
            if width.bits() == 128 {
                hash_mix(hash, (bits >> 64) as u64)
            } else {
                hash
            }
        }
    })
}

impl EvalState<'_> {
    pub(super) fn library(
        &self,
        operation: &LibraryOp,
        args: Vec<Value>,
    ) -> Result<Value, EvalError> {
        use LibraryOp::*;
        let layouts = &self.program.layouts;
        Ok(match (operation, args.as_slice()) {
            (Pointer(op), args) => return super::pointers::evaluate(op, args),
            (ForeignCall(function), args) => return super::pointers::foreign(function, args),
            (TableNew(ty), []) => Value::Table(TableValue {
                ty: ty.clone(),
                entries: Rc::default(),
            }),
            (Table(op), [Value::Ref(owner), args @ ..]) => {
                let Value::Table(table) = owner.read()? else {
                    return Err(EvalError::InvalidValue("expected table"));
                };
                table.apply(*op, args, layouts)?
            }
            (SharedNew(kind), [value]) => Value::Shared(*kind, SharedValue::new(value.clone())),
            (Cell(operation), args) => SharedValue::cell(operation, args)?,
            (Lock(guard, inner), [Value::Ref(reference)]) => {
                let Value::Shared(_, owner) = reference.read()? else {
                    return Err(EvalError::InvalidValue("expected lock owner"));
                };
                owner.lock(*guard)?;
                let ty = ValueType::Result(
                    Box::new(ValueType::Shared(*guard, Box::new(inner.clone()))),
                    Box::new(ValueType::Unit),
                );
                Value::Prelude(ty, 0, vec![Value::Shared(*guard, owner)])
            }
            (EnumTag, [Value::Ref(value)]) => value.with(|value| match value {
                Value::Enum(_, index, _) | Value::Prelude(_, index, _) => {
                    Ok(Value::I32(*index as i32))
                }
                _ => Err(EvalError::InvalidValue("expected an enum")),
            })?,
            (EnumField(index, field), [Value::Ref(value)]) => {
                let mut reference = value.clone();
                reference.mutable = false;
                reference
                    .fields
                    .push(super::Projection::Variant(*index, *field));
                reference.with(|_| Ok(()))?;
                Value::Ref(reference)
            }
            (StringFromUtf8, [value]) => super::io::string_from_utf8(value)?,
            (CharFromCode, [Value::U32(code)]) => {
                let value = char::from_u32(*code).map(Value::Char);
                let ty = ValueType::Result(Box::new(ValueType::Char), Box::new(ValueType::Unit));
                match value {
                    Some(value) => Value::Prelude(ty, 0, vec![value]),
                    None => Value::Prelude(ty, 1, vec![Value::Unit]),
                }
            }
            (QuoteDebug, [value]) => super::io::quote_debug(value)?,
            (Compare | PartialCompare, [a, b]) => {
                let order = compare(a, b, layouts)?.map(|order| {
                    Value::Prelude(ValueType::Ordering, (order as i8 + 1) as usize, vec![])
                });
                match operation {
                    Compare => order.ok_or(EvalError::InvalidValue("unordered Ord operands"))?,
                    _ => Value::Prelude(
                        ValueType::option(ValueType::Ordering),
                        usize::from(order.is_none()),
                        order.into_iter().collect(),
                    ),
                }
            }
            (CompareTest(test), [a, b]) => {
                use crate::types::IntOp::*;
                Value::Bool(matches!(
                    (test, compare(a, b, layouts)?),
                    (Lt | Le, Some(Ordering::Less))
                        | (Le | Ge, Some(Ordering::Equal))
                        | (Gt | Ge, Some(Ordering::Greater))
                ))
            }
            (MinMax { max }, [a, b]) => {
                let order = compare(a, b, layouts)?;
                let choose_first = if *max {
                    order == Some(Ordering::Greater)
                } else {
                    order != Some(Ordering::Greater)
                };
                let (winner, loser) = if choose_first { (a, b) } else { (b, a) };
                release(loser)?;
                winner.clone()
            }
            (Swap, [Value::Ref(a), Value::Ref(b)]) => {
                let av = a.read()?;
                let bv = b.read()?;
                replace(a, bv)?;
                replace(b, av)?;
                Value::Unit
            }
            (Replace, [Value::Ref(place), value]) => replace(place, value.clone())?,
            (Unwrap, [Value::Prelude(_, 0, values)]) => values[0].clone(),
            (Unwrap, [_]) => {
                return Err(EvalError::InvalidValue(
                    "unwrap of an absent or error value",
                ))
            }
            (IsSuccess(success), [Value::Prelude(_, tag, _)]) => {
                Value::Bool((*tag == 0) == *success)
            }
            _ => {
                return Err(EvalError::InvalidValue(
                    "invalid standard library operation",
                ))
            }
        })
    }
}
