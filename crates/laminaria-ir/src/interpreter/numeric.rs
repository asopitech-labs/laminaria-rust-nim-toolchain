use super::*;
use crate::types::{Arithmetic, NumericOp};

pub(super) fn evaluate(op: NumericOp, args: &[Value]) -> Result<Value, EvalError> {
    use NumericOp::*;
    let invalid = || EvalError::InvalidValue("invalid numeric operation operands");
    let result = match (op, args) {
        (FromBytes(width, big), [Value::Array(bytes)]) => {
            let mut bits = [0; 16];
            for (dst, src) in bits.iter_mut().zip(bytes) {
                let Value::U8(byte) = src else {
                    return Err(invalid());
                };
                *dst = *byte;
            }
            if big {
                bits[..bytes.len()].reverse();
            }
            Value::from_integer(width, u128::from_le_bytes(bits) as i128)
        }
        (ToBytes(width, big), [value]) => {
            let bytes = value.integer()?.1.to_le_bytes();
            let mut bytes = bytes[..(width.bits() / 8) as usize].to_vec();
            if big {
                bytes.reverse();
            }
            Value::Array(bytes.into_iter().map(Value::U8).collect())
        }
        (Checked(width, arithmetic), [left, right]) => {
            let result = checked(width, arithmetic, left.integer()?.1, right.integer()?.1);
            let ty = ValueType::option(width.into());
            match result {
                Some(bits) => Value::Prelude(ty, 0, vec![Value::from_integer(width, bits)]),
                None => Value::Prelude(ty, 1, vec![]),
            }
        }
        (Saturating(width, sub), [left, right]) => {
            let lhs = left.integer()?.1;
            let rhs = right.integer()?.1;
            let arithmetic = if sub {
                Arithmetic::Sub
            } else {
                Arithmetic::Add
            };
            let bits = checked(width, arithmetic, lhs, rhs).unwrap_or_else(|| {
                if (width.signed() && ((rhs < 0) != sub)) || (!width.signed() && sub) {
                    width.min()
                } else {
                    width.max() as i128
                }
            });
            Value::from_integer(width, bits)
        }
        (Rotate(width, right), [value, Value::U32(amount)]) => {
            let count = width.bits();
            let mask = u128::MAX >> (128 - count);
            let bits = value.integer()?.1 as u128 & mask;
            let left = if right {
                amount.wrapping_neg()
            } else {
                *amount
            } % count;
            let rotated = (bits << left) | (bits >> ((count - left) % count));
            Value::from_integer(width, rotated as i128)
        }
        (
            FloatBits {
                wide: false,
                from_bits: true,
            },
            [Value::U32(bits)],
        ) => Value::Float(FloatValue::F32(*bits)),
        (
            FloatBits {
                wide: true,
                from_bits: true,
            },
            [Value::U64(bits)],
        ) => Value::Float(FloatValue::F64(*bits)),
        (
            FloatBits {
                wide: false,
                from_bits: false,
            },
            [Value::Float(FloatValue::F32(bits))],
        ) => Value::U32(*bits),
        (
            FloatBits {
                wide: true,
                from_bits: false,
            },
            [Value::Float(FloatValue::F64(bits))],
        ) => Value::U64(*bits),
        _ => return Err(invalid()),
    };
    Ok(result)
}

fn checked(width: IntWidth, operation: Arithmetic, lhs: i128, rhs: i128) -> Option<i128> {
    use Arithmetic::*;
    if width.signed() {
        let result = match operation {
            Add => lhs.checked_add(rhs),
            Sub => lhs.checked_sub(rhs),
            Mul => lhs.checked_mul(rhs),
        }?;
        (width.min()..=width.max() as i128)
            .contains(&result)
            .then_some(result)
    } else {
        let (lhs, rhs) = (lhs as u128, rhs as u128);
        let result = match operation {
            Add => lhs.checked_add(rhs),
            Sub => lhs.checked_sub(rhs),
            Mul => lhs.checked_mul(rhs),
        }?;
        (result <= width.max()).then_some(result as i128)
    }
}
