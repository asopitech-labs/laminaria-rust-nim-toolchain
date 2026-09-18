//! A7 (monomorphization, `GenericDefinition` -> `InstantiationKey`) worklist
//! type design -- issue #86's concrete type design for the BFS worklist
//! algorithm issue #83 confirmed adopting directly from rustc's
//! `rustc_monomorphize/src/collector.rs` (root collection, then a
//! recursive MIR-walk worklist tracked by three sets: `visited`,
//! `mentioned`, `usage_map`).
//!
//! This module defines *types only*. It does not implement the worklist's
//! execution loop, does not wire into any scheduler or executor, and does
//! not propose any change to rustc itself -- issue #86's own non-goals.
//!
//! # What is verified vs. what is inferred
//!
//! rustc's actual `collector.rs` source was not available to read in this
//! environment (no network access to fetch it). The algorithm description
//! below is taken from issue #83's own first-source investigation (comment
//! <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/83#issuecomment-5724814923>-adjacent
//! text, quoting `compiler/rustc_monomorphize/src/collector.rs`,
//! `compiler/rustc_passes/src/dead.rs`, `reachable.rs`, and
//! rustc-dev-guide as primary sources for that issue's own investigation).
//! This design treats issue #83's summary as verified fact (it was
//! produced by reading rustc's own source, not by inference), but does not
//! independently re-verify rustc's source in this session. Field names and
//! exact algorithmic details beyond what issue #83 documented (root
//! collection; a recursive worklist; three tracking sets: `visited`,
//! `mentioned`, `usage_map`) are this design's own inference, not a
//! rustc-verified fact, and are marked as such inline.

use std::collections::{BTreeMap, BTreeSet};

/// A `GenericDefinition`'s own identifier -- issue #71's entity model
/// defines `GenericDefinition` as "宣言(関数・型・トレイト実装)全般"
/// (comment
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708484170>'s
/// correction), but no concrete Rust type for it exists yet in this crate
/// (`grep`-confirmed: `crates/laminaria-ir/src/types.rs` has no
/// `GenericDefinition`/`SourceUnit` struct). This design does not define
/// those types itself (out of issue #86's scope) -- it only assumes the
/// minimal interface a worklist needs: a stable, comparable identifier.
/// When `GenericDefinition` is defined for real, this alias should be
/// replaced by that type's own identifier field, not kept as a bare
/// `String`.
pub type GenericDefinitionId = String;

/// The 5-tuple `InstantiationKey` identity, as issue #71 confirmed it
/// (comment
/// <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708484170>,
/// with the const-generic and feature-set corrections in the same
/// discussion thread).
///
/// This is the single, shared definition of `InstantiationKey` -- issue #86
/// (this module) and issue #87 (`invalidation.rs`) were initially scoped
/// and executed as independent design issues and each defined its own
/// field-identical copy (`monomorphization::InstantiationKey` and
/// `invalidation::InstantiationKeyIdentity`). The issue #86/#87
/// unification experiment (see
/// `crates/laminaria-ir/src/monomorphization_invalidation_link.rs`)
/// removed the duplicate: `invalidation.rs` now imports this type
/// directly, so `A9InvalidationReason::InstantiationKeyAdded`/`Removed`
/// name the exact same `InstantiationKey` value this worklist's
/// `usage_map` tracks -- not a structurally-equal-but-distinct type a
/// caller would have to convert between.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstantiationKey {
    pub declaration_id: GenericDefinitionId,
    pub type_arguments: Vec<String>,
    pub const_generic_values: Vec<String>,
    pub abi_target: String,
    pub enabled_features: Vec<String>,
}

