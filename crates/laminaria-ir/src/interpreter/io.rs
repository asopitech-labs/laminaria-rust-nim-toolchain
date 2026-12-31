use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::rc::Rc;

use super::collections::{release, view};
use super::*;
use crate::types::{IoOp, IO_ERROR_KINDS, IO_INVALID_PATH, IO_WRITE_ZERO};

#[derive(Debug, Clone)]
pub struct OwnedFile(Rc<RefCell<Option<File>>>);

impl PartialEq for OwnedFile {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for OwnedFile {}

impl OwnedFile {
    pub(super) fn close(&self) {
        self.0.borrow_mut().take();
    }

    fn with<T>(&self, operation: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
        self.0
            .borrow_mut()
            .as_mut()
            .map_or_else(|| Err(io::Error::from_raw_os_error(9)), operation)
    }
}

fn sequence(bytes: impl IntoIterator<Item = u8>) -> Sequence {
    Sequence::new(bytes.into_iter().map(Value::U8).collect())
}

pub(super) fn bytes(value: &Value) -> Result<Vec<u8>, EvalError> {
    view(value.clone())?
        .copy()?
        .into_iter()
        .map(|value| {
            if let Value::U8(byte) = value {
                Ok(byte)
            } else {
                Err(EvalError::InvalidValue("expected byte storage"))
            }
        })
        .collect()
}

fn utf8(value: &Value) -> Result<String, EvalError> {
    String::from_utf8(bytes(value)?).map_err(|_| EvalError::InvalidValue("expected UTF-8 storage"))
}

fn native_path(value: &Value) -> Result<std::path::PathBuf, EvalError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(std::ffi::OsString::from_vec(bytes(value)?).into())
    }
    #[cfg(not(unix))]
    {
        Ok(utf8(value)?.into())
    }
}

fn native_bytes(path: std::ffi::OsString) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        path.into_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

fn result(ty: ValueType, value: io::Result<Value>) -> Value {
    let ty = IoOp::result(ty);
    match value {
        Ok(value) => Value::Prelude(ty, 0, vec![value]),
        Err(error) => {
            let code = error
                .raw_os_error()
                .map(i64::from)
                .unwrap_or_else(|| match error.kind() {
                    io::ErrorKind::WriteZero => IO_WRITE_ZERO,
                    io::ErrorKind::InvalidInput => IO_INVALID_PATH,
                    _ => 5, // EIO for a host error without an errno.
                });
            Value::Prelude(ty, 1, vec![Value::IoError(code)])
        }
    }
}

fn file(value: &Value) -> Result<OwnedFile, EvalError> {
    match value {
        Value::Ref(reference) => reference.with(|value| {
            if let Value::File(file) = value {
                Ok(file.clone())
            } else {
                Err(EvalError::InvalidValue("expected File"))
            }
        }),
        _ => Err(EvalError::InvalidValue("expected borrowed File")),
    }
}

fn error_code(value: &Value) -> Result<i64, EvalError> {
    match value {
        Value::IoError(code) => Ok(*code),
        Value::Ref(reference) => reference.with(error_code),
        _ => Err(EvalError::InvalidValue("expected io::Error")),
    }
}

