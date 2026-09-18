//! Structured cache-invalidation reasons for A6 (semantic analysis) and A9
//! (codegen preparation) -- issue #87's "DirtyReason相当" design, requested
//! by issue #83's physical-design work on A0-origin/A1-N1-parallel
//! execution.
//!
//! This module defines *types only*. It is deliberately not wired into any
//! cache mechanism, executor, or the existing `laminaria-run::reuse`
//! reuse-decision code -- issue #87's own non-goals rule out both "starting
//! the cache mechanism's implementation" and "deciding to adopt the cache
//! itself before issue #67's state-retention feasibility experiment
//! concludes." Whether LAMINARIA ever *keeps* a durable A6/A9 cache is
//! still an open, unresolved question; this type only answers "if a cache
//! existed, what would explain a cache miss," which is a diagnostic-quality
//! improvement independent of that adoption decision.
//!
//! # Why a new enum, not `LoweringError`
//!
//! `diagnostics::LoweringError` (see that module's own doc comment) answers
//! "why did lowering *fail*" -- every variant is a rejection: the source
//! could not be understood as a `Program` at all. `InvalidationReason`
//! answers a structurally different question: "why is an already-succeeded
//! result no longer trustworthy," which can fire even when both the old
//! and the new computation would succeed (e.g. a dependency's
//! `SemanticFact` simply changed). Mixing the two into one enum would force
//! every `LoweringError` match arm to also handle "the input is fine, but
//! stale" cases that have no parse/shape/postcondition failure at all, and
//! would make `Diagnostic::from_lowering_error`'s language/span-carrying
//! contract lie for invalidation reasons that often have no single source
//! span to point at (e.g. "a feature flag changed"). Keeping them separate
//! also matches the entity model's own separation
//! (`docs/02-research-areas/compiler/laminaria-entity-model_ja.md`): A6 and
//! A9 are staleness/re-run decisions over an *activity's inputs*, not
//! rejections of a *source's* content.
//!
//! # What is shared with `LoweringError`/`Diagnostic`
//!
//! The same closed-enum discipline: every reason a reader might need to
//! assert on (in a future cache's own tests) is a named variant, never a
//! bare `String`. This is the direct type-level replacement this design
//! targets for `laminaria-run::reuse::ReuseDecision::MustRebuild { reasons:
//! Vec<String> }`, which already tracks *some* of this (source digest,
//! toolchain digest, command identity, target identity) but as
//! human-readable strings rather than a closed set a caller can match on.
//! `InvalidationReason` does not replace that Run-level identity key (that
//! module answers "is this whole Run reusable," predating A6/A9 as
//! concepts); it operates at the A6/A9 activity granularity the entity
//! model defines.

use crate::types::SourceSpan;

/// The `InstantiationKey` 5-tuple identity, exactly as issue #71 confirmed
/// it (comment
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708484170>,
/// as amended by the `rustflags`/`config` correction in
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5724908869>,
/// which confirmed compiler flags belong to A9's target parameters, not to
/// this key). This module does not otherwise define `InstantiationKey`
/// itself (that is A7's own type, issue #86's scope) -- only the identity
/// fields `InvalidationReason` needs to *name* which key changed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstantiationKeyIdentity {
    /// The `GenericDefinition`'s own identifier.
    pub declaration_id: String,
    /// The concrete type arguments this instantiation was requested with.
    pub type_arguments: Vec<String>,
    /// Const-generic values, if any (kept separate from `type_arguments`
    /// because issue #71 lists them as a distinct one of the 5 key
    /// elements, not folded into the type-argument list).
    pub const_generic_values: Vec<String>,
    /// ABI/target triple component of the key (the target *triple* only --
    /// not `rustflags`/`config`, which issue #71's correction attributes to
    /// A9's target parameters instead; see `TargetParameterKind` below).
    pub abi_target: String,
    /// The set of enabled features this instantiation was resolved under.
    pub enabled_features: Vec<String>,
}

/// A9's "target parameters" axis, per issue #71's own definition (comment
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708707511>
/// for core count/CGU-equivalent split/target CPU-ABI, and the later
/// correction
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5724908869>
/// for `rustflags`/`config`/`compile_kind`). Deliberately a closed set, not
/// a free-form key-value map -- issue #87's own concern #2 is naming these
/// as an *independent invalidation axis* from `InstantiationKey` changes,
/// which a closed enum makes assertable in a future cache's tests the same
/// way `LoweringError`'s variants are.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetParameterKind {
    /// `RUSTFLAGS`/`RUSTDOCFLAGS` environment variable or Cargo config
    /// equivalent -- issue #71's correction confirmed these affect codegen
    /// directly and are irrelevant to A7 (monomorphization must stay
    /// decorrelated from compiler flags).
    RustFlags,
    /// Any other `config` value that changes compilation behavior without
    /// being captured by `RustFlags` or `CompileKind` (e.g. profile
    /// settings, codegen-units count itself).
    CompileConfig,
    /// The compile target itself (`compile_kind`) beyond the target triple
    /// already carried in `InstantiationKeyIdentity::abi_target` -- e.g.
    /// host-vs-target build distinction, or additional target-detail
    /// settings issue #71 attributed to A9 rather than the key.
    CompileKind,
    /// Core count / CGU-equivalent split configuration, as named in A9's
    /// own entry-condition list.
    ParallelismConfig,
    /// Target CPU/ABI detail beyond the target triple (e.g. `target-cpu`,
    /// `target-feature` codegen options).
    TargetCpuAbi,
}

