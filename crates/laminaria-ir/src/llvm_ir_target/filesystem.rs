use super::collections::{byte_pointer, usize_operand};
use super::*;
use crate::types::{
    IoOp, ENV_NOT_PRESENT, ENV_NOT_UNICODE, IO_ERROR_KINDS, IO_INVALID_PATH, IO_WRITE_ZERO,
};

pub(super) const DECLARATIONS: &str = "
declare i32 @open(i8*, i32, ...)
declare i32 @close(i32)
declare i32 @unlink(i8*)
declare i64 @read(i32, i8*, i64)
declare i64 @write(i32, i8*, i64)
declare i8* @memchr(i8*, i32, i64)
declare i8* @getenv(i8*)
declare i64 @strlen(i8*)
declare void @exit(i32) noreturn
declare i32* @__errno_location()
";

// Return the valid prefix length and the number of bytes to replace at the
// first error. A truncated final scalar is replaced as one sequence.
pub(super) const UTF8_VALIDATOR: &str = "
define internal { i64, i64 } @__laminaria$utf8_prefix(i8* %data, i64 %len) {
entry:
  br label %scan
scan:
  %i = phi i64 [ 0, %entry ], [ %next, %advance ]
  %scalar = phi i64 [ 0, %entry ], [ %nextscalar, %advance ]
  %remaining = phi i8 [ 0, %entry ], [ %left, %advance ]
  %lo = phi i8 [ 128, %entry ], [ %nextlo, %advance ]
  %hi = phi i8 [ 191, %entry ], [ %nexthi, %advance ]
  %end = icmp eq i64 %i, %len
  %boundary = icmp eq i8 %remaining, 0
  br i1 %end, label %finish, label %byte
byte:
  %p = getelementptr i8, i8* %data, i64 %i
  %b = load i8, i8* %p
  br i1 %boundary, label %start, label %continuation
start:
  %ascii = icmp ult i8 %b, 128
  %min = icmp uge i8 %b, 194
  %max = icmp ule i8 %b, 244
  %multibyte = and i1 %min, %max
  %valid = or i1 %ascii, %multibyte
  %two = icmp ult i8 %b, 224
  %three = icmp ult i8 %b, 240
  %long = select i1 %three, i8 2, i8 3
  %count = select i1 %two, i8 1, i8 %long
  %startleft = select i1 %ascii, i8 0, i8 %count
  %e0 = icmp eq i8 %b, 224
  %ed = icmp eq i8 %b, 237
  %f0 = icmp eq i8 %b, 240
  %f4 = icmp eq i8 %b, 244
  %base_lo = select i1 %f0, i8 144, i8 128
  %base_hi = select i1 %f4, i8 143, i8 191
  %startlo = select i1 %e0, i8 160, i8 %base_lo
  %starthi = select i1 %ed, i8 159, i8 %base_hi
  br i1 %valid, label %advance, label %invalid
continuation:
  %low_ok = icmp uge i8 %b, %lo
  %high_ok = icmp ule i8 %b, %hi
  %in_range = and i1 %low_ok, %high_ok
  %contleft = sub i8 %remaining, 1
  br i1 %in_range, label %advance, label %invalid
advance:
  %nextscalar = phi i64 [ %i, %start ], [ %scalar, %continuation ]
  %left = phi i8 [ %startleft, %start ], [ %contleft, %continuation ]
  %nextlo = phi i8 [ %startlo, %start ], [ 128, %continuation ]
  %nexthi = phi i8 [ %starthi, %start ], [ 191, %continuation ]
  %next = add i64 %i, 1
  br label %scan
finish:
  %prefix = select i1 %boundary, i64 %len, i64 %scalar
  %trailing = sub i64 %len, %prefix
  %finished_prefix = insertvalue { i64, i64 } poison, i64 %prefix, 0
  %finished = insertvalue { i64, i64 } %finished_prefix, i64 %trailing, 1
  ret { i64, i64 } %finished
invalid:
  %bad_start = phi i64 [ %i, %start ], [ %scalar, %continuation ]
  %resume = phi i64 [ 1, %start ], [ 0, %continuation ]
  %consumed = sub i64 %i, %bad_start
  %bad_len = add i64 %consumed, %resume
  %bad_prefix = insertvalue { i64, i64 } poison, i64 %bad_start, 0
  %bad = insertvalue { i64, i64 } %bad_prefix, i64 %bad_len, 1
  ret { i64, i64 } %bad
}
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
            PathDisplay => {
                let text = self.lossy_utf8(first);
                self.aggregate(ValueType::Struct(IoOp::PATH_DISPLAY.into()), &[text])
            }
            ExitSucceeded => {
                let status = self.read_scalar(first);
                let code = self.extract(&status, 0, ValueType::I32);
                self.cmp("eq", &code, &i32_value(0))
            }
            OsView => self.byte_view(first, ValueType::OsStr),
            OsBytes => self.byte_view(first, ValueType::Slice(Box::new(ValueType::U8), false)),
            PathOwned | OsOwned => {
                let ty = if operation == PathOwned {
                    ValueType::PathBuf
                } else {
                    ValueType::OsString
                };
                if matches!(
                    first.ty,
                    ValueType::String | ValueType::PathBuf | ValueType::OsString
                ) {
                    Operand::new(ty, first.value)
                } else {
                    let out = self.empty_owner(ty);
                    let text = self.byte_view(first, ValueType::Str);
                    self.push(out.clone(), text, true);
                    self.load(out)
                }
            }
            PathJoin => self.path_join(first, args[1].clone()),
            PathToStr => {
                let text = self.byte_view(first, ValueType::Str);
                let (data, len) = self.storage(text.clone());
                let valid = self.valid_utf8(&data, &len);
                let ty = ValueType::option(ValueType::Str);
                let some = self.variant(ty.clone(), 0, &[text]);
                let none = self.variant(ty, 1, &[]);
                self.select(&valid, &some, &none)
            }
            OsLossy => self.lossy_utf8(first),
            OsIntoString => {
                let (data, len) = self.storage(first.clone());
                let valid = self.valid_utf8(&data, &len);
                let ty =
                    ValueType::Result(Box::new(ValueType::String), Box::new(ValueType::OsString));
                let text = Operand::new(ValueType::String, &first.value);
                let ok = self.variant(ty.clone(), 0, &[text]);
                let err = self.variant(ty, 1, &[first]);
                self.select(&valid, &ok, &err)
            }
            EnvVar { os } => self.env_var(first, os),
            CommandNew => {
                let program = self.filesystem(OsOwned, &[first]);
                let arguments = Operand::new(
                    ValueType::Vec(Box::new(ValueType::OsString)),
                    "zeroinitializer",
                );
                self.aggregate(IoOp::command_type(), &[program, arguments])
            }
            CommandArg => {
                let argument = self.filesystem(OsOwned, &[args[1].clone()]);
                let arguments = self.field_pointer(first.clone(), "args");
                self.push(arguments, argument, false);
                first
            }
            CompilerQuery => self.compiler_query(first),
            StrStartsWith => self.text_prefix(first, args[1].clone()),
            StrReplace => self.text_replace(first, args[1].clone(), args[2].clone()),
            StrSplit => {
                let text = self.byte_view(first, ValueType::Str);
                let separator = self.byte_view(args[1].clone(), ValueType::Str);
                self.aggregate(
                    IoOp::split_type(),
                    &[
                        text,
                        separator,
                        Operand::new(ValueType::Bool, "false"),
                        Operand::new(ValueType::Bool, "true"),
                    ],
                )
            }
            SplitNext | SplitNth => {
                let cursor = if matches!(first.ty, ValueType::Ref { .. }) {
                    first
                } else {
                    self.slot(first)
                };
                let skip = args.get(1).cloned().unwrap_or_else(|| usize_operand(0));
                self.text_split_nth(cursor, skip)
            }
            StrFromUtf8 => {
                let (data, len) = self.storage(first);
                let text = self.aggregate(ValueType::Str, &[data.clone(), len.clone()]);
                let valid = self.valid_utf8(&data, &len);
                let ty = IoOp::text_result(ValueType::Str, IoOp::UTF8_ERROR);
                let ok = self.variant(ty.clone(), 0, &[text]);
                let err = self.variant(
                    ty,
                    1,
                    &[Operand::new(
                        ValueType::Struct(IoOp::UTF8_ERROR.into()),
                        "zeroinitializer",
                    )],
                );
                self.select(&valid, &ok, &err)
            }
            ParseU32 => self.text_parse_u32(first),
            Exit => {
                self.runtime.fs = true;
                writeln!(self.output, "  call void @exit({})", first.typed()).unwrap();
                Operand::unit()
            }
            Print { stderr } => {
                self.write_all(&i32_value(if stderr { 2 } else { 1 }), first.clone());
                self.drop_value(first);
                Operand::unit()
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

    fn utf8_prefix(&mut self, data: &Operand, len: &Operand) -> Operand {
        self.runtime.utf8 = true;
        self.instruction(
            ValueType::Tuple(vec![ValueType::Usize, ValueType::Usize]),
            format!(
                "call {{ i64, i64 }} @__laminaria$utf8_prefix({}, {})",
                data.typed(),
                len.typed()
            ),
        )
    }

    fn valid_utf8(&mut self, data: &Operand, len: &Operand) -> Operand {
        let scan = self.utf8_prefix(data, len);
        let invalid = self.extract(&scan, 1, ValueType::Usize);
        self.cmp("eq", &invalid, &usize_operand(0))
    }

    fn lossy_utf8(&mut self, value: Operand) -> Operand {
        let (data, len) = self.storage(value);
        let out = self.empty_owner(ValueType::String);
        let offset = self.slot(usize_operand(0));
        let id = self.fresh();
        let head = format!("lossy_head{id}");
        let scan = format!("lossy_scan{id}");
        let replace = format!("lossy_replace{id}");
        let done = format!("lossy_done{id}");
        self.jump(&head);
        self.label(&head);
        let start = self.load(offset.clone());
        let nonempty = self.cmp("ult", &start, &len);
        self.branch_if(&nonempty, &scan, &done);
        self.label(&scan);
        let rest = self.pointer_offset(&data, &start);
        let remaining = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), start.value),
        );
        let chunk = self.utf8_prefix(&rest, &remaining);
        let prefix = self.extract(&chunk, 0, ValueType::Usize);
        let invalid = self.extract(&chunk, 1, ValueType::Usize);
        let text = self.aggregate(ValueType::Str, &[rest, prefix.clone()]);
        self.push(out.clone(), text, true);
        let has_error = self.cmp("ne", &invalid, &usize_operand(0));
        self.branch_if(&has_error, &replace, &done);
        self.label(&replace);
        let replacement = self.bytes("\u{fffd}".as_bytes(), false);
        self.push(out.clone(), replacement, true);
        let consumed = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", prefix.typed(), invalid.value),
        );
        let next = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", start.typed(), consumed.value),
        );
        self.store(&offset, &next);
        self.jump(&head);
        self.label(&done);
        self.load(out)
    }

    fn c_string(&mut self, value: Operand) -> (Operand, Operand, Operand) {
        let (data, len) = self.storage(value.clone());
        let owned = self.empty_owner(ValueType::String);
        let view = self.aggregate(ValueType::Str, &[data, len.clone()]);
        self.push(owned.clone(), view, true);
        let nul = self.bytes(b"\0", false);
        self.push(owned.clone(), nul, true);
        self.drop_value(value);
        let owned = self.load(owned);
        let (data, _) = self.storage(owned.clone());
        (owned, data, len)
    }

    fn contains_byte(&mut self, data: &Operand, len: &Operand, byte: u8) -> Operand {
        let found = self.instruction(
            byte_pointer(),
            format!(
                "call i8* @memchr({}, i32 {byte}, {})",
                data.typed(),
                len.typed()
            ),
        );
        self.instruction(ValueType::Bool, format!("icmp ne {}, null", found.typed()))
    }

    fn text_prefix(&mut self, text: Operand, pattern: Operand) -> Operand {
        let (data, len) = self.storage(text);
        let (pattern_data, pattern_len) = self.storage(pattern);
        let fits = self.cmp("ule", &pattern_len, &len);
        let prefix_len = self.select(&fits, &pattern_len, &len);
        let prefix = self.aggregate(ValueType::Str, &[data, prefix_len]);
        let pattern = self.aggregate(ValueType::Str, &[pattern_data, pattern_len]);
        self.equal_value(prefix, pattern)
    }

    fn text_at(&mut self, data: &Operand, start: &Operand, len: &Operand) -> Operand {
        let start = self.pointer_offset(data, start);
        self.aggregate(ValueType::Str, &[start, len.clone()])
    }

    // Return the byte offset of the next non-overlapping match, or len on miss.
    fn text_find(&mut self, data: &Operand, len: &Operand, pattern: &Operand) -> Operand {
        let cursor = self.slot(usize_operand(0));
        let id = self.fresh();
        let scan = format!("text_find{id}");
        let test = format!("text_test{id}");
        let advance = format!("text_advance{id}");
        let done = format!("text_found{id}");
        self.jump(&scan);
        self.label(&scan);
        let offset = self.load(cursor.clone());
        let remaining = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), offset.value),
        );
        let in_range = self.cmp("ne", &remaining, &usize_operand(0));
        self.branch_if(&in_range, &test, &done);
        self.label(&test);
        let suffix = self.text_at(data, &offset, &remaining);
        let matches = self.text_prefix(suffix, pattern.clone());
        self.branch_if(&matches, &done, &advance);
        self.label(&advance);
        let next = self.instruction(ValueType::Usize, format!("add {}, 1", offset.typed()));
        self.store(&cursor, &next);
        self.jump(&scan);
        self.label(&done);
        self.load(cursor)
    }

    fn text_replace(&mut self, text: Operand, pattern: Operand, replacement: Operand) -> Operand {
        let text = self.byte_view(text, ValueType::Str);
        let pattern = self.byte_view(pattern, ValueType::Str);
        let replacement = self.byte_view(replacement, ValueType::Str);
        let (data, len) = self.storage(text);
        let (_, pattern_len) = self.storage(pattern.clone());
        let out = self.empty_owner(ValueType::String);
        let id = self.fresh();
        let empty = format!("replace_empty{id}");
        let with_pattern = format!("replace_pattern{id}");
        let scan = format!("replace_scan{id}");
        let append = format!("replace_match{id}");
        let done = format!("replace_done{id}");
        let pattern_empty = self.cmp("eq", &pattern_len, &usize_operand(0));
        self.branch_if(&pattern_empty, &empty, &with_pattern);
        self.label(&empty);
        self.each(&len, |function, index| {
            let byte_ptr = function.pointer_offset(&data, &index);
            let byte = function.load(byte_ptr);
            let hi = function.instruction(ValueType::U8, format!("and {}, 192", byte.typed()));
            let boundary = function.cmp("ne", &hi, &Operand::new(ValueType::U8, "128"));
            let insert = format!("replace_boundary{id}");
            let copy = format!("replace_byte{id}");
            function.branch_if(&boundary, &insert, &copy);
            function.label(&insert);
            function.push(out.clone(), replacement.clone(), true);
            function.jump(&copy);
            function.label(&copy);
            let byte = function.text_at(&data, &index, &usize_operand(1));
            function.push(out.clone(), byte, true);
        });
        self.push(out.clone(), replacement.clone(), true);
        self.jump(&done);
        self.label(&with_pattern);
        let cursor = self.slot(usize_operand(0));
        self.jump(&scan);
        self.label(&scan);
        let offset = self.load(cursor.clone());
        let remaining = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), offset.value),
        );
        let suffix = self.pointer_offset(&data, &offset);
        let prefix_len = self.text_find(&suffix, &remaining, &pattern);
        let prefix = self.text_at(&suffix, &usize_operand(0), &prefix_len);
        self.push(out.clone(), prefix, true);
        let found = self.cmp("ne", &prefix_len, &remaining);
        self.branch_if(&found, &append, &done);
        self.label(&append);
        self.push(out.clone(), replacement, true);
        let match_end = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", prefix_len.typed(), pattern_len.value),
        );
        let next = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", offset.typed(), match_end.value),
        );
        self.store(&cursor, &next);
        self.jump(&scan);
        self.label(&done);
        self.load(out)
    }

    fn text_split_nth(&mut self, cursor: Operand, skip: Operand) -> Operand {
        let rest = self.field_pointer(cursor.clone(), "rest");
        let separator = self.field_pointer(cursor.clone(), "separator");
        let finished = self.field_pointer(cursor.clone(), "done");
        let leading = self.field_pointer(cursor, "leading");
        let separator = self.load(separator);
        let (_, separator_len) = self.storage(separator.clone());
        let count = self.slot(skip);
        let ty = ValueType::option(ValueType::Str);
        let result = self.allocate(&ty);
        let none = self.variant(ty.clone(), 1, &[]);
        self.store(&result, &none);
        let id = self.fresh();
        let scan = format!("split_scan{id}");
        let step = format!("split_step{id}");
        let empty = format!("split_empty{id}");
        let scalar = format!("split_scalar{id}");
        let separated = format!("split_separated{id}");
        let update = format!("split_update{id}");
        let count_down = format!("split_count{id}");
        let take = format!("split_take{id}");
        let done = format!("split_done{id}");
        self.jump(&scan);
        self.label(&scan);
        let already_done = self.load(finished.clone());
        self.branch_if(&already_done, &done, &step);
        self.label(&step);
        let text = self.load(rest.clone());
        let (data, len) = self.storage(text);
        let prefix_len = self.slot(usize_operand(0));
        let consumed = self.slot(usize_operand(0));
        let empty_separator = self.cmp("eq", &separator_len, &usize_operand(0));
        self.branch_if(&empty_separator, &empty, &separated);
        self.label(&empty);
        let is_leading = self.load(leading.clone());
        self.store(&leading, &Operand::new(ValueType::Bool, "false"));
        let no_bytes = self.cmp("eq", &len, &usize_operand(0));
        let at_end = self.select(
            &is_leading,
            &Operand::new(ValueType::Bool, "false"),
            &no_bytes,
        );
        self.store(&finished, &at_end);
        let skip_scalar = self.instruction(
            ValueType::Bool,
            format!("or {}, {}", is_leading.typed(), no_bytes.value),
        );
        self.branch_if(&skip_scalar, &update, &scalar);
        self.label(&scalar);
        let byte = self.load(data.clone());
        let ascii = self.cmp("ult", &byte, &Operand::new(ValueType::U8, "128"));
        let two = self.cmp("ult", &byte, &Operand::new(ValueType::U8, "224"));
        let three = self.cmp("ult", &byte, &Operand::new(ValueType::U8, "240"));
        let wide = self.select(&three, &usize_operand(3), &usize_operand(4));
        let wide = self.select(&two, &usize_operand(2), &wide);
        let width = self.select(&ascii, &usize_operand(1), &wide);
        self.store(&prefix_len, &width);
        self.store(&consumed, &width);
        self.jump(&update);
        self.label(&separated);
        let part = self.text_find(&data, &len, &separator);
        let last = self.cmp("eq", &part, &len);
        self.store(&finished, &last);
        let after = self.instruction(
            ValueType::Usize,
            format!("add {}, {}", part.typed(), separator_len.value),
        );
        let after = self.select(&last, &len, &after);
        self.store(&prefix_len, &part);
        self.store(&consumed, &after);
        self.jump(&update);
        self.label(&update);
        let prefix_len = self.load(prefix_len);
        let consumed = self.load(consumed);
        let remainder_len = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), consumed.value),
        );
        let remainder = self.text_at(&data, &consumed, &remainder_len);
        self.store(&rest, &remainder);
        let left = self.load(count.clone());
        let take_this = self.cmp("eq", &left, &usize_operand(0));
        self.branch_if(&take_this, &take, &count_down);
        self.label(&count_down);
        let left = self.instruction(ValueType::Usize, format!("sub {}, 1", left.typed()));
        self.store(&count, &left);
        self.jump(&scan);
        self.label(&take);
        let value = self.text_at(&data, &usize_operand(0), &prefix_len);
        let some = self.variant(ty, 0, &[value]);
        self.store(&result, &some);
        self.jump(&done);
        self.label(&done);
        self.load(result)
    }

    fn text_parse_u32(&mut self, text: Operand) -> Operand {
        let (data, len) = self.storage(text);
        let first = self.edge_byte(&data, &len, false);
        let plus = self.cmp("eq", &first, &Operand::new(ValueType::U8, "43"));
        let start = self.select(&plus, &usize_operand(1), &usize_operand(0));
        let chars = self.instruction(
            ValueType::Usize,
            format!("sub {}, {}", len.typed(), start.value),
        );
        let has_digits = self.cmp("ne", &chars, &usize_operand(0));
        let valid = self.slot(has_digits);
        let acc = self.slot(usize_operand(0));
        self.each(&chars, |function, index| {
            let offset = function.instruction(
                ValueType::Usize,
                format!("add {}, {}", start.typed(), index.value),
            );
            let ptr = function.pointer_offset(&data, &offset);
            let byte = function.load(ptr);
            let digit = function.instruction(ValueType::U8, format!("sub {}, 48", byte.typed()));
            let decimal = function.cmp("ult", &digit, &Operand::new(ValueType::U8, "10"));
            let digit =
                function.instruction(ValueType::Usize, format!("zext {} to i64", digit.typed()));
            let previous = function.load(acc.clone());
            let times_ten =
                function.instruction(ValueType::Usize, format!("mul {}, 10", previous.typed()));
            let next = function.instruction(
                ValueType::Usize,
                format!("add {}, {}", times_ten.typed(), digit.value),
            );
            let fits = function.cmp("ule", &next, &usize_operand(u32::MAX as usize));
            let okay = function.instruction(
                ValueType::Bool,
                format!("and {}, {}", decimal.typed(), fits.value),
            );
            let previous_valid = function.load(valid.clone());
            let okay = function.instruction(
                ValueType::Bool,
                format!("and {}, {}", okay.typed(), previous_valid.value),
            );
            function.store(&valid, &okay);
            let next = function.select(&okay, &next, &usize_operand(0));
            function.store(&acc, &next);
        });
        let acc = self.load(acc);
        let value = self.instruction(ValueType::U32, format!("trunc {} to i32", acc.typed()));
        let ty = IoOp::text_result(ValueType::U32, IoOp::PARSE_INT_ERROR);
        let ok = self.variant(ty.clone(), 0, &[value]);
        let err = self.variant(
            ty,
            1,
            &[Operand::new(
                ValueType::Struct(IoOp::PARSE_INT_ERROR.into()),
                "zeroinitializer",
            )],
        );
        let valid = self.load(valid);
        self.select(&valid, &ok, &err)
    }

    fn query_environment(&mut self, key: &str) -> (Operand, Operand) {
        self.runtime.fs = true;
        let mut key = key.as_bytes().to_vec();
        key.push(0);
        let key = self.bytes(&key, false);
        let (key, _) = self.storage(key);
        let found = self.instruction(byte_pointer(), format!("call i8* @getenv({})", key.typed()));
        let present = self.instruction(ValueType::Bool, format!("icmp ne {}, null", found.typed()));
        let empty = self.bytes(&[0], false);
        let (empty, _) = self.storage(empty);
        let data = self.select(&present, &found, &empty);
        let len = self.instruction(
            ValueType::Usize,
            format!("call i64 @strlen({})", data.typed()),
        );
        (present, self.aggregate(ValueType::Str, &[data, len]))
    }

    fn compiler_query(&mut self, command: Operand) -> Operand {
        use crate::compiler_query::{ENABLE_ENV, PROGRAM, QUERIES, TARGET_ENV};

        let ty = IoOp::query_result();
        let result = self.allocate(&ty);
        let denied = self.variant(ty.clone(), 1, &[error(13)]);
        self.store(&result, &denied);
        let program = self.bytes(PROGRAM.as_bytes(), false);
        let supplied = self.field_pointer(command.clone(), "program");
        let supplied = self.byte_view(supplied, ValueType::Str);
        let arguments = self.field_pointer(command, "args");
        let (argv, argc) = self.storage(arguments);
        let is_query = self.equal_value(supplied, program);
        let (enabled, _) = self.query_environment(ENABLE_ENV);
        let accepted = self.instruction(
            ValueType::Bool,
            format!("and {}, {}", is_query.typed(), enabled.value),
        );
        let id = self.fresh();
        let dispatch = format!("query_dispatch{id}");
        let done = format!("query_done{id}");
        self.branch_if(&accepted, &dispatch, &done);
        self.label(&dispatch);

        for (index, query) in QUERIES.iter().enumerate() {
            let check = format!("query_check{id}_{index}");
            let reply = format!("query_reply{id}_{index}");
            let copy = format!("query_copy{id}_{index}");
            let next = format!("query_next{id}_{index}");
            let arity = self.cmp("eq", &argc, &usize_operand(query.args.len()));
            self.branch_if(&arity, &check, &next);
            self.label(&check);
            let mut condition = Operand::new(ValueType::Bool, "true");
            for (position, expected) in query.args.iter().enumerate() {
                let expected = if expected.is_empty() {
                    self.query_environment(TARGET_ENV).1
                } else {
                    self.bytes(expected.as_bytes(), false)
                };
                let actual = self.pointer_offset(&argv, &usize_operand(position));
                let actual = self.byte_view(actual, ValueType::Str);
                let same = self.equal_value(actual, expected);
                condition = self.instruction(
                    ValueType::Bool,
                    format!("and {}, {}", condition.typed(), same.value),
                );
            }
            self.branch_if(&condition, &reply, &next);
            self.label(&reply);
            let (present, text) = self.query_environment(query.env);
            self.branch_if(&present, &copy, &done);
            self.label(&copy);
            let stdout = self.empty_owner(ValueType::String);
            self.push(stdout.clone(), text, true);
            let stdout = self.load(stdout);
            let bytes = ValueType::Vec(Box::new(ValueType::U8));
            let status =
                self.aggregate(ValueType::Struct(IoOp::EXIT_STATUS.into()), &[i32_value(0)]);
            let output = self.aggregate(
                ValueType::Struct(IoOp::COMMAND_OUTPUT.into()),
                &[
                    status,
                    Operand::new(bytes.clone(), stdout.value),
                    Operand::new(bytes, "zeroinitializer"),
                ],
            );
            let output = self.variant(ty.clone(), 0, &[output]);
            self.store(&result, &output);
            self.jump(&done);
            self.label(&next);
        }
        self.jump(&done);
        self.label(&done);
        self.load(result)
    }

    fn env_var(&mut self, key: Operand, os: bool) -> Operand {
        self.runtime.fs = true;
        let (owned, data, len) = self.c_string(key);
        let nul = self.contains_byte(&data, &len, 0);
        let equal = self.contains_byte(&data, &len, b'=');
        let invalid = self.instruction(
            ValueType::Bool,
            format!("or {}, {}", nul.typed(), equal.value),
        );
        let ty = IoOp::env_result(os);
        let result = self.allocate(&ty);
        let id = self.fresh();
        let absent = format!("env_absent{id}");
        let lookup = format!("env_lookup{id}");
        let present = format!("env_present{id}");
        let copy = format!("env_copy{id}");
        let done = format!("env_done{id}");
        self.branch_if(&invalid, &absent, &lookup);
        self.label(&lookup);
        let value = self.instruction(
            byte_pointer(),
            format!("call i8* @getenv({})", data.typed()),
        );
        let missing = self.instruction(ValueType::Bool, format!("icmp eq {}, null", value.typed()));
        self.branch_if(&missing, &absent, &present);
        self.label(&absent);
        let errors = if os {
            Vec::new()
        } else {
            vec![error(ENV_NOT_PRESENT)]
        };
        let absent = self.variant(ty.clone(), 1, &errors);
        self.store(&result, &absent);
        self.jump(&done);
        self.label(&present);
        let len = self.instruction(
            ValueType::Usize,
            format!("call i64 @strlen({})", value.typed()),
        );
        if !os {
            let valid = self.valid_utf8(&value, &len);
            let non_unicode = format!("env_non_unicode{id}");
            self.branch_if(&valid, &copy, &non_unicode);
            self.label(&non_unicode);
            let residual = self.variant(ty.clone(), 1, &[error(ENV_NOT_UNICODE)]);
            self.store(&result, &residual);
            self.jump(&done);
            self.label(&copy);
        }
        let view = self.aggregate(ValueType::Str, &[value, len]);
        let storage = self.empty_owner(if os {
            ValueType::OsString
        } else {
            ValueType::String
        });
        self.push(storage.clone(), view, true);
        let stored = self.load(storage);
        let success = self.variant(ty, 0, &[stored]);
        self.store(&result, &success);
        self.jump(&done);
        self.label(&done);
        self.drop_value(owned);
        self.load(result)
    }

    fn with_path(
        &mut self,
        path: Operand,
        payload: ValueType,
        open: Option<bool>,
        success: impl FnOnce(&mut Self, Operand) -> Operand,
    ) -> Operand {
        self.runtime.fs = true;
        let (c_string, data, len) = self.c_string(path);
        let invalid = self.contains_byte(&data, &len, 0);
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

    pub(super) fn string_from_utf8(&mut self, bytes: Operand) -> Operand {
        let (data, len) = self.storage(bytes);
        let valid = self.valid_utf8(&data, &len);
        let ty = ValueType::Result(Box::new(ValueType::String), Box::new(ValueType::Unit));
        let bad = self.variant(ty.clone(), 1, &[Operand::unit()]);
        let result = self.slot(bad);
        let id = self.fresh();
        let work = format!("utf8_valid{id}");
        let done = format!("utf8_done{id}");
        self.branch_if(&valid, &work, &done);
        self.label(&work);
        let owner = self.empty_owner(ValueType::String);
        let text = self.aggregate(ValueType::Str, &[data, len]);
        self.push(owner.clone(), text, true);
        let text = self.load(owner);
        let good = self.variant(ty, 0, &[text]);
        self.store(&result, &good);
        self.jump(&done);
        self.label(&done);
        self.load(result)
    }

    pub(super) fn quote_debug(&mut self, value: Operand) -> Operand {
        let read = self.read_scalar(value);
        let (quote, text) = if read.ty == ValueType::Char {
            (b'\'', self.utf8_char(read))
        } else {
            (b'"', self.byte_view(read, ValueType::Str))
        };
        let mut escapes = Vec::with_capacity(256 * 8);
        for byte in 0..=u8::MAX {
            let mut entry = [0; 8];
            if let Some(replacement) = crate::types::debug_ascii_escape(byte, quote) {
                entry[0] = replacement.len() as u8;
                entry[1..=replacement.len()].copy_from_slice(replacement.as_bytes());
            } else {
                entry[0] = 1;
                entry[1] = byte;
            }
            escapes.extend(entry);
        }
        let table = self.bytes(&escapes, false);
        let (table, _) = self.storage(table);
        let out = self.empty_owner(ValueType::String);
        let quote = self.bytes(&[quote], false);
        self.push(out.clone(), quote.clone(), true);
        let (data, len) = self.storage(text);
        self.each(&len, |this, index| {
            let ptr = this.pointer_offset(&data, &index);
            let byte = this.load(ptr);
            let byte = this.cast(byte, ValueType::Usize);
            let entry = this.instruction(ValueType::Usize, format!("shl {}, 3", byte.typed()));
            let base = this.pointer_offset(&table, &entry);
            let width = this.load(base.clone());
            let width = this.cast(width, ValueType::Usize);
            let text = this.pointer_offset(&base, &usize_operand(1));
            let fragment = this.aggregate(ValueType::Str, &[text, width]);
            this.push(out.clone(), fragment, true);
        });
        self.push(out.clone(), quote, true);
        self.load(out)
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
                ValueType::Str | ValueType::String | ValueType::FormatArgs => {
                    self.byte_view(read, ValueType::Str)
                }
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

    pub(super) fn format_hex(&mut self, spec: crate::types::HexFormat, value: Operand) -> Operand {
        let value = self.read_scalar(value);
        let digits = self.radix(value, Some(spec));
        let out = self.empty_owner(ValueType::String);
        self.push(out.clone(), digits, true);
        self.load(out)
    }

    fn decimal(&mut self, value: Operand) -> Operand {
        self.radix(value, None)
    }

    fn radix(&mut self, value: Operand, hex: Option<crate::types::HexFormat>) -> Operand {
        let width = value.ty.integer().unwrap();
        let work = if width.bits() == 128 {
            ValueType::U128
        } else {
            ValueType::U64
        };
        let sign = if width.signed() && hex.is_none() {
            let zero = Operand::new(value.ty.clone(), "0");
            self.cmp("slt", &value, &zero)
        } else {
            Operand::new(ValueType::Bool, "false")
        };
        let integer = if hex.is_some() && width.bits() < work.integer().unwrap().bits() {
            self.instruction(
                work.clone(),
                format!("zext {} to {}", value.typed(), llvm_type(&work)),
            )
        } else {
            self.cast(value, work.clone())
        };
        let negative = self.instruction(
            work.clone(),
            format!("sub {} 0, {}", llvm_type(&work), integer.value),
        );
        let magnitude = self.select(&sign, &negative, &integer);
        let magnitude = self.slot(magnitude);
        let capacity = hex.map_or(40, |spec| usize::from(spec.width).max(34));
        let digits = self.allocate(&ValueType::Array(Box::new(ValueType::U8), capacity));
        let digits = self.pointer_cast(digits, byte_pointer());
        let start = self.slot(usize_operand(capacity));
        let radix = if hex.is_some() { 16 } else { 10 };
        let id = self.fresh();
        let head = format!("decimal{id}");
        let sign_test = format!("decimal_sign_test{id}");
        let sign_write = format!("decimal_sign{id}");
        let done = format!("decimal_done{id}");
        self.jump(&head);
        self.label(&head);
        let current = self.load(magnitude.clone());
        let digit = self.instruction(work.clone(), format!("urem {}, {radix}", current.typed()));
        let digit = self.cast(digit, ValueType::U8);
        let decimal = self.instruction(ValueType::U8, format!("add {}, 48", digit.typed()));
        let digit = if let Some(spec) = hex {
            let offset = if spec.upper { 55 } else { 87 };
            let letter =
                self.instruction(ValueType::U8, format!("add {}, {offset}", digit.typed()));
            let numeric = self.cmp("ult", &digit, &Operand::new(ValueType::U8, "10"));
            self.select(&numeric, &decimal, &letter)
        } else {
            decimal
        };
        self.prepend_byte(&digits, &start, &digit);
        let quotient = self.instruction(work.clone(), format!("udiv {}, {radix}", current.typed()));
        self.store(&magnitude, &quotient);
        let more = self.cmp("ne", &quotient, &Operand::new(work, "0"));
        self.branch_if(&more, &head, &sign_test);
        self.label(&sign_test);
        self.branch_if(&sign, &sign_write, &done);
        self.label(&sign_write);
        self.prepend_byte(&digits, &start, &Operand::new(ValueType::U8, "45"));
        self.jump(&done);
        self.label(&done);
        if let Some(spec) = hex {
            let pad = |this: &mut Self, from| {
                let id = this.fresh();
                let head = format!("hex_pad{id}");
                let body = format!("hex_padding{id}");
                let done = format!("hex_done{id}");
                this.jump(&head);
                this.label(&head);
                let offset = this.load(start.clone());
                let needed = this.cmp("ugt", &offset, &usize_operand(from));
                this.branch_if(&needed, &body, &done);
                this.label(&body);
                let byte = Operand::new(ValueType::U8, if spec.zero { "48" } else { "32" });
                this.prepend_byte(&digits, &start, &byte);
                this.jump(&head);
                this.label(&done);
            };
            let from = capacity - usize::from(spec.width);
            if spec.zero {
                pad(self, from + usize::from(spec.prefix) * 2);
            }
            if spec.prefix {
                self.prepend_byte(&digits, &start, &Operand::new(ValueType::U8, "120"));
                self.prepend_byte(&digits, &start, &Operand::new(ValueType::U8, "48"));
            }
            if !spec.zero && spec.width != 0 {
                pad(self, from);
            }
        }
        let offset = self.load(start);
        let data = self.pointer_offset(&digits, &offset);
        let len = self.instruction(
            ValueType::Usize,
            format!("sub i64 {capacity}, {}", offset.value),
        );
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