pub(super) fn operation(op: IoOp, values: &[Value]) -> Result<Value, EvalError> {
    use IoOp::*;
    let value = &values[0];
    Ok(match op {
        PathView => Value::Path(view(value.clone())?),
        PathDisplay => Value::Struct(
            IoOp::PATH_DISPLAY.into(),
            BTreeMap::from([(
                "text".into(),
                Value::String(sequence(
                    String::from_utf8_lossy(&bytes(value)?)
                        .into_owned()
                        .into_bytes(),
                )),
            )]),
        ),
        ExitSucceeded => {
            let owned;
            let status = if let Value::Ref(reference) = value {
                owned = reference.read()?;
                &owned
            } else {
                value
            };
            let Value::Struct(_, fields) = status else {
                return Err(EvalError::InvalidValue("expected exit status"));
            };
            Value::Bool(fields["code"] == Value::I32(0))
        }
        PathOwned | OsOwned => {
            let storage = match value {
                Value::String(storage) | Value::PathBuf(storage) | Value::OsString(storage) => {
                    storage.clone()
                }
                _ => sequence(bytes(value)?),
            };
            if op == PathOwned {
                Value::PathBuf(storage)
            } else {
                Value::OsString(storage)
            }
        }
        OsView => Value::OsStr(view(value.clone())?),
        OsBytes => Value::Slice(view(value.clone())?),
        OsLossy => Value::String(sequence(
            String::from_utf8_lossy(&bytes(value)?)
                .into_owned()
                .into_bytes(),
        )),
        OsIntoString => {
            let Value::OsString(storage) = value else {
                return Err(EvalError::InvalidValue("expected owned OsString"));
            };
            let ty = ValueType::Result(Box::new(ValueType::String), Box::new(ValueType::OsString));
            if std::str::from_utf8(&bytes(value)?).is_ok() {
                Value::Prelude(ty, 0, vec![Value::String(storage.clone())])
            } else {
                Value::Prelude(ty, 1, vec![value.clone()])
            }
        }
        PathJoin => {
            let mut base = native_path(value)?;
            base.push(native_path(&values[1])?);
            release(&values[1])?;
            Value::PathBuf(sequence(native_bytes(base.into_os_string())))
        }
        PathToStr => {
            let ty = ValueType::option(ValueType::Str);
            if std::str::from_utf8(&bytes(value)?).is_ok() {
                Value::Prelude(ty, 0, vec![Value::Str(view(value.clone())?)])
            } else {
                Value::Prelude(ty, 1, Vec::new())
            }
        }
        StrStartsWith => Value::Bool(utf8(value)?.starts_with(utf8(&values[1])?.as_str())),
        StrReplace => Value::String(sequence(
            utf8(value)?
                .replace(utf8(&values[1])?.as_str(), &utf8(&values[2])?)
                .into_bytes(),
        )),
        StrSplit => Value::Struct(
            IoOp::SPLIT.into(),
            BTreeMap::from([
                ("rest".into(), Value::Str(view(value.clone())?)),
                ("separator".into(), Value::Str(view(values[1].clone())?)),
                ("done".into(), Value::Bool(false)),
                ("leading".into(), Value::Bool(true)),
            ]),
        ),
        SplitNext | SplitNth => {
            let cursor = match value {
                Value::Ref(cursor) => cursor.clone(),
                _ => Reference::root(slot(value.clone())),
            };
            let skip = if let Some(Value::Usize(skip)) = values.get(1) {
                *skip
            } else {
                0
            };
            let ty = ValueType::option(ValueType::Str);
            cursor.with_mut(|value| {
                let Value::Struct(id, fields) = value else {
                    return Err(EvalError::InvalidValue("expected split iterator"));
                };
                if id != IoOp::SPLIT {
                    return Err(EvalError::InvalidValue("expected split iterator"));
                }
                let separator = utf8(&fields["separator"])?;
                for index in 0..=skip {
                    if fields["done"] == Value::Bool(true) {
                        break;
                    }
                    let text = utf8(&fields["rest"])?;
                    let leading = fields["leading"] == Value::Bool(true);
                    let (end, consumed, done) = if separator.is_empty() {
                        let first = if leading { None } else { text.chars().next() };
                        let width = first.map_or(0, char::len_utf8);
                        (width, width, !leading && first.is_none())
                    } else if let Some(end) = text.find(&separator) {
                        (end, end + separator.len(), false)
                    } else {
                        (text.len(), text.len(), true)
                    };
                    let rest = view(fields["rest"].clone())?;
                    fields.insert(
                        "rest".into(),
                        Value::Str(rest.clone().subview(consumed, text.len(), false)?),
                    );
                    fields.insert("done".into(), Value::Bool(done));
                    fields.insert("leading".into(), Value::Bool(false));
                    if index == skip {
                        return Ok(Value::Prelude(
                            ty,
                            0,
                            vec![Value::Str(rest.subview(0, end, false)?)],
                        ));
                    }
                }
                Ok(Value::Prelude(ty, 1, Vec::new()))
            })?
        }
        StrFromUtf8 => {
            let ty = IoOp::text_result(ValueType::Str, IoOp::UTF8_ERROR);
            if std::str::from_utf8(&bytes(value)?).is_ok() {
                Value::Prelude(ty, 0, vec![Value::Str(view(value.clone())?)])
            } else {
                Value::Prelude(
                    ty,
                    1,
                    vec![Value::Struct(IoOp::UTF8_ERROR.into(), BTreeMap::new())],
                )
            }
        }
        ParseU32 => {
            let ty = IoOp::text_result(ValueType::U32, IoOp::PARSE_INT_ERROR);
            match utf8(value)?.parse() {
                Ok(number) => Value::Prelude(ty, 0, vec![Value::U32(number)]),
                Err(_) => Value::Prelude(
                    ty,
                    1,
                    vec![Value::Struct(IoOp::PARSE_INT_ERROR.into(), BTreeMap::new())],
                ),
            }
        }
        CommandNew => {
            let program = Value::OsString(sequence(bytes(value)?));
            release(value)?;
            Value::Struct(
                IoOp::COMMAND.into(),
                BTreeMap::from([
                    ("program".into(), program),
                    ("args".into(), Value::Vec(ValueType::OsString, sequence([]))),
                ]),
            )
        }
        CommandArg => {
            let Value::Ref(command) = value else {
                return Err(EvalError::InvalidValue("expected borrowed Command"));
            };
            let arg = Value::OsString(sequence(bytes(&values[1])?));
            release(&values[1])?;
            command.with(|value| {
                let Value::Struct(_, fields) = value else {
                    return Err(EvalError::InvalidValue("expected Command"));
                };
                let Value::Vec(_, arguments) = &fields["args"] else {
                    return Err(EvalError::InvalidValue("expected Command arguments"));
                };
                arguments.edit(|args| args.push(arg))
            })?;
            value.clone()
        }
        CompilerQuery => {
            use crate::compiler_query::{ENABLE_ENV, PROGRAM, QUERIES, TARGET_ENV};
            let target = std::env::var(TARGET_ENV).unwrap_or_default();
            let Value::Ref(command) = value else {
                return Err(EvalError::InvalidValue("expected borrowed Command"));
            };
            let (program, args) = command.with(|command| {
                let Value::Struct(_, fields) = command else {
                    return Err(EvalError::InvalidValue("expected Command"));
                };
                let Value::Vec(_, args) = &fields["args"] else {
                    return Err(EvalError::InvalidValue("expected Command arguments"));
                };
                let args = args.0.with(|value| {
                    let Value::Array(args) = value else {
                        return Err(EvalError::InvalidValue("expected Command argument storage"));
                    };
                    args.iter().map(bytes).collect::<Result<Vec<_>, _>>()
                })?;
                Ok((bytes(&fields["program"])?, args))
            })?;
            let response =
                if program == PROGRAM.as_bytes() && std::env::var_os(ENABLE_ENV).is_some() {
                    QUERIES
                        .iter()
                        .find(|query| {
                            query.args.len() == args.len()
                                && query.args.iter().zip(&args).all(|(expected, actual)| {
                                    let expected = if expected.is_empty() {
                                        target.as_str()
                                    } else {
                                        expected
                                    };
                                    expected.as_bytes() == actual
                                })
                        })
                        .and_then(|query| std::env::var(query.env).ok())
                } else {
                    None
                };
            let ty = IoOp::query_result();
            match response {
                Some(response) => Value::Prelude(
                    ty,
                    0,
                    vec![Value::Struct(
                        IoOp::COMMAND_OUTPUT.into(),
                        BTreeMap::from([
                            (
                                "status".into(),
                                Value::Struct(
                                    IoOp::EXIT_STATUS.into(),
                                    BTreeMap::from([("code".into(), Value::I32(0))]),
                                ),
                            ),
                            (
                                "stdout".into(),
                                Value::Vec(ValueType::U8, sequence(response.into_bytes())),
                            ),
                            (
                                "stderr".into(),
                                Value::Vec(ValueType::U8, sequence(Vec::new())),
                            ),
                        ]),
                    )],
                ),
                None => Value::Prelude(ty, 1, vec![Value::IoError(13)]),
            }
        }
        EnvVar { os } => {
            let key = native_path(value)?;
            let found = std::env::var_os(key.as_os_str());
            release(value)?;
            let ty = IoOp::env_result(os);
            match found {
                Some(value) if os => {
                    Value::Prelude(ty, 0, vec![Value::OsString(sequence(native_bytes(value)))])
                }
                Some(value) => match value.into_string() {
                    Ok(text) => {
                        Value::Prelude(ty, 0, vec![Value::String(sequence(text.into_bytes()))])
                    }
                    Err(_) => {
                        Value::Prelude(ty, 1, vec![Value::IoError(crate::types::ENV_NOT_UNICODE)])
                    }
                },
                None if os => Value::Prelude(ty, 1, Vec::new()),
                None => Value::Prelude(ty, 1, vec![Value::IoError(crate::types::ENV_NOT_PRESENT)]),
            }
        }
        Exit => {
            let Value::I32(code) = value else {
                return Err(EvalError::InvalidValue("expected process exit code"));
            };
            return Err(EvalError::ProcessExit(*code));
        }
        Print { stderr } => {
            let text = bytes(value)?;
            if stderr {
                let _ = std::io::stderr().write_all(&text);
            } else {
                let _ = std::io::stdout().write_all(&text);
            }
            release(value)?;
            Value::Unit
        }
        FileOpen { create } => {
            let path = native_path(value)?;
            let opened = if create {
                File::create(path)
            } else {
                File::open(path)
            };
            release(value)?;
            result(
                ValueType::File,
                opened.map(|file| Value::File(OwnedFile(Rc::new(RefCell::new(Some(file)))))),
            )
        }
        Read => {
            let path = native_path(value)?;
            let read = fs::read(path);
            release(value)?;
            result(
                ValueType::Vec(Box::new(ValueType::U8)),
                read.map(|bytes| Value::Vec(ValueType::U8, sequence(bytes))),
            )
        }
        Write => {
            let written = fs::write(native_path(value)?, bytes(&values[1])?);
            release(value)?;
            release(&values[1])?;
            result(ValueType::Unit, written.map(|()| Value::Unit))
        }
        Remove => {
            let removed = fs::remove_file(native_path(value)?);
            release(value)?;
            result(ValueType::Unit, removed.map(|()| Value::Unit))
        }
        FileRead => {
            let owner = file(value)?;
            let mut bytes = Vec::new();
            let read = owner.with(|file| file.read_to_end(&mut bytes));
            let Value::Ref(out) = &values[1] else {
                return Err(EvalError::InvalidValue("expected borrowed output buffer"));
            };
            let storage = out.with(|value| {
                if let Value::Vec(_, storage) = value {
                    Ok(storage.clone())
                } else {
                    Err(EvalError::InvalidValue("expected output vector"))
                }
            })?;
            storage.edit(|out| out.extend(bytes.into_iter().map(Value::U8)))?;
            result(
                ValueType::Usize,
                read.map(|count| Value::Usize(count as u64)),
            )
        }
        FileWrite => {
            let owner = file(value)?;
            let input = bytes(&values[1])?;
            let written = owner.with(|file| file.write_all(&input));
            release(&values[1])?;
            result(ValueType::Unit, written.map(|()| Value::Unit))
        }
        ErrorFromCode => Value::IoError(value.integer()?.1 as i64),
        ErrorCode => {
            let ty = ValueType::option(ValueType::I32);
            match i32::try_from(error_code(value)?) {
                Ok(code) => Value::Prelude(ty, 0, vec![Value::I32(code)]),
                Err(_) => Value::Prelude(ty, 1, vec![]),
            }
        }
        ErrorKind => {
            let code = error_code(value)?;
            let index = IO_ERROR_KINDS
                .iter()
                .position(|(name, codes)| match code {
                    IO_WRITE_ZERO => *name == "WriteZero",
                    IO_INVALID_PATH => *name == "InvalidInput",
                    _ => codes.iter().any(|&value| i64::from(value) == code),
                })
                .unwrap_or(0);
            Value::Prelude(ValueType::IoErrorKind, index, vec![])
        }
    })
}

