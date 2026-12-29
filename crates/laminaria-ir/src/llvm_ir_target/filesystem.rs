use super::collections::{byte_pointer, usize_operand};
use super::*;
use crate::types::{IoOp, IO_ERROR_KINDS, IO_INVALID_PATH, IO_WRITE_ZERO};

pub(super) const DECLARATIONS: &str = "
declare i32 @open(i8*, i32, ...)
declare i32 @close(i32)
declare i32 @unlink(i8*)
declare i64 @read(i32, i8*, i64)
declare i64 @write(i32, i8*, i64)
declare i8* @memchr(i8*, i32, i64)
declare i32* @__errno_location()
";

fn i32_value(n: i32) -> Operand {
    Operand::new(ValueType::I32, n.to_string())
}

fn error(n: i64) -> Operand {
    Operand::new(ValueType::IoError, n.to_string())
}

impl Function<'_> {
    pub(super) fn filesystem(&mut self, operation: IoOp, args: &[Operand]) -> Operand {
        use IoOp::*;
        let first = args[0].clone();
        match operation {
            PathView => self.byte_view(first, ValueType::Path),
            PathOwned => {
                if matches!(first.ty, ValueType::String | ValueType::PathBuf) {
                    Operand::new(ValueType::PathBuf, first.value)
                } else {
                    let out = self.empty_owner(ValueType::PathBuf);
                    let text = self.byte_view(first, ValueType::Str);
                    self.push(out.clone(), text, true);
                    self.load(out)
                }
            }
            PathJoin => self.path_join(first, args[1].clone()),
            PathToStr => {
                let text = self.byte_view(first, ValueType::Str);
                self.variant(ValueType::option(ValueType::Str), 0, &[text])
            }
            FileOpen { create } => {
                self.with_path(first, ValueType::File, Some(create), |function, fd| {
                    let file =
                        function.instruction(ValueType::File, format!("add {}, 1", fd.typed()));
                    function.variant(IoOp::result(ValueType::File), 0, &[file])
                })
            }
            Remove => self.with_path(first, ValueType::Unit, None, |function, _| {
                function.variant(IoOp::result(ValueType::Unit), 0, &[Operand::unit()])
            }),
            Read => {
                let ty = ValueType::Vec(Box::new(ValueType::U8));
                self.with_path(first, ty.clone(), Some(false), |function, fd| {
                    let buffer = function.empty_owner(ty.clone());
                    let (_, code) = function.read_all(&fd, &buffer);
                    function.close_fd(&fd);
                    let data = function.load(buffer);
                    function.io_result(data, code, true)
                })
            }
            Write => {
                let bytes = args[1].clone();
                let result = self.with_path(first, ValueType::Unit, Some(true), |function, fd| {
                    let code = function.write_all(&fd, bytes.clone());
                    function.close_fd(&fd);
                    function.io_result(Operand::unit(), code, false)
                });
                self.drop_value(bytes);
                result
            }
            FileRead => {
                let file = self.load(first);
                let fd = self.file_fd(&file);
                let (count, code) = self.read_all(&fd, &args[1]);
                self.io_result(count, code, false)
            }
            FileWrite => {
                let file = self.load(first);
                let fd = self.file_fd(&file);
                let code = self.write_all(&fd, args[1].clone());
                self.drop_value(args[1].clone());
                self.io_result(Operand::unit(), code, false)
            }
            ErrorFromCode => {
                self.instruction(ValueType::IoError, format!("sext {} to i64", first.typed()))
            }
            ErrorCode => {
                let code = self.read_scalar(first);
                let target = ValueType::option(ValueType::I32);
                let raw =
                    self.instruction(ValueType::I32, format!("trunc {} to i32", code.typed()));
                let absent = self.cmp("sge", &code, &error(IO_INVALID_PATH));
                let some = self.variant(target.clone(), 0, &[raw]);
                let none = self.variant(target.clone(), 1, &[]);
                self.select(&absent, &none, &some)
            }
            ErrorKind => {
                let code = self.read_scalar(first);
                let mut kind = i32_value(0);
                for (index, &(name, codes)) in IO_ERROR_KINDS.iter().enumerate() {
                    let synthetic = match name {
                        "WriteZero" => Some(IO_WRITE_ZERO),
                        "InvalidInput" => Some(IO_INVALID_PATH),
                        _ => None,
                    };
                    for value in codes.iter().copied().map(i64::from).chain(synthetic) {
                        let matches = self.cmp("eq", &code, &error(value));
                        kind = self.select(&matches, &i32_value(index as i32), &kind);
                    }
                }
                self.aggregate(ValueType::IoErrorKind, &[kind])
            }
        }
    }

    fn read_scalar(&mut self, value: Operand) -> Operand {
        if matches!(value.ty, ValueType::Ref { .. }) {
            self.load(value)
        } else {
            value
        }
    }

    fn byte_view(&mut self, value: Operand, ty: ValueType) -> Operand {
        let (data, len) = self.storage(value);
        self.aggregate(ty, &[data, len])
    }

    fn empty_owner(&mut self, ty: ValueType) -> Operand {
        self.slot(Operand::new(ty, "zeroinitializer"))
    }

    fn edge_byte(&mut self, data: &Operand, len: &Operand, last: bool) -> Operand {
        let id = self.fresh();
        let read = format!("path_read{id}");
        let empty = format!("path_empty{id}");
        let done = format!("path_edge{id}");
        let nonempty = self.cmp("ne", len, &usize_operand(0));
        self.branch_if(&nonempty, &read, &empty);
        self.label(&read);
        let offset = if last {
            self.instruction(ValueType::Usize, format!("sub {}, 1", len.typed()))
        } else {
            usize_operand(0)
        };
        let byte = self.pointer_offset(data, &offset);
        let byte = self.load(byte);
        self.jump(&done);
        self.label(&empty);
        self.jump(&done);
        self.label(&done);
        self.instruction(
            ValueType::U8,
            format!("phi i8 [{}, %{read}], [0, %{empty}]", byte.value),
        )
    }

    fn path_join(&mut self, base: Operand, tail: Operand) -> Operand {
        let out = self.empty_owner(ValueType::PathBuf);
        let (data, len) = self.storage(tail.clone());
        let first = self.edge_byte(&data, &len, false);
        let slash = Operand::new(ValueType::U8, b'/'.to_string());
        let absolute = self.cmp("eq", &first, &slash);
        let id = self.fresh();
        let relative = format!("path_relative{id}");
        let separator = format!("path_separator{id}");
        let append = format!("path_append{id}");
        self.branch_if(&absolute, &append, &relative);
        self.label(&relative);
        let (data, len) = self.storage(base);
        let last = self.edge_byte(&data, &len, true);
        let text = self.aggregate(ValueType::Str, &[data, len.clone()]);
        self.push(out.clone(), text, true);
        let nonempty = self.cmp("ne", &len, &usize_operand(0));
        let has_no_slash = self.cmp("ne", &last, &slash);
        let needs_slash = self.instruction(
            ValueType::Bool,
            format!("and {}, {}", nonempty.typed(), has_no_slash.value),
        );
        self.branch_if(&needs_slash, &separator, &append);
        self.label(&separator);
        let slash = self.bytes(b"/", false);
        self.push(out.clone(), slash, true);
        self.jump(&append);
        self.label(&append);
        let text = self.byte_view(tail.clone(), ValueType::Str);
        self.push(out.clone(), text, true);
        self.drop_value(tail);
        self.load(out)
    }

    fn with_path(
        &mut self,
        path: Operand,
        payload: ValueType,
        open: Option<bool>,
        success: impl FnOnce(&mut Self, Operand) -> Operand,
    ) -> Operand {
        self.runtime.fs = true;
        let c_string = self.empty_owner(ValueType::String);
        let (data, len) = self.storage(path.clone());
        let view = self.aggregate(ValueType::Str, &[data, len.clone()]);
        self.push(c_string.clone(), view, true);
        let nul = self.bytes(b"\0", false);
        self.push(c_string.clone(), nul, true);
        self.drop_value(path);
        let c_string = self.load(c_string);
        let (data, _) = self.storage(c_string.clone());
        let nul_in_path = self.instruction(
            byte_pointer(),
            format!("call i8* @memchr({}, i32 0, {})", data.typed(), len.typed()),
        );
        let invalid = self.instruction(
            ValueType::Bool,
            format!("icmp ne {}, null", nul_in_path.typed()),
        );
        let ty = IoOp::result(payload);
        let result = self.allocate(&ty);
        let id = self.fresh();
        let bad_path = format!("io_bad_path{id}");
        let invoke = format!("io_path_call{id}");
        let failure = format!("io_path_failure{id}");
        let passed = format!("io_path_success{id}");
        let done = format!("io_path_done{id}");
        self.branch_if(&invalid, &bad_path, &invoke);
        self.label(&bad_path);
        let residual = self.variant(ty.clone(), 1, &[error(IO_INVALID_PATH)]);
        self.store(&result, &residual);
        self.jump(&done);
        self.label(&invoke);
        let call = match open {
            // Linux O_CLOEXEC, and O_WRONLY|O_CREAT|O_TRUNC when creating.
            Some(create) => format!(
                "call i32 (i8*, i32, ...) @open({}, i32 {}, i32 438)",
                data.typed(),
                if create { 0o2001101 } else { 0o2000000 }
            ),
            None => format!("call i32 @unlink({})", data.typed()),
        };
        let status = self.instruction(ValueType::I32, call);
        let failed = self.cmp("slt", &status, &i32_value(0));
        self.branch_if(&failed, &failure, &passed);
        self.label(&failure);
        let code = self.errno();
        if open.is_some() {
            let report = format!("io_path_report{id}");
            let interrupted = self.cmp("eq", &code, &error(4));
            self.branch_if(&interrupted, &invoke, &report);
            self.label(&report);
        }
        let residual = self.variant(ty, 1, &[code]);
        self.store(&result, &residual);
        self.jump(&done);
        self.label(&passed);
        let value = success(self, status);
        self.store(&result, &value);
        self.jump(&done);
        self.label(&done);
        self.drop_value(c_string);
        self.load(result)
    }

    fn errno(&mut self) -> Operand {
        let pointer = self.instruction(
            ValueType::reference(ValueType::I32, false),
            "call i32* @__errno_location()".into(),
        );
        let code = self.load(pointer);
        self.instruction(ValueType::IoError, format!("sext {} to i64", code.typed()))
    }

    fn file_fd(&mut self, file: &Operand) -> Operand {
        self.instruction(ValueType::I32, format!("sub {}, 1", file.typed()))
    }

    fn close_fd(&mut self, fd: &Operand) {
        self.runtime.fs = true;
        writeln!(self.output, "  call i32 @close({})", fd.typed()).unwrap();
    }

    pub(super) fn close_file(&mut self, file: Operand) {
        let id = self.fresh();
        let close = format!("io_close{id}");
        let done = format!("io_close_done{id}");
        let open = self.instruction(ValueType::Bool, format!("icmp ne {}, 0", file.typed()));
        self.branch_if(&open, &close, &done);
        self.label(&close);
        let fd = self.file_fd(&file);
        self.close_fd(&fd);
        self.jump(&done);
        self.label(&done);
    }

    fn io_result(&mut self, value: Operand, code: Operand, drop_on_error: bool) -> Operand {
        let ty = IoOp::result(value.ty.clone());
        let result = self.allocate(&ty);
        let id = self.fresh();
        let good = format!("io_ok{id}");
        let bad = format!("io_err{id}");
        let done = format!("io_done{id}");
        let success = self.cmp("eq", &code, &error(0));
        self.branch_if(&success, &good, &bad);
        self.label(&good);
        let success = self.variant(ty.clone(), 0, std::slice::from_ref(&value));
        self.store(&result, &success);
        self.jump(&done);
        self.label(&bad);
        if drop_on_error {
            self.drop_value(value);
        }
        let failure = self.variant(ty, 1, &[code]);
        self.store(&result, &failure);
        self.jump(&done);
        self.label(&done);
        self.load(result)
    }

    fn read_all(&mut self, fd: &Operand, out: &Operand) -> (Operand, Operand) {
        self.runtime.fs = true;
        let array_ty = ValueType::Array(Box::new(ValueType::U8), 4096);
        let array = self.allocate(&array_ty);
        let data = self.pointer_cast(array, byte_pointer());
        let initial = self.load(out.clone());
        let initial_len = self.extract(&initial, 1, ValueType::Usize);
        let error_slot = self.slot(error(0));
        let id = self.fresh();
        let read = format!("io_read{id}");
        let failed = format!("io_read_failed{id}");
        let progress = format!("io_read_progress{id}");
        let append = format!("io_read_append{id}");
        let done = format!("io_read_done{id}");
        self.jump(&read);
        self.label(&read);
        let size = self.instruction(
            ValueType::Isize,
            format!("call i64 @read({}, {}, i64 4096)", fd.typed(), data.typed()),
        );
        let negative = self.cmp("slt", &size, &Operand::new(ValueType::Isize, "0"));
        self.branch_if(&negative, &failed, &progress);
        self.label(&failed);
        let code = self.errno();
        self.store(&error_slot, &code);
        let retry = self.cmp("eq", &code, &error(4));
        self.branch_if(&retry, &read, &done);
        self.label(&progress);
        self.store(&error_slot, &error(0));
        let more = self.cmp("ne", &size, &Operand::new(ValueType::Isize, "0"));
        self.branch_if(&more, &append, &done);
        self.label(&append);
        let chunk = self.aggregate(
            ValueType::Str,
            &[data, Operand::new(ValueType::Usize, size.value)],
        );
        self.push(out.clone(), chunk, true);
        self.jump(&read);
        self.label(&done);
        let state = self.load(out.clone());
        let len = self.extract(&state, 1, ValueType::Usize);
        let count = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), initial_len.value),
        );
        (count, self.load(error_slot))
    }

    fn write_all(&mut self, fd: &Operand, bytes: Operand) -> Operand {
        self.runtime.fs = true;
        let (data, len) = self.storage(bytes);
        let offset = self.slot(usize_operand(0));
        let error_slot = self.slot(error(0));
        let id = self.fresh();
        let head = format!("io_write_head{id}");
        let write = format!("io_write{id}");
        let failed = format!("io_write_failed{id}");
        let progress = format!("io_write_progress{id}");
        let stalled = format!("io_write_stalled{id}");
        let advance = format!("io_write_advance{id}");
        let done = format!("io_write_done{id}");
        self.jump(&head);
        self.label(&head);
        let pos = self.load(offset.clone());
        let complete = self.cmp("eq", &pos, &len);
        self.branch_if(&complete, &done, &write);
        self.label(&write);
        let bytes = self.pointer_offset(&data, &pos);
        let remaining = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), pos.value),
        );
        let count = self.instruction(
            ValueType::Isize,
            format!(
                "call i64 @write({}, {}, {})",
                fd.typed(),
                bytes.typed(),
                remaining.typed()
            ),
        );
        let zero = Operand::new(ValueType::Isize, "0");
        let negative = self.cmp("slt", &count, &zero);
        self.branch_if(&negative, &failed, &progress);
        self.label(&failed);
        let code = self.errno();
        let interrupted = self.cmp("eq", &code, &error(4));
        let settled = self.select(&interrupted, &error(0), &code);
        self.store(&error_slot, &settled);
        self.branch_if(&interrupted, &head, &done);
        self.label(&progress);
        let empty = self.cmp("eq", &count, &zero);
        self.branch_if(&empty, &stalled, &advance);
        self.label(&stalled);
        self.store(&error_slot, &error(IO_WRITE_ZERO));
        self.jump(&done);
        self.label(&advance);
        let pos = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", pos.typed(), count.value),
        );
        self.store(&offset, &pos);
        self.jump(&head);
        self.label(&done);
        self.load(error_slot)
    }

    pub(super) fn format_text(&mut self, fragments: &[String], values: &[Operand]) -> Operand {
        let out = self.empty_owner(ValueType::String);
        let first = self.bytes(fragments[0].as_bytes(), false);
        self.push(out.clone(), first, true);
        for (value, fragment) in values.iter().zip(&fragments[1..]) {
            let read = self.read_scalar(value.clone());
            let text = match &read.ty {
                ValueType::Bool => {
                    let yes = self.bytes(b"true", false);
                    let no = self.bytes(b"false", false);
                    self.select(&read, &yes, &no)
                }
                ValueType::Str | ValueType::String => self.byte_view(read, ValueType::Str),
                ValueType::Char => self.utf8_char(read),
                _ => self.decimal(read),
            };
            self.push(out.clone(), text, true);
            self.drop_value(value.clone());
            let fragment = self.bytes(fragment.as_bytes(), false);
            self.push(out.clone(), fragment, true);
        }
        self.load(out)
    }

    fn decimal(&mut self, value: Operand) -> Operand {
        let width = value.ty.integer().unwrap();
        let work = if width.bits() == 128 {
            ValueType::U128
        } else {
            ValueType::U64
        };
        let sign = if width.signed() {
            let zero = Operand::new(value.ty.clone(), "0");
            self.cmp("slt", &value, &zero)
        } else {
            Operand::new(ValueType::Bool, "false")
        };
        let integer = self.cast(value, work.clone());
        let negative = self.instruction(
            work.clone(),
            format!("sub {} 0, {}", llvm_type(&work), integer.value),
        );
        let magnitude = self.select(&sign, &negative, &integer);
        let magnitude = self.slot(magnitude);
        let digits = self.allocate(&ValueType::Array(Box::new(ValueType::U8), 40));
        let digits = self.pointer_cast(digits, byte_pointer());
        let start = self.slot(usize_operand(40));
        let id = self.fresh();
        let head = format!("decimal{id}");
        let sign_test = format!("decimal_sign_test{id}");
        let sign_write = format!("decimal_sign{id}");
        let done = format!("decimal_done{id}");
        self.jump(&head);
        self.label(&head);
        let current = self.load(magnitude.clone());
        let digit = self.instruction(work.clone(), format!("urem {}, 10", current.typed()));
        let digit = self.cast(digit, ValueType::U8);
        let digit = self.instruction(ValueType::U8, format!("add {}, 48", digit.typed()));
        self.prepend_byte(&digits, &start, &digit);
        let quotient = self.instruction(work.clone(), format!("udiv {}, 10", current.typed()));
        self.store(&magnitude, &quotient);
        let more = self.cmp("ne", &quotient, &Operand::new(work, "0"));
        self.branch_if(&more, &head, &sign_test);
        self.label(&sign_test);
        self.branch_if(&sign, &sign_write, &done);
        self.label(&sign_write);
        self.prepend_byte(&digits, &start, &Operand::new(ValueType::U8, "45"));
        self.jump(&done);
        self.label(&done);
        let offset = self.load(start);
        let data = self.pointer_offset(&digits, &offset);
        let len = self.instruction(ValueType::Usize, format!("sub i64 40, {}", offset.value));
        self.aggregate(ValueType::Str, &[data, len])
    }

    fn utf8_char(&mut self, value: Operand) -> Operand {
        let code = Operand::new(ValueType::I32, value.value);
        let len1 = self.cmp("ult", &code, &i32_value(0x80));
        let len2 = self.cmp("ult", &code, &i32_value(0x800));
        let len3 = self.cmp("ult", &code, &i32_value(0x10000));
        let length = self.select(&len3, &usize_operand(3), &usize_operand(4));
        let length = self.select(&len2, &usize_operand(2), &length);
        let length = self.select(&len1, &usize_operand(1), &length);
        let bytes = self.allocate(&ValueType::Array(Box::new(ValueType::U8), 4));
        let bytes = self.pointer_cast(bytes, byte_pointer());
        for (index, (shift, tag, short)) in [
            (18, 0xf0, None),
            (12, 0xe0, Some(len3)),
            (6, 0xc0, Some(len2)),
            (0, 0, Some(len1)),
        ]
        .into_iter()
        .enumerate()
        {
            let part = self.instruction(ValueType::I32, format!("lshr {}, {shift}", code.typed()));
            let ascii = self.cast(part, ValueType::U8);
            let head = self.instruction(ValueType::U8, format!("or {}, {tag}", ascii.typed()));
            let byte = if let Some(short) = short {
                let part = self.instruction(ValueType::U8, format!("and {}, 63", ascii.typed()));
                let tail = self.instruction(ValueType::U8, format!("or {}, 128", part.typed()));
                self.select(&short, &head, &tail)
            } else {
                head
            };
            let ptr = self.pointer_offset(&bytes, &usize_operand(index));
            self.store(&ptr, &byte);
        }
        let start = self.instruction(ValueType::Usize, format!("sub i64 4, {}", length.value));
        let data = self.pointer_offset(&bytes, &start);
        self.aggregate(ValueType::Str, &[data, length])
    }

    fn prepend_byte(&mut self, data: &Operand, start: &Operand, byte: &Operand) {
        let offset = self.load(start.clone());
        let offset = self.instruction(ValueType::Usize, format!("sub {}, 1", offset.typed()));
        self.store(start, &offset);
        let ptr = self.pointer_offset(data, &offset);
        self.store(&ptr, byte);
    }
}
