use super::collections::byte_pointer;
use super::*;
use crate::types::DynKind;

pub(super) type Vtables = BTreeMap<(ValueType, Vec<String>), usize>;

const VTABLE: &str = "{ void (i8*)*, void (i8*)*, i64, [0 x i8*] }";

fn vtable_type(methods: usize) -> String {
    format!("{{ void (i8*)*, void (i8*)*, i64, [{methods} x i8*] }}")
}

pub(super) fn emit_vtables(
    output: &mut String,
    runtime: &mut Runtime,
    signatures: &BTreeMap<String, FnSignature>,
    layouts: &TypeLayouts,
    needs_trap: &mut bool,
) {
    for ((owner, methods), index) in std::mem::take(&mut runtime.vtables) {
        let drop = if matches!(owner, ValueType::Boxed(_) | ValueType::Shared(..)) {
            format!("@.dyn.drop.{index}")
        } else {
            "null".into()
        };
        let (retain, offset) = if let ValueType::Shared(_, inner) = &owner {
            let header = llvm_type(&library::shared_header(inner));
            let inner = llvm_type(inner);
            (format!("@.dyn.retain.{index}"),
                format!("ptrtoint ({inner}* getelementptr ({header}, {header}* null, i32 0, i32 2) to i64)"))
        } else {
            ("null".into(), "0".into())
        };
        let entries = methods
            .iter()
            .map(|method| {
                let signature = &signatures[method];
                let params = signature
                    .params
                    .iter()
                    .filter(|ty| **ty != ValueType::Unit)
                    .map(llvm_type)
                    .collect::<Vec<_>>()
                    .join(", ");
                let result = llvm_result(&signature.result, false);
                format!(
                    "i8* bitcast ({result} ({params})* {} to i8*)",
                    symbol(method, false)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let count = methods.len();
        writeln!(
            output,
            "@.dyn.vtable.{index} = private constant {} {{ void (i8*)* {drop}, void (i8*)* {retain}, i64 {offset}, [{count} x i8*] [{entries}] }}",
            vtable_type(count)
        ).unwrap();
        for (routine, retain) in [(&drop, false), (&retain, true)] {
            if routine == "null" {
                continue;
            }
            writeln!(
                output,
                "define private void {routine}(i8* %owner) {{\nentry:"
            )
            .unwrap();
            let entry = output.len();
            let mut function = Function {
                output,
                next: 0,
                locals: BTreeMap::new(),
                addressed_locals: BTreeSet::new(),
                param_slots: BTreeMap::new(),
                signature: &FnSignature {
                    params: Vec::new(),
                    result: ValueType::Unit,
                },
                signatures,
                layouts,
                external_main: false,
                is_entry: false,
                allocations: String::new(),
                loops: Vec::new(),
                cleanups: Vec::new(),
                needs_trap,
                runtime,
            };
            let pointer =
                function.pointer_cast(Operand::new(byte_pointer(), "%owner"), owner.clone());
            if retain {
                function.retain_shared(&pointer);
            } else {
                function.drop_value(pointer);
            }
            function.output.insert_str(entry, &function.allocations);
            function.output.push_str("  ret void\n}\n");
        }
    }
}

impl Function<'_> {
    pub(super) fn dyn_upcast(
        &mut self,
        kind: DynKind,
        id: &str,
        methods: &[FnId],
        owner: Operand,
    ) -> Operand {
        let next = self.runtime.vtables.len();
        let index = *self
            .runtime
            .vtables
            .entry((
                owner.ty.clone(),
                methods.iter().map(|id| id.0.clone()).collect(),
            ))
            .or_insert(next);
        let data = self.pointer_cast(owner, byte_pointer());
        let table = Operand::new(
            byte_pointer(),
            format!(
                "bitcast ({}* @.dyn.vtable.{index} to i8*)",
                vtable_type(methods.len())
            ),
        );
        self.aggregate(ValueType::Dyn(kind, id.into()), &[data, table])
    }

    fn dyn_value(&mut self, value: Operand) -> Operand {
        if matches!(value.ty, ValueType::Ref { .. }) {
            self.load(value)
        } else {
            value
        }
    }

    fn dyn_table(&mut self, value: &Operand) -> Operand {
        self.extract(value, 1, byte_pointer())
    }

    fn dyn_data(&mut self, value: &Operand, table: &Operand) -> Operand {
        let data = self.extract(value, 0, byte_pointer());
        if matches!(value.ty, ValueType::Dyn(DynKind::Arc, _)) {
            let offset = self.vtable_entry(table, "i64", "2", ValueType::Usize);
            self.instruction(
                byte_pointer(),
                format!("getelementptr i8, {}, {}", data.typed(), offset.typed()),
            )
        } else {
            data
        }
    }

    fn vtable_entry(
        &mut self,
        table: &Operand,
        entry_type: &str,
        path: &str,
        ty: ValueType,
    ) -> Operand {
        let table = self.instruction(
            byte_pointer(),
            format!("bitcast {} to {VTABLE}*", table.typed()),
        );
        let address = self.instruction(
            byte_pointer(),
            format!(
                "getelementptr {VTABLE}, {VTABLE}* {}, i32 0, i32 {path}",
                table.value
            ),
        );
        self.instruction(
            ty,
            format!("load {entry_type}, {entry_type}* {}", address.value),
        )
    }

    pub(super) fn dyn_borrow(&mut self, mutable: bool, value: Operand) -> Operand {
        let value = self.dyn_value(value);
        let ValueType::Dyn(_, id) = &value.ty else {
            unreachable!("validated dyn object")
        };
        let table = self.dyn_table(&value);
        let data = self.dyn_data(&value, &table);
        self.aggregate(
            ValueType::Dyn(
                if mutable { DynKind::Mut } else { DynKind::Ref },
                id.clone(),
            ),
            &[data, table],
        )
    }

    pub(super) fn dyn_call(
        &mut self,
        slot: usize,
        signature: &FnSignature,
        values: &[Operand],
    ) -> Operand {
        let receiver = self.dyn_value(values[0].clone());
        let table = self.dyn_table(&receiver);
        let data = self.dyn_data(&receiver, &table);
        let callee = self.vtable_entry(&table, "i8*", &format!("3, i64 {slot}"), byte_pointer());
        let args = std::iter::once(&data)
            .chain(&values[1..])
            .filter(|arg| arg.ty != ValueType::Unit)
            .collect::<Vec<_>>();
        let params = args
            .iter()
            .map(|arg| llvm_type(&arg.ty))
            .collect::<Vec<_>>()
            .join(", ");
        let result = llvm_result(&signature.result, false);
        let pointer = self.instruction(
            byte_pointer(),
            format!("bitcast {} to {result} ({params})*", callee.typed()),
        );
        let args = args
            .into_iter()
            .map(Operand::typed)
            .collect::<Vec<_>>()
            .join(", ");
        let call = format!("call {result} {}({args})", pointer.value);
        if signature.result == ValueType::Unit {
            writeln!(self.output, "  {call}").unwrap();
            Operand::unit()
        } else {
            self.instruction(signature.result.clone(), call)
        }
    }

    fn dyn_owner_call(&mut self, value: &Operand, slot: &str) {
        let data = self.extract(value, 0, byte_pointer());
        let table = self.dyn_table(value);
        let routine = self.vtable_entry(&table, "void (i8*)*", slot, byte_pointer());
        writeln!(
            self.output,
            "  call void {}({})",
            routine.value,
            data.typed()
        )
        .unwrap();
    }

    pub(super) fn drop_dyn(&mut self, value: Operand) {
        let table = self.dyn_table(&value);
        let live = self.instruction(ValueType::Bool, format!("icmp ne {}, null", table.typed()));
        let id = self.fresh();
        let active = format!("dyn_drop{id}");
        let done = format!("dyn_done{id}");
        self.branch_if(&live, &active, &done);
        self.label(&active);
        self.dyn_owner_call(&value, "0");
        self.jump(&done);
        self.label(&done);
    }

    pub(super) fn retain_dyn(&mut self, value: &Operand) {
        self.dyn_owner_call(value, "1");
    }
}