pub(super) fn format_hex(spec: crate::types::HexFormat, value: &Value) -> Result<Value, EvalError> {
    let read = match value {
        Value::Ref(pointer) => pointer.read()?,
        value => value.clone(),
    };
    let (width, integer) = read.integer()?;
    let bits = (integer as u128) & (u128::MAX >> (128 - width.bits()));
    let digits = if spec.upper {
        format!("{bits:X}")
    } else {
        format!("{bits:x}")
    };
    let prefix = if spec.prefix { "0x" } else { "" };
    let pad = usize::from(spec.width).saturating_sub(digits.len() + prefix.len());
    let text = if spec.zero {
        format!("{prefix}{:0>pad$}{digits}", "")
    } else {
        format!("{:>pad$}{prefix}{digits}", "")
    };
    Ok(Value::String(sequence(text.into_bytes())))
}

pub(super) fn format(fragments: &[String], args: &[Value]) -> Result<Value, EvalError> {
    let mut out = fragments[0].clone();
    for (value, fragment) in args.iter().zip(&fragments[1..]) {
        let read = match value {
            Value::Ref(pointer) => pointer.read()?,
            value => value.clone(),
        };
        match read {
            Value::Bool(value) => out.push_str(if value { "true" } else { "false" }),
            Value::Char(value) => out.push(value),
            Value::Str(_) | Value::String(_) | Value::FormatArgs(_) => out.push_str(&utf8(&read)?),
            _ => {
                let (width, integer) = read.integer()?;
                if width.signed() {
                    out.push_str(&integer.to_string());
                } else {
                    out.push_str(&(integer as u128).to_string());
                }
            }
        }
        release(value)?;
        out.push_str(fragment);
    }
    Ok(Value::String(sequence(out.into_bytes())))
}

pub(super) fn string_from_utf8(value: &Value) -> Result<Value, EvalError> {
    let ty = ValueType::Result(Box::new(ValueType::String), Box::new(ValueType::Unit));
    let bytes = bytes(value)?;
    Ok(if std::str::from_utf8(&bytes).is_ok() {
        Value::Prelude(ty, 0, vec![Value::String(sequence(bytes))])
    } else {
        Value::Prelude(ty, 1, vec![Value::Unit])
    })
}

pub(super) fn quote_debug(value: &Value) -> Result<Value, EvalError> {
    let read = match value {
        Value::Ref(reference) => reference.read()?,
        value => value.clone(),
    };
    let (quote, text) = match read {
        Value::Char(character) => ('\'', character.to_string()),
        _ => ('"', utf8(&read)?),
    };
    let quote = quote as u8;
    let mut out = vec![quote];
    for &byte in text.as_bytes() {
        if let Some(escaped) = crate::types::debug_ascii_escape(byte, quote) {
            out.extend(escaped.bytes());
        } else {
            out.push(byte);
        }
    }
    out.push(quote);
    Ok(Value::String(sequence(out)))
}
