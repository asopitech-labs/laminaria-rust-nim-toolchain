use super::*;
use crate::types::{ConstantValue, LibraryOp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sequence(pub(super) Reference);

impl Sequence {
    pub(super) fn new(values: Vec<Value>) -> Self {
        Self(Reference::root(slot(Value::Array(values))))
    }

    pub(super) fn edit<T>(&self, edit: impl FnOnce(&mut Vec<Value>) -> T) -> Result<T, EvalError> {
        self.0.with_mut(|value| match value {
            Value::Array(values) => Ok(edit(values)),
            _ => Err(EvalError::InvalidValue("invalid sequence")),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceValue {
    storage: SliceStorage,
    start: usize,
    len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SliceStorage {
    Sequence(Reference),
    Raw(RawPointer),
}

fn constant_value(value: &ConstantValue) -> Value {
    match value {
        ConstantValue::Integer(value, width) => Value::from_integer(*width, i128::from(*value)),
        ConstantValue::WideInteger(value, width) => {
            Value::from_integer(*width, value.bits() as i128)
        }
        ConstantValue::Float(value) => Value::Float(*value),
        ConstantValue::Char(value) => Value::Char(*value),
        ConstantValue::Bool(value) => Value::Bool(*value),
        ConstantValue::Str(value) => Value::Str(SliceValue::bytes(value.as_bytes())),
        ConstantValue::Bytes(value) => Value::Slice(SliceValue::bytes(value)),
        ConstantValue::Array(_, values) => {
            Value::Array(values.iter().map(constant_value).collect())
        }
        ConstantValue::Tuple(values) => Value::Tuple(values.iter().map(constant_value).collect()),
        ConstantValue::Slice(_, values) => {
            let Sequence(mut storage) = Sequence::new(values.iter().map(constant_value).collect());
            storage.mutable = false;
            Value::Slice(SliceValue::full(storage).unwrap())
        }
    }
}

impl SliceValue {
    fn full(storage: Reference) -> Result<Self, EvalError> {
        let len = storage.with(|value| match value {
            Value::Array(values) => Ok(values.len()),
            _ => Err(EvalError::InvalidValue("view requires contiguous storage")),
        })?;
        Ok(Self {
            storage: SliceStorage::Sequence(storage),
            start: 0,
            len,
        })
    }

    fn bytes(bytes: &[u8]) -> Self {
        let mut slice = Self::full(Self::byte_storage(bytes)).unwrap();
        slice.set_mutability(false).unwrap();
        slice
    }

    fn byte_storage(bytes: &[u8]) -> Reference {
        let Sequence(mut storage) = Sequence::new(bytes.iter().copied().map(Value::U8).collect());
        storage.mutable = false;
        storage
    }

    pub(super) fn raw(pointer: RawPointer, len: usize) -> Self {
        Self {
            storage: SliceStorage::Raw(pointer),
            start: 0,
            len,
        }
    }

    pub(super) fn data(&self, ty: &ValueType, mutable: bool) -> Result<RawPointer, EvalError> {
        match &self.storage {
            SliceStorage::Sequence(storage) => {
                RawPointer::from_sequence(storage.clone(), ty, mutable)
            }
            SliceStorage::Raw(pointer) => pointer.cast(ty, mutable),
        }
        .offset(self.start as i128)
    }

    fn mutable(&self) -> bool {
        match &self.storage {
            SliceStorage::Sequence(value) => value.mutable,
            SliceStorage::Raw(value) => value.mutable(),
        }
    }

    fn set_mutability(&mut self, mutable: bool) -> Result<(), EvalError> {
        if mutable && !self.mutable() {
            return Err(EvalError::InvalidValue("expected mutable slice storage"));
        }
        match &mut self.storage {
            SliceStorage::Sequence(value) => value.mutable = mutable,
            SliceStorage::Raw(value) => value.set_mutable(mutable),
        }
        Ok(())
    }

    pub(super) fn subview(
        mut self,
        start: usize,
        end: usize,
        mutable: bool,
    ) -> Result<Self, EvalError> {
        if start > end || end > self.len {
            return Err(EvalError::InvalidValue("slice range out of bounds"));
        }
        self.set_mutability(mutable)?;
        self.start += start;
        self.len = end - start;
        Ok(self)
    }

    fn at(&self, index: usize) -> Result<Reference, EvalError> {
        if index >= self.len {
            return Err(EvalError::InvalidValue("index out of bounds"));
        }
        let index = self.start + index;
        match &self.storage {
            SliceStorage::Sequence(storage) => {
                let mut reference = storage.clone();
                reference.fields.push(Projection::Index(index));
                Ok(reference)
            }
            SliceStorage::Raw(pointer) => pointer.offset(index as i128)?.place(),
        }
    }

    pub(super) fn matches(&self, inner: &ValueType, mutable: bool, program: &Program) -> bool {
        if self.mutable() != mutable {
            return false;
        }
        match &self.storage {
            SliceStorage::Sequence(storage) => storage
                .with(|value| match value {
                    Value::Array(values) => Ok(values
                        .get(self.start..self.start + self.len)
                        .is_some_and(|values| {
                            values.iter().all(|value| value.matches(inner, program))
                        })),
                    _ => Ok(false),
                })
                .unwrap_or(false),
            SliceStorage::Raw(_) => (0..self.len).all(|index| {
                self.at(index)
                    .and_then(|place| place.with(|value| Ok(value.matches(inner, program))))
                    .unwrap_or(false)
            }),
        }
    }

    pub(super) fn copy(&self) -> Result<Vec<Value>, EvalError> {
        match &self.storage {
            SliceStorage::Sequence(storage) => storage.with(|value| match value {
                Value::Array(values) => values
                    .get(self.start..self.start + self.len)
                    .map(<[Value]>::to_vec)
                    .ok_or(EvalError::InvalidValue("slice range out of bounds")),
                _ => Err(EvalError::InvalidValue("invalid slice")),
            }),
            SliceStorage::Raw(_) => (0..self.len).map(|index| self.at(index)?.read()).collect(),
        }
    }
}

pub(super) fn view(value: Value) -> Result<SliceValue, EvalError> {
    match value {
        Value::Slice(slice) | Value::Str(slice) | Value::Path(slice) | Value::OsStr(slice) => {
            Ok(slice)
        }
        Value::Vec(_, Sequence(storage))
        | Value::String(Sequence(storage))
        | Value::FormatArgs(Sequence(storage))
        | Value::PathBuf(Sequence(storage))
        | Value::OsString(Sequence(storage)) => SliceValue::full(storage),
        Value::Array(values) => {
            let mut storage = Reference::root(slot(Value::Array(values)));
            storage.mutable = false;
            SliceValue::full(storage)
        }
        Value::Ref(reference) => {
            let view = reference.with(|value| match value {
                Value::Vec(_, Sequence(storage))
                | Value::String(Sequence(storage))
                | Value::FormatArgs(Sequence(storage))
                | Value::PathBuf(Sequence(storage))
                | Value::OsString(Sequence(storage)) => {
                    let mut storage = storage.clone();
                    storage.mutable = reference.mutable;
                    SliceValue::full(storage).map(Some)
                }
                Value::Slice(slice)
                | Value::Str(slice)
                | Value::Path(slice)
                | Value::OsStr(slice) => Ok(Some(slice.clone())),
                _ => Ok(None),
            })?;
            view.map_or_else(|| SliceValue::full(reference), Ok)
        }
        _ => Err(EvalError::InvalidValue("expected contiguous storage")),
    }
}

fn index(value: &Value) -> Result<usize, EvalError> {
    if let Value::Usize(index) = value {
        usize::try_from(*index).map_err(|_| EvalError::InvalidValue("index out of bounds"))
    } else {
        Err(EvalError::InvalidValue("index requires usize"))
    }
}

pub(super) fn release(value: &Value) -> Result<(), EvalError> {
    match value {
        Value::File(file) => file.close(),
        Value::Dyn(value) => value.release()?,
        Value::Shared(kind, shared) => shared.release(*kind)?,
        Value::Table(table) => table.release()?,
        Value::Boxed(owner)
        | Value::Vec(_, Sequence(owner))
        | Value::String(Sequence(owner))
        | Value::FormatArgs(Sequence(owner))
        | Value::PathBuf(Sequence(owner))
        | Value::OsString(Sequence(owner)) => {
            let inner = owner.with_mut(|value| Ok(std::mem::replace(value, Value::Released)))?;
            release(&inner)?;
        }
        Value::Array(values)
        | Value::Tuple(values)
        | Value::Enum(_, _, values)
        | Value::Prelude(_, _, values) => {
            for value in values {
                release(value)?;
            }
        }
        Value::Struct(_, fields) => {
            for value in fields.values() {
                release(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl EvalState<'_> {
    pub(super) fn index_place(&mut self, base: &Expr, at: &Expr) -> Result<Reference, Flow> {
        let slice = view(self.value(base, false)?)?;
        let at = index(&self.expr(at)?)?;
        Ok(slice.at(at)?)
    }

    pub(super) fn collection(
        &mut self,
        op: &CollectionOp,
        args: &[Expr],
        consume: bool,
    ) -> Result<Value, Flow> {
        use CollectionOp::*;
        if matches!(op, Index | TakeIndex) {
            return Ok(self
                .index_place(&args[0], &args[1])?
                .read_value(consume || *op == TakeIndex)?);
        }
        let values = args
            .iter()
            .enumerate()
            .map(|(index, expr)| self.value(expr, !op.reads_operand(index)))
            .collect::<Result<Vec<_>, _>>()?;
        let result = match (op, values.as_slice()) {
            (Library(LibraryOp::Io(op)), _) => io::operation(*op, &values)?,
            (Library(LibraryOp::Trap(_)), _) => return Err(EvalError::Trap.into()),
            (Library(LibraryOp::X86Feature(feature)), []) => Value::Bool(feature.detected()),
            (Library(LibraryOp::WriteText), [Value::Ref(destination), text]) => {
                let bytes = io::bytes(text)?;
                let (sequence, error) = destination.with(|value| match value {
                    Value::String(sequence) => Ok((sequence.clone(), ValueType::Unit)),
                    Value::Vec(ValueType::U8, sequence) => {
                        Ok((sequence.clone(), ValueType::IoError))
                    }
                    _ => Err(EvalError::InvalidValue(
                        "expected a writable text or byte buffer",
                    )),
                })?;
                sequence.edit(|values| values.extend(bytes.into_iter().map(Value::U8)))?;
                release(text)?;
                Value::Prelude(
                    ValueType::Result(Box::new(ValueType::Unit), Box::new(error)),
                    0,
                    vec![Value::Unit],
                )
            }
            (Library(LibraryOp::FormatHex(spec)), [value]) => io::format_hex(*spec, value)?,
            (Library(LibraryOp::Format(fragments)), _) => io::format(fragments, &values)?,
            (Library(LibraryOp::MakeFormatArgs), [Value::String(text)]) => {
                Value::FormatArgs(text.clone())
            }
            (Library(LibraryOp::FormatArgsIntoString), [Value::FormatArgs(text)]) => {
                Value::String(text.clone())
            }
            (
                Library(
                    library @ (LibraryOp::DynUpcast { .. }
                    | LibraryOp::DynBorrow(_)
                    | LibraryOp::DynCall { .. }),
                ),
                _,
            ) => {
                return self.dyn_operation(library, values);
            }
            (Library(op), _) => return Ok(self.library(op, values)?),
            (Numeric(op), _) => return Ok(super::numeric::evaluate(*op, &values)?),
            (CloneValue, [value]) => clone_value(value)?,
            (Equal, [a, b]) => Value::Bool(equal_value(a, b)?),
            (Array(_), _) => Value::Array(values),
            (Repeat(0), [value]) => {
                release(value)?;
                Value::Array(Vec::new())
            }
            (Repeat(count), [value]) => Value::Array(vec![value.clone(); *count]),
            (ArrayRef(mutable), [value]) => {
                let mut reference = Reference::root(slot(value.clone()));
                reference.mutable = *mutable;
                Value::Ref(reference)
            }
            (Bytes(bytes, true), []) => Value::Ref(SliceValue::byte_storage(bytes)),
            (Bytes(bytes, false), []) => Value::Str(SliceValue::bytes(bytes)),
            (StaticRef(name, value), []) => Value::Ref(
                self.statics
                    .entry(name.clone())
                    .or_insert_with(|| {
                        let value = constant_value(value);
                        let mut reference = Reference::root(slot(value));
                        reference.mutable = false;
                        reference
                    })
                    .clone(),
            ),
            (Len, [value]) => match value {
                Value::Table(table) => Value::Usize(table.len() as u64),
                Value::Ref(reference) => match reference.read()? {
                    Value::Table(table) => Value::Usize(table.len() as u64),
                    _ => Value::Usize(view(value.clone())?.len as u64),
                },
                _ => Value::Usize(view(value.clone())?.len as u64),
            },
            (
                View {
                    mutable,
                    start,
                    end,
                },
                [value, bounds @ ..],
            ) => {
                let slice = view(value.clone())?;
                let lo = if *start { index(&bounds[0])? } else { 0 };
                let hi = if *end {
                    index(&bounds[usize::from(*start)])?
                } else {
                    slice.len
                };
                Value::Slice(slice.subview(lo, hi, *mutable)?)
            }
            (AsStr, [value]) => {
                let mut slice = view(value.clone())?;
                slice.set_mutability(false)?;
                Value::Str(slice)
            }
            (BoxNew, [value]) => Value::Boxed(Reference::root(slot(value.clone()))),
            (VecNew(element), []) => Value::Vec(element.clone(), Sequence::new(vec![])),
            (StringNew, []) => Value::String(Sequence::new(vec![])),
            (Push, [Value::Ref(owner), value]) => {
                let Value::Vec(_, vec) = owner.read()? else {
                    return Err(EvalError::InvalidValue("push requires Vec").into());
                };
                vec.edit(|values| values.push(value.clone()))?;
                Value::Unit
            }
            (Pop, [Value::Ref(owner)]) => {
                let Value::Vec(ty, vec) = owner.read()? else {
                    return Err(EvalError::InvalidValue("pop requires Vec").into());
                };
                let payload = vec.edit(Vec::pop)?;
                Value::Prelude(
                    ValueType::Option(Box::new(ty)),
                    usize::from(payload.is_none()),
                    payload.into_iter().collect(),
                )
            }
            (PushStr, [Value::Ref(owner), Value::Str(slice)]) => {
                let Value::String(string) = owner.read()? else {
                    return Err(EvalError::InvalidValue("push_str requires String").into());
                };
                let bytes = slice.copy()?;
                string.edit(|values| values.extend(bytes))?;
                Value::Unit
            }
            (Drop, [value]) => {
                release(value)?;
                Value::Unit
            }
            _ => return Err(EvalError::InvalidValue("invalid collection operation").into()),
        };
        Ok(result)
    }
}

pub(super) fn clone_value(value: &Value) -> Result<Value, EvalError> {
    let children = |values: &[Value]| {
        values
            .iter()
            .map(clone_value)
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(match value {
        Value::Struct(name, fields) => Value::Struct(
            name.clone(),
            fields
                .iter()
                .map(|(name, value)| Ok((name.clone(), clone_value(value)?)))
                .collect::<Result<_, EvalError>>()?,
        ),
        Value::Enum(name, tag, fields) => Value::Enum(name.clone(), *tag, children(fields)?),
        Value::Prelude(ty, tag, fields) => Value::Prelude(ty.clone(), *tag, children(fields)?),
        Value::Array(values) => Value::Array(children(values)?),
        Value::Tuple(values) => Value::Tuple(children(values)?),
        Value::Boxed(owner) => Value::Boxed(Reference::root(slot(owner.with(clone_value)?))),
        Value::Shared(kind, owner) => {
            owner.retain()?;
            Value::Shared(*kind, owner.clone())
        }
        Value::Dyn(value) => Value::Dyn(value.clone_owner()?),
        Value::Vec(element, sequence) => Value::Vec(
            element.clone(),
            Sequence(Reference::root(slot(sequence.0.with(clone_value)?))),
        ),
        Value::String(sequence) => Value::String(Sequence(Reference::root(slot(
            sequence.0.with(clone_value)?,
        )))),
        Value::FormatArgs(sequence) => Value::FormatArgs(Sequence(Reference::root(slot(
            sequence.0.with(clone_value)?,
        )))),
        Value::PathBuf(sequence) => Value::PathBuf(Sequence(Reference::root(slot(
            sequence.0.with(clone_value)?,
        )))),
        Value::OsString(sequence) => Value::OsString(Sequence(Reference::root(slot(
            sequence.0.with(clone_value)?,
        )))),
        Value::Released => return Err(EvalError::InvalidValue("clone of a released value")),
        _ => value.clone(),
    })
}

fn equal_values(a: &[Value], b: &[Value]) -> Result<bool, EvalError> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (left, right) in a.iter().zip(b) {
        if !equal_value(left, right)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn equal_value(a: &Value, b: &Value) -> Result<bool, EvalError> {
    match (a, b) {
        (Value::Float(a), Value::Float(b)) => Ok(a.as_f64() == b.as_f64()),
        (Value::Struct(_, a), Value::Struct(_, b)) => {
            for (left, right) in a.values().zip(b.values()) {
                if !equal_value(left, right)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Value::Enum(_, tag, a), Value::Enum(_, other_tag, b))
        | (Value::Prelude(_, tag, a), Value::Prelude(_, other_tag, b)) => {
            if tag == other_tag {
                equal_values(a, b)
            } else {
                Ok(false)
            }
        }
        (Value::Ref(a), Value::Ref(b)) | (Value::Boxed(a), Value::Boxed(b)) => {
            a.with(|a| b.with(|b| equal_value(a, b)))
        }
        (Value::Vec(_, Sequence(a)), Value::Vec(_, Sequence(b)))
        | (Value::String(Sequence(a)), Value::String(Sequence(b))) => {
            a.with(|a| b.with(|b| equal_value(a, b)))
        }
        (Value::Slice(a), Value::Slice(b)) | (Value::Str(a), Value::Str(b)) => {
            equal_values(&a.copy()?, &b.copy()?)
        }
        (Value::Array(a), Value::Array(b)) | (Value::Tuple(a), Value::Tuple(b)) => {
            equal_values(a, b)
        }
        (Value::Released, _) | (_, Value::Released) => {
            Err(EvalError::InvalidValue("comparison of a released value"))
        }
        _ => Ok(a == b),
    }
}
