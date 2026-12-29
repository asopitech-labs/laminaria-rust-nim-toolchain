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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourcePosition {
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpan {
    pub start: SourcePosition,
    pub end: SourcePosition,
}

/// Where an IR node actually came from: which file, which language, and
/// which exact span in that file's text -- the concrete answer to "does
/// this IR carry source positions," which the hand-transcribed fixture
/// this generalizes never had to answer because it was never derived from
/// a real parse in the first place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub source_file: PathBuf,
    pub span: SourceSpan,
    pub language: SourceLanguage,
}

/// Fixed integer bit width carried by an integer literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntWidth {
    I32,
    I64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum ValueType {
    I32,
    I64,
    Bool,
    Unit,
    Struct(String),
    Enum(String),
}

impl ValueType {
    pub fn named(&self) -> Option<&str> {
        match self {
            Self::Struct(name) | Self::Enum(name) => Some(name),
            _ => None,
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(self, Self::I32 | Self::I64)
    }
}

impl From<IntWidth> for ValueType {
    fn from(width: IntWidth) -> Self {
        match width {
            IntWidth::I32 => Self::I32,
            IntWidth::I64 => Self::I64,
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
}

impl TypeLayouts {
    pub fn types(&self) -> impl Iterator<Item = ValueType> + '_ {
        self.structs
            .keys()
            .cloned()
            .map(ValueType::Struct)
            .chain(self.enums.keys().cloned().map(ValueType::Enum))
    }

    /// Include the transitive ABI of a by-value type in an interface.
    pub fn include(&mut self, ty: &ValueType, available: &Self) -> Result<(), String> {
        let (name, children): (_, Vec<_>) = match ty {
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
            _ => return Ok(()),
        };
        if available.private.contains(name) {
            self.private.insert(name.clone());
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
    #[serde(flatten)]
    pub layouts: TypeLayouts,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalId(pub u32);

/// Identifies a callable function by name within a [`Program`]. A thin
/// wrapper over `String` (not an interned/validated handle yet) --
/// resolving a `Call`'s `FnId` against `Program::functions` is the
/// consuming code's job (`interpreter.rs` does this at evaluation time).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FnId(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchPattern {
    Variant {
        index: usize,
        /// An ignored payload slot has no binding.
        bindings: Vec<Option<LocalId>>,
    },
    Wildcard,
}

impl MatchPattern {
    pub fn bindings(&self) -> &[Option<LocalId>] {
        match self {
            Self::Variant { bindings, .. } => bindings,
            Self::Wildcard => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub body: Expr,
}

/// The owned expression grammar. Every variant carries the [`Provenance`]
/// of the exact source construct it was lowered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    IntLit(i64, IntWidth, Provenance),
    BoolLit(bool, Provenance),
    Unit(Provenance),
    /// Field initializers retain source evaluation order.
    Struct(String, Vec<(String, Expr)>, Provenance),
    Field(Box<Expr>, String, Provenance),
    Variant(String, usize, Vec<Expr>, Provenance),
    Match(Box<Expr>, Vec<MatchArm>, Provenance),
    /// Reference to the enclosing function's `n`-th parameter.
    Param(usize, Provenance),
    /// Reference to a `let`-bound local, by the [`LocalId`] its introducing
    /// [`Expr::Let`] assigned.
    Local(LocalId, Provenance),
    /// Wrapping (two's-complement, no overflow trap) addition -- `rustc`'s
    /// `i32::wrapping_add`/Nim's `+%`.
    WrappingAdd(Box<Expr>, Box<Expr>, Provenance),
    WrappingSub(Box<Expr>, Box<Expr>, Provenance),
    WrappingMul(Box<Expr>, Box<Expr>, Provenance),
    /// Whether an integer expression is nonzero.
    NotEqZero(Box<Expr>, Provenance),
    BoolNot(Box<Expr>, Provenance),
    /// Call another function (by name, looked up in the same
    /// [`Program::functions`] map) with the given argument expressions, in
    /// left-to-right source order.
    Call(FnId, Vec<Expr>, Provenance),
    /// `let LocalId = value; body` -- `value` is evaluated exactly once,
    /// before `body`, and bound to `LocalId` for every [`Expr::Local`]
    /// reference inside `body`. The single-evaluation, in-order binding
    /// primitive `transform::anf_insert` relies on structurally.
    Let {
        local: LocalId,
        value: Box<Expr>,
        body: Box<Expr>,
        provenance: Provenance,
    },
}

impl Expr {
    pub fn provenance(&self) -> &Provenance {
        match self {
            Expr::IntLit(_, _, p)
            | Expr::BoolLit(_, p)
            | Expr::Unit(p)
            | Expr::Struct(_, _, p)
            | Expr::Field(_, _, p)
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
            | Expr::Let { provenance: p, .. } => p,
        }
    }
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    Let {
        local: LocalId,
        value: Expr,
        body: Box<Stmt>,
        provenance: Provenance,
    },
    If {
        cond: Expr,
        then: Box<Stmt>,
        els: Box<Stmt>,
        provenance: Provenance,
    },
    /// Run one branch, then run the shared continuation on fallthrough.
    IfThen {
        cond: Expr,
        then: Box<Stmt>,
        els: Box<Stmt>,
        next: Box<Stmt>,
        provenance: Provenance,
    },
    Eval {
        expr: Expr,
        body: Box<Stmt>,
        provenance: Provenance,
    },
    /// End a branch of an `IfThen` and resume its continuation.
    Fallthrough(Provenance),
    Return(Expr, Provenance),
    ReturnUnit(Provenance),
}

impl Stmt {
    pub fn provenance(&self) -> &Provenance {
        match self {
            Stmt::Let { provenance: p, .. } => p,
            Stmt::If { provenance: p, .. } => p,
            Stmt::IfThen { provenance: p, .. } | Stmt::Eval { provenance: p, .. } => p,
            Stmt::Return(_, p) | Stmt::ReturnUnit(p) | Stmt::Fallthrough(p) => p,
        }
    }
}

/// One function's semantic facts: its parameters (name kept for
/// diagnostics/debugging, type for the actual semantics), return type,
/// body, and where it was declared. Unlike the fixture's `FnFact`, there is
/// no `has_side_effects: bool` here -- whether a function can have an
/// observable effect is derived structurally (does its body transitively
/// contain a `Call`?), and the *actual* effect model lives in
/// `interpreter::EvalOutcome`'s effect trace, not a declared fact. See this
/// crate's top-level doc comment for why a bare boolean was replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnFact {
    pub name: String,
    pub params: Vec<(String, ValueType)>,
    pub return_type: ValueType,
    pub body: Stmt,
    pub provenance: Provenance,
}

impl FnFact {
    pub fn signature(&self) -> FnSignature {
        FnSignature {
            params: self.params.iter().map(|(_, ty)| ty.clone()).collect(),
            result: self.return_type.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Program {
    pub functions: BTreeMap<String, FnFact>,
    pub layouts: TypeLayouts,
}

impl Program {
    pub fn insert(&mut self, fact: FnFact) {
        self.functions.insert(fact.name.clone(), fact);
    }
}

/// Whether `expr`'s subtree can contain a [`Expr::Call`] at all -- the
/// structural stand-in for the old `has_side_effects: bool` fact: a
/// function with no `Call` anywhere in its body is definitely pure in this
/// subset (arithmetic/conditionals/bindings have no other effect source),
/// so purity is *derived*, not separately declared and therefore possible
/// to get out of sync with the real body.
pub fn expr_contains_call(expr: &Expr) -> bool {
    match expr {
        Expr::IntLit(..)
        | Expr::BoolLit(..)
        | Expr::Unit(..)
        | Expr::Param(..)
        | Expr::Local(..) => false,
        Expr::WrappingAdd(a, b, _) | Expr::WrappingSub(a, b, _) | Expr::WrappingMul(a, b, _) => {
            expr_contains_call(a) || expr_contains_call(b)
        }
        Expr::NotEqZero(inner, _) | Expr::BoolNot(inner, _) | Expr::Field(inner, ..) => {
            expr_contains_call(inner)
        }
        Expr::Struct(_, fields, _) => fields.iter().any(|(_, value)| expr_contains_call(value)),
        Expr::Variant(_, _, args, _) => args.iter().any(expr_contains_call),
        Expr::Match(value, arms, _) => {
            expr_contains_call(value) || arms.iter().any(|arm| expr_contains_call(&arm.body))
        }
        Expr::Call(..) => true,
        Expr::Let { value, body, .. } => expr_contains_call(value) || expr_contains_call(body),
    }
}

pub fn stmt_contains_call(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Let { value, body, .. } => expr_contains_call(value) || stmt_contains_call(body),
        Stmt::If {
            cond, then, els, ..
        } => expr_contains_call(cond) || stmt_contains_call(then) || stmt_contains_call(els),
        Stmt::IfThen {
            cond,
            then,
            els,
            next,
            ..
        } => {
            expr_contains_call(cond)
                || stmt_contains_call(then)
                || stmt_contains_call(els)
                || stmt_contains_call(next)
        }
        Stmt::Eval { expr, body, .. } => expr_contains_call(expr) || stmt_contains_call(body),
        Stmt::Return(expr, _) => expr_contains_call(expr),
        Stmt::ReturnUnit(_) | Stmt::Fallthrough(_) => false,
    }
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
        Expr::IntLit(..) | Expr::BoolLit(..) | Expr::Unit(..) | Expr::Param(..) => None,
        Expr::Local(id, _) => Some(id.0),
        Expr::WrappingAdd(a, b, _) | Expr::WrappingSub(a, b, _) | Expr::WrappingMul(a, b, _) => {
            max_opt(max_local_id_in_expr(a), max_local_id_in_expr(b))
        }
        Expr::NotEqZero(inner, _) | Expr::BoolNot(inner, _) | Expr::Field(inner, ..) => {
            max_local_id_in_expr(inner)
        }
        Expr::Struct(_, fields, _) => fields
            .iter()
            .filter_map(|(_, value)| max_local_id_in_expr(value))
            .max(),
        Expr::Call(_, args, _) | Expr::Variant(_, _, args, _) => {
            args.iter().filter_map(max_local_id_in_expr).max()
        }
        Expr::Match(value, arms, _) => {
            let arm_max = arms
                .iter()
                .filter_map(|arm| {
                    let bindings = arm.pattern.bindings().iter().flatten().map(|id| id.0).max();
                    max_opt(bindings, max_local_id_in_expr(&arm.body))
                })
                .max();
            max_opt(max_local_id_in_expr(value), arm_max)
        }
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
        Stmt::Return(expr, _) => max_local_id_in_expr(expr),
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
        Stmt::ReturnUnit(_) | Stmt::Fallthrough(_) => None,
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
