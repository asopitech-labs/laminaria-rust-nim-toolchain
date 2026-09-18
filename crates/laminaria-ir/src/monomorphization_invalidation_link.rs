//! Issue #86/#87 unification experiment: wires A7's
//! [`crate::monomorphization::MonomorphizationWorklist`] directly to A9's
//! [`crate::invalidation::A9InvalidationReason`], proving the two designs
//! -- executed independently and initially each defining their own
//! `InstantiationKey`-shaped type -- actually compose into one working
//! pipeline once the type is shared (see `invalidation.rs`'s own doc
//! comment on that unification).
//!
//! # What this experiment demonstrates
//!
//! A9's own entry condition (issue #71, corrected): "グルーピング対象の
//! `InstantiationKey`集合が変わった(新規追加・除去)". This module answers
//! the concrete question both design issues left open: *when* A7's
//! worklist observes such a membership change, can it produce the exact
//! `A9InvalidationReason` value a future cache would need, without any
//! conversion step between the two types? The answer this experiment
//! demonstrates (via `diff_membership` and its tests) is yes -- because
//! `invalidation::A9InvalidationReason::InstantiationKeyAdded`/`Removed`
//! now carry `monomorphization::InstantiationKey` directly.
//!
//! # What this experiment is *not*
//!
//! - Not a cache implementation. `diff_membership` takes two already-
//!   computed `BTreeSet<InstantiationKey>` snapshots and returns reasons;
//!   it does not decide when to snapshot, does not persist anything, and
//!   is not wired into any executor. This keeps both issue #86's and
//!   issue #87's non-goals intact ("A7全体の実装着手そのもの", "キャッシュ
//!   機構自体の実装着手") -- this module is strictly downstream glue
//!   between two already-designed type sets, not a new mechanism.
//! - Not a resolution of issue #67 (state-retention feasibility). Whether
//!   `visited`-set snapshots are ever actually retained across runs is
//!   exactly the question issue #67 is investigating; this experiment
//!   only shows what *would* happen to two in-memory snapshots handed to
//!   it, regardless of whether retention across runs is ever adopted.

use std::collections::BTreeSet;

use crate::invalidation::A9InvalidationReason;
use crate::monomorphization::InstantiationKey;

