use super::*;
use crate::types::{Arithmetic, NumericOp};

impl Function<'_> {
    pub(super) fn numeric(&mut self, op: NumericOp, args: &[Operand]) -> Operand {
        use NumericOp::*;
        let value = &args[0];
        match op {
            FloatBits { .. } => {
                let target = op.signature().1;
                let instruction = format!("bitcast {} to {}", value.typed(), llvm_type(&target));
                self.instruction(target, instruction)
            }
            FromBytes(width, big) => {
                let ty = ValueType::from(width);
                let mut bits = Operand::new(ty.clone(), "0");
                for (index, offset) in byte_offsets(width, big).enumerate() {
                    let byte = self.extract(value, index, ValueType::U8);
                    let byte = self.cast(byte, ty.clone());
                    let byte = shift(self, byte, "shl", offset);
                    bits = self.int_binary(IntOp::Or, bits, byte);
                }
                bits
            }
            ToBytes(width, big) => {
                let bytes: Vec<_> = byte_offsets(width, big)
                    .map(|offset| {
                        let byte = shift(self, value.clone(), "lshr", offset);
                        self.cast(byte, ValueType::U8)
                    })
                    .collect();
                self.aggregate(op.signature().1, &bytes)
            }
            Checked(width, arithmetic) => self.checked_integer(width, arithmetic, args),
            Saturating(width, sub) => {
                let name = if sub { "sub" } else { "add" };
                let signed = if width.signed() { 's' } else { 'u' };
                self.integer_intrinsic(&format!("{signed}{name}.sat"), width, args)
            }
            Rotate(width, right) => {
                // Funnel shifts reduce the count modulo the bit width.
                let count = self.cast(args[1].clone(), width.into());
                self.integer_intrinsic(
                    if right { "fshr" } else { "fshl" },
                    width,
                    &[value.clone(), value.clone(), count],
                )
            }
        }
    }

    fn integer_intrinsic(&mut self, name: &str, width: IntWidth, args: &[Operand]) -> Operand {
        let ty = ValueType::from(width);
        let int = llvm_type(&ty);
        let name = format!("@llvm.{name}.{int}");
        let types = vec![int.as_str(); args.len()].join(", ");
        self.runtime
            .intrinsics
            .insert(format!("{int} {name}({types})"));
        let args = args
            .iter()
            .map(Operand::typed)
            .collect::<Vec<_>>()
            .join(", ");
        self.instruction(ty, format!("call {int} {name}({args})"))
    }

    fn checked_integer(
        &mut self,
        width: IntWidth,
        arithmetic: Arithmetic,
        args: &[Operand],
    ) -> Operand {
        let ty = ValueType::from(width);
        let int = llvm_type(&ty);
        let name = match arithmetic {
            Arithmetic::Add => "add",
            Arithmetic::Sub => "sub",
            Arithmetic::Mul => "mul",
        };
        let signed = if width.signed() { 's' } else { 'u' };
        let name = format!("@llvm.{signed}{name}.with.overflow.{int}");
        let pair = ValueType::Tuple(vec![ty.clone(), ValueType::Bool]);
        let pair_layout = llvm_type(&pair);
        self.runtime
            .intrinsics
            .insert(format!("{pair_layout} {name}({int}, {int})"));
        let value = self.instruction(
            pair,
            format!(
                "call {pair_layout} {name}({}, {})",
                args[0].typed(),
                args[1].typed()
            ),
        );
        let payload = self.extract(&value, 0, ty.clone());
        let overflow = self.extract(&value, 1, ValueType::Bool);
        let option = self.variant(ValueType::option(ty), 0, &[payload]);
        let tag = self.cast(overflow, ValueType::I32);
        self.instruction(
            option.ty.clone(),
            format!("insertvalue {}, {}, 0", option.typed(), tag.typed()),
        )
    }
}

fn byte_offsets(width: IntWidth, big: bool) -> impl Iterator<Item = u32> {
    (0..width.bits())
        .step_by(8)
        .map(move |i| if big { width.bits() - 8 - i } else { i })
}

fn shift(function: &mut Function<'_>, value: Operand, opcode: &str, offset: u32) -> Operand {
    if offset == 0 {
        return value;
    }
    function.instruction(
        value.ty.clone(),
        format!("{opcode} {}, {offset}", value.typed()),
    )
}
