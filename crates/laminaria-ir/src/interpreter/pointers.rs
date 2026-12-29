use std::rc::Rc;

use super::*;
use crate::types::{ForeignFunction, PointerOffset, PointerOp};

/// An address retains its originating allocation and element type. Casts
/// change the access type and stride without severing that storage identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPointer {
    allocation: Option<Rc<Allocation>>,
    target: Box<ValueType>,
    position: i128,
    mutable: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Allocation {
    base: Reference,
    sequence: bool,
    element: ValueType,
}

impl RawPointer {
    fn allocated(
        reference: Reference,
        element: &ValueType,
        mutable: bool,
        sequence: bool,
        position: i128,
    ) -> Self {
        Self {
            allocation: Some(Rc::new(Allocation {
                base: reference,
                sequence,
                element: element.clone(),
            })),
            target: Box::new(element.clone()),
            position,
            mutable,
        }
    }

    fn allocation(&self) -> Result<&Allocation, EvalError> {
        self.allocation
            .as_deref()
            .ok_or(EvalError::InvalidValue("null raw pointer"))
    }

    pub(super) fn from_reference(mut reference: Reference, ty: &ValueType, mutable: bool) -> Self {
        if let [Projection::Raw(pointer)] = reference.fields.as_slice() {
            return pointer.cast(ty, mutable);
        }
        let mut position = 0;
        let sequence = if let Some(Projection::Index(index)) = reference.fields.last() {
            position = *index as i128 * stride(ty);
            reference.fields.pop();
            true
        } else {
            false
        };
        Self::allocated(reference, ty, mutable, sequence, position)
    }

    pub(super) fn from_sequence(reference: Reference, ty: &ValueType, mutable: bool) -> Self {
        Self::allocated(reference, ty, mutable, true, 0)
    }

    pub(super) fn cast(&self, ty: &ValueType, mutable: bool) -> Self {
        Self {
            target: Box::new(ty.clone()),
            mutable,
            ..self.clone()
        }
    }

    pub(super) fn mutable(&self) -> bool {
        self.mutable
    }

    pub(super) fn set_mutable(&mut self, mutable: bool) {
        self.mutable = mutable;
    }

    pub(super) fn matches(&self, ty: &ValueType, mutable: bool) -> bool {
        self.target.as_ref() == ty && self.mutable == mutable
    }

    pub(super) fn offset(&self, count: i128) -> Result<Self, EvalError> {
        let stride = if byte_size(&self.target) == Some(0) {
            0
        } else {
            stride(&self.target)
        };
        let position = count
            .checked_mul(stride)
            .and_then(|delta| self.position.checked_add(delta))
            .ok_or(EvalError::InvalidValue("raw pointer offset overflow"))?;
        Ok(Self {
            position,
            ..self.clone()
        })
    }

    fn origin_place(&self, index: i128) -> Result<Reference, EvalError> {
        let allocation = self.allocation()?;
        let mut place = allocation.base.clone();
        place.mutable &= self.mutable;
        if allocation.sequence {
            let index = usize::try_from(index)
                .map_err(|_| EvalError::InvalidValue("raw pointer outside storage"))?;
            place.fields.push(Projection::Index(index));
        } else if index != 0 {
            return Err(EvalError::InvalidValue("raw pointer outside storage"));
        }
        Ok(place)
    }

    pub(super) fn place(&self) -> Result<Reference, EvalError> {
        let allocation = self.allocation()?;
        let stride = stride(&allocation.element);
        if *self.target == allocation.element && self.position.rem_euclid(stride) == 0 {
            return self.origin_place(self.position.div_euclid(stride));
        }
        let mut reference = allocation.base.clone();
        reference.mutable &= self.mutable;
        reference.fields = vec![Projection::Raw(self.clone())];
        Ok(reference)
    }

    fn origin_byte(&self, position: i128) -> Result<(Reference, usize), EvalError> {
        let size = byte_size(&self.allocation()?.element)
            .filter(|size| *size > 0)
            .ok_or(EvalError::InvalidValue(
                "raw cast requires a scalar or array byte representation",
            ))?;
        Ok((
            self.origin_place(position.div_euclid(size as i128))?,
            position.rem_euclid(size as i128) as usize,
        ))
    }

    fn byte_position(&self, offset: usize) -> Result<i128, EvalError> {
        self.position
            .checked_add(offset as i128)
            .ok_or(EvalError::InvalidValue("raw pointer offset overflow"))
    }