/// Compares two `InstantiationKey` membership snapshots -- e.g. A7's
/// worklist `visited` set before and after a source edit -- and returns
/// one `A9InvalidationReason` per key that entered or left the set.
///
/// Deliberately takes plain `&BTreeSet<InstantiationKey>` rather than
/// `&MonomorphizationWorklist` directly: `visited` is a private field (by
/// design -- `monomorphization.rs`'s own encapsulation), and forcing this
/// function to go through a future accessor keeps this experiment from
/// silently depending on `MonomorphizationWorklist`'s internal layout.
/// A real caller in a later implementation would obtain both snapshots
/// through whatever public accessor A7's real execution loop exposes
/// (out of this experiment's scope).
///
/// The result order is deterministic (`BTreeSet`'s own ordering, additions
/// before removals) so a test can assert on exact output without a
/// separate sort step -- matching this crate's existing discipline of
/// never leaving iteration-order nondeterminism for a caller to work
/// around.
pub fn diff_membership(
    before: &BTreeSet<InstantiationKey>,
    after: &BTreeSet<InstantiationKey>,
) -> Vec<A9InvalidationReason> {
    let mut reasons = Vec::new();
    for key in after.difference(before) {
        reasons.push(A9InvalidationReason::InstantiationKeyAdded { key: key.clone() });
    }
    for key in before.difference(after) {
        reasons.push(A9InvalidationReason::InstantiationKeyRemoved { key: key.clone() });
    }
    reasons
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monomorphization::{
        AdmissionOutcome, InstantiationRequest, MonomorphizationWorklist,
    };

    fn key(declaration_id: &str, type_arg: &str) -> InstantiationKey {
        InstantiationKey {
            declaration_id: declaration_id.to_string(),
            type_arguments: vec![type_arg.to_string()],
            const_generic_values: vec![],
            abi_target: "x86_64-unknown-linux-gnu".to_string(),
            enabled_features: vec!["default".to_string()],
        }
    }

    /// End-to-end scenario: a `GenericDefinition` is first instantiated at
    /// `u32`, admitted and visited by A7's worklist (simulating a body
    /// scan having completed). A source edit then adds a second call site
    /// requesting the same generic at `u64` -- a genuinely new
    /// `InstantiationKey` per A7's own 5-tuple dedup rule (issue #86's
    /// `distinct_type_arguments_produce_distinct_keys_never_collapsed`
    /// test already proved this at the worklist level; this test proves
    /// the *consequence* propagates into a concrete `A9InvalidationReason`
    /// naming exactly that new key).
    #[test]
    fn a_new_type_argument_at_a_call_site_produces_an_instantiation_key_added_reason() {
        let mut worklist = MonomorphizationWorklist::new();
        let u32_key = key("crate::generic_fn", "u32");
        assert_eq!(
            worklist.admit(InstantiationRequest {
                key: u32_key.clone(),
                requesting_declaration: "crate::caller".to_string(),
            }),
            AdmissionOutcome::NewlyQueued
        );
        worklist.mark_visited(&u32_key);

        let before: BTreeSet<InstantiationKey> = [u32_key.clone()].into_iter().collect();

        let u64_key = key("crate::generic_fn", "u64");
        assert_eq!(
            worklist.admit(InstantiationRequest {
                key: u64_key.clone(),
                requesting_declaration: "crate::caller".to_string(),
            }),
            AdmissionOutcome::NewlyQueued
        );
        worklist.mark_visited(&u64_key);

        let after: BTreeSet<InstantiationKey> =
            [u32_key.clone(), u64_key.clone()].into_iter().collect();

        let reasons = diff_membership(&before, &after);
        assert_eq!(
            reasons,
            vec![A9InvalidationReason::InstantiationKeyAdded { key: u64_key }]
        );
    }

    /// The mirror scenario: a call site that used to request an
    /// `InstantiationKey` is removed (e.g. the calling code itself was
    /// deleted), and the key drops out of the membership set entirely --
    /// producing `InstantiationKeyRemoved` rather than `Added`, matching
    /// issue #87's own design rationale for keeping growth and shrinkage
    /// as distinct variants.
    #[test]
    fn a_call_site_removal_produces_an_instantiation_key_removed_reason() {
        let stale_key = key("crate::generic_fn", "u64");
        let remaining_key = key("crate::generic_fn", "u32");
        let before: BTreeSet<InstantiationKey> = [remaining_key.clone(), stale_key.clone()]
            .into_iter()
            .collect();
        let after: BTreeSet<InstantiationKey> = [remaining_key].into_iter().collect();

        let reasons = diff_membership(&before, &after);
        assert_eq!(
            reasons,
            vec![A9InvalidationReason::InstantiationKeyRemoved { key: stale_key }]
        );
    }

    /// No membership change at all -- e.g. an edit to a call site's own
    /// body that does not change which `InstantiationKey`s it requests --
    /// must produce zero reasons, matching A9's own entry condition
    /// ("グルーピング対象のInstantiationKey集合が変わった") firing only on
    /// an actual set change, never spuriously.
    #[test]
    fn an_unchanged_membership_set_produces_no_reasons() {
        let k = key("crate::generic_fn", "u32");
        let snapshot: BTreeSet<InstantiationKey> = [k].into_iter().collect();

        let reasons = diff_membership(&snapshot, &snapshot.clone());
        assert!(reasons.is_empty());
    }

    /// A simultaneous add and remove (one call site swaps `u32` for
    /// `u64`) must report both reasons independently -- proving the two
    /// axes issue #87 designed (`InstantiationKeyAdded` vs `Removed`) do
    /// not collapse into a single "changed" signal even when they occur
    /// in the same diff.
    #[test]
    fn a_simultaneous_add_and_remove_reports_both_reasons() {
        let old_key = key("crate::generic_fn", "u32");
        let new_key = key("crate::generic_fn", "u64");
        let before: BTreeSet<InstantiationKey> = [old_key.clone()].into_iter().collect();
        let after: BTreeSet<InstantiationKey> = [new_key.clone()].into_iter().collect();

        let mut reasons = diff_membership(&before, &after);
        reasons.sort_by_key(|r| match r {
            A9InvalidationReason::InstantiationKeyAdded { .. } => 0,
            A9InvalidationReason::InstantiationKeyRemoved { .. } => 1,
            A9InvalidationReason::TargetParameterChanged { .. } => 2,
        });
        assert_eq!(
            reasons,
            vec![
                A9InvalidationReason::InstantiationKeyAdded { key: new_key },
                A9InvalidationReason::InstantiationKeyRemoved { key: old_key },
            ]
        );
    }
}
