//! LAMINARIA's own owned IR for a declared Rust/Nim source subset (issues
//! #25/#3), generalizing `fixtures/laminaria-semantic-substrate-prototype/
//! substrate/src/repr.rs`'s hand-transcribed `Expr`/`Stmt` grammar to close
//! two concrete gaps that fixture's own doc comments name honestly:
//!
//! - Every node here carries real source [`Provenance`] (file + span),
//!   populated by `rust_frontend`/`nim_frontend` from the actual parsed
//!   source, not omitted the way the hand-transcribed fixture omits it
//!   entirely.
//! - [`Expr::Let`] is a new, explicit single-evaluation binding form. The
//!   fixture's `inline.rs` names its absence directly: "a real
//!   single-evaluation order-preserving `let`-like binding form remains
//!   unimplemented." `transform::anf_insert` is built on exactly this node.
//!
//! This is deliberately still a small grammar, scoped to this task's
//! declared subset (fixed-width integers, explicit wrapping arithmetic,
//! function calls, conditionals, local bindings) -- not a general-purpose
//! IR, and not a claim that this shape is the final answer for LAMINARIA's
//! eventual compiler (see `docs/02-research-areas/compiler/llvm-rediscovery-research.md`: arriving at a
//! different architecture later is equally acceptable).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// Which source language a [`Provenance`] (and therefore an IR node) was
/// derived from -- carried explicitly so a later consumer (e.g. a
/// diagnostic renderer, or issue #3's cross-language comparison work) never
/// has to guess it back out of a file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SourceLanguage {
    Rust,
    Nim,
}

/// A `(line, column)` position, 1-indexed to match how editors and
/// compilers conventionally report positions to humans -- both frontends
/// convert their own native span representation (`proc_macro2::LineColumn`
/// for Rust, the hand-written Nim lexer's own line/column counters) into
/// this one shared type, so every diagnostic/IR node is comparable
/// regardless of source language.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct SourcePosition {
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceSpan {
    pub start: SourcePosition,
    pub end: SourcePosition,
}

/// Where an IR node actually came from: which file, which language, and
/// which exact span in that file's text -- the concrete answer to "does
/// this IR carry source positions," which the hand-transcribed fixture
/// this generalizes never had to answer because it was never derived from
/// a real parse in the first place.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Provenance {
    pub source_file: PathBuf,
    pub span: SourceSpan,
    pub language: SourceLanguage,
}

// The native codegen cache payload omits source positions, so moving an
// unchanged definition does not discard its object.
impl Default for Provenance {
    fn default() -> Self {
        let position = SourcePosition { line: 1, column: 1 };
        Self {
            source_file: PathBuf::new(),
            span: SourceSpan {
                start: position,
                end: position,
            },
            language: SourceLanguage::Rust,
        }
    }
}

/// Integer type carried by a literal. Pointer-sized integers use the native
/// LLVM lane's 64-bit ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IntWidth {
    I8,
    I16,
    U16,
    I128,
    U128,
    I32,
    I64,
    U8,
    U32,
    U64,
    Usize,
    Isize,
}

