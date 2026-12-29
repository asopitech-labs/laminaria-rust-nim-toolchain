//! LLVM 14 text emission for separately owned modules of typed IR.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io;

use crate::types::{
    CollectionOp, Expr, FnId, FnSignature, IntOp, IntWidth, LocalId, MatchArm, MatchPattern,
    Program, Stmt, TypeLayouts, ValueType,
};
use crate::validate::validate_module;

mod collections;
use collections::Runtime;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct LoweredModule {
    pub program: Program,
    pub exports: BTreeSet<String>,
    pub imports: BTreeMap<String, FnSignature>,
}

impl LoweredModule {
    pub fn emit_llvm_ir(&self) -> io::Result<String> {
        validate_module(&self.program, &self.imports)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let mut signatures = self.imports.clone();
        signatures.extend(
            self.program
                .functions
                .iter()
                .map(|(name, fact)| (name.clone(), fact.signature())),
        );
        for name in &self.exports {
            if !self.program.functions.contains_key(name) {
                return Err(invalid(format!("missing exported definition of {name}")));
            }
        }
        let entry = self.exports.contains("main") || self.imports.contains_key("main");
        if entry {
            let main = &signatures["main"];
            if !main.params.is_empty() || !matches!(main.result, ValueType::I32 | ValueType::Unit) {
                return Err(invalid("main must have no parameters and return i32 or ()"));
            }
        }

        let mut output = String::from("source_filename = \"laminaria\"\n");
        for (name, fields) in &self.program.layouts.structs {
            let fields = fields
                .iter()
                .map(|field| llvm_type(&field.ty))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(output, "{} = type {{ {fields} }}", struct_type(name)).unwrap();
        }
        for (name, variants) in &self.program.layouts.enums {
            // Each data variant has a typed slot. Inactive slots are zeroed.
            // The tag and slots follow declaration order across all units.
            write!(output, "{} = type {{ i32", enum_type(name)).unwrap();
            for variant in variants {
                let fields = variant
                    .payload
                    .iter()
                    .map(llvm_type)
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(output, ", {{ {fields} }}").unwrap();
            }
            writeln!(output, " }}").unwrap();
        }
        for (name, signature) in &self.imports {
            let params = signature
                .params
                .iter()
                .filter(|ty| **ty != ValueType::Unit)
                .map(llvm_type)
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(
                output,
                "declare {} {}({params}) nobuiltin",
                llvm_result(&signature.result, name == "main"),
                symbol(name, true)
            )
            .unwrap();
        }
        let mut needs_trap = false;
        let mut runtime = Runtime::default();
        for (name, fact) in &self.program.functions {
            let exported = self.exports.contains(name);
            let is_entry = name == "main" && exported;
            let params = fact
                .params
                .iter()
                .enumerate()
                .filter(|(_, (_, ty))| *ty != ValueType::Unit)
                .map(|(i, (_, ty))| format!("{} %arg{i}", llvm_type(ty)))
                .collect::<Vec<_>>()
                .join(", ");
            let linkage = if exported { "" } else { "internal " };
            writeln!(
                output,
                "\ndefine {linkage}{} {}({params}) nobuiltin {{\nentry:",
                llvm_result(&fact.return_type, is_entry),
                symbol(name, exported)
            )
            .unwrap();
            let entry_start = output.len();
            let mut addressed_params: BTreeSet<_> = fact
                .params
                .iter()
                .enumerate()
                .filter(|(_, (_, ty))| self.program.layouts.needs_drop(ty))
                .map(|(index, _)| index)
                .collect();
            let mut addressed_locals = BTreeSet::new();
            fact.body.walk_exprs(&mut |expr| {
                let place = match expr {
                    Expr::Borrow(place, ..) | Expr::Assign(place, ..) => Some(place.as_ref()),
                    Expr::Collection(CollectionOp::Index, args, _) => args.first(),
                    _ => None,
                };
                if let Some(mut base) = place {
                    loop {
                        base = match base {
                            Expr::Field(inner, ..) => inner,
                            Expr::Collection(CollectionOp::Index, args, _) => &args[0],
                            _ => break,
                        };
                    }
                    match base {
                        Expr::Param(index, _) => {
                            addressed_params.insert(*index);
                        }
                        Expr::Local(id, _) => {
                            addressed_locals.insert(*id);
                        }
                        _ => {}
                    }
                }
            });
            let mut function = Function {
                output: &mut output,
                next: 0,
                locals: BTreeMap::new(),
                addressed_locals,
                param_slots: BTreeMap::new(),
                signature: &signatures[name],
                signatures: &signatures,
                layouts: &self.program.layouts,
                external_main: entry,
                is_entry,
                allocations: String::new(),
                loops: Vec::new(),
                cleanups: Vec::new(),
                needs_trap: &mut needs_trap,
                runtime: &mut runtime,
            };
            for index in addressed_params {
                let arg = function.param(index);
                let owned = self.program.layouts.needs_drop(&arg.ty);
                let slot = function.slot(arg);
                if owned {
                    function.cleanups.push(slot.clone());
                }
                function.param_slots.insert(index, slot);
            }
            function.stmt(&fact.body, None);
            let allocations = std::mem::take(&mut function.allocations);
            output.insert_str(entry_start, &allocations);
            output.push_str(
                "}
",
            );
        }
        if needs_trap {
            output.push_str("\ndeclare void @llvm.trap()\n");
        }
        runtime.declarations(&mut output);
        Ok(output)
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn quoted_name(prefix: &str, name: &str) -> String {
    let mut quoted = prefix.to_string();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'$') {
            quoted.push(char::from(byte));
        } else {
            write!(quoted, "\\{byte:02X}").unwrap();
        }
    }
    quoted.push('"');
    quoted
}