/// A6 (semantic analysis, `SourceUnit` -> `SemanticFact`) cache-invalidation
/// reasons, scoped to exactly A6's own entry conditions from issue #71:
/// "対象`SourceUnit`自体の内容が変わった、または名前解決で参照する依存先の
/// `SemanticFact`が変わった" (comment
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708677511>).
/// Nothing outside those two conditions belongs here -- in particular, no
/// monomorphization-shaped reason (that is A7/A9's concern, represented by
/// `A9InvalidationReason`), matching A6's own explicitly-disclaimed
/// responsibility ("保証しないこと — 具体的な型引数への単相化(A7の責務)").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A6InvalidationReason {
    /// The target `SourceUnit`'s own content changed (source text edited).
    /// Carries a span so a diagnostic UI can point at *where* in the
    /// source the tracked change was detected, mirroring
    /// `LoweringError`'s own span-carrying variants.
    SourceUnitContentChanged {
        source_unit_id: String,
        span: SourceSpan,
    },
    /// A `SemanticFact` this `SourceUnit`'s name resolution refers to
    /// (a dependency) changed, even though this `SourceUnit`'s own source
    /// text did not. Named explicitly rather than folded into
    /// `SourceUnitContentChanged` because A6's own decision-flow
    /// (comment #5708677511) treats "own content" and "referenced
    /// dependency fact" as the two independent entry conditions, and a
    /// future cache needs to tell a reader which one fired without
    /// re-deriving it from a diff.
    ReferencedSemanticFactChanged {
        source_unit_id: String,
        dependency_source_unit_id: String,
    },
}

/// A9 (codegen preparation, `InstantiationKey`群+`OptimizationDecision` ->
/// `LoweredModule`) cache-invalidation reasons, scoped to A9's own entry
/// conditions from issue #71's corrected definition: "グルーピング対象の
/// `InstantiationKey`集合が変わった(新規追加・除去)、または確定済み
/// ターゲットパラメータ...が変わった" (comment
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708707335>).
/// These are the two independent invalidation axes issue #87's concern #2
/// asks to represent: an `InstantiationKey`-set change is orthogonal to a
/// target-parameter change -- either can fire without the other, and a
/// future cache must not conflate "the code identity changed" with "the
/// same code now compiles differently."
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A9InvalidationReason {
    /// A new `InstantiationKey` entered the grouping set that produces this
    /// `LoweredModule` (A9's "新規追加" case).
    InstantiationKeyAdded { key: InstantiationKeyIdentity },
    /// An `InstantiationKey` that used to be part of this `LoweredModule`'s
    /// grouping set no longer is (A9's "除去" case) -- distinct from
    /// `InstantiationKeyAdded` because a future cache's re-grouping logic
    /// may need to treat growth and shrinkage differently (e.g. shrinkage
    /// alone never requires re-running A8's optimization decision for the
    /// remaining keys, while growth might).
    InstantiationKeyRemoved { key: InstantiationKeyIdentity },
    /// One of A9's target parameters changed -- independent of any
    /// `InstantiationKey` membership change. Per issue #71's correction,
    /// this is where `rustflags`/`config`/`compile_kind` changes are
    /// attributed, never as a change to `InstantiationKey` itself (A7 must
    /// stay decorrelated from compiler flags).
    TargetParameterChanged { kind: TargetParameterKind },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SourcePosition;

    fn sample_span() -> SourceSpan {
        let pos = SourcePosition { line: 1, column: 1 };
        SourceSpan {
            start: pos,
            end: pos,
        }
    }

    #[test]
    fn a6_reasons_are_a_closed_set_matchable_without_a_wildcard() {
        let reason = A6InvalidationReason::SourceUnitContentChanged {
            source_unit_id: "crate::foo".to_string(),
            span: sample_span(),
        };
        match reason {
            A6InvalidationReason::SourceUnitContentChanged { .. } => {}
            A6InvalidationReason::ReferencedSemanticFactChanged { .. } => {
                panic!("wrong variant")
            }
        }
    }

    #[test]
    fn a9_key_membership_and_target_parameter_reasons_are_distinct_axes() {
        let key = InstantiationKeyIdentity {
            declaration_id: "crate::generic_fn".to_string(),
            type_arguments: vec!["u32".to_string()],
            const_generic_values: vec![],
            abi_target: "x86_64-unknown-linux-gnu".to_string(),
            enabled_features: vec!["default".to_string()],
        };
        let added = A9InvalidationReason::InstantiationKeyAdded { key: key.clone() };
        let target_changed = A9InvalidationReason::TargetParameterChanged {
            kind: TargetParameterKind::RustFlags,
        };
        assert_ne!(added, target_changed);

        match added {
            A9InvalidationReason::InstantiationKeyAdded { key: added_key } => {
                assert_eq!(added_key, key);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn instantiation_key_identity_equality_is_field_wise() {
        let a = InstantiationKeyIdentity {
            declaration_id: "crate::f".to_string(),
            type_arguments: vec!["u32".to_string()],
            const_generic_values: vec![],
            abi_target: "x86_64-unknown-linux-gnu".to_string(),
            enabled_features: vec![],
        };
        let mut b = a.clone();
        assert_eq!(a, b);
        b.type_arguments = vec!["u64".to_string()];
        assert_ne!(a, b);
    }
}