impl IntWidth {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "i8" => Self::I8,
            "i16" => Self::I16,
            "u16" => Self::U16,
            "i128" => Self::I128,
            "u128" => Self::U128,
            "i32" => Self::I32,
            "i64" => Self::I64,
            "u8" => Self::U8,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "usize" => Self::Usize,
            "isize" => Self::Isize,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::U16 => "u16",
            Self::I128 => "i128",
            Self::U128 => "u128",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::U8 => "u8",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Usize => "usize",
            Self::Isize => "isize",
        }
    }

    pub fn bits(self) -> u32 {
        match self {
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I128 | Self::U128 => 128,
            Self::I32 | Self::U32 => 32,
            Self::I64 | Self::U64 | Self::Usize | Self::Isize => 64,
        }
    }

    pub fn signed(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::Isize | Self::I128
        )
    }

    pub fn min(self) -> i128 {
        if self.signed() {
            -1_i128 << (self.bits() - 1)
        } else {
            0
        }
    }

    pub fn max(self) -> u128 {
        u128::MAX >> (128 - self.bits() + u32::from(self.signed()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IntOp {
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

impl IntOp {
    pub fn comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge
        )
    }

    pub fn shift(self) -> bool {
        matches!(self, Self::Shl | Self::Shr)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum ValueType {
    F32,
    F64,
    Char,
    I8,
    I16,
    U16,
    I128,
    U128,
    I32,
    I64,
    Bool,
    Unit,
    Struct(String),
    Enum(String),
    Ref {
        target: Box<ValueType>,
        mutable: bool,
    },
    RawPtr(Box<ValueType>, bool),
    U8,
    U32,
    U64,
    Usize,
    Isize,
    Tuple(Vec<ValueType>),
    Option(Box<ValueType>),
    Result(Box<ValueType>, Box<ValueType>),
    Array(Box<ValueType>, usize),
    Slice(Box<ValueType>, bool),
    Str,
    Boxed(Box<ValueType>),
    Vec(Box<ValueType>),
    String,
    Table(TableKind, Box<ValueType>, Box<ValueType>),
    Shared(SharedKind, Box<ValueType>),
    Ordering,
    Dyn(DynKind, String),
    Path,
    PathBuf,
    File,
    IoError,
    IoErrorKind,
    OsStr,
    OsString,
    FormatArgs,
}

// Linux errno values used by the libc backend. Unknown codes retain their
// raw value and map to Other. The interpreter uses the same classification.
pub(crate) const IO_ERROR_KINDS: &[(&str, &[i32])] = &[
    ("Other", &[]),
    ("NotFound", &[2]),
    ("PermissionDenied", &[1, 13]),
    ("AlreadyExists", &[17]),
    ("WouldBlock", &[11]),
    ("InvalidInput", &[22]),
    ("Interrupted", &[4]),
    ("BrokenPipe", &[32]),
    ("UnexpectedEof", &[]),
    ("WriteZero", &[]),
    ("IsADirectory", &[21]),
    ("NotADirectory", &[20]),
    ("DirectoryNotEmpty", &[39]),
    ("StorageFull", &[28]),
    ("Unsupported", &[38, 95]),
    ("InvalidData", &[]),
];

pub(crate) const IO_WRITE_ZERO: i64 = i64::MAX;
pub(crate) const ENV_NOT_PRESENT: i64 = 0x1_0000_0002;
pub(crate) const ENV_NOT_UNICODE: i64 = 0x1_0000_0003;

pub(crate) const IO_INVALID_PATH: i64 = i64::MAX - 1;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum DynKind {
    Ref,
    Mut,
    Box,
    Arc,
}

impl DynKind {
    pub(crate) fn borrowed(self) -> bool {
        matches!(self, Self::Ref | Self::Mut)
    }

    pub(crate) fn concrete(self, ty: &ValueType) -> Option<&ValueType> {
        match (self, ty) {
            (Self::Ref, ValueType::Ref { target, .. })
            | (
                Self::Mut,
                ValueType::Ref {
                    target,
                    mutable: true,
                },
            )
            | (Self::Box, ValueType::Boxed(target))
            | (Self::Arc, ValueType::Shared(SharedKind::Arc, target)) => Some(target),
            _ => None,
        }
    }

    pub(crate) fn permits_mut(self, ty: &ValueType) -> bool {
        match ty {
            ValueType::Ref { mutable, .. } => *mutable && matches!(self, Self::Mut | Self::Box),
            _ => matches!(self, Self::Mut | Self::Box),
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum TableKind {
    BTreeMap,
    HashMap,
    HashSet,
}

// Stable scalar mixing for the owned hash containers.
pub(crate) const TABLE_HASH_SEED: u64 = 0xcbf2_9ce4_8422_2325;
pub(crate) const TABLE_HASH_FACTOR: u64 = 0x0100_0000_01b3;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum SharedKind {
    Arc,
    Mutex,
    RwLock,
    MutexGuard,
    ReadGuard,
    WriteGuard,
    Cell,
    UnsafeCell,
    RefCell,
    CellRef,
    CellRefMut,
}

impl SharedKind {
    pub(crate) fn deref_mutability(self) -> Option<bool> {
        match self {
            Self::Arc | Self::ReadGuard | Self::CellRef => Some(false),
            Self::MutexGuard | Self::WriteGuard | Self::CellRefMut => Some(true),
            _ => None,
        }
    }

    pub(crate) fn lock_owner(self) -> Option<Self> {
        match self {
            Self::MutexGuard => Some(Self::Mutex),
            Self::ReadGuard | Self::WriteGuard => Some(Self::RwLock),
            Self::CellRef | Self::CellRefMut => Some(Self::RefCell),
            _ => None,
        }
    }

    pub(crate) fn is_read_guard(self) -> bool {
        matches!(self, Self::ReadGuard | Self::CellRef)
    }

    pub(crate) fn is_cell(self) -> bool {
        matches!(self, Self::Cell | Self::UnsafeCell | Self::RefCell)
    }
}

impl ValueType {
    pub(crate) fn option(ty: Self) -> Self {
        Self::Option(Box::new(ty))
    }

    pub(crate) fn table_entry(&self) -> Self {
        let Self::Table(kind, key, value) = self else {
            unreachable!("table type")
        };
        let mut fields = vec![(**key).clone(), (**value).clone()];
        if *kind != TableKind::BTreeMap {
            fields.push(Self::U64);
        }
        Self::Tuple(fields)
    }

    pub(crate) fn deref_target(&self) -> Option<(&Self, bool)> {
        match self {
            Self::Ref { target, mutable } => Some((target, *mutable)),
            Self::RawPtr(inner, mutable) => Some((inner, *mutable)),
            Self::Boxed(inner) => Some((inner, true)),
            Self::Shared(kind, inner) => Some((inner, kind.deref_mutability()?)),
            _ => None,
        }
    }

    pub(crate) fn primitive(name: &str) -> Option<Self> {
        Some(match name {
            "f32" => Self::F32,
            "f64" => Self::F64,
            "char" => Self::Char,
            "bool" => Self::Bool,
            _ => IntWidth::from_name(name)?.into(),
        })
    }

    pub(crate) fn is_float(&self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    pub(crate) fn c_abi_scalar(&self) -> bool {
        self.is_integer() || self.is_float() || matches!(self, Self::Bool | Self::RawPtr(..))
    }

    pub(crate) fn casts_to(&self, target: &Self) -> bool {
        let numeric = |ty: &Self| ty.is_integer() || ty.is_float();
        (numeric(self) && numeric(target))
            || (matches!(self, Self::Char | Self::Bool) && target.is_integer())
            || (*self == Self::U8 && *target == Self::Char)
            || match (self, target) {
                (Self::RawPtr(..), Self::RawPtr(..)) => true,
                (Self::Ref { target, mutable }, Self::RawPtr(inner, writable)) => {
                    target == inner && (!writable || *mutable)
                }
                _ => false,
            }
    }

    pub fn reference(target: Self, mutable: bool) -> Self {
        Self::Ref {
            target: Box::new(target),
            mutable,
        }
    }

    pub fn referent(&self) -> &Self {
        match self {
            Self::Ref { target, .. } => target,
            _ => self,
        }
    }

    /// The element type of indexed storage (strings expose bytes via a view).
    pub fn element(&self) -> Option<&Self> {
        match self.referent() {
            Self::Array(inner, _) | Self::Slice(inner, _) | Self::Vec(inner) => Some(inner),
            _ => None,
        }
    }

    pub fn is_borrowed(&self) -> bool {
        matches!(
            self,
            Self::Ref { .. }
                | Self::Slice(..)
                | Self::Str
                | Self::Path
                | Self::Dyn(DynKind::Ref | DynKind::Mut, _)
        )
    }

    pub fn named(&self) -> Option<&str> {
        match self {
            Self::Struct(name) | Self::Enum(name) => Some(name),
            _ => None,
        }
    }

    pub fn is_integer(&self) -> bool {
        self.integer().is_some()
    }

    pub fn integer(&self) -> Option<IntWidth> {
        Some(match self {
            Self::I8 => IntWidth::I8,
            Self::I16 => IntWidth::I16,
            Self::U16 => IntWidth::U16,
            Self::I128 => IntWidth::I128,
            Self::U128 => IntWidth::U128,
            Self::I32 => IntWidth::I32,
            Self::I64 => IntWidth::I64,
            Self::U8 => IntWidth::U8,
            Self::U32 => IntWidth::U32,
            Self::U64 => IntWidth::U64,
            Self::Usize => IntWidth::Usize,
            Self::Isize => IntWidth::Isize,
            _ => return None,
        })
    }

    pub fn structural_children(&self) -> Vec<&Self> {
        match self {
            Self::Tuple(fields) => fields.iter().collect(),
            Self::Option(inner)
            | Self::RawPtr(inner, _)
            | Self::Array(inner, _)
            | Self::Slice(inner, _)
            | Self::Boxed(inner)
            | Self::Vec(inner)
            | Self::Shared(_, inner) => vec![inner],
            Self::Result(ok, err) | Self::Table(_, ok, err) => vec![ok, err],
            _ => Vec::new(),
        }
    }

    /// The success payload of `?` when the enclosing return type accepts
    /// this residual, optionally through a resolved From implementation.
    pub fn try_success(&self, result: &Self, conversion: Option<&FnSignature>) -> Option<&Self> {
        match (self, result, conversion) {
            (Self::Option(inner), Self::Option(_), None) => Some(inner),
            (Self::Result(ok, err), Self::Result(_, returned), None) if err == returned => Some(ok),
            (Self::Result(ok, err), Self::Result(_, returned), Some(signature))
                if signature.params.as_slice() == std::slice::from_ref(err.as_ref())
                    && signature.result == **returned =>
            {
                Some(ok)
            }
            _ => None,
        }
    }
}

impl From<IntWidth> for ValueType {
    fn from(width: IntWidth) -> Self {
        match width {
            IntWidth::I8 => Self::I8,
            IntWidth::I16 => Self::I16,
            IntWidth::U16 => Self::U16,
            IntWidth::I128 => Self::I128,
            IntWidth::U128 => Self::U128,
            IntWidth::I32 => Self::I32,
            IntWidth::I64 => Self::I64,
            IntWidth::U8 => Self::U8,
            IntWidth::U32 => Self::U32,
            IntWidth::U64 => Self::U64,
            IntWidth::Usize => Self::Usize,
            IntWidth::Isize => Self::Isize,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StructField {
    pub name: String,
    pub ty: ValueType,
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EnumVariant {
    pub name: String,
    pub payload: Vec<ValueType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_names: Option<Vec<String>>,
}

/// Compiler-provided traits whose implementations are determined by layout.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum BuiltinTrait {
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Debug,
    Default,
}

/// Named layouts use the defining unit's identity. Field and variant order
/// participate in the ABI. Private types can still have a by-value ABI.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TypeLayouts {
    pub structs: BTreeMap<String, Vec<StructField>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, Vec<EnumVariant>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub private: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub derives: BTreeMap<String, BTreeSet<BuiltinTrait>>,
}

impl TypeLayouts {
    pub fn variants(&self, ty: &ValueType) -> Option<std::borrow::Cow<'_, [EnumVariant]>> {
        use std::borrow::Cow;
        let variant = |name: &str, ty: Option<&ValueType>| EnumVariant {
            name: name.into(),
            payload: ty.into_iter().cloned().collect(),
            field_names: None,
        };
        Some(match ty {
            ValueType::Enum(name) => Cow::Borrowed(self.enums.get(name)?),
            // Success is tag zero for both prelude enums.
            ValueType::Option(inner) => {
                Cow::Owned(vec![variant("Some", Some(inner)), variant("None", None)])
            }
            ValueType::Result(ok, err) => {
                Cow::Owned(vec![variant("Ok", Some(ok)), variant("Err", Some(err))])
            }
            ValueType::Ordering => Cow::Owned(
                ["Less", "Equal", "Greater"]
                    .map(|name| variant(name, None))
                    .into(),
            ),
            ValueType::IoErrorKind => Cow::Owned(
                IO_ERROR_KINDS
                    .iter()
                    .map(|(name, _)| variant(name, None))
                    .collect(),
            ),
            _ => return None,
        })
    }

    pub fn supports(&self, ty: &ValueType, capability: BuiltinTrait) -> bool {
        self.supports_inner(ty, capability, &mut BTreeSet::new())
    }

    fn supports_inner<'a>(
        &'a self,
        ty: &'a ValueType,
        capability: BuiltinTrait,
        visiting: &mut BTreeSet<&'a str>,
    ) -> bool {
        use BuiltinTrait::{Clone, Copy, Eq, Hash, Ord};
        if capability == BuiltinTrait::Default {
            return match ty {
                ValueType::Struct(id) | ValueType::Enum(id) => self
                    .derives
                    .get(id)
                    .is_some_and(|derived| derived.contains(&capability)),
                ValueType::Array(inner, _) | ValueType::Boxed(inner) => {
                    self.supports_inner(inner, capability, visiting)
                }
                ValueType::Tuple(fields) => fields
                    .iter()
                    .all(|ty| self.supports_inner(ty, capability, visiting)),
                ValueType::Unit
                | ValueType::Bool
                | ValueType::Char
                | ValueType::F32
                | ValueType::F64
                | ValueType::Str
                | ValueType::String
                | ValueType::Vec(_)
                | ValueType::Option(_)
                | ValueType::Table(..) => true,
                _ => ty.is_integer(),
            };
        }
        match ty {
            ValueType::Ref { target, mutable } => match capability {
                Clone | Copy => !mutable,
                _ => self.supports_inner(target, capability, visiting),
            },
            ValueType::RawPtr(..) => matches!(capability, Copy | Clone),
            ValueType::Slice(inner, mutable) => match capability {
                Clone | Copy => !mutable,
                _ => self.supports_inner(inner, capability, visiting),
            },
            ValueType::F32 | ValueType::F64 if matches!(capability, Eq | Ord | Hash) => false,
            ValueType::String if capability == Copy => false,
            ValueType::Boxed(_) | ValueType::Vec(_) if capability == Copy => false,
            ValueType::Shared(kind, _) => *kind == SharedKind::Arc && capability == Clone,
            ValueType::Dyn(DynKind::Ref, _) => matches!(capability, Copy | Clone),
            ValueType::Dyn(DynKind::Arc, _) => capability == Clone,
            ValueType::Dyn(..) => false,
            ValueType::Table(..) => false,
            ValueType::Path | ValueType::OsStr => matches!(capability, Copy | Clone),
            ValueType::PathBuf | ValueType::OsString => capability == Clone,
            ValueType::File | ValueType::IoError => false,
            ValueType::Struct(name) | ValueType::Enum(name) => {
                if !self
                    .derives
                    .get(name)
                    .is_some_and(|set| set.contains(&capability))
                    || !visiting.insert(name)
                {
                    return false;
                }
                let result = self
                    .structs
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(|field| &field.ty)
                    .chain(
                        self.enums
                            .get(name)
                            .into_iter()
                            .flatten()
                            .flat_map(|variant| &variant.payload),
                    )
                    .all(|field| self.supports_inner(field, capability, visiting));
                visiting.remove(name.as_str());
                result
            }
            _ => ty
                .structural_children()
                .into_iter()
                .all(|field| self.supports_inner(field, capability, visiting)),
        }
    }

    pub(crate) fn contains_borrow(&self, ty: &ValueType) -> bool {
        fn visit(layouts: &TypeLayouts, ty: &ValueType, seen: &mut BTreeSet<String>) -> bool {
            if ty.is_borrowed() {
                return true;
            }
            if let Some(name) = ty.named() {
                if !seen.insert(name.to_owned()) {
                    return false;
                }
                return layouts
                    .structs
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(|field| &field.ty)
                    .chain(
                        layouts
                            .enums
                            .get(name)
                            .into_iter()
                            .flatten()
                            .flat_map(|variant| &variant.payload),
                    )
                    .any(|ty| visit(layouts, ty, seen));
            }
            if matches!(ty, ValueType::RawPtr(..)) {
                return false;
            }
            ty.structural_children()
                .into_iter()
                .any(|ty| visit(layouts, ty, seen))
        }
        visit(self, ty, &mut BTreeSet::new())
    }

    /// Whether a value owns heap storage directly or through an aggregate.
    /// Borrowed data never contributes to the enclosing value's destructor.
    pub fn needs_drop(&self, ty: &ValueType) -> bool {
        match ty {
            ValueType::Boxed(_)
            | ValueType::Vec(_)
            | ValueType::String
            | ValueType::Dyn(DynKind::Box | DynKind::Arc, _)
            | ValueType::PathBuf
            | ValueType::OsString
            | ValueType::FormatArgs
            | ValueType::File
            | ValueType::Shared(..)
            | ValueType::Table(..) => true,
            ValueType::Struct(name) => self
                .structs
                .get(name)
                .is_some_and(|fields| fields.iter().any(|field| self.needs_drop(&field.ty))),
            ValueType::Enum(name) => self.enums.get(name).is_some_and(|variants| {
                variants
                    .iter()
                    .flat_map(|variant| &variant.payload)
                    .any(|field| self.needs_drop(field))
            }),
            ValueType::Slice(..) => false,
            _ => ty
                .structural_children()
                .into_iter()
                .any(|child| self.needs_drop(child)),
        }
    }

    pub fn types(&self) -> impl Iterator<Item = ValueType> + '_ {
        self.structs
            .keys()
            .cloned()
            .map(ValueType::Struct)
            .chain(self.enums.keys().cloned().map(ValueType::Enum))
    }

    /// Include the transitive ABI of a by-value type in an interface.
    pub fn include(&mut self, ty: &ValueType, available: &Self) -> Result<(), String> {
        let builtin = match ty {
            ValueType::Struct(name)
                if !self.structs.contains_key(name) && !available.structs.contains_key(name) =>
            {
                IoOp::builtin_layout(name).map(|fields| (name, fields))
            }
            _ => None,
        };
        if let Some((name, fields)) = builtin {
            for field in &fields {
                self.include(&field.ty, available)?;
            }
            self.structs.insert(name.clone(), fields);
            return Ok(());
        }
        let (name, children): (_, Vec<_>) = match ty {
            ValueType::Ref { target, .. } => return self.include(target, available),
            ValueType::Struct(name) if !self.structs.contains_key(name) => {
                let fields = available
                    .structs
                    .get(name)
                    .ok_or_else(|| format!("unknown struct {name}"))?;
                self.structs.insert(name.clone(), fields.clone());
                (name, fields.iter().map(|field| &field.ty).collect())
            }
            ValueType::Enum(name) if !self.enums.contains_key(name) => {
                let variants = available
                    .enums
                    .get(name)
                    .ok_or_else(|| format!("unknown enum {name}"))?;
                self.enums.insert(name.clone(), variants.clone());
                (
                    name,
                    variants
                        .iter()
                        .flat_map(|variant| &variant.payload)
                        .collect(),
                )
            }
            _ => {
                for child in ty.structural_children() {
                    self.include(child, available)?;
                }
                return Ok(());
            }
        };
        if available.private.contains(name) {
            self.private.insert(name.clone());
        }
        if let Some(derives) = available.derives.get(name) {
            self.derives.insert(name.clone(), derives.clone());
        }
        for ty in children {
            self.include(ty, available)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FnSignature {
    pub params: Vec<ValueType>,
    pub result: ValueType,
}

impl FnSignature {
    pub fn i32(arity: usize) -> Self {
        Self {
            params: vec![ValueType::I32; arity],
            result: ValueType::I32,
        }
    }

    pub fn types(&self) -> impl Iterator<Item = &ValueType> {
        self.params.iter().chain(std::iter::once(&self.result))
    }
}

/// Stable rows for A6. Function parameter names and body provenance do not
/// participate in the interface. Struct field order and visibility do.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PublicInterface {
    pub functions: BTreeMap<String, FnSignature>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unsafe_functions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub foreign_functions: BTreeMap<String, ForeignFunction>,
    /// Qualified Rust spellings map to the original declaration, including
    /// re-exports. These rows grant lookup access independently of ABI rows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exports: BTreeMap<String, String>,
    /// Public functions, constants and struct constructors in the value namespace.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub value_exports: BTreeMap<String, String>,
    /// Public glob spellings with multiple targets, diagnosed on use.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ambiguous_type_exports: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ambiguous_value_exports: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub exported_modules: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constructors: BTreeMap<String, StructConstructor>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constants: BTreeMap<String, ConstantValue>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub statics: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, TypeAlias>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub methods: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generic_functions: BTreeMap<String, GenericFunctionSignature>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generic_structs: BTreeMap<String, GenericStructSignature>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub traits: BTreeMap<String, TraitSignature>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trait_impls: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trait_impl_items: BTreeMap<String, BTreeMap<String, TraitImplItems>>,
    /// Trait identity and owning impl identity index the implementation scheme.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generic_trait_impls: BTreeMap<String, BTreeMap<String, GenericTraitImplSignature>>,
    #[serde(flatten)]
    pub layouts: TypeLayouts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StructConstructor {
    Tuple,
    Unit,
}

/// A bit-exact literal payload, including NaNs and signed zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FloatValue {
    F32(u32),
    F64(u64),
}

impl FloatValue {
    pub fn ty(self) -> ValueType {
        match self {
            Self::F32(_) => ValueType::F32,
            Self::F64(_) => ValueType::F64,
        }
    }

    pub(crate) fn as_f64(self) -> f64 {
        match self {
            Self::F32(bits) => f64::from(f32::from_bits(bits)),
            Self::F64(bits) => f64::from_bits(bits),
        }
    }
}

/// Two portable JSON words retain all 128 bits in the CAS payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WideInteger(u64, u64);

impl WideInteger {
    pub(crate) fn new(bits: u128) -> Self {
        Self((bits >> 64) as u64, bits as u64)
    }

    pub(crate) fn bits(self) -> u128 {
        (u128::from(self.0) << 64) | u128::from(self.1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConstantValue {
    Integer(i64, IntWidth),
    WideInteger(WideInteger, IntWidth),
    Float(FloatValue),
    Char(char),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    Array(ValueType, Vec<ConstantValue>),
    Slice(ValueType, Vec<ConstantValue>),
    Tuple(Vec<ConstantValue>),
}

impl ConstantValue {
    pub(crate) fn ty(&self) -> ValueType {
        match self {
            Self::Integer(_, width) | Self::WideInteger(_, width) => (*width).into(),
            Self::Float(value) => value.ty(),
            Self::Char(_) => ValueType::Char,
            Self::Bool(_) => ValueType::Bool,
            Self::Str(_) => ValueType::Str,
            Self::Bytes(_) => ValueType::Slice(Box::new(ValueType::U8), false),
            Self::Array(element, values) => {
                ValueType::Array(Box::new(element.clone()), values.len())
            }
            Self::Slice(element, _) => ValueType::Slice(Box::new(element.clone()), false),
            Self::Tuple(values) => ValueType::Tuple(values.iter().map(Self::ty).collect()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TypeAlias {
    pub parameters: usize,
    pub target: TypePattern,
}

/// A6's type scheme. Parameter indices make alpha-renaming invisible to A6.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TypePattern {
    Concrete(ValueType),
    Parameter(usize),
    Const(ConstScalar),
    ConstArray(Box<TypePattern>, Box<TypePattern>),
    RawPtr(Box<TypePattern>, bool),
    Projection {
        receiver: Box<TypePattern>,
        trait_id: String,
        item: String,
    },
    Struct(String, Vec<TypePattern>),
    Ref(Box<TypePattern>, bool),
    Tuple(Vec<TypePattern>),
    Option(Box<TypePattern>),
    Result(Box<TypePattern>, Box<TypePattern>),
    Array(Box<TypePattern>, usize),
    Slice(Box<TypePattern>, bool),
    Boxed(Box<TypePattern>),
    Vec(Box<TypePattern>),
    Table(TableKind, Box<TypePattern>, Box<TypePattern>),
    Shared(SharedKind, Box<TypePattern>),
}

impl TypePattern {
    pub(crate) fn substitute(&self, args: &[Self]) -> Self {
        self.substitute_with(args, &|_, _, _| None)
    }

    pub(crate) fn substitute_with(
        &self,
        args: &[Self],
        project: &impl Fn(&Self, &str, &str) -> Option<Self>,
    ) -> Self {
        let recurse = |ty: &Self| ty.substitute_with(args, project);
        match self {
            Self::Parameter(index) => args[*index].clone(),
            Self::Const(value) => Self::Const(value.clone()),
            Self::ConstArray(inner, length) => {
                Self::ConstArray(Box::new(recurse(inner)), Box::new(recurse(length)))
            }
            Self::RawPtr(inner, mutable) => Self::RawPtr(Box::new(recurse(inner)), *mutable),
            Self::Projection {
                receiver,
                trait_id,
                item,
            } => {
                let receiver = recurse(receiver);
                project(&receiver, trait_id, item).unwrap_or_else(|| Self::Projection {
                    receiver: Box::new(receiver),
                    trait_id: trait_id.clone(),
                    item: item.clone(),
                })
            }
            Self::Concrete(ty) => Self::Concrete(ty.clone()),
            Self::Struct(id, fields) => {
                Self::Struct(id.clone(), fields.iter().map(recurse).collect())
            }
            Self::Ref(inner, mutable) => Self::Ref(Box::new(recurse(inner)), *mutable),
            Self::Tuple(fields) => Self::Tuple(fields.iter().map(recurse).collect()),
            Self::Option(inner) => Self::Option(Box::new(recurse(inner))),
            Self::Result(ok, err) => Self::Result(Box::new(recurse(ok)), Box::new(recurse(err))),
            Self::Array(inner, n) => Self::Array(Box::new(recurse(inner)), *n),
            Self::Slice(inner, mutable) => Self::Slice(Box::new(recurse(inner)), *mutable),
            Self::Boxed(inner) => Self::Boxed(Box::new(recurse(inner))),
            Self::Vec(inner) => Self::Vec(Box::new(recurse(inner))),
            Self::Shared(kind, inner) => Self::Shared(*kind, Box::new(recurse(inner))),
            Self::Table(kind, key, value) => {
                Self::Table(*kind, Box::new(recurse(key)), Box::new(recurse(value)))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GenericTraitImplSignature {
    pub receiver: TypePattern,
    pub parameters: usize,
    pub const_parameters: Vec<(usize, ValueType)>,
    pub bounds: Vec<BTreeSet<String>>,
    pub associated_bounds: Vec<AssociatedTypeBound>,
    pub associated_types: BTreeMap<String, TypePattern>,
    /// The declarations that own the concrete method instances.
    pub methods: BTreeMap<String, String>,
}

/// Scalar values that participate in generic argument identity.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConstScalar {
    Integer(IntWidth, u64, u64),
    Bool(bool),
    Char(char),
}

impl ConstScalar {
    pub(crate) fn constant(&self) -> ConstantValue {
        match *self {
            Self::Integer(width, low, high) if width.bits() == 128 => {
                ConstantValue::WideInteger(WideInteger(low, high), width)
            }
            Self::Integer(width, low, _) => ConstantValue::Integer(low as i64, width),
            Self::Bool(value) => ConstantValue::Bool(value),
            Self::Char(value) => ConstantValue::Char(value),
        }
    }

    pub(crate) fn from_constant(value: ConstantValue) -> Option<Self> {
        Some(match value {
            ConstantValue::Integer(bits, width) => Self::Integer(width, bits as u64, 0),
            ConstantValue::WideInteger(WideInteger(low, high), width) => {
                Self::Integer(width, low, high)
            }
            ConstantValue::Bool(value) => Self::Bool(value),
            ConstantValue::Char(value) => Self::Char(value),
            _ => return None,
        })
    }

    pub(crate) fn identity(&self) -> String {
        match self.constant() {
            ConstantValue::Integer(bits, width) if !width.signed() => (bits as u64).to_string(),
            ConstantValue::Integer(bits, _) => bits.to_string(),
            ConstantValue::WideInteger(bits, width) if width.signed() => {
                (bits.bits() as i128).to_string()
            }
            ConstantValue::WideInteger(bits, _) => bits.bits().to_string(),
            ConstantValue::Bool(value) => value.to_string(),
            ConstantValue::Char(value) => format!("{value:?}"),
            _ => unreachable!("const scalar"),
        }
    }

    pub(crate) fn length(&self) -> Option<usize> {
        match *self {
            Self::Integer(IntWidth::Usize, bits, 0) => usize::try_from(bits).ok(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GenericFunctionSignature {
    pub parameters: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsafe_call: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub const_parameters: Vec<(usize, ValueType)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bounds: Vec<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_bounds: Vec<AssociatedTypeBound>,
    pub inputs: Vec<TypePattern>,
    pub result: TypePattern,
}

/// Method schemes use parameter zero for `Self`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TraitSignature {
    pub public: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dyn_incompatible: Option<String>,
    pub methods: BTreeMap<String, GenericFunctionSignature>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub associated_functions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub supertraits: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub associated_types: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constants: BTreeMap<String, AssociatedConstSignature>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub default_methods: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssociatedTypeBound {
    pub parameter: usize,
    pub trait_id: String,
    pub item: String,
    pub expected: TypePattern,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssociatedConstSignature {
    pub ty: TypePattern,
    pub has_default: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TraitImplItems {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub types: BTreeMap<String, ValueType>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constants: BTreeMap<String, ConstantValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GenericStructSignature {
    pub parameters: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub const_parameters: Vec<(usize, ValueType)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bounds: Vec<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_bounds: Vec<AssociatedTypeBound>,
    pub public: bool,
    pub fields: Vec<(String, TypePattern, bool)>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub derives: BTreeSet<BuiltinTrait>,
}

impl PublicInterface {
    pub fn legacy_i32(functions: &BTreeMap<String, usize>) -> Self {
        Self {
            functions: functions
                .iter()
                .map(|(name, arity)| (name.clone(), FnSignature::i32(*arity)))
                .collect(),
            ..Self::default()
        }
    }
}

/// Identifies one `let`-bound local within a single function body. Scoped
/// per-function (not globally unique), assigned by whichever frontend
/// lowers that function.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct LocalId(pub u32);

/// Identifies a callable function by name within a [`Program`]. A thin
/// wrapper over `String` (not an interned/validated handle yet) --
/// resolving a `Call`'s `FnId` against `Program::functions` is the
/// consuming code's job (`interpreter.rs` does this at evaluation time).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct FnId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MatchPattern {
    Variant { index: usize, fields: Vec<Self> },
    Product(Vec<Self>),
    Literal(ConstantValue),
    Binding(LocalId),
    Or(Vec<Self>),
    Wildcard,
}

impl MatchPattern {
    pub(crate) fn visit_bindings(&mut self, visit: &mut impl FnMut(&mut LocalId)) {
        match self {
            Self::Binding(id) => visit(id),
            Self::Variant { fields, .. } | Self::Product(fields) | Self::Or(fields) => {
                for field in fields {
                    field.visit_bindings(visit);
                }
            }
            Self::Literal(_) | Self::Wildcard => {}
        }
    }

    pub(crate) fn binding_ids(&self) -> BTreeSet<LocalId> {
        match self {
            Self::Binding(id) => BTreeSet::from([*id]),
            Self::Variant { fields, .. } | Self::Product(fields) | Self::Or(fields) => {
                fields.iter().flat_map(Self::binding_ids).collect()
            }
            Self::Literal(_) | Self::Wildcard => BTreeSet::new(),
        }
    }

    pub(crate) fn alternatives(&self) -> Vec<Self> {
        let (index, fields) = match self {
            Self::Or(patterns) => return patterns.iter().flat_map(Self::alternatives).collect(),
            Self::Variant { index, fields } => (Some(*index), fields),
            Self::Product(fields) => (None, fields),
            pattern => return vec![pattern.clone()],
        };
        let mut choices = vec![Vec::new()];
        for field in fields {
            let column = field.alternatives();
            choices = choices
                .into_iter()
                .flat_map(|row| {
                    column.iter().map(move |pattern| {
                        let mut row = row.clone();
                        row.push(pattern.clone());
                        row
                    })
                })
                .collect();
        }
        choices
            .into_iter()
            .map(|fields| match index {
                Some(index) => Self::Variant { index, fields },
                None => Self::Product(fields),
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<Expr>,
    pub body: Expr,
}

/// Typed operations on contiguous storage. View and index operands retain
/// their storage identity. Slice bounds are half-open, with omitted bounds
/// supplied by the storage itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CollectionOp {
    Array(ValueType),
    Repeat(usize),
    ArrayRef(bool),
    Bytes(Vec<u8>, bool),
    StaticRef(String, ConstantValue),
    /// An item reads the address and type of a separately owned static.
    StaticAddress(String, ValueType),
    Index,
    TakeIndex,
    View {
        mutable: bool,
        start: bool,
        end: bool,
    },
    Len,
    AsStr,
    BoxNew,
    VecNew(ValueType),
    Push,
    Pop,
    StringNew,
    PushStr,
    Drop,
    CloneValue,
    Equal,
    Library(LibraryOp),
    Numeric(NumericOp),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NumericOp {
    FromBytes(IntWidth, bool),
    ToBytes(IntWidth, bool),
    Checked(IntWidth, Arithmetic),
    Saturating(IntWidth, bool),
    Rotate(IntWidth, bool),
    FloatBits { wide: bool, from_bits: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Arithmetic {
    Add,
    Sub,
    Mul,
}

impl NumericOp {
    pub(crate) fn signature(self) -> (Vec<ValueType>, ValueType) {
        let bytes = |width: IntWidth| {
            ValueType::Array(Box::new(ValueType::U8), (width.bits() / 8) as usize)
        };
        match self {
            Self::FromBytes(width, _) => (vec![bytes(width)], width.into()),
            Self::ToBytes(width, _) => (vec![width.into()], bytes(width)),
            Self::Checked(w, _) => (vec![w.into(), w.into()], ValueType::option(w.into())),
            Self::Saturating(w, _) => (vec![w.into(), w.into()], w.into()),
            Self::Rotate(w, _) => (vec![w.into(), ValueType::U32], w.into()),
            Self::FloatBits { wide, from_bits } => {
                let (float, bits) = if wide {
                    (ValueType::F64, ValueType::U64)
                } else {
                    (ValueType::F32, ValueType::U32)
                };
                if from_bits {
                    (vec![bits], float)
                } else {
                    (vec![float], bits)
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TableOp {
    Insert,
    Get,
    Contains,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PointerOp {
    Null(ValueType),
    Data { mutable: bool, element: ValueType },
    IsNull,
    Offset(PointerOffset),
    Read,
    Write,
    CopyNonoverlapping,
    Slice(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PointerOffset {
    Add,
    Sub,
    Offset,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForeignFunction {
    pub symbol: String,
    pub signature: FnSignature,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LibraryOp {
    X86Feature(crate::x86_features::X86Feature),
    Pointer(PointerOp),
    ForeignCall(ForeignFunction),
    TableNew(ValueType),
    Table(TableOp),
    SharedNew(SharedKind),
    Lock(SharedKind, ValueType),
    Cell(CellOp),
    Compare,
    PartialCompare,
    CompareTest(IntOp),
    MinMax {
        max: bool,
    },
    Swap,
    Replace,
    Unwrap,
    IsSuccess(bool),
    EnumTag,
    EnumField(usize, usize),
    StringFromUtf8,
    CharFromCode,
    QuoteDebug,
    DynUpcast {
        kind: DynKind,
        trait_id: String,
        methods: Vec<FnId>,
    },
    DynBorrow(bool),
    DynCall {
        slot: usize,
        mutable: bool,
        signature: FnSignature,
    },
    Io(IoOp),
    Format(Vec<String>),
    MakeFormatArgs,
    FormatArgsIntoString,
    Trap(ValueType),
    WriteText,
    FormatHex(HexFormat),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CellOp {
    Get,
    Replace { return_old: bool },
    AsPtr(ValueType),
    Borrow { mutable: bool },
    IntoInner,
}

impl CellOp {
    pub(crate) fn borrow_kind(mutable: bool) -> SharedKind {
        if mutable {
            SharedKind::CellRefMut
        } else {
            SharedKind::CellRef
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HexFormat {
    pub upper: bool,
    pub prefix: bool,
    pub width: u8,
    pub zero: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IoOp {
    PathView,
    PathOwned,
    PathJoin,
    PathToStr,
    FileOpen { create: bool },
    FileRead,
    FileWrite,
    Read,
    Write,
    Remove,
    ErrorCode,
    ErrorKind,
    ErrorFromCode,
    EnvVar { os: bool },
    Print { stderr: bool },
    Exit,
    OsView,
    OsOwned,
    OsBytes,
    OsLossy,
    OsIntoString,
    CommandNew,
    CommandArg,
    CompilerQuery,
    ExitSucceeded,
    PathDisplay,
    StrStartsWith,
    StrReplace,
    StrSplit,
    SplitNext,
    SplitNth,
    StrFromUtf8,
    ParseU32,
}

impl IoOp {
    pub(crate) const COMMAND: &str = "$lib::process::Command";
    pub(crate) const EXIT_STATUS: &str = "$lib::process::ExitStatus";
    pub(crate) const PATH_DISPLAY: &str = "$lib::path::Display";
    pub(crate) const COMMAND_OUTPUT: &str = "$lib::process::Output";

    pub(crate) const SPLIT: &str = "$lib::str::Split";
    pub(crate) const UTF8_ERROR: &str = "$lib::str::Utf8Error";
    pub(crate) const PARSE_INT_ERROR: &str = "$lib::num::ParseIntError";

    pub(crate) fn builtin_layout(name: &str) -> Option<Vec<StructField>> {
        match name {
            Self::COMMAND_OUTPUT => Some(Self::query_layout()),
            Self::EXIT_STATUS => Some(vec![StructField {
                name: "code".into(),
                ty: ValueType::I32,
                public: false,
            }]),
            Self::PATH_DISPLAY => Some(vec![StructField {
                name: "text".into(),
                ty: ValueType::String,
                public: false,
            }]),
            Self::COMMAND => Some(
                [
                    ("program", ValueType::OsString),
                    ("args", ValueType::Vec(Box::new(ValueType::OsString))),
                ]
                .into_iter()
                .map(|(name, ty)| StructField {
                    name: name.into(),
                    ty,
                    public: false,
                })
                .collect(),
            ),
            Self::SPLIT => Some(
                [
                    ("rest", ValueType::Str),
                    ("separator", ValueType::Str),
                    ("done", ValueType::Bool),
                    ("leading", ValueType::Bool),
                ]
                .into_iter()
                .map(|(name, ty)| StructField {
                    name: name.into(),
                    ty,
                    public: false,
                })
                .collect(),
            ),
            Self::UTF8_ERROR | Self::PARSE_INT_ERROR => Some(Vec::new()),
            _ => None,
        }
    }

    pub(crate) fn layout_type(self) -> Option<ValueType> {
        match self {
            Self::CommandNew | Self::CommandArg => Some(Self::command_type()),
            Self::ExitSucceeded => Some(ValueType::Struct(Self::EXIT_STATUS.into())),
            Self::PathDisplay => Some(ValueType::Struct(Self::PATH_DISPLAY.into())),
            Self::CompilerQuery => Some(ValueType::Tuple(vec![
                Self::command_type(),
                Self::query_result(),
            ])),
            Self::StrSplit | Self::SplitNext | Self::SplitNth => Some(Self::split_type()),
            Self::StrFromUtf8 => Some(Self::text_result(ValueType::Str, Self::UTF8_ERROR)),
            Self::ParseU32 => Some(Self::text_result(ValueType::U32, Self::PARSE_INT_ERROR)),
            _ => None,
        }
    }

    pub(crate) fn command_type() -> ValueType {
        ValueType::Struct(Self::COMMAND.into())
    }

    pub(crate) fn split_type() -> ValueType {
        ValueType::Struct(Self::SPLIT.into())
    }

    pub(crate) fn text_result(ty: ValueType, error: &str) -> ValueType {
        ValueType::Result(Box::new(ty), Box::new(ValueType::Struct(error.into())))
    }

    pub(crate) fn query_result() -> ValueType {
        Self::result(ValueType::Struct(Self::COMMAND_OUTPUT.into()))
    }

    pub(crate) fn query_layout() -> Vec<StructField> {
        [
            ("status", ValueType::Struct(Self::EXIT_STATUS.into())),
            ("stdout", ValueType::Vec(Box::new(ValueType::U8))),
            ("stderr", ValueType::Vec(Box::new(ValueType::U8))),
        ]
        .into_iter()
        .map(|(name, ty)| StructField {
            name: name.into(),
            ty,
            public: true,
        })
        .collect()
    }

    pub(crate) fn result(ty: ValueType) -> ValueType {
        ValueType::Result(Box::new(ty), Box::new(ValueType::IoError))
    }

    pub(crate) fn env_result(os: bool) -> ValueType {
        if os {
            ValueType::option(ValueType::OsString)
        } else {
            Self::result(ValueType::String)
        }
    }

    pub(crate) fn bytes(ty: &ValueType) -> bool {
        matches!(
            ty.referent(),
            ValueType::Str
                | ValueType::String
                | ValueType::Slice(..)
                | ValueType::Vec(_)
                | ValueType::Array(..)
        ) && ty
            .referent()
            .element()
            .is_none_or(|element| *element == ValueType::U8)
    }

    pub(crate) fn path(ty: &ValueType) -> bool {
        matches!(
            ty.referent(),
            ValueType::Path
                | ValueType::PathBuf
                | ValueType::Str
                | ValueType::String
                | ValueType::OsStr
                | ValueType::OsString
        )
    }

    pub(crate) fn os(ty: &ValueType) -> bool {
        matches!(ty.referent(), ValueType::OsStr | ValueType::OsString)
    }
}

impl CollectionOp {
    /// Which operands are read without transferring ownership.
    pub(crate) fn reads_operand(&self, index: usize) -> bool {
        matches!(
            self,
            Self::CloneValue
                | Self::Equal
                | Self::Library(
                    LibraryOp::Compare
                        | LibraryOp::PartialCompare
                        | LibraryOp::CompareTest(_)
                        | LibraryOp::IsSuccess(_)
                        | LibraryOp::EnumTag
                        | LibraryOp::EnumField(..)
                        | LibraryOp::StringFromUtf8
                        | LibraryOp::QuoteDebug
                        | LibraryOp::Io(
                            IoOp::StrStartsWith
                                | IoOp::StrReplace
                                | IoOp::StrSplit
                                | IoOp::StrFromUtf8
                                | IoOp::ParseU32
                        )
                )
        ) || (index == 0
            && matches!(
                self,
                Self::Len
                    | Self::View { .. }
                    | Self::AsStr
                    | Self::Index
                    | Self::TakeIndex
                    | Self::Library(
                        LibraryOp::DynBorrow(_)
                            | LibraryOp::DynCall { .. }
                            | LibraryOp::Pointer(PointerOp::Data { .. })
                    )
                    | Self::Library(LibraryOp::Io(
                        IoOp::PathView
                            | IoOp::PathDisplay
                            | IoOp::ExitSucceeded
                            | IoOp::PathToStr
                            | IoOp::PathJoin
                            | IoOp::OsView
                            | IoOp::OsBytes
                            | IoOp::OsLossy
                            | IoOp::ErrorCode
                            | IoOp::ErrorKind
                    ))
            ))
    }
}

/// The owned expression grammar. Every variant carries the [`Provenance`]
/// of the exact source construct it was lowered from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Expr {
    /// Unsigned 64-bit literals use the full bit pattern of the i64 field.
    IntLit(i64, IntWidth, #[serde(skip)] Provenance),
    WideIntLit(WideInteger, IntWidth, #[serde(skip)] Provenance),
    FloatLit(FloatValue, #[serde(skip)] Provenance),
    CharLit(char, #[serde(skip)] Provenance),
    Neg(Box<Expr>, #[serde(skip)] Provenance),
    /// A statement branch in expression position. Fallthrough yields unit.
    Branch(Box<Stmt>, #[serde(skip)] Provenance),
    BoolLit(bool, #[serde(skip)] Provenance),
    Unit(#[serde(skip)] Provenance),
    /// Field initializers retain source evaluation order.
    Struct(String, Vec<(String, Expr)>, #[serde(skip)] Provenance),
    Field(Box<Expr>, String, #[serde(skip)] Provenance),
    /// Address of a parameter, local, dereferenced reference, or its field.
    Borrow(Box<Expr>, bool, #[serde(skip)] Provenance),
    Deref(Box<Expr>, #[serde(skip)] Provenance),
    /// Assignment evaluates the value before the destination place.
    Assign(Box<Expr>, Box<Expr>, #[serde(skip)] Provenance),
    Variant(String, usize, Vec<Expr>, #[serde(skip)] Provenance),
    Match(Box<Expr>, Vec<MatchArm>, #[serde(skip)] Provenance),
    /// Reference to the enclosing function's `n`-th parameter.
    Param(usize, #[serde(skip)] Provenance),
    /// Reference to a `let`-bound local, by the [`LocalId`] its introducing
    /// [`Expr::Let`] assigned.
    Local(LocalId, #[serde(skip)] Provenance),
    /// Wrapping (two's-complement, no overflow trap) addition -- `rustc`'s
    /// `i32::wrapping_add`/Nim's `+%`.
    WrappingAdd(Box<Expr>, Box<Expr>, #[serde(skip)] Provenance),
    WrappingSub(Box<Expr>, Box<Expr>, #[serde(skip)] Provenance),
    WrappingMul(Box<Expr>, Box<Expr>, #[serde(skip)] Provenance),
    /// Whether an integer expression is nonzero.
    NotEqZero(Box<Expr>, #[serde(skip)] Provenance),
    BoolNot(Box<Expr>, #[serde(skip)] Provenance),
    /// Call another function (by name, looked up in the same
    /// [`Program::functions`] map) with the given argument expressions, in
    /// left-to-right source order.
    Call(FnId, Vec<Expr>, #[serde(skip)] Provenance),
    /// `let LocalId = value; body` -- `value` is evaluated exactly once,
    /// before `body`, and bound to `LocalId` for every [`Expr::Local`]
    /// reference inside `body`. The single-evaluation, in-order binding
    /// primitive `transform::anf_insert` relies on structurally.
    Let {
        local: LocalId,
        value: Box<Expr>,
        body: Box<Expr>,
        #[serde(skip)]
        provenance: Provenance,
    },
    IntBinary(IntOp, Box<Expr>, Box<Expr>, #[serde(skip)] Provenance),
    Cast(Box<Expr>, ValueType, #[serde(skip)] Provenance),
    Tuple(Vec<Expr>, #[serde(skip)] Provenance),
    TupleField(Box<Expr>, usize, #[serde(skip)] Provenance),
    PreludeVariant(ValueType, usize, Vec<Expr>, #[serde(skip)] Provenance),
    Try(Box<Expr>, Option<FnId>, #[serde(skip)] Provenance),
    Collection(CollectionOp, Vec<Expr>, #[serde(skip)] Provenance),
    Loop {
        condition: Option<Box<Expr>>,
        body: Box<Stmt>,
        result: ValueType,
        #[serde(skip)]
        provenance: Provenance,
    },
}

// Keep the mutable projection walk on the same owned IR grammar as the read walk.
macro_rules! visit_order {
    (before (), $visit:ident, $node:ident) => {
        $visit($node)
    };
    (after (mut), $visit:ident, $node:ident) => {
        $visit($node)
    };
    ($position:ident ($($mutability:tt)?), $visit:ident, $node:ident) => {};
}

macro_rules! expr_walk {
    ($walk:ident, $walk_exprs:ident, $walk_both:ident, $walk_all:ident $(, $mutability:tt)?) => {
        /// Visits expressions in structural order.
        pub fn $walk(&$($mutability)? self, visit: &mut impl FnMut(&$($mutability)? Self)) {
            self.$walk_both(visit, &mut |_| {});
        }

        fn $walk_both(
            &$($mutability)? self,
            visit: &mut impl FnMut(&$($mutability)? Self),
            visit_stmt: &mut impl FnMut(&$($mutability)? Stmt),
        ) {
            visit_order!(before ($($mutability)?), visit, self);
            match self {
                Self::IntLit(..)
                | Self::WideIntLit(..)
                | Self::FloatLit(..)
                | Self::CharLit(..)
                | Self::BoolLit(..)
                | Self::Unit(..)
                | Self::Param(..)
                | Self::Local(..) => {}
                Self::Field(value, ..)
                | Self::TupleField(value, ..)
                | Self::Cast(value, ..)
                | Self::Try(value, ..)
                | Self::Borrow(value, ..)
                | Self::Deref(value, _)
                | Self::NotEqZero(value, _)
                | Self::Neg(value, _)
                | Self::BoolNot(value, _) => value.$walk_both(visit, visit_stmt),
                Self::Assign(a, b, _)
                | Self::IntBinary(_, a, b, _)
                | Self::WrappingAdd(a, b, _)
                | Self::WrappingSub(a, b, _)
                | Self::WrappingMul(a, b, _)
                | Self::Let {
                    value: a, body: b, ..
                } => {
                    a.$walk_both(visit, visit_stmt);
                    b.$walk_both(visit, visit_stmt);
                }
                Self::Call(_, args, _)
                | Self::Variant(_, _, args, _)
                | Self::Collection(_, args, _)
                | Self::Tuple(args, _)
                | Self::PreludeVariant(_, _, args, _) => {
                    for arg in args {
                        arg.$walk_both(visit, visit_stmt);
                    }
                }
                Self::Struct(_, fields, _) => {
                    for (_, value) in fields {
                        value.$walk_both(visit, visit_stmt);
                    }
                }
                Self::Match(value, arms, _) => {
                    value.$walk_both(visit, visit_stmt);
                    for arm in arms {
                        if let Some(guard) = &$($mutability)? arm.guard {
                            guard.$walk_both(visit, visit_stmt);
                        }
                        arm.body.$walk_both(visit, visit_stmt);
                    }
                }
                Self::Branch(body, _) => body.$walk_all(visit, visit_stmt),
                Self::Loop {
                    condition, body, ..
                } => {
                    if let Some(condition) = condition {
                        condition.$walk_both(visit, visit_stmt);
                    }
                    body.$walk_all(visit, visit_stmt);
                }
            }
            visit_order!(after ($($mutability)?), visit, self);
        }
    };
}

macro_rules! stmt_walk {
    ($walk:ident, $walk_exprs:ident, $walk_both:ident, $walk_all:ident $(, $mutability:tt)?) => {
        pub fn $walk_exprs(&$($mutability)? self, visit: &mut impl FnMut(&$($mutability)? Expr)) {
            self.$walk_all(visit, &mut |_| {});
        }

        pub(crate) fn $walk_all(
            &$($mutability)? self,
            visit: &mut impl FnMut(&$($mutability)? Expr),
            visit_stmt: &mut impl FnMut(&$($mutability)? Stmt),
        ) {
            match self {
                Self::Return(expr, _) | Self::Break(expr, _) => expr.$walk_both(visit, visit_stmt),
                Self::ReturnUnit(_) | Self::Fallthrough(_) | Self::Continue(_) => {}
                Self::Let { value, body, .. }
                | Self::Eval {
                    expr: value, body, ..
                } => {
                    value.$walk_both(visit, visit_stmt);
                    body.$walk_all(visit, visit_stmt);
                }
                Self::If {
                    cond, then, els, ..
                }
                | Self::IfThen {
                    cond, then, els, ..
                } => {
                    cond.$walk_both(visit, visit_stmt);
                    then.$walk_all(visit, visit_stmt);
                    els.$walk_all(visit, visit_stmt);
                    if let Self::IfThen { next, .. } = self {
                        next.$walk_all(visit, visit_stmt);
                    }
                }
            }
            visit_stmt(self);
        }
    };
}

macro_rules! provenance_accessors {
    ($value:ident, $($pattern:pat_param)|+) => {
        pub fn provenance(&self) -> &Provenance {
            match self { $($pattern)|+ => $value }
        }

        fn provenance_mut(&mut self) -> &mut Provenance {
            match self { $($pattern)|+ => $value }
        }
    };
}

impl Expr {
    expr_walk!(walk, walk_exprs, walk_both, walk_all);
    expr_walk!(walk_mut, walk_exprs_mut, walk_both_mut, walk_all_mut, mut);

    provenance_accessors!(
        p,
        Expr::IntLit(_, _, p)
            | Expr::WideIntLit(_, _, p)
            | Expr::FloatLit(_, p)
            | Expr::CharLit(_, p)
            | Expr::Neg(_, p)
            | Expr::Branch(_, p)
            | Expr::BoolLit(_, p)
            | Expr::Unit(p)
            | Expr::Struct(_, _, p)
            | Expr::Field(_, _, p)
            | Expr::Borrow(_, _, p)
            | Expr::Deref(_, p)
            | Expr::Assign(_, _, p)
            | Expr::Variant(_, _, _, p)
            | Expr::Match(_, _, p)
            | Expr::Param(_, p)
            | Expr::Local(_, p)
            | Expr::WrappingAdd(_, _, p)
            | Expr::WrappingSub(_, _, p)
            | Expr::WrappingMul(_, _, p)
            | Expr::NotEqZero(_, p)
            | Expr::BoolNot(_, p)
            | Expr::Call(_, _, p)
            | Expr::IntBinary(_, _, _, p)
            | Expr::Cast(_, _, p)
            | Expr::Tuple(_, p)
            | Expr::TupleField(_, _, p)
            | Expr::PreludeVariant(_, _, _, p)
            | Expr::Collection(_, _, p)
            | Expr::Try(_, _, p)
            | Expr::Loop { provenance: p, .. }
            | Expr::Let { provenance: p, .. }
    );
}

/// A function body is a `Stmt`. `Let` sequences a source-level `let NAME =
/// EXPR;` statement (as it actually appears in Rust/Nim surface syntax --
/// always a statement there, never an expression position) ahead of the
/// rest of the body; `body` is everything that follows in the same block.
/// This is distinct from [`Expr::Let`], which binds a value at an
/// *expression* position -- `transform::anf_insert` needs that form to
/// hoist a call-containing sub-expression in the middle of an arithmetic
/// tree, a position `Stmt::Let` cannot reach (it can only wrap a whole
/// statement, not a sub-expression). Both forms bind their `LocalId`
/// exactly once, evaluated before anything that can reference it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Stmt {
    Let {
        local: LocalId,
        value: Expr,
        body: Box<Stmt>,
        #[serde(skip)]
        provenance: Provenance,
    },
    If {
        cond: Expr,
        then: Box<Stmt>,
        els: Box<Stmt>,
        #[serde(skip)]
        provenance: Provenance,
    },
    /// Run one branch, then run the shared continuation on fallthrough.
    IfThen {
        cond: Expr,
        then: Box<Stmt>,
        els: Box<Stmt>,
        next: Box<Stmt>,
        #[serde(skip)]
        provenance: Provenance,
    },
    Eval {
        expr: Expr,
        body: Box<Stmt>,
        #[serde(skip)]
        provenance: Provenance,
    },
    /// End a branch of an `IfThen` and resume its continuation.
    Fallthrough(#[serde(skip)] Provenance),
    Return(Expr, #[serde(skip)] Provenance),
    ReturnUnit(#[serde(skip)] Provenance),
    Break(Expr, #[serde(skip)] Provenance),
    Continue(#[serde(skip)] Provenance),
}

impl Stmt {
    stmt_walk!(walk, walk_exprs, walk_both, walk_all);
    stmt_walk!(walk_mut, walk_exprs_mut, walk_both_mut, walk_all_mut, mut);

    pub fn has_memory_ops(&self) -> bool {
        let mut found = false;
        self.walk_exprs(&mut |expr| {
            found |= matches!(
                expr,
                Expr::Borrow(..) | Expr::Deref(..) | Expr::Assign(..) | Expr::Collection(..)
            )
        });
        found
    }

    provenance_accessors!(
        p,
        Stmt::Let { provenance: p, .. }
            | Stmt::If { provenance: p, .. }
            | Stmt::IfThen { provenance: p, .. }
            | Stmt::Eval { provenance: p, .. }
            | Stmt::Return(_, p)
            | Stmt::ReturnUnit(p)
            | Stmt::Fallthrough(p)
            | Stmt::Break(_, p)
            | Stmt::Continue(p)
    );
}

/// A function's parameter names and types, result type, body, and source
/// provenance. The interpreter records calls as they occur during evaluation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FnFact {
    pub name: String,
    pub params: Vec<(String, ValueType)>,
    pub return_type: ValueType,
    pub body: Stmt,
    #[serde(skip)]
    pub provenance: Provenance,
}

impl FnFact {
    pub(crate) fn visit_provenance_mut(&mut self, mut visit: impl FnMut(&mut Provenance)) {
        use std::cell::RefCell;
        visit(&mut self.provenance);
        let visit = RefCell::new(visit);
        self.body.walk_all_mut(
            &mut |expr| visit.borrow_mut()(expr.provenance_mut()),
            &mut |stmt| visit.borrow_mut()(stmt.provenance_mut()),
        );
    }

    pub fn signature(&self) -> FnSignature {
        FnSignature {
            params: self.params.iter().map(|(_, ty)| ty.clone()).collect(),
            result: self.return_type.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Program {
    pub functions: BTreeMap<String, FnFact>,
    pub layouts: TypeLayouts,
}

impl Program {
    pub fn insert(&mut self, fact: FnFact) {
        self.functions.insert(fact.name.clone(), fact);
    }
}

/// Detects calls for consumers of the call trace. Transformations that
/// reason about memory effects also check for address and storage operations.
pub fn expr_contains_call(expr: &Expr) -> bool {
    let mut found = false;
    expr.walk(&mut |expr| found |= matches!(expr, Expr::Call(..)));
    found
}

pub fn stmt_contains_call(stmt: &Stmt) -> bool {
    let mut found = false;
    stmt.walk_exprs(&mut |expr| found |= matches!(expr, Expr::Call(..)));
    found
}

/// The highest [`LocalId`] number referenced or bound anywhere in `expr`
/// (both a binding site, `Expr::Let`'s own `local`, and a use site,
/// `Expr::Local`), or `None` if it contains no local at all. Used by any
/// transformation that introduces *new* `LocalId`s (e.g.
/// `transform::anf_insert`) to pick a starting counter that cannot collide
/// with a `LocalId` already in scope -- a fresh id that happens to equal
/// an existing one is a real correctness bug, not just a naming
/// oddity: the interpreter's `Let`-scoping (save the previous binding,
/// restore it afterward) is only correct when the *same* numeric id always
/// refers to the *same* logical binding at any position that can observe
/// both; reusing a number for a genuinely different binding lets a later
/// read of the original variable resolve to the new one instead.
pub fn max_local_id_in_expr(expr: &Expr) -> Option<u32> {
    match expr {
        Expr::IntLit(..)
        | Expr::WideIntLit(..)
        | Expr::FloatLit(..)
        | Expr::CharLit(..)
        | Expr::BoolLit(..)
        | Expr::Unit(..)
        | Expr::Param(..) => None,
        Expr::Local(id, _) => Some(id.0),
        Expr::IntBinary(_, a, b, _)
        | Expr::WrappingAdd(a, b, _)
        | Expr::WrappingSub(a, b, _)
        | Expr::WrappingMul(a, b, _) => max_opt(max_local_id_in_expr(a), max_local_id_in_expr(b)),
        Expr::Neg(inner, _)
        | Expr::NotEqZero(inner, _)
        | Expr::BoolNot(inner, _)
        | Expr::Field(inner, ..)
        | Expr::TupleField(inner, ..)
        | Expr::Cast(inner, ..)
        | Expr::Try(inner, ..)
        | Expr::Borrow(inner, ..)
        | Expr::Deref(inner, _) => max_local_id_in_expr(inner),
        Expr::Assign(place, value, _) => {
            max_opt(max_local_id_in_expr(place), max_local_id_in_expr(value))
        }
        Expr::Struct(_, fields, _) => fields
            .iter()
            .filter_map(|(_, value)| max_local_id_in_expr(value))
            .max(),
        Expr::Call(_, args, _)
        | Expr::Variant(_, _, args, _)
        | Expr::PreludeVariant(_, _, args, _)
        | Expr::Collection(_, args, _)
        | Expr::Tuple(args, _) => args.iter().filter_map(max_local_id_in_expr).max(),
        Expr::Match(value, arms, _) => {
            let arm_max = arms
                .iter()
                .filter_map(|arm| {
                    let bindings = arm.pattern.binding_ids().iter().map(|id| id.0).max();
                    let guard = arm.guard.as_ref().and_then(max_local_id_in_expr);
                    max_opt(max_opt(bindings, guard), max_local_id_in_expr(&arm.body))
                })
                .max();
            max_opt(max_local_id_in_expr(value), arm_max)
        }
        Expr::Branch(body, _) => max_local_id_in_stmt(body),
        Expr::Loop {
            condition, body, ..
        } => max_opt(
            condition.as_deref().and_then(max_local_id_in_expr),
            max_local_id_in_stmt(body),
        ),
        Expr::Let {
            local, value, body, ..
        } => max_opt(
            Some(local.0),
            max_opt(max_local_id_in_expr(value), max_local_id_in_expr(body)),
        ),
    }
}

pub fn max_local_id_in_stmt(stmt: &Stmt) -> Option<u32> {
    match stmt {
        Stmt::Let {
            local, value, body, ..
        } => max_opt(
            Some(local.0),
            max_opt(max_local_id_in_expr(value), max_local_id_in_stmt(body)),
        ),
        Stmt::If {
            cond, then, els, ..
        } => max_opt(
            max_local_id_in_expr(cond),
            max_opt(max_local_id_in_stmt(then), max_local_id_in_stmt(els)),
        ),
        Stmt::Return(expr, _) | Stmt::Break(expr, _) => max_local_id_in_expr(expr),
        Stmt::IfThen {
            cond,
            then,
            els,
            next,
            ..
        } => [
            max_local_id_in_expr(cond),
            max_local_id_in_stmt(then),
            max_local_id_in_stmt(els),
            max_local_id_in_stmt(next),
        ]
        .into_iter()
        .flatten()
        .max(),
        Stmt::Eval { expr, body, .. } => {
            max_opt(max_local_id_in_expr(expr), max_local_id_in_stmt(body))
        }
        Stmt::ReturnUnit(_) | Stmt::Fallthrough(_) | Stmt::Continue(_) => None,
    }
}

fn max_opt(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(crate) fn debug_ascii_escape(byte: u8, quote: u8) -> Option<String> {
    Some(match byte {
        0 => r"\0".into(),
        b'\t' => r"\t".into(),
        b'\n' => r"\n".into(),
        b'\r' => r"\r".into(),
        b'\\' => r"\\".into(),
        byte if byte == quote => format!("\\{}", char::from(byte)),
        byte if byte.is_ascii_control() => format!("\\u{{{byte:x}}}"),
        _ => return None,
    })
}