/// One call-site's request to instantiate a `GenericDefinition` with a
/// concrete 5-tuple key -- the worklist's input unit, corresponding to
/// rustc's `MonoItem` collection trigger (a use of a generic item at a
/// concrete type). Not itself an `InstantiationKey` (it is a *request*
/// that produces or reuses one) -- keeping the two separate mirrors A7's
/// own entry condition in issue #71: "呼び出し側が要求する5要素キーの新規
/// 組み合わせが出現した" is the event that triggers A7, distinct from the
/// `InstantiationKey` that event's processing yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstantiationRequest {
    pub key: InstantiationKey,
    /// The `GenericDefinition` (or, once defined, its identifier) whose
    /// body is scanned to discover further requests -- corresponds to
    /// rustc's MIR-body walk step (`collect_items_rec` per issue #83's
    /// description). This design does not define a MIR-equivalent body
    /// representation (out of scope; `laminaria-ir` does not yet have
    /// monomorphized-body IR) -- callers of the worklist supply whatever
    /// body representation exists when A7 is actually implemented.
    pub requesting_declaration: GenericDefinitionId,
}

/// **Root collection** (rustc's `collect_roots`, per issue #83's
/// description: public non-generic items, entry points, and lang items as
/// roots; lazy mode restricts this to reachable items only). Mapped onto
/// LAMINARIA's own entities: a root is a `SourceUnit`-level declaration
/// that is *not itself generic* (no `InstantiationKey` needed to identify
/// it) and is either publicly visible, an entry point, or a lang-item
/// equivalent LAMINARIA defines for its own runtime.
///
/// This enum exists to keep root classification a closed, named decision
/// (matching `LoweringError`/`InvalidationReason`'s own "closed enum, not
/// a bare bool/string" discipline) rather than an ad hoc boolean
/// `is_root` flag scattered across call sites -- a future implementation's
/// tests can assert on *which* rule made something a root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootReason {
    /// A publicly-visible, non-generic declaration -- always a root
    /// regardless of collection mode (eager or lazy).
    PubliclyVisible,
    /// A binary/library entry point (`fn main`, or the equivalent for a
    /// `[lib]`/`[[bin]]` target LAMINARIA's own linking model defines).
    EntryPoint,
    /// A LAMINARIA-defined equivalent of rustc's lang items -- declarations
    /// the runtime itself requires regardless of reachability from `main`.
    LangItemEquivalent,
    /// Lazy-mode-only: reachable from an already-established root, but not
    /// itself unconditionally a root. Named separately from the three
    /// unconditional reasons above because lazy mode is a *mode switch*
    /// (issue #83: "lazyモードでは到達可能項目のみルート化"), not a
    /// property of the declaration itself -- whether this reason applies
    /// depends on which mode A7 currently runs in, so it must not be
    /// conflated with the unconditional reasons a caller could otherwise
    /// cache independent of mode.
    ReachableInLazyMode,
}

