use super::*;
use crate::types::ConstantValue;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) vtables: super::objects::Vtables,
    pub(super) fs: bool,
    pub(super) utf8: bool,
    pub(super) intrinsics: BTreeSet<String>,
    pub(super) foreign: BTreeMap<String, String>,
    pub(super) foreign_conflict: Option<String>,
    literals: BTreeMap<Vec<u8>, usize>,
    constant_arrays: Vec<(ValueType, Vec<ConstantValue>)>,
    statics: BTreeMap<String, ConstantValue>,
    external_statics: bool,
    static_imports: BTreeMap<String, ValueType>,
    malloc: bool,
    realloc: bool,
    free: bool,
    memcpy: bool,
    pub(super) memmove: bool,
}

impl Runtime {
    pub(super) fn new(external_statics: bool) -> Self {
        Self {
            external_statics,
            ..Self::default()
        }
    }

    pub(super) fn record_static(&mut self, name: &str, value: &ConstantValue) {
        if self.external_statics {
            self.static_imports.insert(name.into(), value.ty());
        } else {
            self.define_static(name, value);
        }
    }

    pub(super) fn define_static(&mut self, name: &str, value: &ConstantValue) {
        self.register_constant(value);
        self.statics.insert(name.to_owned(), value.clone());
    }

    fn register_constant(&mut self, value: &ConstantValue) {
        match value {
            ConstantValue::Str(text) => {
                self.literal(text.as_bytes());
            }
            ConstantValue::Bytes(bytes) => {
                self.literal(bytes);
            }
            ConstantValue::Array(_, values) | ConstantValue::Tuple(values) => {
                for value in values {
                    self.register_constant(value);
                }
            }
            ConstantValue::Slice(element, values)
                if self.constant_array_index(element, values).is_none() =>
            {
                for value in values {
                    self.register_constant(value);
                }
                self.constant_arrays.push((element.clone(), values.clone()));
            }
            _ => {}
        }
    }

    fn constant_array_index(&self, element: &ValueType, values: &[ConstantValue]) -> Option<usize> {
        self.constant_arrays
            .iter()
            .position(|(ty, contents)| ty == element && contents == values)
    }