    pub(super) fn read_bits(&self) -> Result<Value, EvalError> {
        let size = byte_size(&self.target)
            .ok_or(EvalError::InvalidValue("unsupported raw cast target"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| EvalError::InvalidValue("raw read size overflow"))?;
        let element = &self.allocation()?.element;
        for index in 0..size {
            let (place, offset) = self.origin_byte(self.byte_position(index)?)?;
            bytes.push(place.with(|value| get_byte(value, element, offset))?);
        }
        decode(&self.target, &bytes)
    }

    pub(super) fn write_bits(&self, value: &Value) -> Result<(), EvalError> {
        let size = byte_size(&self.target)
            .ok_or(EvalError::InvalidValue("unsupported raw cast target"))?;
        // Decode each complete originating scalar once. Individual byte
        // writes need not define valid intermediate scalar values.
        let mut written = 0;
        let element = &self.allocation()?.element;
        while written < size {
            let (mut place, mut offset) = self.origin_byte(self.byte_position(written)?)?;
            let mut ty = element;
            while let ValueType::Array(inner, _) = ty {
                let stride = byte_size(inner).unwrap();
                place.fields.push(Projection::Index(offset / stride));
                offset %= stride;
                ty = inner;
            }
            let mut bytes = encode(&place.read()?, ty)?;
            let chunk = (size - written).min(bytes.len() - offset);
            for (index, byte) in bytes[offset..offset + chunk].iter_mut().enumerate() {
                *byte = get_byte(value, &self.target, written + index)?;
            }
            let updated = decode(ty, &bytes)?;
            place.with_mut(|cell| {
                *cell = updated;
                Ok(())
            })?;
            written += chunk;
        }
        Ok(())
    }
}

fn stride(ty: &ValueType) -> i128 {
    byte_size(ty).unwrap_or(1).max(1) as i128
}

fn byte_size(ty: &ValueType) -> Option<usize> {
    if let Some(width) = ty.integer() {
        return Some((width.bits() / 8) as usize);
    }
    match ty {
        ValueType::Bool => Some(1),
        ValueType::F32 | ValueType::Char => Some(4),
        ValueType::F64 => Some(8),
        ValueType::Unit => Some(0),
        ValueType::Array(inner, count) => byte_size(inner)?.checked_mul(*count),
        _ => None,
    }
}

fn encode(value: &Value, ty: &ValueType) -> Result<Vec<u8>, EvalError> {
    let bytes = match value {
        Value::Bool(value) => vec![u8::from(*value)],
        Value::Char(value) => u32::from(*value).to_le_bytes().to_vec(),
        Value::Float(FloatValue::F32(value)) => value.to_le_bytes().to_vec(),
        Value::Float(FloatValue::F64(value)) => value.to_le_bytes().to_vec(),
        Value::Unit => vec![],
        value => {
            let (width, bits) = value.integer()?;
            bits.to_le_bytes()[..(width.bits() / 8) as usize].to_vec()
        }
    };
    if byte_size(ty) != Some(bytes.len()) {
        return Err(EvalError::InvalidValue("raw pointer storage type mismatch"));
    }
    Ok(bytes)
}

fn get_byte(value: &Value, ty: &ValueType, offset: usize) -> Result<u8, EvalError> {
    if let (ValueType::Array(inner, _), Value::Array(values)) = (ty, value) {
        let stride = byte_size(inner)
            .filter(|size| *size > 0)
            .ok_or(EvalError::InvalidValue("invalid raw array byte access"))?;
        let item = values
            .get(offset / stride)
            .ok_or(EvalError::InvalidValue("raw array access out of bounds"))?;
        return get_byte(item, inner, offset % stride);
    }
    encode(value, ty)?
        .get(offset)
        .copied()
        .ok_or(EvalError::InvalidValue("raw access out of bounds"))
}

fn decode(ty: &ValueType, bytes: &[u8]) -> Result<Value, EvalError> {
    if let ValueType::Array(inner, len) = ty {
        let size = byte_size(inner).unwrap();
        return (0..*len)
            .map(|index| decode(inner, &bytes[index * size..(index + 1) * size]))
            .collect::<Result<_, _>>()
            .map(Value::Array);
    }
    if let Some(width) = ty.integer() {
        let mut raw = [0; 16];
        raw[..bytes.len()].copy_from_slice(bytes);
        return Ok(Value::from_integer(width, i128::from_le_bytes(raw)));
    }
    Ok(match ty {
        ValueType::Bool if bytes[0] <= 1 => Value::Bool(bytes[0] != 0),
        ValueType::F32 => Value::Float(FloatValue::F32(u32::from_le_bytes(
            bytes.try_into().unwrap(),
        ))),
        ValueType::F64 => Value::Float(FloatValue::F64(u64::from_le_bytes(
            bytes.try_into().unwrap(),
        ))),
        ValueType::Char => Value::Char(
            char::from_u32(u32::from_le_bytes(bytes.try_into().unwrap()))
                .ok_or(EvalError::InvalidValue("invalid char bit pattern"))?,
        ),
        ValueType::Unit => Value::Unit,
        _ => return Err(EvalError::InvalidValue("unsupported raw cast target")),
    })
}

pub(super) fn evaluate(op: &PointerOp, args: &[Value]) -> Result<Value, EvalError> {
    Ok(match (op, args) {
        (PointerOp::Null(ValueType::RawPtr(target, mutable)), []) => Value::RawPtr(RawPointer {
            allocation: None,
            target: target.clone(),
            position: 0,
            mutable: *mutable,
        }),
        (PointerOp::IsNull, [Value::RawPtr(pointer)]) => Value::Bool(pointer.allocation.is_none()),
        (PointerOp::Offset(kind), [Value::RawPtr(pointer), count]) => {
            let (_, count) = count.integer()?;
            Value::RawPtr(pointer.offset(if *kind == PointerOffset::Sub {
                -count
            } else {
                count
            })?)
        }
        (PointerOp::Data { mutable, element }, [storage]) => {
            Value::RawPtr(collections::view(storage.clone())?.data(element, *mutable)?)
        }
        (PointerOp::Read, [Value::RawPtr(pointer)]) => pointer.place()?.read()?,
        (PointerOp::Write, [Value::RawPtr(pointer), value]) => {
            pointer.place()?.with_mut(|old| {
                *old = value.clone();
                Ok(())
            })?;
            Value::Unit
        }
        (
            PointerOp::CopyNonoverlapping,
            [Value::RawPtr(src), Value::RawPtr(dst), Value::Usize(len)],
        ) => {
            for index in 0..*len {
                let value = src.offset(i128::from(index))?.place()?.read()?;
                dst.offset(i128::from(index))?.place()?.with_mut(|old| {
                    *old = value;
                    Ok(())
                })?;
            }
            Value::Unit
        }
        (PointerOp::Slice(mutable), [Value::RawPtr(pointer), Value::Usize(len)]) => {
            Value::Slice(SliceValue::raw(
                pointer.cast(&pointer.target, *mutable),
                usize::try_from(*len)
                    .map_err(|_| EvalError::InvalidValue("raw slice length overflow"))?,
            ))
        }
        _ => return Err(EvalError::InvalidValue("invalid raw pointer arguments")),
    })
}

fn read_byte(pointer: &RawPointer, index: u64) -> Result<u8, EvalError> {
    let pointer = pointer
        .cast(&ValueType::U8, false)
        .offset(i128::from(index))?;
    let Value::U8(byte) = pointer.place()?.read()? else {
        return Err(EvalError::InvalidValue("expected a byte in C storage"));
    };
    Ok(byte)
}

fn read_bytes(pointer: &RawPointer, len: u64) -> Result<Vec<u8>, EvalError> {
    let capacity =
        usize::try_from(len).map_err(|_| EvalError::InvalidValue("C byte count overflow"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| EvalError::InvalidValue("C byte count overflow"))?;
    for index in 0..len {
        bytes.push(read_byte(pointer, index)?);
    }
    Ok(bytes)
}

pub(super) fn foreign(function: &ForeignFunction, args: &[Value]) -> Result<Value, EvalError> {
    match (function.symbol.as_str(), &function.signature.result, args) {
        ("strlen", ValueType::Usize | ValueType::U64, [Value::RawPtr(pointer)]) => {
            let mut len = 0;
            while read_byte(pointer, len)? != 0 {
                len += 1;
            }
            Ok(Value::from_integer(
                function.signature.result.integer().unwrap(),
                i128::from(len),
            ))
        }
        (
            "memcmp",
            ValueType::I32,
            [Value::RawPtr(left), Value::RawPtr(right), Value::Usize(len) | Value::U64(len)],
        ) => {
            let left = read_bytes(left, *len)?;
            let right = read_bytes(right, *len)?;
            extern "C" {
                fn memcmp(a: *const std::ffi::c_void, b: *const std::ffi::c_void, n: usize) -> i32;
            }
            // Both copies have n initialized bytes. Use the host C result,
            // which can encode lexical ordering with different magnitudes.
            Ok(Value::I32(unsafe {
                memcmp(left.as_ptr().cast(), right.as_ptr().cast(), left.len())
            }))
        }
        _ => Err(EvalError::UnknownFunction(format!(
            "extern C: {}",
            function.symbol
        ))),
    }
}
