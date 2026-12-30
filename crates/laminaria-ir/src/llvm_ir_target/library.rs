use super::collections::{byte_pointer, usize_operand};
use super::*;
use crate::types::{
    CellOp, LibraryOp, SharedKind, TableKind, TableOp, TABLE_HASH_FACTOR, TABLE_HASH_SEED,
};

pub(super) fn shared_header(inner: &ValueType) -> ValueType {
    ValueType::Tuple(vec![ValueType::Usize, ValueType::Isize, inner.clone()])
}

fn i32_operand(value: i32) -> Operand {
    Operand::new(ValueType::I32, value.to_string())
}

impl Function<'_> {
    pub(super) fn library(&mut self, op: &LibraryOp, values: Vec<Operand>) -> Operand {
        use LibraryOp::*;
        match op {
            X86Feature(feature) => self.x86_feature(*feature),
            Pointer(op) => self.raw_pointer(op, &values),
            ForeignCall(function) => self.foreign_call(function, &values),
            Io(operation) => self.filesystem(*operation, &values),
            Trap(ty) => {
                self.trap();
                Operand::new(ty.clone(), "poison")
            }
            WriteText => {
                let owner = values[0].clone();
                let value = values[1].clone();
                let text = if value.ty == ValueType::Str {
                    value
                } else {
                    let data = self.extract(&value, 0, byte_pointer());
                    let len = self.extract(&value, 1, ValueType::Usize);
                    self.aggregate(ValueType::Str, &[data, len])
                };
                self.push(owner.clone(), text, true);
                self.drop_value(values[1].clone());
                let ty = if *owner.ty.referent() == ValueType::String {
                    ValueType::Result(Box::new(ValueType::Unit), Box::new(ValueType::Unit))
                } else {
                    crate::types::IoOp::result(ValueType::Unit)
                };
                self.variant(ty, 0, &[Operand::unit()])
            }
            FormatHex(spec) => self.format_hex(*spec, values[0].clone()),
            Format(fragments) => self.format_text(fragments, &values),
            MakeFormatArgs => Operand::new(ValueType::FormatArgs, &values[0].value),
            FormatArgsIntoString => Operand::new(ValueType::String, &values[0].value),
            DynUpcast {
                kind,
                trait_id,
                methods,
            } => self.dyn_upcast(*kind, trait_id, methods, values[0].clone()),
            DynBorrow(mutable) => self.dyn_borrow(*mutable, values[0].clone()),
            DynCall {
                slot, signature, ..
            } => self.dyn_call(*slot, signature, &values),
            TableNew(ty) => Operand::new(ty.clone(), "zeroinitializer"),
            Table(op) => self.table(*op, &values),
            SharedNew(kind) => self.new_shared(*kind, values[0].clone()),
            Lock(guard, inner) => self.lock_shared(*guard, inner, values[0].clone()),
            Cell(operation) => self.cell(operation, &values),
            EnumTag => {
                let value = self.load(values[0].clone());
                self.extract(&value, 0, ValueType::I32)
            }
            EnumField(index, field) => {
                let value = self.load(values[0].clone());
                let tag = self.extract(&value, 0, ValueType::I32);
                let wrong = self.cmp("ne", &tag, &i32_operand(*index as i32));
                self.guard(wrong);
                let ty = self.layouts.variants(&value.ty).unwrap()[*index].payload[*field].clone();
                self.instruction(
                    ValueType::reference(ty, false),
                    format!(
                        "getelementptr inbounds {}, {}, i32 0, i32 {}, i32 {field}",
                        llvm_type(&value.ty),
                        values[0].typed(),
                        index + 1
                    ),
                )
            }
            StringFromUtf8 => self.string_from_utf8(values[0].clone()),
            CharFromCode => {
                let code = &values[0];
                let max = self.cmp("ugt", code, &Operand::new(ValueType::U32, "1114111"));
                let offset =
                    self.instruction(ValueType::U32, format!("sub {}, 55296", code.typed()));
                let surrogate = self.cmp("ult", &offset, &Operand::new(ValueType::U32, "2048"));
                let invalid = self.instruction(
                    ValueType::Bool,
                    format!("or {}, {}", max.typed(), surrogate.value),
                );
                let ty = ValueType::Result(Box::new(ValueType::Char), Box::new(ValueType::Unit));
                let value = self.variant(
                    ty.clone(),
                    0,
                    &[Operand::new(ValueType::Char, code.value.clone())],
                );
                let error = self.variant(ty, 1, &[Operand::unit()]);
                self.select(&invalid, &error, &value)
            }
            QuoteDebug => self.quote_debug(values[0].clone()),
            Compare | PartialCompare => {
                let order = self.compare(values[0].clone(), values[1].clone());
                let tag = self.instruction(ValueType::I32, format!("add {}, 1", order.typed()));
                let ordered = self.instruction(
                    ValueType::Ordering,
                    format!(
                        "insertvalue {} zeroinitializer, {}, 0",
                        llvm_type(&ValueType::Ordering),
                        tag.typed()
                    ),
                );
                if matches!(op, Compare) {
                    return ordered;
                }
                let ty = ValueType::option(ValueType::Ordering);
                let some = self.variant(ty.clone(), 0, &[ordered]);
                let none = self.variant(ty, 1, &[]);
                let unordered = self.cmp("eq", &order, &i32_operand(2));
                self.select(&unordered, &none, &some)
            }
            CompareTest(test) => {
                use crate::types::IntOp::*;
                let order = self.compare(values[0].clone(), values[1].clone());
                let (predicate, bound) = match test {
                    Lt => ("eq", -1),
                    Le => ("sle", 0),
                    Gt => ("eq", 1),
                    Ge => ("ult", 2),
                    _ => unreachable!("validated comparison predicate"),
                };
                self.cmp(predicate, &order, &i32_operand(bound))
            }
            MinMax { max } => self.min_max(*max, values[0].clone(), values[1].clone()),
            Swap => {
                let first = self.load(values[0].clone());
                let second = self.load(values[1].clone());
                self.store(&values[0], &second);
                self.store(&values[1], &first);
                Operand::unit()
            }
            Replace => {
                let old = self.load(values[0].clone());
                self.store(&values[0], &values[1]);
                old
            }
            Unwrap => {
                let value = &values[0];
                let tag = self.extract(value, 0, ValueType::I32);
                let invalid = self.cmp("ne", &tag, &i32_operand(0));
                self.guard(invalid);
                let ty = self.layouts.variants(&value.ty).unwrap()[0].payload[0].clone();
                self.variant_field(value, 0, 0, ty)
            }
            IsSuccess(success) => {
                let tag = self.extract(&values[0], 0, ValueType::I32);
                self.cmp(if *success { "eq" } else { "ne" }, &tag, &i32_operand(0))
            }
        }
    }

    fn cpuid(&mut self, leaf: u32) -> Operand {
        self.instruction(
            ValueType::Tuple(vec![ValueType::U32; 4]),
            format!(r#"call {{ i32, i32, i32, i32 }} asm "cpuid", "={{eax}},={{ebx}},={{ecx}},={{edx}},{{eax}},{{ecx}},~{{flags}}"(i32 {leaf}, i32 0)"#),
        )
    }

    fn x86_feature(&mut self, feature: crate::x86_features::X86Feature) -> Operand {
        let (leaf, register, mask, state) = feature.requirements();
        let maximum = self.cpuid(0);
        let maximum = self.extract(&maximum, 0, ValueType::U32);
        let queried = self.cpuid(leaf);
        let bits = self.extract(&queried, register, ValueType::U32);
        let supported = self.instruction(
            ValueType::Bool,
            format!("icmp uge {}, {leaf}", maximum.typed()),
        );
        let bit = self.instruction(ValueType::U32, format!("and {}, {mask}", bits.typed()));
        let present = self.instruction(ValueType::Bool, format!("icmp ne {}, 0", bit.typed()));
        let usable = self.instruction(
            ValueType::Bool,
            format!("and {}, {}", supported.typed(), present.value),
        );
        if state == 0 {
            return usable;
        }

        let leaf_one = if leaf == 1 { queried } else { self.cpuid(1) };
        let flags = self.extract(&leaf_one, 2, ValueType::U32);
        let mask = crate::x86_features::OSXSAVE;
        let flags = self.instruction(ValueType::U32, format!("and {}, {mask}", flags.typed()));
        let osxsave = self.instruction(ValueType::Bool, format!("icmp ne {}, 0", flags.typed()));
        let check = self.instruction(
            ValueType::Bool,
            format!("and {}, {}", usable.typed(), osxsave.value),
        );
        let result = self.slot(Operand::new(ValueType::Bool, "false"));
        let id = self.fresh();
        let os = format!("feature_os{id}");
        let done = format!("feature_done{id}");
        self.branch_if(&check, &os, &done);
        self.label(&os);
        let xcr0 = self.instruction(
            ValueType::Tuple(vec![ValueType::U32; 2]),
            r#"call { i32, i32 } asm sideeffect "xgetbv", "={eax},={edx},{ecx},~{flags}"(i32 0)"#
                .into(),
        );
        let xcr0 = self.extract(&xcr0, 0, ValueType::U32);
        let enabled = self.instruction(ValueType::U32, format!("and {}, {state}", xcr0.typed()));
        let enabled = self.instruction(
            ValueType::Bool,
            format!("icmp eq {}, {state}", enabled.typed()),
        );
        self.store(&result, &enabled);
        self.jump(&done);
        self.label(&done);
        self.load(result)
    }

    pub(super) fn table_storage(&mut self, value: Operand) -> (Operand, Operand) {
        let value = if matches!(value.ty, ValueType::Ref { .. }) {
            self.load(value)
        } else {
            value
        };
        self.storage(Operand::new(
            ValueType::Vec(Box::new(value.ty.table_entry())),
            value.value,
        ))
    }

    /// Lower bound over the ordered keys or fingerprints, followed by
    /// an equality scan within a single fingerprint's collision range.
    fn table_lookup(
        &mut self,
        data: &Operand,
        len: &Operand,
        key: &Operand,
        hash: Option<&Operand>,
    ) -> (Operand, Operand) {
        let low = self.slot(usize_operand(0));
        let high = self.slot(len.clone());
        let id = self.fresh();
        let head = format!("table_bound{id}");
        let check = format!("table_check{id}");
        let scan = format!("table_scan{id}");
        let probe = format!("table_probe{id}");
        let candidate = format!("table_candidate{id}");
        let advance = format!("table_next{id}");
        let done = format!("table_end{id}");
        self.jump(&head);
        self.label(&head);
        let lo = self.load(low.clone());
        let hi = self.load(high.clone());
        let more = self.cmp("ult", &lo, &hi);
        self.branch_if(&more, &check, &scan);
        self.label(&check);
        let width = self.sub(&hi, &lo);
        let half = self.instruction(ValueType::Usize, format!("lshr {}, 1", width.typed()));
        let mid = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", lo.typed(), half.value),
        );
        let entry = self.pointer_offset(data, &mid);
        let less = if let Some(hash) = hash {
            let stored = self.tuple_pointer(entry, 2);
            let stored = self.load(stored);
            self.cmp("ult", &stored, hash)
        } else {
            let stored = self.tuple_pointer(entry, 0);
            let stored = self.load(stored);
            let order = self.compare(stored, key.clone());
            self.cmp("slt", &order, &i32_operand(0))
        };
        let next = self.instruction(ValueType::Usize, format!("add {}, 1", mid.typed()));
        let lo = self.select(&less, &next, &lo);
        let hi = self.select(&less, &hi, &mid);
        self.store(&low, &lo);
        self.store(&high, &hi);
        self.jump(&head);

        self.label(&scan);
        let at = self.load(low.clone());
        let within = self.cmp("ult", &at, len);
        self.branch_if(&within, &probe, &done);
        self.label(&probe);
        let entry = self.pointer_offset(data, &at);
        if let Some(hash) = hash {
            let stored_hash = self.tuple_pointer(entry.clone(), 2);
            let stored_hash = self.load(stored_hash);
            let same_hash = self.cmp("eq", &stored_hash, hash);
            self.branch_if(&same_hash, &candidate, &done);
            self.label(&candidate);
        }
        let stored = self.tuple_pointer(entry, 0);
        let stored = self.load(stored);
        let equal = self.equal_value(stored, key.clone());
        let found = format!("table_match{id}");
        if hash.is_some() {
            self.branch_if(&equal, &found, &advance);
            self.label(&advance);
            let next = self.instruction(ValueType::Usize, format!("add {}, 1", at.typed()));
            self.store(&low, &next);
            self.jump(&scan);
        } else {
            self.branch_if(&equal, &found, &done);
        }
        let join = format!("table_lookup_join{id}");
        self.label(&found);
        self.jump(&join);
        self.label(&done);
        self.jump(&join);
        self.label(&join);
        let hit = self.instruction(
            ValueType::Bool,
            format!("phi i1 [true, %{found}], [false, %{done}]"),
        );
        (self.load(low), hit)
    }

    fn move_entries(
        &mut self,
        data: &Operand,
        later: &Operand,
        earlier: &Operand,
        count: &Operand,
        right: bool,
    ) {
        let target = self.pointer_offset(data, if right { later } else { earlier });
        let source = self.pointer_offset(data, if right { earlier } else { later });
        let target = self.pointer_cast(target, byte_pointer());
        let source = self.pointer_cast(source, byte_pointer());
        let end = self.pointer_offset(&Operand::new(data.ty.clone(), "null"), count);
        let size = self.instruction(ValueType::Usize, format!("ptrtoint {} to i64", end.typed()));
        self.runtime.memmove = true;
        writeln!(
            self.output,
            "  call i8* @memmove({}, {}, {})",
            target.typed(),
            source.typed(),
            size.typed()
        )
        .unwrap();
    }

    fn table(&mut self, op: TableOp, args: &[Operand]) -> Operand {
        let owner = &args[0];
        let state = self.load(owner.clone());
        let ValueType::Table(kind, key_ty, item_ty) = state.ty.clone() else {
            unreachable!()
        };
        let set = matches!(kind, TableKind::HashSet);
        let entry_ty = state.ty.table_entry();
        let data = self.extract(&state, 0, ValueType::reference(entry_ty.clone(), true));
        let len = self.extract(&state, 1, ValueType::Usize);
        let key = if op == TableOp::Insert {
            args[1].clone()
        } else {
            self.load(args[1].clone())
        };
        debug_assert_eq!(key.ty, *key_ty);
        let hash = (kind != TableKind::BTreeMap).then(|| {
            self.hash_value(
                key.clone(),
                Operand::new(ValueType::U64, TABLE_HASH_SEED.to_string()),
            )
        });
        let (index, found) = self.table_lookup(&data, &len, &key, hash.as_ref());
        if op == TableOp::Contains {
            return found;
        }
        let item = args.get(2).cloned().unwrap_or_else(Operand::unit);
        let payload = if op == TableOp::Get {
            ValueType::reference((*item_ty).clone(), false)
        } else {
            (*item_ty).clone()
        };
        let result = if set {
            ValueType::Bool
        } else {
            ValueType::option(payload.clone())
        };
        let slot = self.allocate(&result);
        let id = self.fresh();
        let present = format!("table_present{id}");
        let absent = format!("table_absent{id}");
        let done = format!("table_done{id}");
        self.branch_if(&found, &present, &absent);
        self.label(&present);
        let entry = self.pointer_offset(&data, &index);
        let value_place = self.tuple_pointer(entry.clone(), 1);
        let previous = match op {
            TableOp::Get => Operand::new(payload, value_place.value),
            TableOp::Insert => {
                let previous = self.load(value_place.clone());
                self.store(&value_place, &item);
                self.drop_value(key.clone());
                previous
            }
            TableOp::Remove => {
                let previous = self.load(value_place);
                let dropped_key = self.tuple_pointer(entry, 0);
                let dropped_key = self.load(dropped_key);
                self.drop_value(dropped_key);
                let next = self.instruction(ValueType::Usize, format!("add {}, 1", index.typed()));
                let remaining = self.sub(&len, &next);
                self.move_entries(&data, &next, &index, &remaining, false);
                let new_len = self.sub(&len, &usize_operand(1));
                let updated = self.instruction(
                    state.ty.clone(),
                    format!("insertvalue {}, {}, 1", state.typed(), new_len.typed()),
                );
                self.store(owner, &updated);
                previous
            }
            TableOp::Contains => unreachable!(),
        };
        let hit = if set {
            Operand::new(
                ValueType::Bool,
                if op == TableOp::Insert {
                    "false"
                } else {
                    "true"
                },
            )
        } else {
            self.variant(result.clone(), 0, &[previous])
        };
        self.store(&slot, &hit);
        self.jump(&done);
        self.label(&absent);
        if op == TableOp::Insert {
            let needed = self.instruction(ValueType::Usize, format!("add {}, 1", len.typed()));
            let overflow = self.cmp("ult", &needed, &len);
            self.guard(overflow);
            let cap = self.extract(&state, 2, ValueType::Usize);
            let (data, cap) = self.reserve(&data, &cap, &needed);
            let next = self.instruction(ValueType::Usize, format!("add {}, 1", index.typed()));
            let remaining = self.sub(&len, &index);
            self.move_entries(&data, &next, &index, &remaining, true);
            let place = self.pointer_offset(&data, &index);
            let mut fields = vec![key, item];
            fields.extend(hash);
            let entry = self.aggregate(entry_ty, &fields);
            self.store(&place, &entry);
            let updated = self.aggregate(state.ty, &[data, needed, cap]);
            self.store(owner, &updated);
        }
        let miss = if set {
            Operand::new(
                ValueType::Bool,
                if op == TableOp::Insert {
                    "true"
                } else {
                    "false"
                },
            )
        } else {
            self.variant(result, 1, &[])
        };
        self.store(&slot, &miss);
        self.jump(&done);
        self.label(&done);
        self.load(slot)
    }

    fn new_shared(&mut self, kind: SharedKind, value: Operand) -> Operand {
        let inner = value.ty.clone();
        let header = self.aggregate(
            shared_header(&inner),
            &[usize_operand(1), Operand::new(ValueType::Isize, "0"), value],
        );
        let owner = self.box_new(header);
        Operand::new(ValueType::Shared(kind, Box::new(inner)), owner.value)
    }

    fn shared_pointer(owner: &Operand) -> Operand {
        let ValueType::Shared(_, inner) = &owner.ty else {
            unreachable!()
        };
        Operand::new(
            ValueType::reference(shared_header(inner), true),
            &owner.value,
        )
    }

    pub(super) fn retain_shared(&mut self, owner: &Operand) {
        self.nonnull(owner);
        let count = self.tuple_pointer(Self::shared_pointer(owner), 0);
        let previous = self.instruction(
            ValueType::Usize,
            format!("atomicrmw add {}, i64 1 monotonic", count.typed()),
        );
        let overflow = self.cmp("uge", &previous, &usize_operand(isize::MAX as usize));
        self.guard(overflow);
    }

    fn lock_shared(&mut self, guard: SharedKind, inner: &ValueType, receiver: Operand) -> Operand {
        let owner = self.load(receiver);
        self.nonnull(&owner);
        let lock = self.tuple_pointer(Self::shared_pointer(&owner), 1);
        let id = self.fresh();
        let retry = format!("lock_retry{id}");
        let attempt = format!("lock_try{id}");
        let acquired = format!("lock_held{id}");
        self.jump(&retry);
        self.label(&retry);
        let state = self.instruction(
            ValueType::Isize,
            format!("load atomic i64, {} monotonic, align 8", lock.typed()),
        );
        let read = guard == SharedKind::ReadGuard;
        let ready = if read {
            self.cmp(
                "ult",
                &state,
                &Operand::new(ValueType::Isize, isize::MAX.to_string()),
            )
        } else {
            self.cmp("eq", &state, &Operand::new(ValueType::Isize, "0"))
        };
        self.branch_if(&ready, &attempt, &retry);
        self.label(&attempt);
        let next = if read {
            self.instruction(ValueType::Isize, format!("add {}, 1", state.typed()))
        } else {
            Operand::new(ValueType::Isize, "-1")
        };
        let exchange = self.instruction(
            ValueType::Tuple(vec![ValueType::Isize, ValueType::Bool]),
            format!(
                "cmpxchg {}, {}, {} acquire monotonic",
                lock.typed(),
                state.typed(),
                next.typed()
            ),
        );
        let success = self.extract(&exchange, 1, ValueType::Bool);
        self.branch_if(&success, &acquired, &retry);
        self.label(&acquired);
        self.retain_shared(&owner);
        let ty = ValueType::Shared(guard, Box::new(inner.clone()));
        let result = ValueType::Result(Box::new(ty.clone()), Box::new(ValueType::Unit));
        self.variant(result, 0, &[Operand::new(ty, owner.value)])
    }

    fn cell(&mut self, operation: &CellOp, args: &[Operand]) -> Operand {
        let owner = if *operation == CellOp::IntoInner {
            args[0].clone()
        } else {
            self.load(args[0].clone())
        };
        self.nonnull(&owner);
        let header = Self::shared_pointer(&owner);
        let payload = self.tuple_pointer(header.clone(), 2);
        match operation {
            CellOp::Get => self.load(payload),
            CellOp::Replace { return_old } => {
                let old = self.load(payload.clone());
                self.store(&payload, &args[1]);
                if *return_old {
                    old
                } else {
                    self.drop_value(old);
                    Operand::unit()
                }
            }
            CellOp::AsPtr(pointee) => Operand::new(
                ValueType::RawPtr(Box::new(pointee.clone()), true),
                payload.value,
            ),
            CellOp::Borrow { mutable } => {
                let lock = self.tuple_pointer(header, 1);
                let state = self.load(lock.clone());
                let (invalid, next) = if *mutable {
                    let busy = self.cmp("ne", &state, &Operand::new(ValueType::Isize, "0"));
                    (busy, Operand::new(ValueType::Isize, "-1"))
                } else {
                    let invalid = self.cmp(
                        "uge",
                        &state,
                        &Operand::new(ValueType::Isize, isize::MAX.to_string()),
                    );
                    let next =
                        self.instruction(ValueType::Isize, format!("add {}, 1", state.typed()));
                    (invalid, next)
                };
                self.guard(invalid);
                self.store(&lock, &next);
                self.retain_shared(&owner);
                Operand::new(
                    ValueType::Shared(
                        CellOp::borrow_kind(*mutable),
                        Box::new(payload.ty.referent().clone()),
                    ),
                    owner.value,
                )
            }
            CellOp::IntoInner => {
                let count = self.tuple_pointer(header.clone(), 0);
                let count = self.load(count);
                let aliased = self.cmp("ne", &count, &usize_operand(1));
                self.guard(aliased);
                let value = self.load(payload);
                self.free(header);
                value
            }
        }
    }

    pub(super) fn drop_shared(&mut self, owner: Operand, kind: SharedKind) {
        let id = self.fresh();
        let active = format!("shared_active{id}");
        let destroy = format!("shared_destroy{id}");
        let done = format!("shared_done{id}");
        let live = self.instruction(ValueType::Bool, format!("icmp ne {}, null", owner.typed()));
        self.branch_if(&live, &active, &done);
        self.label(&active);
        let header = Self::shared_pointer(&owner);
        if kind.lock_owner().is_some() {
            let lock = self.tuple_pointer(header.clone(), 1);
            if kind.is_read_guard() {
                self.instruction(
                    ValueType::Isize,
                    format!("atomicrmw sub {}, i64 1 release", lock.typed()),
                );
            } else {
                writeln!(
                    self.output,
                    "  store atomic i64 0, {} release, align 8",
                    lock.typed()
                )
                .unwrap();
            }
        }
        let count = self.tuple_pointer(header.clone(), 0);
        let previous = self.instruction(
            ValueType::Usize,
            format!("atomicrmw sub {}, i64 1 acq_rel", count.typed()),
        );
        let last = self.cmp("eq", &previous, &usize_operand(1));
        self.branch_if(&last, &destroy, &done);
        self.label(&destroy);
        let payload = self.tuple_pointer(header.clone(), 2);
        if self.layouts.needs_drop(payload.ty.referent()) {
            let value = self.load(payload);
            self.drop_value(value);
        }
        self.free(header);
        self.jump(&done);
        self.label(&done);
    }

    fn hash_mix(&mut self, hash: Operand, bits: &Operand) -> Operand {
        let combined = self.instruction(
            ValueType::U64,
            format!("xor {}, {}", hash.typed(), bits.value),
        );
        self.instruction(
            ValueType::U64,
            format!("mul {}, {TABLE_HASH_FACTOR}", combined.typed()),
        )
    }

    fn hash_value(&mut self, value: Operand, mut hash: Operand) -> Operand {
        match value.ty.clone() {
            ValueType::Unit => hash,
            ValueType::Ref { .. } | ValueType::Boxed(_) => {
                let ptr = Operand::new(
                    ValueType::reference(value.ty.deref_target().unwrap().0.clone(), false),
                    value.value,
                );
                let value = self.load(ptr);
                self.hash_value(value, hash)
            }
            ValueType::Array(..)
            | ValueType::Vec(_)
            | ValueType::String
            | ValueType::Slice(..)
            | ValueType::Str => {
                let (data, len) = self.storage(value);
                let hash = self.hash_mix(hash, &len);
                let state = self.slot(hash);
                self.each(&len, |this, index| {
                    let ptr = this.pointer_offset(&data, &index);
                    let item = this.load(ptr);
                    let hash = this.load(state.clone());
                    let hash = this.hash_value(item, hash);
                    this.store(&state, &hash);
                });
                self.load(state)
            }
            ty @ (ValueType::Struct(_) | ValueType::Tuple(_)) => {
                for (index, ty) in self.aggregate_fields(&ty).into_iter().enumerate() {
                    let field = self.extract(&value, index, ty);
                    hash = self.hash_value(field, hash);
                }
                hash
            }
            ty @ (ValueType::Enum(_)
            | ValueType::Option(_)
            | ValueType::Result(..)
            | ValueType::Ordering
            | ValueType::IoErrorKind) => {
                let tag = self.extract(&value, 0, ValueType::I32);
                hash = self.hash_value(tag.clone(), hash);
                let state = self.slot(hash.clone());
                self.each_variant(&ty, &tag, |this, index, fields| {
                    let mut hash = hash.clone();
                    for (field, ty) in fields.iter().enumerate() {
                        let value = this.variant_field(&value, index, field, ty.clone());
                        hash = this.hash_value(value, hash);
                    }
                    this.store(&state, &hash);
                });
                self.load(state)
            }
            ValueType::I128 | ValueType::U128 => {
                let low =
                    self.instruction(ValueType::U64, format!("trunc {} to i64", value.typed()));
                hash = self.hash_mix(hash, &low);
                let high =
                    self.instruction(value.ty.clone(), format!("lshr {}, 64", value.typed()));
                let high =
                    self.instruction(ValueType::U64, format!("trunc {} to i64", high.typed()));
                self.hash_mix(hash, &high)
            }
            _ => {
                let bits = if llvm_type(&value.ty) == "i64" {
                    value
                } else {
                    self.instruction(ValueType::U64, format!("zext {} to i64", value.typed()))
                };
                self.hash_mix(hash, &bits)
            }
        }
    }

    pub(super) fn select(&mut self, condition: &Operand, yes: &Operand, no: &Operand) -> Operand {
        self.instruction(
            yes.ty.clone(),
            format!(
                "select {}, {}, {}",
                condition.typed(),
                yes.typed(),
                no.typed()
            ),
        )
    }

    fn min_max(&mut self, max: bool, a: Operand, b: Operand) -> Operand {
        let comparison = self.compare(a.clone(), b.clone());
        let take_a = self.cmp(
            if max { "sgt" } else { "sle" },
            &comparison,
            &i32_operand(0),
        );
        if self.layouts.needs_drop(&a.ty) {
            let discarded = self.select(&take_a, &b, &a);
            self.drop_value(discarded);
        }
        self.select(&take_a, &a, &b)
    }

    fn compare_scalars(&mut self, a: &Operand, b: &Operand, signed: bool) -> Operand {
        let less = self.cmp(if signed { "slt" } else { "ult" }, a, b);
        let greater = self.cmp(if signed { "sgt" } else { "ugt" }, a, b);
        let nonnegative = self.select(&greater, &i32_operand(1), &i32_operand(0));
        self.select(&less, &i32_operand(-1), &nonnegative)
    }

    fn compare_fields(&mut self, fields: impl IntoIterator<Item = (Operand, Operand)>) -> Operand {
        let mut order = i32_operand(0);
        for (a, b) in fields {
            let next = self.compare(a, b);
            let tied = self.cmp("eq", &order, &i32_operand(0));
            order = self.select(&tied, &next, &order);
        }
        order
    }

    fn compare(&mut self, a: Operand, b: Operand) -> Operand {
        match a.ty.clone() {
            ValueType::Unit => i32_operand(0),
            ValueType::F32 | ValueType::F64 => {
                let less = self.float_binary(crate::types::IntOp::Lt, a.clone(), b.clone());
                let greater = self.float_binary(crate::types::IntOp::Gt, a.clone(), b.clone());
                let unordered = self.instruction(
                    ValueType::Bool,
                    format!("fcmp uno {}, {}", a.typed(), b.value),
                );
                let positive = self.select(&greater, &i32_operand(1), &i32_operand(0));
                let ordered = self.select(&less, &i32_operand(-1), &positive);
                self.select(&unordered, &i32_operand(2), &ordered)
            }
            ValueType::Ref { .. } | ValueType::Boxed(_) => {
                let a = self.load(Operand::new(
                    ValueType::reference(a.ty.deref_target().unwrap().0.clone(), false),
                    a.value,
                ));
                let b = self.load(Operand::new(
                    ValueType::reference(b.ty.deref_target().unwrap().0.clone(), false),
                    b.value,
                ));
                self.compare(a, b)
            }
            ValueType::Array(..)
            | ValueType::Vec(_)
            | ValueType::String
            | ValueType::Slice(..)
            | ValueType::Str => {
                let (a, a_len) = self.storage(a);
                let (b, b_len) = self.storage(b);
                let shorter = self.cmp("ult", &a_len, &b_len);
                let common = self.select(&shorter, &a_len, &b_len);
                let order = self.slot(i32_operand(0));
                self.each(&common, |this, index| {
                    let left = this.pointer_offset(&a, &index);
                    let right = this.pointer_offset(&b, &index);
                    let left = this.load(left);
                    let right = this.load(right);
                    let next = this.compare(left, right);
                    let previous = this.load(order.clone());
                    let tied = this.cmp("eq", &previous, &i32_operand(0));
                    let result = this.select(&tied, &next, &previous);
                    this.store(&order, &result);
                });
                let order = self.load(order);
                let tied = self.cmp("eq", &order, &i32_operand(0));
                let by_length = self.compare_scalars(&a_len, &b_len, false);
                self.select(&tied, &by_length, &order)
            }
            ty @ (ValueType::Struct(_) | ValueType::Tuple(_)) => {
                let fields = self
                    .aggregate_fields(&ty)
                    .into_iter()
                    .enumerate()
                    .map(|(index, ty)| {
                        (
                            self.extract(&a, index, ty.clone()),
                            self.extract(&b, index, ty),
                        )
                    })
                    .collect::<Vec<_>>();
                self.compare_fields(fields)
            }
            ValueType::Ordering | ValueType::IoErrorKind => {
                let left = self.extract(&a, 0, ValueType::I32);
                let right = self.extract(&b, 0, ValueType::I32);
                self.compare_scalars(&left, &right, false)
            }
            ty @ (ValueType::Enum(_) | ValueType::Option(_) | ValueType::Result(..)) => {
                let left = self.extract(&a, 0, ValueType::I32);
                let right = self.extract(&b, 0, ValueType::I32);
                let by_tag = if matches!(ty, ValueType::Option(_)) {
                    self.compare_scalars(&right, &left, false)
                } else {
                    self.compare_scalars(&left, &right, false)
                };
                let order = self.slot(by_tag);
                let tied = self.cmp("eq", &left, &right);
                let id = self.fresh();
                let work = format!("compare_variant{id}");
                let done = format!("compare_done{id}");
                self.branch_if(&tied, &work, &done);
                self.label(&work);
                self.each_variant(&ty, &left, |this, index, fields| {
                    let fields = fields
                        .iter()
                        .enumerate()
                        .map(|(field, ty)| {
                            (
                                this.variant_field(&a, index, field, ty.clone()),
                                this.variant_field(&b, index, field, ty.clone()),
                            )
                        })
                        .collect::<Vec<_>>();
                    let compared = this.compare_fields(fields);
                    this.store(&order, &compared);
                });
                self.jump(&done);
                self.label(&done);
                self.load(order)
            }
            _ => self.compare_scalars(&a, &b, a.ty.integer().is_some_and(|width| width.signed())),
        }
    }
}