fn struct_type(name: &str) -> String {
    quoted_name("%\"struct.", name)
}

fn enum_type(name: &str) -> String {
    quoted_name("%\"enum.", name)
}

fn symbol(name: &str, external: bool) -> String {
    if name == "main" && external {
        return "@\"main\"".into();
    }
    quoted_name("@\"laminaria.", name)
}

fn llvm_type(ty: &ValueType) -> String {
    if let Some(width) = ty.integer() {
        return format!("i{}", width.bits());
    }
    match ty {
        ValueType::Bool => "i1".into(),
        ValueType::Unit => "{}".into(),
        ValueType::Struct(name) => struct_type(name),
        ValueType::Enum(name) => enum_type(name),
        ValueType::Ref { target, .. } | ValueType::Boxed(target) => {
            format!("{}*", llvm_type(target))
        }
        ValueType::Array(inner, len) => format!("[{len} x {}]", llvm_type(inner)),
        ValueType::Slice(inner, _) => format!("{{ {}*, i64 }}", llvm_type(inner)),
        ValueType::Str => "{ i8*, i64 }".into(),
        ValueType::Vec(inner) => format!("{{ {}*, i64, i64 }}", llvm_type(inner)),
        ValueType::String => "{ i8*, i64, i64 }".into(),
        ValueType::Tuple(fields) => format!(
            "{{ {} }}",
            fields.iter().map(llvm_type).collect::<Vec<_>>().join(", ")
        ),
        ValueType::Option(inner) => format!("{{ i32, {{ {} }}, {{}} }}", llvm_type(inner)),
        ValueType::Result(ok, err) => format!(
            "{{ i32, {{ {} }}, {{ {} }} }}",
            llvm_type(ok),
            llvm_type(err)
        ),
        _ => unreachable!("integer type"),
    }
}

fn llvm_result(ty: &ValueType, entry: bool) -> String {
    match ty {
        ValueType::Unit if entry => "i32".into(),
        ValueType::Unit => "void".into(),
        _ => llvm_type(ty),
    }
}

#[derive(Clone)]
struct Operand {
    ty: ValueType,
    value: String,
}

impl Operand {
    fn new(ty: ValueType, value: impl Into<String>) -> Self {
        Self {
            ty,
            value: value.into(),
        }
    }

    fn unit() -> Self {
        Self::new(ValueType::Unit, "zeroinitializer")
    }

    fn typed(&self) -> String {
        format!("{} {}", llvm_type(&self.ty), self.value)
    }
}

struct LoopTarget {
    head: String,
    exit: String,
    slot: Option<Operand>,
    depth: usize,
}

struct LocalBinding {
    value: Operand,
    addressed: bool,
}

