use super::collections::byte_pointer;
use super::*;
use crate::types::{ForeignFunction, PointerOffset, PointerOp};

fn raw_reference(pointer: &Operand) -> Operand {
    let ValueType::RawPtr(inner, mutable) = &pointer.ty else {
        unreachable!("validated raw pointer")
    };
    Operand::new(
        ValueType::reference((**inner).clone(), *mutable),
        pointer.value.clone(),
    )
}

fn c_extension(ty: &ValueType) -> &'static str {
    match ty {
        ValueType::I8 | ValueType::I16 => "signext",
        ValueType::Bool | ValueType::U8 | ValueType::U16 => "zeroext",
        _ => "",
    }
}

impl Function<'_> {
    pub(super) fn raw_pointer(&mut self, op: &PointerOp, args: &[Operand]) -> Operand {
        match op {
            PointerOp::Null(ty) => Operand::new(ty.clone(), "null"),
            PointerOp::Data { mutable, element } => {
                let (address, _) = self.storage(args[0].clone());
                let target = ValueType::RawPtr(Box::new(element.clone()), *mutable);
                if !matches!(args[0].ty.referent(), ValueType::Vec(_) | ValueType::String) {
                    return Operand::new(target, address.value);
                }
                // Empty owners can represent their allocation with null. Rust's
                // data pointer still has a non-null, aligned dangling address.
                let empty = self.cmp("eq", &address, &Operand::new(address.ty.clone(), "null"));
                let inner = llvm_type(element);
                let aligned = format!("{{ i8, {inner} }}");
                let dangling = format!("getelementptr ({aligned}, {aligned}* null, i32 0, i32 1)");
                self.instruction(
                    target,
                    format!(
                        "select {}, {inner}* {dangling}, {}",
                        empty.typed(),
                        address.typed()
                    ),
                )
            }
            PointerOp::IsNull => {
                self.cmp("eq", &args[0], &Operand::new(args[0].ty.clone(), "null"))
            }
            PointerOp::Offset(kind) => {
                let offset = if *kind == PointerOffset::Sub {
                    self.instruction(ValueType::Isize, format!("sub i64 0, {}", args[1].value))
                } else {
                    args[1].clone()
                };
                let result = self.pointer_offset(&raw_reference(&args[0]), &offset);
                Operand::new(args[0].ty.clone(), result.value)
            }
            PointerOp::Read => self.load(raw_reference(&args[0])),
            PointerOp::Write => {
                self.store(&raw_reference(&args[0]), &args[1]);
                Operand::unit()
            }
            PointerOp::Slice(mutable) => {
                let address = raw_reference(&args[0]);
                self.aggregate(
                    ValueType::Slice(Box::new(address.ty.referent().clone()), *mutable),
                    &[address, args[1].clone()],
                )
            }
            PointerOp::CopyNonoverlapping => {
                let source = raw_reference(&args[0]);
                let elem = llvm_type(source.ty.referent());
                let size = self.instruction(
                    ValueType::Usize,
                    format!("mul {}, ptrtoint ({elem}* getelementptr ({elem}, {elem}* null, i64 1) to i64)", args[2].typed()),
                );
                let source = self.pointer_cast(source, byte_pointer());
                let dest = self.pointer_cast(args[1].clone(), byte_pointer());
                self.runtime
                    .intrinsics
                    .insert("void @llvm.memcpy.p0i8.p0i8.i64(i8*, i8*, i64, i1 immarg)".into());
                writeln!(
                    self.output,
                    "  call void @llvm.memcpy.p0i8.p0i8.i64({}, {}, {}, i1 false)",
                    dest.typed(),
                    source.typed(),
                    size.typed(),
                )
                .unwrap();
                Operand::unit()
            }
        }
    }

    pub(super) fn foreign_call(&mut self, function: &ForeignFunction, args: &[Operand]) -> Operand {
        let name = quoted_name("@\"", &function.symbol);
        let ty = &function.signature.result;
        let result = [c_extension(ty).into(), llvm_result(ty, false)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let params = function
            .signature
            .params
            .iter()
            .map(|ty| {
                format!("{} {}", llvm_type(ty), c_extension(ty))
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join(", ");
        let declaration = format!("declare {result} {name}({params})");
        if let Some(previous) = self
            .runtime
            .foreign
            .insert(function.symbol.clone(), declaration.clone())
        {
            if declaration != previous {
                self.runtime.foreign_conflict = Some(function.symbol.clone());
            }
        }
        let args = args
            .iter()
            .map(|arg| {
                format!(
                    "{} {} {}",
                    llvm_type(&arg.ty),
                    c_extension(&arg.ty),
                    arg.value
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let call = format!("call {result} {name}({args}) nobuiltin");
        if *ty == ValueType::Unit {
            writeln!(self.output, "  {call}").unwrap();
            Operand::unit()
        } else {
            self.instruction(ty.clone(), call)
        }
    }
}