/// The worklist's three tracking sets, mapped from rustc's `visited` /
/// `mentioned` / `usage_map` (issue #83's own naming, quoted directly) onto
/// LAMINARIA's own key type. Kept as one struct (not three free-standing
/// collections threaded through function signatures) so the invariant
/// between them -- every `InstantiationKey` in `usage_map` must also be a
/// key in `visited` or `mentioned` -- can be checked in one place rather
/// than re-derived at every call site.
///
/// # Set semantics (this design's own mapping, not independently
/// rustc-verified beyond issue #83's naming)
///
/// - `visited`: `InstantiationKey`s whose body has been fully scanned for
///   further `InstantiationRequest`s. This is exactly A7's own duplicate-
///   elimination guarantee (issue #71: "既存の(定義, 5要素キー)の組が既に
///   キャッシュされていれば、新規生成せず既存のキーをそのまま返す") --
///   `visited` *is* that cache, keyed on the full 5-tuple so two requests
///   for the same `InstantiationKey` from different call sites converge on
///   one entry regardless of which `SourceUnit`/workspace requested it
///   first (issue #71's "共有スコープは...依存関係グラフ上の到達可能性で
///   決まる" -- a global set, not scoped per crate/workspace).
/// - `mentioned`: `InstantiationKey`s referenced (e.g. through a function
///   pointer or a trait object) but not yet confirmed as needing a full
///   body scan -- rustc's own `mentioned` distinguishes "this symbol must
///   exist" from "this symbol's body must be walked for further
///   instantiations," which matters for correctness (a symbol can be
///   *referenced* without every reachable-from-it path being taken) without
///   over-collecting. A key can move from `mentioned` to `visited` once its
///   body is actually scanned; the reverse never happens (once visited,
///   staying visited is the duplicate-elimination guarantee itself).
/// - `usage_map`: for each `InstantiationKey`, the set of
///   `GenericDefinitionId`s whose scan produced a request for it -- the
///   provenance rustc needs for diagnostics ("this instantiation exists
///   because X called it") and that LAMINARIA's own diagnostic-quality
///   goals (matching `Diagnostic`'s span-carrying discipline) need for the
///   same reason. This is the structure `A9InvalidationReason::
///   InstantiationKeyAdded`/`InstantiationKeyRemoved` (issue #87's design)
///   would consult when explaining *why* a `LoweredModule`'s
///   `InstantiationKey` membership grew or shrank.
#[derive(Debug, Clone, Default)]
pub struct MonomorphizationWorklist {
    visited: BTreeSet<InstantiationKey>,
    mentioned: BTreeSet<InstantiationKey>,
    usage_map: BTreeMap<InstantiationKey, BTreeSet<GenericDefinitionId>>,
    /// Pending requests not yet processed -- the BFS queue itself (rustc's
    /// `collect_items_rec` recursion; represented here as an explicit
    /// queue rather than recursion so a future implementation can bound
    /// memory/depth deterministically, matching this crate's existing
    /// fail-closed discipline of never silently unbounding a traversal).
    pending: Vec<InstantiationRequest>,
}

/// The outcome of asking the worklist to admit one `InstantiationRequest`
/// -- issue #71's own A7 guarantee ("重複を許さない...既存の(定義, 5要素
/// キー)の組が既にキャッシュされていれば、新規生成せず既存のキーをそのまま
/// 返す") made into a checkable return value rather than a side effect a
/// caller has to separately verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionOutcome {
    /// This exact `InstantiationKey` was already `visited` -- the request
    /// is fully a duplicate; no new work is scheduled, matching A7's
    /// dedup guarantee.
    AlreadyVisited,
    /// This exact `InstantiationKey` was already `mentioned` but not yet
    /// `visited` -- the usage-map entry is recorded, but the key's body was
    /// already queued once and is not queued a second time.
    AlreadyMentioned,
    /// A genuinely new `InstantiationKey` -- queued for a body scan.
    NewlyQueued,
}

impl MonomorphizationWorklist {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds the worklist from a set of roots -- LAMINARIA's equivalent of
    /// `collect_roots`. Roots are non-generic by definition (see
    /// `RootReason`'s own doc comment), so they do not themselves produce
    /// `InstantiationKey`s; this method exists to make explicit that root
    /// collection is a *distinct, prior* step from the generic-
    /// instantiation worklist below, matching issue #83's own two-step
    /// description (root collection, then the BFS worklist) rather than
    /// merging them into one undifferentiated queue.
    pub fn seed_roots(&mut self, roots: &[(GenericDefinitionId, RootReason)]) {
        // Root scanning discovers InstantiationRequests by walking each
        // root's own body -- that walk is A7's actual execution logic
        // (out of this design's scope, per issue #86's non-goal "A7全体の
        // 実装着手そのもの"). This method's contract is limited to
        // recording that these declarations are roots, not to performing
        // the scan itself.
        let _ = roots;
    }