struct Function<'a> {
    output: &'a mut String,
    next: usize,
    locals: BTreeMap<LocalId, LocalBinding>,
    addressed_locals: BTreeSet<LocalId>,
    param_slots: BTreeMap<usize, Operand>,
    signature: &'a FnSignature,
    signatures: &'a BTreeMap<String, FnSignature>,
    layouts: &'a TypeLayouts,
    external_main: bool,
    is_entry: bool,
    allocations: String,
    loops: Vec<LoopTarget>,
    cleanups: Vec<Operand>,
    needs_trap: &'a mut bool,
    runtime: &'a mut Runtime,
}

impl Function<'_> {
    fn fresh(&mut self) -> usize {
        let next = self.next;
        self.next += 1;
        next
    }

    fn instruction(&mut self, ty: ValueType, instruction: String) -> Operand {
        let result = format!("%v{}", self.fresh());
        writeln!(self.output, "  {result} = {instruction}").unwrap();
        Operand::new(ty, result)
    }

    fn field(&self, ty: &ValueType, name: &str) -> (usize, ValueType) {
        let ValueType::Struct(struct_name) = ty else {
            unreachable!("validated aggregate");
        };
        let (index, field) = self.layouts.structs[struct_name]
            .iter()
            .enumerate()
            .find(|(_, field)| field.name == name)
            .expect("validated field");
        (index, field.ty.clone())
    }

    fn param(&self, index: usize) -> Operand {
        let ty = &self.signature.params[index];
        if *ty == ValueType::Unit {
            Operand::unit()
        } else {
            Operand::new(ty.clone(), format!("%arg{index}"))
        }
    }

    fn store(&mut self, pointer: &Operand, value: &Operand) {
        writeln!(
            self.output,
            "  store {}, {}",
            value.typed(),
            pointer.typed()
        )
        .unwrap();
    }

    fn slot(&mut self, value: Operand) -> Operand {
        let slot = self.allocate(&value.ty);
        self.store(&slot, &value);
        slot
    }

    fn allocate(&mut self, ty: &ValueType) -> Operand {
        // Locals initialized in loops reuse their stack slots on each iteration.
        let name = format!("%v{}", self.fresh());
        writeln!(self.allocations, "  {name} = alloca {}", llvm_type(ty)).unwrap();
        Operand::new(ValueType::reference(ty.clone(), true), name)
    }

    fn load(&mut self, pointer: Operand) -> Operand {
        let ty = pointer.ty.referent().clone();
        self.instruction(
            ty.clone(),
            format!("load {}, {}", llvm_type(&ty), pointer.typed()),
        )
    }

    fn field_pointer(&mut self, base: Operand, field: &str) -> Operand {
        let aggregate = base.ty.referent();
        let (index, ty) = self.field(aggregate, field);
        self.instruction(
            ValueType::reference(ty, true),
            format!(
                "getelementptr {}, {}, i32 0, i32 {index}",
                llvm_type(aggregate),
                base.typed()
            ),
        )
    }

    fn place(&mut self, expr: &Expr) -> Operand {
        match expr {
            Expr::Param(index, _) => self.param_slots[index].clone(),
            Expr::Local(id, _) => self.locals[id].value.clone(),
            Expr::Deref(reference, _) => self.deref_pointer(reference),
            Expr::Collection(CollectionOp::Index, args, _) => {
                self.index_pointer(&args[0], &args[1])
            }
            Expr::Field(base, field, _) => {
                let base = self.place(base);
                self.field_pointer(base, field)
            }
            Expr::TupleField(base, index, _) => {
                let base = self.place(base);
                self.tuple_pointer(base, *index)
            }
            _ => unreachable!("validated place"),
        }
    }

    fn bind(&mut self, local: LocalId, mut value: Operand) -> Option<LocalBinding> {
        let owned = self.layouts.needs_drop(&value.ty);
        let addressed = owned || self.addressed_locals.contains(&local);
        if addressed {
            value = self.slot(value);
        }
        if owned {
            self.cleanups.push(value.clone());
        }
        self.locals.insert(local, LocalBinding { value, addressed })
    }

    fn expr(&mut self, expr: &Expr) -> Operand {
        self.value(expr, true)
    }

    fn can_address(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Param(index, _) => self.param_slots.contains_key(index),
            Expr::Local(id, _) => self.locals[id].addressed,
            Expr::Deref(..) | Expr::Collection(CollectionOp::Index, ..) => true,
            Expr::Field(base, ..) | Expr::TupleField(base, ..) => self.can_address(base),
            _ => false,
        }
    }

    fn value(&mut self, expr: &Expr, consume: bool) -> Operand {
        let value = self.value_inner(expr, consume);
        if !consume && !self.can_address(expr) && self.layouts.needs_drop(&value.ty) {
            let slot = self.slot(value.clone());
            self.cleanups.push(slot);
        }
        value
    }

    fn value_inner(&mut self, expr: &Expr, consume: bool) -> Operand {
        match expr {
            Expr::IntLit(value, width, _) => Operand::new((*width).into(), value.to_string()),
            Expr::BoolLit(value, _) => Operand::new(ValueType::Bool, value.to_string()),
            Expr::Unit(_) => Operand::unit(),
            Expr::Param(index, _) => match self.param_slots.get(index).cloned() {
                Some(slot) => self.read_slot(slot, consume),
                None => self.param(*index),
            },
            Expr::Local(id, _) => {
                let local = &self.locals[id];
                let value = local.value.clone();
                if local.addressed {
                    self.read_slot(value, consume)
                } else {
                    value
                }
            }
            Expr::Borrow(place, mutable, _) => {
                let mut slot = self.place(place);
                slot.ty = ValueType::reference(slot.ty.referent().clone(), *mutable);
                slot
            }
            Expr::Collection(op, args, _) => self.collection(op, args, consume),
            Expr::Deref(inner, _) => {
                let pointer = self.deref_pointer(inner);
                self.read_slot(pointer, consume)
            }
            Expr::Assign(place, value, _) => {
                let value = self.expr(value);
                let pointer = self.place(place);
                if self.layouts.needs_drop(&value.ty) {
                    let old = self.load(pointer.clone());
                    self.drop_value(old);
                }
                self.store(&pointer, &value);
                Operand::unit()
            }
            Expr::WrappingAdd(lhs, rhs, _)
            | Expr::WrappingSub(lhs, rhs, _)
            | Expr::WrappingMul(lhs, rhs, _) => {
                let op = match expr {
                    Expr::WrappingAdd(..) => "add",
                    Expr::WrappingSub(..) => "sub",
                    _ => "mul",
                };
                let lhs = self.expr(lhs);
                let rhs = self.expr(rhs);
                self.instruction(
                    lhs.ty.clone(),
                    format!("{op} {}, {}", lhs.typed(), rhs.value),
                )
            }
            Expr::NotEqZero(value, _) => {
                let value = self.expr(value);
                self.instruction(ValueType::Bool, format!("icmp ne {}, 0", value.typed()))
            }
            Expr::IntBinary(op, lhs, rhs, _) => {
                let lhs = self.expr(lhs);
                let rhs = self.expr(rhs);
                self.int_binary(*op, lhs, rhs)
            }
            Expr::Cast(value, width, _) => {
                let value = self.expr(value);
                self.cast(value, *width)
            }
            Expr::Tuple(fields, _) => {
                let fields = fields
                    .iter()
                    .map(|field| self.expr(field))
                    .collect::<Vec<_>>();
                let ty = ValueType::Tuple(fields.iter().map(|field| field.ty.clone()).collect());
                let mut tuple = Operand::new(ty, "zeroinitializer");
                for (index, field) in fields.into_iter().enumerate() {
                    tuple = self.instruction(
                        tuple.ty.clone(),
                        format!("insertvalue {}, {}, {index}", tuple.typed(), field.typed()),
                    );
                }
                tuple
            }
            Expr::TupleField(base, index, _) => {
                if self.can_address(base) {
                    let base = self.place(base);
                    let pointer = self.tuple_pointer(base, *index);
                    return self.read_slot(pointer, consume);
                }
                let base = self.expr(base);
                let ValueType::Tuple(fields) = &base.ty else {
                    unreachable!("validated tuple");
                };
                let ty = fields[*index].clone();
                self.extract_temporary(base, *index, ty)
            }
            Expr::Try(value, _) => self.try_expr(value),
            Expr::Loop {
                condition,
                body,
                result,
                ..
            } => self.loop_expr(condition.as_deref(), body, result),
            Expr::BoolNot(value, _) => {
                let value = self.expr(value);
                self.instruction(ValueType::Bool, format!("xor {}, true", value.typed()))
            }
            Expr::Struct(name, fields, _) => {
                let mut aggregate =
                    Operand::new(ValueType::Struct(name.clone()), "zeroinitializer");
                for (field, value) in fields {
                    let (index, _) = self.field(&aggregate.ty, field);
                    let value = self.expr(value);
                    aggregate = self.instruction(
                        aggregate.ty.clone(),
                        format!(
                            "insertvalue {}, {}, {index}",
                            aggregate.typed(),
                            value.typed()
                        ),
                    );
                }
                aggregate
            }
            Expr::Variant(name, index, args, _) => {
                let args = args.iter().map(|arg| self.expr(arg)).collect::<Vec<_>>();
                self.variant(ValueType::Enum(name.clone()), *index, &args)
            }
            Expr::PreludeVariant(ty, index, args, _) => {
                let args = args.iter().map(|arg| self.expr(arg)).collect::<Vec<_>>();
                self.variant(ty.clone(), *index, &args)
            }
            Expr::Match(value, arms, _) => self.match_expr(value, arms),
            Expr::Field(base, field, _) => {
                if self.can_address(base) {
                    let base = self.place(base);
                    let pointer = self.field_pointer(base, field);
                    return self.read_slot(pointer, consume);
                }
                let base = self.expr(base);
                let (index, ty) = self.field(&base.ty, field);
                self.extract_temporary(base, index, ty)
            }
            Expr::Call(FnId(name), args, _) => {
                // Unit arguments occupy no ABI slots, but their expressions run
                // in argument order just like those with an LLVM operand.
                let args = args
                    .iter()
                    .map(|arg| self.expr(arg))
                    .filter(|arg| arg.ty != ValueType::Unit)
                    .map(|arg| arg.typed())
                    .collect::<Vec<_>>()
                    .join(", ");
                let ty = self.signatures[name].result.clone();
                let call = format!(
                    "call {} {}({args}) nobuiltin",
                    llvm_result(&ty, name == "main" && self.external_main),
                    symbol(name, self.external_main)
                );
                if ty == ValueType::Unit {
                    writeln!(self.output, "  {call}").unwrap();
                    Operand::unit()
                } else {
                    self.instruction(ty, call)
                }
            }
            Expr::Let {
                local, value, body, ..
            } => {
                let depth = self.cleanups.len();
                let value = self.expr(value);
                let previous = self.bind(*local, value);
                let result = self.expr(body);
                self.cleanup_to(depth);
                self.cleanups.truncate(depth);
                self.restore(*local, previous);
                result
            }
        }
    }

    fn cast(&mut self, value: Operand, target: IntWidth) -> Operand {
        let source = value.ty.integer().unwrap();
        let ty = target.into();
        let op = match source.bits().cmp(&target.bits()) {
            std::cmp::Ordering::Equal => return Operand::new(ty, value.value),
            std::cmp::Ordering::Greater => "trunc",
            std::cmp::Ordering::Less if source.signed() => "sext",
            std::cmp::Ordering::Less => "zext",
        };
        self.instruction(ty, format!("{op} {} to i{}", value.typed(), target.bits()))
    }

    fn guard(&mut self, invalid: Operand) {
        *self.needs_trap = true;
        let label = self.fresh();
        writeln!(self.output,
            "  br i1 {}, label %trap{label}, label %valid{label}\ntrap{label}:\n  call void @llvm.trap()\n  unreachable\nvalid{label}:",
            invalid.value,
        ).unwrap();
    }

    fn int_binary(&mut self, op: IntOp, lhs: Operand, mut rhs: Operand) -> Operand {
        let width = lhs.ty.integer().unwrap();
        let signed = width.signed();
        if op.shift() {
            let invalid = self.instruction(
                ValueType::Bool,
                format!("icmp uge {}, {}", rhs.typed(), width.bits()),
            );
            self.guard(invalid);
            rhs = self.cast(rhs, width);
        }
        if matches!(op, IntOp::Div | IntOp::Rem) {
            let zero = self.instruction(ValueType::Bool, format!("icmp eq {}, 0", rhs.typed()));
            let invalid = if signed {
                let min = self.instruction(
                    ValueType::Bool,
                    format!("icmp eq {}, {}", lhs.typed(), width.bounds().0),
                );
                let minus_one =
                    self.instruction(ValueType::Bool, format!("icmp eq {}, -1", rhs.typed()));
                let overflow = self.instruction(
                    ValueType::Bool,
                    format!("and {}, {}", min.typed(), minus_one.value),
                );
                self.instruction(
                    ValueType::Bool,
                    format!("or {}, {}", zero.typed(), overflow.value),
                )
            } else {
                zero
            };
            self.guard(invalid);
        }
        let opcode = match op {
            IntOp::Div if signed => "sdiv",
            IntOp::Div => "udiv",
            IntOp::Rem if signed => "srem",
            IntOp::Rem => "urem",
            IntOp::And => "and",
            IntOp::Or => "or",
            IntOp::Xor => "xor",
            IntOp::Shl => "shl",
            IntOp::Shr if signed => "ashr",
            IntOp::Shr => "lshr",
            IntOp::Eq => "icmp eq",
            IntOp::Ne => "icmp ne",
            IntOp::Lt if signed => "icmp slt",
            IntOp::Le if signed => "icmp sle",
            IntOp::Gt if signed => "icmp sgt",
            IntOp::Ge if signed => "icmp sge",
            IntOp::Lt => "icmp ult",
            IntOp::Le => "icmp ule",
            IntOp::Gt => "icmp ugt",
            IntOp::Ge => "icmp uge",
        };
        let ty = if op.comparison() {
            ValueType::Bool
        } else {
            lhs.ty.clone()
        };
        self.instruction(ty, format!("{opcode} {}, {}", lhs.typed(), rhs.value))
    }

    fn variant(&mut self, ty: ValueType, index: usize, args: &[Operand]) -> Operand {
        let mut value = self.instruction(
            ty.clone(),
            format!(
                "insertvalue {} zeroinitializer, i32 {index}, 0",
                llvm_type(&ty)
            ),
        );
        let slot = index + 1;
        for (field, arg) in args.iter().enumerate() {
            value = self.instruction(
                ty.clone(),
                format!(
                    "insertvalue {}, {}, {slot}, {field}",
                    value.typed(),
                    arg.typed()
                ),
            );
        }
        value
    }

    fn try_expr(&mut self, expr: &Expr) -> Operand {
        let value = self.expr(expr);
        let success = value
            .ty
            .try_success(&self.signature.result)
            .unwrap()
            .clone();
        let tag = self.instruction(ValueType::I32, format!("extractvalue {}, 0", value.typed()));
        let test = self.instruction(ValueType::Bool, format!("icmp eq {}, 0", tag.typed()));
        let label = self.fresh();
        writeln!(
            self.output,
            "  br i1 {}, label %success{label}, label %residual{label}\nresidual{label}:",
            test.value
        )
        .unwrap();
        let payload = match &value.ty {
            ValueType::Result(_, err) => vec![self.instruction(
                (**err).clone(),
                format!("extractvalue {}, 2, 0", value.typed()),
            )],
            _ => Vec::new(),
        };
        let residual = self.variant(self.signature.result.clone(), 1, &payload);
        self.cleanup_to(0);
        writeln!(self.output, "  ret {}\nsuccess{label}:", residual.typed()).unwrap();
        self.instruction(success, format!("extractvalue {}, 1, 0", value.typed()))
    }

    fn loop_expr(&mut self, condition: Option<&Expr>, body: &Stmt, result: &ValueType) -> Operand {
        let label = self.fresh();
        let head = format!("loop_head{label}");
        let exit = format!("loop_exit{label}");
        let slot = (result != &ValueType::Unit).then(|| self.allocate(result));
        writeln!(self.output, "  br label %{head}\n{head}:").unwrap();
        if let Some(condition) = condition {
            let flag = self.condition(condition);
            writeln!(
                self.output,
                "  br i1 {}, label %loop_body{label}, label %{exit}\nloop_body{label}:",
                flag.value
            )
            .unwrap();
        }
        let depth = self.cleanups.len();
        self.loops.push(LoopTarget {
            head: head.clone(),
            exit: exit.clone(),
            slot: slot.clone(),
            depth,
        });
        self.stmt(body, Some((&head, depth)));
        self.loops.pop();
        writeln!(self.output, "{exit}:").unwrap();
        slot.map_or_else(Operand::unit, |slot| self.load(slot))
    }

    fn match_expr(&mut self, value: &Expr, arms: &[MatchArm]) -> Operand {
        let value = self.expr(value);
        let variants = self
            .layouts
            .variants(&value.ty)
            .expect("validated enum match");
        let tag = self.instruction(ValueType::I32, format!("extractvalue {}, 0", value.typed()));
        let label = self.fresh();
        let wildcard = arms
            .iter()
            .position(|arm| matches!(arm.pattern, MatchPattern::Wildcard));
        let default = match wildcard {
            Some(i) => format!("arm{label}_{i}"),
            None => format!("invalid{label}"),
        };
        writeln!(self.output, "  switch {}, label %{default} [", tag.typed()).unwrap();
        for (i, arm) in arms.iter().enumerate() {
            if let MatchPattern::Variant { index, .. } = arm.pattern {
                writeln!(self.output, "    i32 {index}, label %arm{label}_{i}").unwrap();
            }
        }
        writeln!(self.output, "  ]").unwrap();
        if wildcard.is_none() {
            writeln!(self.output, "invalid{label}:\n  unreachable").unwrap();
        }
        let mut results = Vec::new();
        for (i, arm) in arms.iter().enumerate() {
            writeln!(self.output, "arm{label}_{i}:").unwrap();
            let depth = self.cleanups.len();
            let mut bound = Vec::new();
            if let MatchPattern::Variant { index, bindings } = &arm.pattern {
                let payload = &variants[*index].payload;
                let slot = index + 1;
                for (field, (binding, ty)) in bindings.iter().zip(payload).enumerate() {
                    if binding.is_some() || self.layouts.needs_drop(ty) {
                        let operand = self.instruction(
                            ty.clone(),
                            format!("extractvalue {}, {slot}, {field}", value.typed()),
                        );
                        if let Some(id) = binding {
                            bound.push((*id, self.bind(*id, operand)));
                        } else {
                            self.drop_value(operand);
                        }
                    }
                }
            } else {
                self.drop_value(value.clone());
            }
            results.push(self.expr(&arm.body));
            self.cleanup_to(depth);
            self.cleanups.truncate(depth);
            for (id, old) in bound.into_iter().rev() {
                self.restore(id, old);
            }
            // A nested match can end in its own join block. Give every
            // incoming value a known phi predecessor.
            writeln!(self.output, "  br label %arm_exit{label}_{i}\narm_exit{label}_{i}:\n  br label %match_join{label}").unwrap();
        }
        writeln!(self.output, "match_join{label}:").unwrap();
        let ty = results[0].ty.clone();
        if ty == ValueType::Unit {
            return Operand::unit();
        }
        let incoming = results
            .iter()
            .enumerate()
            .map(|(i, result)| format!("[ {}, %arm_exit{label}_{i} ]", result.value))
            .collect::<Vec<_>>()
            .join(", ");
        self.instruction(ty.clone(), format!("phi {} {incoming}", llvm_type(&ty)))
    }

    fn restore(&mut self, local: LocalId, previous: Option<LocalBinding>) {
        if let Some(value) = previous {
            self.locals.insert(local, value);
        } else {
            self.locals.remove(&local);
        }
    }

    fn condition(&mut self, cond: &Expr) -> Operand {
        let depth = self.cleanups.len();
        let flag = self.expr(cond);
        self.cleanup_to(depth);
        self.cleanups.truncate(depth);
        flag
    }

    fn branches(
        &mut self,
        cond: &Expr,
        then: &Stmt,
        els: &Stmt,
        continuation: Option<(&str, usize)>,
    ) {
        let flag = self.condition(cond);
        let label = self.fresh();
        writeln!(
            self.output,
            "  br i1 {}, label %then{label}, label %else{label}\nthen{label}:",
            flag.value
        )
        .unwrap();
        self.stmt(then, continuation);
        writeln!(self.output, "else{label}:").unwrap();
        self.stmt(els, continuation);
    }

    fn stmt(&mut self, stmt: &Stmt, continuation: Option<(&str, usize)>) {
        match stmt {
            Stmt::Return(value, _) => {
                let value = self.expr(value);
                self.cleanup_to(0);
                if value.ty == ValueType::Unit {
                    self.return_unit();
                } else {
                    writeln!(self.output, "  ret {}", value.typed()).unwrap();
                }
            }
            Stmt::ReturnUnit(_) => {
                self.cleanup_to(0);
                self.return_unit();
            }
            Stmt::Fallthrough(_) => {
                let (label, depth) = continuation.expect("validated branch continuation");
                self.cleanup_to(depth);
                writeln!(self.output, "  br label %{label}").unwrap();
            }
            Stmt::Break(value, _) => {
                let value = self.expr(value);
                let target = self.loops.last().expect("validated break");
                let exit = target.exit.clone();
                let depth = target.depth;
                if let Some(slot) = target.slot.clone() {
                    self.store(&slot, &value);
                }
                self.cleanup_to(depth);
                writeln!(self.output, "  br label %{exit}").unwrap();
            }
            Stmt::Continue(_) => {
                let target = self.loops.last().expect("validated continue");
                let head = target.head.clone();
                self.cleanup_to(target.depth);
                writeln!(self.output, "  br label %{head}").unwrap();
            }
            Stmt::Eval { expr, body, .. } => {
                let depth = self.cleanups.len();
                let value = self.expr(expr);
                self.drop_value(value);
                self.cleanup_to(depth);
                self.cleanups.truncate(depth);
                self.stmt(body, continuation);
            }
            Stmt::Let {
                local, value, body, ..
            } => {
                let depth = self.cleanups.len();
                let value = self.expr(value);
                let previous = self.bind(*local, value);
                self.stmt(body, continuation);
                self.cleanups.truncate(depth);
                self.restore(*local, previous);
            }
            Stmt::If {
                cond, then, els, ..
            } => self.branches(cond, then, els, continuation),
            Stmt::IfThen {
                cond,
                then,
                els,
                next,
                ..
            } => {
                let label = format!("join{}", self.fresh());
                self.branches(cond, then, els, Some((&label, self.cleanups.len())));
                writeln!(self.output, "{label}:").unwrap();
                self.stmt(next, continuation);
            }
        }
    }

    fn return_unit(&mut self) {
        self.output.push_str(if self.is_entry {
            "  ret i32 0\n"
        } else {
            "  ret void\n"
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust_frontend::lower_rust_source_with_externals;
    use std::path::Path;

    #[test]
    fn llvm_ir_target_emits_separate_definitions_and_control_flow() {
        let provider = LoweredModule {
            program: lower_rust_source_with_externals(
                Path::new("provider.rs"),
                "fn step(x: i32) -> i32 { x.wrapping_add(3) }",
                &["step"],
                &BTreeMap::new(),
            )
            .unwrap(),
            exports: ["step".to_string()].into(),
            imports: BTreeMap::new(),
        }
        .emit_llvm_ir()
        .unwrap();
        assert!(provider.contains("define i32 @\"laminaria.step\"(i32 %arg0) nobuiltin"));
        assert!(provider.contains("add i32 %arg0, 3"));
        assert!(!provider.contains("declare"));

        let mut consumer = LoweredModule {
            program: lower_rust_source_with_externals(
                Path::new("app.rs"),
                "fn main() -> i32 { let x = step(2); if x != 0 {
                     x.wrapping_mul(2).wrapping_sub(1)
                 } else { 7 } }",
                &["main"],
                &[("step".into(), 1)].into(),
            )
            .unwrap(),
            exports: ["main".to_string()].into(),
            imports: [("step".to_string(), FnSignature::i32(1))].into(),
        };
        let ir = consumer.emit_llvm_ir().unwrap();
        for expected in [
            "declare i32 @\"laminaria.step\"(i32) nobuiltin",
            "define i32 @\"main\"() nobuiltin",
            "call i32 @\"laminaria.step\"(i32 2) nobuiltin",
            "br i1",
            "mul i32",
            "sub i32",
            "ret i32 7",
        ] {
            assert!(ir.contains(expected), "{ir}");
        }
        consumer.imports.insert("step".into(), FnSignature::i32(2));
        assert!(consumer.emit_llvm_ir().is_err());
    }
}