    fn constant_fields(&self, fields: &[ConstantValue]) -> String {
        fields
            .iter()
            .map(|field| {
                format!(
                    "{} {}",
                    llvm_type(&field.ty()),
                    self.constant_initializer(field)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn constant_initializer(&self, value: &ConstantValue) -> String {
        match value {
            ConstantValue::Integer(value, _) => value.to_string(),
            ConstantValue::WideInteger(value, _) => value.bits().to_string(),
            ConstantValue::Float(value) => super::llvm_float(value.as_f64()),
            ConstantValue::Char(value) => u32::from(*value).to_string(),
            ConstantValue::Bool(value) => u8::from(*value).to_string(),
            ConstantValue::Str(value) => self.static_view(value.as_bytes()),
            ConstantValue::Bytes(value) => self.static_view(value),
            ConstantValue::Array(_, values) => format!("[{}]", self.constant_fields(values)),
            ConstantValue::Tuple(values) => format!("{{ {} }}", self.constant_fields(values)),
            ConstantValue::Slice(element, values) => {
                let index = self.constant_array_index(element, values).unwrap();
                let len = values.len();
                let ty = llvm_type(element);
                let array = format!("[{len} x {ty}]");
                format!("{{ {ty}* getelementptr ({array}, {array}* @.const.array.{index}, i64 0, i64 0), i64 {len} }}")
            }
        }
    }

    pub(super) fn declarations(self, out: &mut String, own_statics: bool) -> io::Result<()> {
        if let Some(name) = &self.foreign_conflict {
            return Err(invalid(format!(
                "conflicting extern C declarations for '{name}'"
            )));
        }
        if self.fs {
            out.push_str(super::filesystem::DECLARATIONS);
        }
        if self.utf8 {
            out.push_str(super::filesystem::UTF8_VALIDATOR);
        }
        for intrinsic in &self.intrinsics {
            writeln!(out, "declare {intrinsic}").unwrap();
        }
        for (bytes, index) in &self.literals {
            write!(
                out,
                "@.bytes.{index} = private unnamed_addr constant [{} x i8] c\"",
                bytes.len()
            )
            .unwrap();
            for byte in bytes {
                write!(out, "\\{byte:02X}").unwrap();
            }
            out.push_str("\"\n");
        }
        for (name, ty) in &self.static_imports {
            if !self.statics.contains_key(name) {
                writeln!(
                    out,
                    "{} = external hidden constant {}",
                    static_symbol(name),
                    llvm_type(ty)
                )
                .unwrap();
            }
        }
        for (index, (ty, values)) in self.constant_arrays.iter().enumerate() {
            writeln!(
                out,
                "@.const.array.{index} = private unnamed_addr constant [{} x {}] [{}]",
                values.len(),
                llvm_type(ty),
                self.constant_fields(values)
            )
            .unwrap();
        }
        for (name, value) in &self.statics {
            let initializer = self.constant_initializer(value);
            let linkage = if own_statics {
                "hidden"
            } else {
                "linkonce_odr hidden"
            };
            writeln!(
                out,
                "{} = {linkage} constant {} {initializer}",
                static_symbol(name),
                llvm_type(&value.ty())
            )
            .unwrap();
        }
        let mut declared = BTreeSet::new();
        if self.fs {
            declared.extend(
                super::filesystem::DECLARATIONS
                    .lines()
                    .filter_map(declared_symbol),
            );
        }
        for (used, declaration) in [
            (self.malloc, "declare noalias i8* @malloc(i64)"),
            (self.realloc, "declare noalias i8* @realloc(i8*, i64)"),
            (self.free, "declare void @free(i8*)"),
            (self.memcpy, "declare i8* @memcpy(i8*, i8*, i64)"),
            (self.memmove, "declare i8* @memmove(i8*, i8*, i64)"),
        ] {
            if used {
                writeln!(out, "{declaration}").unwrap();
                declared.extend(declared_symbol(declaration));
            }
        }
        for (name, declaration) in &self.foreign {
            if !declared.contains(name.as_str()) {
                writeln!(out, "{declaration}").unwrap();
            }
        }
        Ok(())
    }
    fn literal(&mut self, bytes: &[u8]) -> usize {
        let next = self.literals.len();
        *self.literals.entry(bytes.to_vec()).or_insert(next)
    }

    fn static_view(&self, bytes: &[u8]) -> String {
        let index = self.literals[bytes];
        let len = bytes.len();
        let array = format!("[{len} x i8]");
        format!(
            "{{ i8* getelementptr ({array}, {array}* @.bytes.{index}, i64 0, i64 0), i64 {len} }}"
        )
    }
}

fn declared_symbol(declaration: &str) -> Option<&str> {
    let (_, rest) = declaration.split_once('@')?;
    rest.split_once('(').map(|(name, _)| name)
}

fn static_symbol(name: &str) -> String {
    quoted_name("@\"laminaria.static.", name)
}

pub(super) fn usize_operand(value: usize) -> Operand {
    Operand::new(ValueType::Usize, value.to_string())
}

pub(super) fn byte_pointer() -> ValueType {
    ValueType::reference(ValueType::U8, true)
}

impl Function<'_> {
    pub(super) fn extract(&mut self, value: &Operand, index: usize, ty: ValueType) -> Operand {
        self.instruction(ty, format!("extractvalue {}, {index}", value.typed()))
    }

    pub(super) fn aggregate(&mut self, ty: ValueType, fields: &[Operand]) -> Operand {
        let mut agg = Operand::new(ty, "zeroinitializer");
        for (i, value) in fields.iter().enumerate() {
            agg = self.instruction(
                agg.ty.clone(),
                format!("insertvalue {}, {}, {i}", agg.typed(), value.typed()),
            );
        }
        agg
    }

    pub(super) fn tuple_pointer(&mut self, base: Operand, index: usize) -> Operand {
        let ValueType::Tuple(fields) = base.ty.referent() else {
            unreachable!("validated tuple");
        };
        self.instruction(
            ValueType::reference(fields[index].clone(), true),
            format!(
                "getelementptr {}, {}, i32 0, i32 {index}",
                llvm_type(base.ty.referent()),
                base.typed(),
            ),
        )
    }

    pub(super) fn read_slot(&mut self, slot: Operand, consume: bool) -> Operand {
        let value = self.load(slot.clone());
        if consume && value.ty == ValueType::FormatArgs {
            return self.clone_value(value);
        }
        if consume && self.layouts.needs_drop(&value.ty) {
            self.store(&slot, &Operand::new(value.ty.clone(), "zeroinitializer"));
        }
        value
    }

    pub(super) fn extract_temporary(
        &mut self,
        base: Operand,
        index: usize,
        ty: ValueType,
    ) -> Operand {
        let field = self.extract(&base, index, ty.clone());
        if self.layouts.needs_drop(&base.ty) {
            let rest = if self.layouts.needs_drop(&ty) {
                self.instruction(
                    base.ty.clone(),
                    format!(
                        "insertvalue {}, {} zeroinitializer, {index}",
                        base.typed(),
                        llvm_type(&ty),
                    ),
                )
            } else {
                base
            };
            self.drop_value(rest);
        }
        field
    }

    pub(super) fn cleanup_to(&mut self, depth: usize) {
        for index in (depth..self.cleanups.len()).rev() {
            let slot = self.cleanups[index].clone();
            let value = self.load(slot);
            self.drop_value(value);
        }
    }

    pub(super) fn drop_value(&mut self, value: Operand) {
        if !self.layouts.needs_drop(&value.ty) {
            return;
        }
        match &value.ty {
            ValueType::Dyn(..) => self.drop_dyn(value),
            ValueType::File => self.close_file(value),
            ValueType::Shared(kind, _) => self.drop_shared(value.clone(), *kind),
            ValueType::Table(..) => self.drop_value(Operand::new(
                ValueType::Vec(Box::new(value.ty.table_entry())),
                value.value,
            )),
            ValueType::Boxed(elem) => {
                let ptr = Operand::new(ValueType::reference((**elem).clone(), true), &value.value);
                if self.layouts.needs_drop(elem) {
                    let id = self.fresh();
                    let active = format!("drop_box{id}");
                    let done = format!("drop_box_done{id}");
                    let nonnull =
                        self.instruction(ValueType::Bool, format!("icmp ne {}, null", ptr.typed()));
                    self.branch_if(&nonnull, &active, &done);
                    self.label(&active);
                    let inner = self.load(ptr.clone());
                    self.drop_value(inner);
                    self.jump(&done);
                    self.label(&done);
                }
                self.free(ptr);
            }
            ValueType::Vec(elem) => {
                let (ptr, len) = self.storage(value.clone());
                if self.layouts.needs_drop(elem) {
                    self.each(&len, |function, index| {
                        let item = function.pointer_offset(&ptr, &index);
                        let item = function.load(item);
                        function.drop_value(item);
                    });
                }
                self.free(ptr);
            }
            ValueType::String
            | ValueType::PathBuf
            | ValueType::OsString
            | ValueType::FormatArgs => {
                let (ptr, _) = self.storage(value);
                self.free(ptr);
            }
            ValueType::Array(elem, len) => {
                let (ptr, _) = self.storage(value.clone());
                if self.layouts.needs_drop(elem) {
                    self.each(&usize_operand(*len), |function, index| {
                        let item = function.pointer_offset(&ptr, &index);
                        let item = function.load(item);
                        function.drop_value(item);
                    });
                }
            }
            ValueType::Struct(name) => {
                for (index, field) in self.layouts.structs[name].iter().enumerate() {
                    if self.layouts.needs_drop(&field.ty) {
                        let field = self.extract(&value, index, field.ty.clone());
                        self.drop_value(field);
                    }
                }
            }
            ValueType::Tuple(fields) => {
                for (index, ty) in fields.iter().enumerate() {
                    if self.layouts.needs_drop(ty) {
                        let field = self.extract(&value, index, ty.clone());
                        self.drop_value(field);
                    }
                }
            }
            ValueType::Enum(_) | ValueType::Option(_) | ValueType::Result(..) => {
                let variants = self.layouts.variants(&value.ty).unwrap();
                // Constructors zero the inactive payload slots, and moved
                // owned fields are zeroed too. A zero slot owns no allocation.
                for (slot, variant) in variants.iter().enumerate() {
                    for (index, ty) in variant.payload.iter().enumerate() {
                        if self.layouts.needs_drop(ty) {
                            let payload = self.instruction(
                                ty.clone(),
                                format!("extractvalue {}, {}, {index}", value.typed(), slot + 1,),
                            );
                            self.drop_value(payload);
                        }
                    }
                }
            }
            _ => unreachable!("type has a heap destructor"),
        }
    }

    pub(super) fn free(&mut self, ptr: Operand) {
        self.runtime.free = true;
        let raw = self.pointer_cast(ptr, byte_pointer());
        writeln!(self.output, "  call void @free({})", raw.typed()).unwrap();
    }

    pub(super) fn pointer_cast(&mut self, ptr: Operand, ty: ValueType) -> Operand {
        if llvm_type(&ptr.ty) == llvm_type(&ty) {
            Operand::new(ty, ptr.value)
        } else {
            self.instruction(
                ty.clone(),
                format!("bitcast {} to {}", ptr.typed(), llvm_type(&ty)),
            )
        }
    }

    pub(super) fn pointer_offset(&mut self, ptr: &Operand, offset: &Operand) -> Operand {
        self.instruction(
            ptr.ty.clone(),
            format!(
                "getelementptr {}, {}, {}",
                llvm_type(ptr.ty.referent()),
                ptr.typed(),
                offset.typed()
            ),
        )
    }

    pub(super) fn deref_pointer(&mut self, expr: &Expr) -> Operand {
        let value = self.value(expr, false);
        if let ValueType::RawPtr(inner, mutable) = &value.ty {
            Operand::new(
                ValueType::reference((**inner).clone(), *mutable),
                value.value,
            )
        } else if let ValueType::Boxed(inner) = &value.ty {
            self.nonnull(&value);
            Operand::new(ValueType::reference((**inner).clone(), true), value.value)
        } else if let ValueType::Shared(_, inner) = &value.ty {
            self.nonnull(&value);
            let header = Operand::new(
                ValueType::reference(super::library::shared_header(inner), true),
                value.value,
            );
            self.tuple_pointer(header, 2)
        } else {
            value
        }
    }

    pub(super) fn nonnull(&mut self, ptr: &Operand) {
        let missing = self.instruction(ValueType::Bool, format!("icmp eq {}, null", ptr.typed()));
        self.guard(missing);
    }

    pub(super) fn sub(&mut self, a: &Operand, b: &Operand) -> Operand {
        self.instruction(ValueType::Usize, format!("sub {}, {}", a.typed(), b.value))
    }

    pub(super) fn cmp(&mut self, pred: &str, a: &Operand, b: &Operand) -> Operand {
        self.instruction(
            ValueType::Bool,
            format!("icmp {pred} {}, {}", a.typed(), b.value),
        )
    }

    pub(super) fn branch_if(&mut self, condition: &Operand, yes: &str, no: &str) {
        writeln!(
            self.output,
            "  br {}, label %{yes}, label %{no}",
            condition.typed()
        )
        .unwrap();
    }

    pub(super) fn jump(&mut self, to: &str) {
        writeln!(self.output, "  br label %{to}",).unwrap();
    }

    pub(super) fn label(&mut self, name: &str) {
        writeln!(self.output, "{name}:").unwrap();
    }

    fn array_data(&mut self, ptr: &Operand, elem: &ValueType) -> Operand {
        let arr = ptr.ty.referent();
        self.instruction(
            ValueType::reference(elem.clone(), true),
            format!(
                "getelementptr {}, {}, i64 0, i64 0",
                llvm_type(arr),
                ptr.typed()
            ),
        )
    }

    pub(super) fn storage(&mut self, value: Operand) -> (Operand, Operand) {
        if let ValueType::Array(elem, len) = value.ty.referent() {
            let (elem, len) = ((**elem).clone(), *len);
            let ptr = if matches!(value.ty, ValueType::Ref { .. }) {
                value
            } else {
                self.slot(value)
            };
            return (self.array_data(&ptr, &elem), usize_operand(len));
        }
        let value = if matches!(value.ty, ValueType::Ref { .. }) {
            self.load(value)
        } else {
            value
        };
        let elem = value.ty.element().cloned().unwrap_or(ValueType::U8);
        let ptr = self.extract(&value, 0, ValueType::reference(elem, true));
        let len = self.extract(&value, 1, ValueType::Usize);
        (ptr, len)
    }

    pub(super) fn index_pointer(&mut self, base: &Expr, index: &Expr) -> Operand {
        let value = self.value(base, false);
        let (data, len) = self.storage(value);
        let index = self.expr(index);
        let outside = self.cmp("uge", &index, &len);
        self.guard(outside);
        self.pointer_offset(&data, &index)
    }

    pub(super) fn bytes(&mut self, bytes: &[u8], array: bool) -> Operand {
        let index = self.runtime.literal(bytes);
        let arr = ValueType::Array(Box::new(ValueType::U8), bytes.len());
        let ptr = Operand::new(ValueType::reference(arr, false), format!("@.bytes.{index}"));
        if array {
            return ptr;
        }
        let data = self.array_data(&ptr, &ValueType::U8);
        self.aggregate(ValueType::Str, &[data, usize_operand(bytes.len())])
    }

    fn repeat(&mut self, value: Operand, count: usize) -> Operand {
        let ty = ValueType::Array(Box::new(value.ty.clone()), count);
        if count == 0 {
            self.drop_value(value);
            return Operand::new(ty, "zeroinitializer");
        }
        let slot = self.allocate(&ty);
        let ptr = self.array_data(&slot, &value.ty);
        self.each(&usize_operand(count), |function, index| {
            let item = function.pointer_offset(&ptr, &index);
            function.store(&item, &value);
        });
        self.load(slot)
    }

    pub(super) fn each(&mut self, len: &Operand, mut body: impl FnMut(&mut Self, Operand)) {
        let id = self.fresh();
        let start = format!("each_start{id}");
        let head = format!("each_head{id}");
        let work = format!("each_work{id}");
        let next = format!("each_next{id}");
        let done = format!("each_done{id}");
        self.jump(&start);
        self.label(&start);
        self.jump(&head);
        self.label(&head);
        let index = self.instruction(
            ValueType::Usize,
            format!("phi i64 [0, %{start}], [%each_inc{id}, %{next}]"),
        );
        let more = self.cmp("ult", &index, len);
        self.branch_if(&more, &work, &done);
        self.label(&work);
        body(self, index.clone());
        self.jump(&next);
        self.label(&next);
        writeln!(self.output, "  %each_inc{id} = add {}, 1", index.typed()).unwrap();
        self.jump(&head);
        self.label(&done);
    }

    fn view(
        &mut self,
        original: Operand,
        start: Option<Operand>,
        end: Option<Operand>,
        mutable: bool,
    ) -> Operand {
        let (data, len) = self.storage(original);
        let elem = data.ty.referent().clone();
        let has_range = start.is_some() || end.is_some();
        let start = start.unwrap_or_else(|| usize_operand(0));
        let end = end.unwrap_or_else(|| len.clone());
        let (data, len) = if has_range {
            let inverted = self.cmp("ugt", &start, &end);
            let outside = self.cmp("ugt", &end, &len);
            let invalid = self.instruction(
                ValueType::Bool,
                format!("or {}, {}", inverted.typed(), outside.value),
            );
            self.guard(invalid);
            (self.pointer_offset(&data, &start), self.sub(&end, &start))
        } else {
            (data, len)
        };
        self.aggregate(ValueType::Slice(Box::new(elem), mutable), &[data, len])
    }

    pub(super) fn allocation_size(&mut self, ty: &ValueType) -> Operand {
        let size = self.instruction(
            ValueType::Usize,
            format!(
                "ptrtoint {0}* getelementptr ({0}, {0}* null, i64 1) to i64",
                llvm_type(ty),
            ),
        );
        let zero = self.cmp("eq", &size, &usize_operand(0));
        self.instruction(
            ValueType::Usize,
            format!("select {}, i64 1, {}", zero.typed(), size.typed()),
        )
    }

    pub(super) fn box_new(&mut self, value: Operand) -> Operand {
        self.runtime.malloc = true;
        let size = self.allocation_size(&value.ty);
        let raw = self.instruction(
            byte_pointer(),
            format!("call i8* @malloc({})", size.typed()),
        );
        self.nonnull(&raw);
        let ptr = self.pointer_cast(raw, ValueType::reference(value.ty.clone(), true));
        self.store(&ptr, &value);
        Operand::new(ValueType::Boxed(Box::new(value.ty)), ptr.value)
    }

    pub(super) fn reserve(
        &mut self,
        ptr: &Operand,
        capacity: &Operand,
        needed: &Operand,
    ) -> (Operand, Operand) {
        self.runtime.realloc = true;
        let id = self.fresh();
        let kept = format!("reserve_kept{id}");
        let grow = format!("reserve_grow{id}");
        let grown = format!("reserve_grown{id}");
        let join = format!("reserve_join{id}");
        let need_growth = self.cmp("ugt", needed, capacity);
        self.branch_if(&need_growth, &grow, &kept);
        self.label(&kept);
        self.jump(&join);
        self.label(&grow);
        // Existing capacities are <= isize::MAX, so doubling is representable
        // in u64. Check the selected capacity in bytes before calling libc.
        let twice = self.instruction(ValueType::Usize, format!("shl {}, 1", capacity.typed()));
        let more = self.cmp("ugt", &twice, needed);
        let new_cap = self.instruction(
            ValueType::Usize,
            format!(
                "select {}, {}, {}",
                more.typed(),
                twice.typed(),
                needed.typed()
            ),
        );
        let size = self.allocation_size(ptr.ty.referent());
        let limit = self.instruction(
            ValueType::Usize,
            format!("udiv i64 {}, {}", i64::MAX, size.value),
        );
        let overflow = self.cmp("ugt", &new_cap, &limit);
        self.guard(overflow);
        let bytes = self.instruction(
            ValueType::Usize,
            format!("mul {}, {}", new_cap.typed(), size.value),
        );
        let raw = self.pointer_cast(ptr.clone(), byte_pointer());
        let raw = self.instruction(
            byte_pointer(),
            format!("call i8* @realloc({}, {})", raw.typed(), bytes.typed()),
        );
        self.nonnull(&raw);
        let new_ptr = self.pointer_cast(raw, ptr.ty.clone());
        self.jump(&grown);
        self.label(&grown);
        self.jump(&join);
        self.label(&join);
        (
            self.instruction(
                ptr.ty.clone(),
                format!(
                    "phi {} [{}, %{kept}], [{}, %{grown}]",
                    llvm_type(&ptr.ty),
                    ptr.value,
                    new_ptr.value
                ),
            ),
            self.instruction(
                ValueType::Usize,
                format!(
                    "phi i64 [{}, %{kept}], [{}, %{grown}]",
                    capacity.value, new_cap.value
                ),
            ),
        )
    }

    pub(super) fn push(&mut self, owner: Operand, value: Operand, string: bool) {
        let state = self.load(owner.clone());
        let element = if string {
            ValueType::U8
        } else {
            value.ty.clone()
        };
        let old_ptr = self.extract(&state, 0, ValueType::reference(element, true));
        let size = self.extract(&state, 1, ValueType::Usize);
        let cap = self.extract(&state, 2, ValueType::Usize);
        let additional = if string {
            self.extract(&value, 1, ValueType::Usize)
        } else {
            usize_operand(1)
        };
        let needed = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", size.typed(), additional.value),
        );
        let overflow = self.cmp("ult", &needed, &size);
        self.guard(overflow);
        let (ptr, cap) = self.reserve(&old_ptr, &cap, &needed);
        let place = self.pointer_offset(&ptr, &size);
        if string {
            self.runtime.memcpy = true;
            let source = self.extract(&value, 0, byte_pointer());
            let id = self.fresh();
            let copy = format!("copy{id}");
            let done = format!("copy_done{id}");
            let nonempty = self.cmp("ne", &additional, &usize_operand(0));
            self.branch_if(&nonempty, &copy, &done);
            self.label(&copy);
            writeln!(
                self.output,
                "  call i8* @memcpy({}, {}, {})",
                place.typed(),
                source.typed(),
                additional.typed()
            )
            .unwrap();
            self.jump(&done);
            self.label(&done);
        } else {
            self.store(&place, &value);
        }
        let state = self.aggregate(state.ty, &[ptr, needed, cap]);
        self.store(&owner, &state);
    }

    fn pop(&mut self, owner: Operand) -> Operand {
        let state = self.load(owner.clone());
        let elem = state.ty.element().unwrap().clone();
        let option = ValueType::Option(Box::new(elem.clone()));
        let len = self.extract(&state, 1, ValueType::Usize);
        let empty = self.cmp("eq", &len, &usize_operand(0));
        let id = self.fresh();
        let none = format!("pop_none{id}");
        let some = format!("pop_some{id}");
        let join = format!("pop_join{id}");
        self.branch_if(&empty, &none, &some);
        self.label(&none);
        let absent = self.variant(option.clone(), 1, &[]);
        self.jump(&join);
        self.label(&some);
        let len = self.sub(&len, &usize_operand(1));
        let updated = self.instruction(
            state.ty.clone(),
            format!("insertvalue {}, {}, 1", state.typed(), len.typed()),
        );
        self.store(&owner, &updated);
        let ptr = self.extract(&state, 0, ValueType::reference(elem, true));
        let item = self.pointer_offset(&ptr, &len);
        let item = self.load(item);
        let present = self.variant(option.clone(), 0, &[item]);
        self.jump(&join);
        self.label(&join);
        self.instruction(
            option.clone(),
            format!(
                "phi {} [{}, %{none}], [{}, %{some}]",
                llvm_type(&option),
                absent.value,
                present.value
            ),
        )
    }

    pub(super) fn collection(
        &mut self,
        op: &CollectionOp,
        args: &[Expr],
        consume: bool,
    ) -> Operand {
        use CollectionOp::*;
        if matches!(op, Index | TakeIndex) {
            let ptr = self.index_pointer(&args[0], &args[1]);
            return self.read_slot(ptr, consume || *op == TakeIndex);
        }
        let values = args
            .iter()
            .enumerate()
            .map(|(index, arg)| self.value(arg, !op.reads_operand(index)))
            .collect::<Vec<_>>();
        match op {
            CloneValue => self.clone_value(values[0].clone()),
            Equal => self.equal_value(values[0].clone(), values[1].clone()),
            Array(elem) => self.aggregate(
                ValueType::Array(Box::new(elem.clone()), values.len()),
                &values,
            ),
            Repeat(n) => self.repeat(values[0].clone(), *n),
            ArrayRef(mutable) => {
                let mut pointer = self.slot(values[0].clone());
                if self.layouts.needs_drop(&values[0].ty) {
                    self.cleanups.push(pointer.clone());
                }
                pointer.ty = ValueType::reference(values[0].ty.clone(), *mutable);
                pointer
            }
            Bytes(value, array) => self.bytes(value, *array),
            StaticRef(name, value) => {
                self.runtime.record_static(name, value);
                Operand::new(ValueType::reference(value.ty(), false), static_symbol(name))
            }

            StaticAddress(name, ty) => {
                self.runtime.static_imports.insert(name.clone(), ty.clone());
                Operand::new(ValueType::reference(ty.clone(), false), static_symbol(name))
            }

            Len => match values[0].ty.referent() {
                ValueType::Array(_, len) => usize_operand(*len),
                ValueType::Table(..) => self.table_storage(values[0].clone()).1,
                _ => self.storage(values[0].clone()).1,
            },
            View {
                mutable,
                start,
                end,
            } => self.view(
                values[0].clone(),
                start.then(|| values[1].clone()),
                end.then(|| values[1 + usize::from(*start)].clone()),
                *mutable,
            ),
            AsStr => {
                let (ptr, len) = self.storage(values[0].clone());
                self.aggregate(ValueType::Str, &[ptr, len])
            }
            BoxNew => self.box_new(values[0].clone()),
            VecNew(elem) => Operand::new(ValueType::Vec(Box::new(elem.clone())), "zeroinitializer"),
            StringNew => Operand::new(ValueType::String, "zeroinitializer"),
            Push | PushStr => {
                self.push(values[0].clone(), values[1].clone(), matches!(op, PushStr));
                Operand::unit()
            }
            Pop => self.pop(values[0].clone()),
            Drop => {
                self.drop_value(values[0].clone());
                Operand::unit()
            }
            Library(op) => self.library(op, values),
            Numeric(op) => self.numeric(*op, &values),
            Index | TakeIndex => unreachable!("index handled as a place"),
        }
    }
}

impl Function<'_> {
    fn clone_value(&mut self, value: Operand) -> Operand {
        if !self.layouts.needs_drop(&value.ty) {
            return value;
        }
        match value.ty.clone() {
            ValueType::Dyn(crate::types::DynKind::Arc, _) => {
                self.retain_dyn(&value);
                value
            }
            ValueType::Shared(crate::types::SharedKind::Arc, _) => {
                self.retain_shared(&value);
                value
            }
            ValueType::Boxed(element) => {
                self.nonnull(&value);
                let original = self.load(Operand::new(
                    ValueType::reference(*element, true),
                    value.value,
                ));
                let cloned = self.clone_value(original);
                self.box_new(cloned)
            }
            ValueType::Vec(_)
            | ValueType::String
            | ValueType::FormatArgs
            | ValueType::PathBuf
            | ValueType::OsString => {
                let ty = value.ty.clone();
                let (source, len) = self.storage(value);
                let empty = Operand::new(source.ty.clone(), "null");
                let (target, cap) = self.reserve(&empty, &usize_operand(0), &len);
                self.clone_sequence(&source, &target, &len);
                self.aggregate(ty, &[target, len, cap])
            }
            ValueType::Array(element, _) => {
                let ty = value.ty.clone();
                let (source, len) = self.storage(value);
                let slot = self.allocate(&ty);
                let target = self.array_data(&slot, &element);
                self.clone_sequence(&source, &target, &len);
                self.load(slot)
            }
            ty @ (ValueType::Struct(_) | ValueType::Tuple(_)) => {
                let fields = self.aggregate_fields(&ty);
                let fields = fields
                    .into_iter()
                    .enumerate()
                    .map(|(index, ty)| {
                        let field = self.extract(&value, index, ty);
                        self.clone_value(field)
                    })
                    .collect::<Vec<_>>();
                self.aggregate(ty, &fields)
            }
            ty => {
                let slot = self.allocate(&ty);
                let tag = self.extract(&value, 0, ValueType::I32);
                self.each_variant(&ty, &tag, |function, index, fields| {
                    let payload = fields
                        .iter()
                        .enumerate()
                        .map(|(field, ty)| {
                            let operand = function.variant_field(&value, index, field, ty.clone());
                            function.clone_value(operand)
                        })
                        .collect::<Vec<_>>();
                    let cloned = function.variant(ty.clone(), index, &payload);
                    function.store(&slot, &cloned);
                });
                self.load(slot)
            }
        }
    }

    fn clone_sequence(&mut self, source: &Operand, target: &Operand, len: &Operand) {
        self.each(len, |function, index| {
            let from = function.pointer_offset(source, &index);
            let to = function.pointer_offset(target, &index);
            let item = function.load(from);
            let item = function.clone_value(item);
            function.store(&to, &item);
        });
    }

    pub(super) fn equal_value(&mut self, left: Operand, right: Operand) -> Operand {
        match left.ty.clone() {
            ValueType::Unit => Operand::new(ValueType::Bool, "true"),
            ValueType::F32 | ValueType::F64 => {
                self.float_binary(crate::types::IntOp::Eq, left, right)
            }
            ValueType::Ref { .. } => {
                let left = self.load(left);
                let right = self.load(right);
                self.equal_value(left, right)
            }
            ValueType::Boxed(element) => {
                self.nonnull(&left);
                self.nonnull(&right);
                let ptr = ValueType::reference(*element, true);
                let left = self.load(Operand::new(ptr.clone(), left.value));
                let right = self.load(Operand::new(ptr, right.value));
                self.equal_value(left, right)
            }
            ValueType::Array(..)
            | ValueType::Vec(_)
            | ValueType::String
            | ValueType::Slice(..)
            | ValueType::Str => {
                let (left, len) = self.storage(left);
                let (right, other_len) = self.storage(right);
                let same_len = self.cmp("eq", &len, &other_len);
                self.equal_when(same_len, |function, result| {
                    function.each(&len, |function, index| {
                        let left = function.pointer_offset(&left, &index);
                        let right = function.pointer_offset(&right, &index);
                        let left = function.load(left);
                        let right = function.load(right);
                        let equal = function.equal_value(left, right);
                        let previous = function.load(result.clone());
                        let equal = function.both(&previous, &equal);
                        function.store(result, &equal);
                    });
                })
            }
            ty @ (ValueType::Struct(_) | ValueType::Tuple(_)) => {
                let mut equal = Operand::new(ValueType::Bool, "true");
                for (index, ty) in self.aggregate_fields(&ty).into_iter().enumerate() {
                    let a = self.extract(&left, index, ty.clone());
                    let b = self.extract(&right, index, ty);
                    let field = self.equal_value(a, b);
                    equal = self.both(&equal, &field);
                }
                equal
            }
            ty @ (ValueType::Enum(_)
            | ValueType::Option(_)
            | ValueType::Result(..)
            | ValueType::Ordering
            | ValueType::IoErrorKind) => {
                let tag = self.extract(&left, 0, ValueType::I32);
                let other_tag = self.extract(&right, 0, ValueType::I32);
                let same_tag = self.cmp("eq", &tag, &other_tag);
                self.equal_when(same_tag, |function, result| {
                    function.each_variant(&ty, &tag, |function, index, fields| {
                        let mut equal = Operand::new(ValueType::Bool, "true");
                        for (field, ty) in fields.iter().enumerate() {
                            let a = function.variant_field(&left, index, field, ty.clone());
                            let b = function.variant_field(&right, index, field, ty.clone());
                            let item = function.equal_value(a, b);
                            equal = function.both(&equal, &item);
                        }
                        function.store(result, &equal);
                    });
                })
            }
            _ => self.cmp("eq", &left, &right),
        }
    }

    pub(super) fn aggregate_fields(&self, ty: &ValueType) -> Vec<ValueType> {
        match ty {
            ValueType::Struct(name) => self.layouts.structs[name]
                .iter()
                .map(|field| field.ty.clone())
                .collect(),
            ValueType::Tuple(fields) => fields.clone(),
            _ => unreachable!("validated aggregate"),
        }
    }

    fn both(&mut self, a: &Operand, b: &Operand) -> Operand {
        self.instruction(ValueType::Bool, format!("and {}, {}", a.typed(), b.value))
    }

    fn equal_when(
        &mut self,
        condition: Operand,
        body: impl FnOnce(&mut Self, &Operand),
    ) -> Operand {
        let slot = self.slot(condition.clone());
        let id = self.fresh();
        let work = format!("equal_work{id}");
        let done = format!("equal_done{id}");
        self.branch_if(&condition, &work, &done);
        self.label(&work);
        body(self, &slot);
        self.jump(&done);
        self.label(&done);
        self.load(slot)
    }

    pub(super) fn variant_field(
        &mut self,
        value: &Operand,
        index: usize,
        field: usize,
        ty: ValueType,
    ) -> Operand {
        self.instruction(
            ty,
            format!("extractvalue {}, {}, {field}", value.typed(), index + 1),
        )
    }

    pub(super) fn each_variant(
        &mut self,
        ty: &ValueType,
        tag: &Operand,
        mut body: impl FnMut(&mut Self, usize, &[ValueType]),
    ) {
        let id = self.fresh();
        let invalid = format!("variant_invalid{id}");
        let done = format!("variant_done{id}");
        let variants = self.layouts.variants(ty).unwrap().into_owned();
        writeln!(self.output, "  switch {}, label %{invalid} [", tag.typed()).unwrap();
        for index in 0..variants.len() {
            writeln!(self.output, "    i32 {index}, label %variant_{id}_{index}").unwrap();
        }
        writeln!(self.output, "  ]\n{invalid}:\n  unreachable").unwrap();
        for (index, variant) in variants.iter().enumerate() {
            self.label(&format!("variant_{id}_{index}"));
            body(self, index, &variant.payload);
            self.jump(&done);
        }
        self.label(&done);
    }
}