    /// Admits one `InstantiationRequest`, applying A7's duplicate-
    /// elimination guarantee. Always records `usage_map` provenance
    /// (`requesting_declaration`) regardless of outcome, since a
    /// `GenericDefinition` can legitimately request the same
    /// `InstantiationKey` it already requested through another path (e.g.
    /// two call sites in the same body) -- `usage_map`'s value is a *set*
    /// specifically so recording the same requester twice is idempotent
    /// rather than an error.
    pub fn admit(&mut self, request: InstantiationRequest) -> AdmissionOutcome {
        let InstantiationRequest {
            key,
            requesting_declaration,
        } = request;

        self.usage_map
            .entry(key.clone())
            .or_default()
            .insert(requesting_declaration);

        if self.visited.contains(&key) {
            return AdmissionOutcome::AlreadyVisited;
        }
        if self.mentioned.contains(&key) {
            return AdmissionOutcome::AlreadyMentioned;
        }

        self.mentioned.insert(key.clone());
        self.pending.push(InstantiationRequest {
            key: key.clone(),
            requesting_declaration: key.declaration_id.clone(),
        });
        AdmissionOutcome::NewlyQueued
    }

    /// Marks a key as fully scanned -- moves it from `mentioned` (if
    /// present) into `visited`. A future implementation calls this once
    /// the corresponding body scan (this design's out-of-scope A7 body
    /// walk) has run and discovered whatever further
    /// `InstantiationRequest`s that body contains.
    pub fn mark_visited(&mut self, key: &InstantiationKey) {
        self.mentioned.remove(key);
        self.visited.insert(key.clone());
    }

    /// Pops the next pending request for a body scan -- the worklist's own
    /// BFS-order guarantee (`Vec::pop`/FIFO-vs-LIFO order is an
    /// implementation choice left to A7's real execution; this design only
    /// commits to "there is one queue, not per-caller queues").
    pub fn pop_pending(&mut self) -> Option<InstantiationRequest> {
        self.pending.pop()
    }

    pub fn is_visited(&self, key: &InstantiationKey) -> bool {
        self.visited.contains(key)
    }

    /// Which `GenericDefinitionId`s requested this `InstantiationKey` --
    /// the provenance issue #87's `A9InvalidationReason` would consult when
    /// explaining an `InstantiationKey` membership change.
    pub fn requesters_of(&self, key: &InstantiationKey) -> Option<&BTreeSet<GenericDefinitionId>> {
        self.usage_map.get(key)
    }
}

// ---------------------------------------------------------------------
// CGU-granularity avoidance (issue #86 concern #3)
// ---------------------------------------------------------------------
//
// rustc's CGU partitioning buckets by `(module_def_id, volatile)` (issue
// #83's own investigation, quoting RFC 1298 and rustc-dev-guide), which
// means every instantiation in the same module falls into one bucket, so
// changing one instantiation invalidates the whole bucket -- a known,
// still-open rustc problem rustc itself is retrofitting a fix for
// (`-Z fine-grained-generic-cgus`, symbol-hash sharding).
//
// This worklist design avoids that problem *by construction*, not by a
// later fix: `MonomorphizationWorklist` never introduces a module-level
// grouping key at all. Its only unit of identity is `InstantiationKey`
// itself (the full 5-tuple), and `usage_map` tracks provenance per
// individual key, not per module. Grouping into compilation units
// (rustc's CGU-equivalent) is explicitly deferred to A9 (per issue #71's
// corrected A9 definition: "InstantiationKey群+OptimizationDecision+
// ターゲットパラメータ -> LoweredModule", a 1:1-per-key-set transform, not
// a module-keyed rebucketing) -- this file defines no CGU-like structure
// for A9 to reintroduce, which is the same discipline issue #71's own A9
// correction already established. In other words: A7's worklist already
// operates at the correct (finest) grain; there is no coarser grouping
// concept in this file for a later `-Z fine-grained-generic-cgus`-style
// retrofit to ever be necessary for.

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str) -> InstantiationKey {
        InstantiationKey {
            declaration_id: id.to_string(),
            type_arguments: vec!["u32".to_string()],
            const_generic_values: vec![],
            abi_target: "x86_64-unknown-linux-gnu".to_string(),
            enabled_features: vec!["default".to_string()],
        }
    }

    #[test]
    fn a_brand_new_key_is_newly_queued_and_then_admitted_again_is_deduplicated() {
        let mut worklist = MonomorphizationWorklist::new();
        let request = InstantiationRequest {
            key: key("crate::generic_fn"),
            requesting_declaration: "crate::caller".to_string(),
        };

        assert_eq!(
            worklist.admit(request.clone()),
            AdmissionOutcome::NewlyQueued
        );
        // Same key, same requester, admitted again -- per issue #71's own
        // A7 guarantee this must be treated as already-mentioned, not
        // queued a second time.
        assert_eq!(worklist.admit(request), AdmissionOutcome::AlreadyMentioned);
    }

    #[test]
    fn visiting_a_key_makes_further_admissions_report_already_visited() {
        let mut worklist = MonomorphizationWorklist::new();
        let k = key("crate::generic_fn");
        worklist.admit(InstantiationRequest {
            key: k.clone(),
            requesting_declaration: "crate::caller_a".to_string(),
        });
        worklist.mark_visited(&k);

        let outcome = worklist.admit(InstantiationRequest {
            key: k.clone(),
            requesting_declaration: "crate::caller_b".to_string(),
        });
        assert_eq!(outcome, AdmissionOutcome::AlreadyVisited);
        assert!(worklist.is_visited(&k));
    }

    #[test]
    fn usage_map_accumulates_every_distinct_requester_across_admissions() {
        let mut worklist = MonomorphizationWorklist::new();
        let k = key("crate::generic_fn");
        worklist.admit(InstantiationRequest {
            key: k.clone(),
            requesting_declaration: "crate::caller_a".to_string(),
        });
        worklist.admit(InstantiationRequest {
            key: k.clone(),
            requesting_declaration: "crate::caller_b".to_string(),
        });
        // A duplicate requester must not be recorded twice (usage_map's
        // value is a set, not a multiset/counter).
        worklist.admit(InstantiationRequest {
            key: k.clone(),
            requesting_declaration: "crate::caller_a".to_string(),
        });

        let requesters = worklist.requesters_of(&k).expect("key must be tracked");
        assert_eq!(requesters.len(), 2);
        assert!(requesters.contains("crate::caller_a"));
        assert!(requesters.contains("crate::caller_b"));
    }

    #[test]
    fn distinct_type_arguments_produce_distinct_keys_never_collapsed() {
        // A different 5-tuple element (here: type_arguments) must never be
        // treated as the same InstantiationKey -- this is the concrete
        // manifestation of A7's dedup guarantee being scoped to the *whole*
        // 5-tuple, not a subset of it.
        let mut worklist = MonomorphizationWorklist::new();
        let mut k_u32 = key("crate::generic_fn");
        let mut k_u64 = key("crate::generic_fn");
        k_u32.type_arguments = vec!["u32".to_string()];
        k_u64.type_arguments = vec!["u64".to_string()];

        let outcome_u32 = worklist.admit(InstantiationRequest {
            key: k_u32,
            requesting_declaration: "crate::caller".to_string(),
        });
        let outcome_u64 = worklist.admit(InstantiationRequest {
            key: k_u64,
            requesting_declaration: "crate::caller".to_string(),
        });
        assert_eq!(outcome_u32, AdmissionOutcome::NewlyQueued);
        assert_eq!(outcome_u64, AdmissionOutcome::NewlyQueued);
    }

    #[test]
    fn pending_queue_yields_every_newly_queued_request_exactly_once() {
        let mut worklist = MonomorphizationWorklist::new();
        worklist.admit(InstantiationRequest {
            key: key("crate::a"),
            requesting_declaration: "crate::root".to_string(),
        });
        worklist.admit(InstantiationRequest {
            key: key("crate::b"),
            requesting_declaration: "crate::root".to_string(),
        });

        let mut popped = Vec::new();
        while let Some(request) = worklist.pop_pending() {
            popped.push(request.key.declaration_id);
        }
        popped.sort();
        assert_eq!(popped, vec!["crate::a".to_string(), "crate::b".to_string()]);
        assert_eq!(worklist.pop_pending(), None);
    }
}
