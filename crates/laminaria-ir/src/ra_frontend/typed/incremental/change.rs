//! Demand-driven validation of owned A6/A7 results.
//!
//! The control flow is adapted from rustc's `try_mark_previous_green` and
//! Salsa's `backdate_if_appropriate`. Source revisions and licenses are
//! recorded in THIRD_PARTY_LICENSES.md.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde::Serialize;

use super::super::reads::{Dependency, Fingerprint};
use super::super::Snapshot;
use super::{Cache, CachedItem};
use crate::rust_frontend::item_graph::layout_row;

#[derive(Clone, Debug)]
struct Memo<K, V> {
    value: V,
    reads: Vec<(K, V)>,
    changed_at: u64,
}

trait Provider<K, V> {
    fn eval_always(&self, key: &K) -> bool;

    fn execute(&self, key: &K, read: &mut dyn FnMut(&K) -> Option<V>) -> Option<V>;
}

struct Revision<'a, K, V> {
    previous: &'a BTreeMap<K, Memo<K, V>>,
    current: BTreeMap<K, Memo<K, V>>,
    active: BTreeSet<K>,
    revision: u64,
}

impl<'a, K: Clone + Ord, V: Copy + Eq> Revision<'a, K, V> {
    fn new(previous: &'a BTreeMap<K, Memo<K, V>>, revision: u64) -> Self {
        Self {
            previous,
            current: BTreeMap::new(),
            active: BTreeSet::new(),
            revision,
        }
    }

    fn read(&mut self, provider: &impl Provider<K, V>, key: &K) -> Option<V> {
        if let Some(memo) = self.current.get(key) {
            return Some(memo.value);
        }
        self.try_mark_green(provider, key)
            .or_else(|| self.force(provider, key))
    }

    fn try_mark_green(&mut self, provider: &impl Provider<K, V>, key: &K) -> Option<V> {
        let previous = self.previous.get(key)?;
        if provider.eval_always(key) || !self.active.insert(key.clone()) {
            return None;
        }

        // Once an old edge goes red, its successors may no longer be
        // required. Preserve the exact order in which it was observed.
        let green = self.try_mark_previous_green(provider, previous);
        self.active.remove(key);
        if green {
            self.current.insert(key.clone(), previous.clone());
            Some(previous.value)
        } else {
            None
        }
    }

    fn try_mark_previous_green(
        &mut self,
        provider: &impl Provider<K, V>,
        previous: &Memo<K, V>,
    ) -> bool {
        for (dependency, expected) in &previous.reads {
            if let Some(current) = self.current.get(dependency) {
                if current.value != *expected {
                    return false;
                }
                continue;
            }

            let value = if !provider.eval_always(dependency) {
                self.try_mark_green(provider, dependency)
            } else {
                None
            };
            let value = value.or_else(|| self.force(provider, dependency));
            if value != Some(*expected) {
                return false;
            }
        }
        true
    }

    fn force(&mut self, provider: &impl Provider<K, V>, key: &K) -> Option<V> {
        if !self.active.insert(key.clone()) {
            return None;
        }
        let mut reads = Vec::new();
        let mut observed = BTreeMap::new();
        let mut incomplete = false;
        let value = provider.execute(key, &mut |dependency| {
            let value = self.read(provider, dependency);
            match value {
                Some(value) => match observed.insert(dependency.clone(), value) {
                    None => reads.push((dependency.clone(), value)),
                    Some(prior) => incomplete |= prior != value,
                },
                None => incomplete = true,
            }
            value
        });
        self.active.remove(key);
        let value = value.filter(|_| !incomplete)?;

        // Backdate the value, never the dependency list. An unknown or
        // provisional computation cannot reach this publication point.
        let changed_at = self
            .previous
            .get(key)
            .filter(|old| old.value == value)
            .map_or(self.revision, |old| old.changed_at);
        self.current.insert(
            key.clone(),
            Memo {
                value,
                reads,
                changed_at,
            },
        );
        Some(value)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
enum Observation<'a> {
    Receipt,
    Input(&'a Dependency),
}

struct Observations<F>(F);

impl<'a, F: Fn(&Dependency) -> Option<Option<Fingerprint>>>
    Provider<Observation<'a>, Option<Fingerprint>> for Observations<F>
{
    fn eval_always(&self, key: &Observation<'a>) -> bool {
        matches!(key, Observation::Input(_))
    }

    fn execute(
        &self,
        key: &Observation<'a>,
        _read: &mut dyn FnMut(&Observation<'a>) -> Option<Option<Fingerprint>>,
    ) -> Option<Option<Fingerprint>> {
        match key {
            Observation::Input(key) => (self.0)(key),
            Observation::Receipt => {
                // An unverified body returns to the ordinary typed demand
                // queue. This provider can read facts, not produce a body.
                None
            }
        }
    }
}

/// Match the old body receipt using independently produced current facts.
pub(in crate::ra_frontend::typed) fn verify_observations<'a>(
    reads: impl Iterator<Item = (&'a Dependency, Option<Fingerprint>)>,
    current: impl Fn(&Dependency) -> Option<Option<Fingerprint>>,
) -> bool {
    let key = Observation::Receipt;
    let old = BTreeMap::from([(
        key,
        Memo {
            value: None,
            reads: reads
                .map(|(key, value)| (Observation::Input(key), value))
                .collect(),
            changed_at: 0,
        },
    )]);
    let provider = Observations(current);
    Revision::new(&old, 1)
        .try_mark_green(&provider, &key)
        .is_some()
}

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
enum ClosedRead {
    Body,
    Resolution,
    LookupEvidence,
}

struct ClosedResolution {
    lookup: Fingerprint,
    selected: Fingerprint,
}

impl Provider<ClosedRead, Fingerprint> for ClosedResolution {
    fn eval_always(&self, key: &ClosedRead) -> bool {
        matches!(key, ClosedRead::LookupEvidence)
    }

    fn execute(
        &self,
        key: &ClosedRead,
        read: &mut dyn FnMut(&ClosedRead) -> Option<Fingerprint>,
    ) -> Option<Fingerprint> {
        match key {
            ClosedRead::Body => None, // Return to the typed demand queue.
            ClosedRead::Resolution => {
                read(&ClosedRead::LookupEvidence)?;
                Some(self.selected)
            }
            ClosedRead::LookupEvidence => Some(self.lookup),
        }
    }
}

/// Validate the typed call through the current resolver receipt. A changed
/// lookup witness forces the resolution; its value can still be unchanged.
pub(in crate::ra_frontend::typed) fn verify_closed_resolution(
    previous_lookup: Fingerprint,
    previous_selection: Fingerprint,
    current_lookup: Fingerprint,
    current_selection: Fingerprint,
) -> bool {
    let old = BTreeMap::from([
        (
            ClosedRead::Body,
            Memo {
                value: previous_selection,
                reads: vec![(ClosedRead::Resolution, previous_selection)],
                changed_at: 0,
            },
        ),
        (
            ClosedRead::Resolution,
            Memo {
                value: previous_selection,
                reads: vec![(ClosedRead::LookupEvidence, previous_lookup)],
                changed_at: 0,
            },
        ),
    ]);
    let provider = ClosedResolution {
        lookup: current_lookup,
        selected: current_selection,
    };
    Revision::new(&old, 1)
        .try_mark_green(&provider, &ClosedRead::Body)
        .is_some()
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ChangeReport {
    pub added: BTreeSet<String>,
    pub modified: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

impl Snapshot {
    /// Compare typed results of the active request with the previous values.
    /// This does not predict the reach of an edit or schedule native work.
    pub fn detect_changes(&self, budget: u64, previous: &Cache) -> io::Result<ChangeReport> {
        let proposed = Self::for_artifacts(self.0.crates.to_vec(), self.0.artifacts.clone());
        let (pending, new) = proposed.analyze_for_cache(budget, Some(previous), |_| Ok(()))?;
        let active = pending.analysis.graph.items();
        let prior = previous.active_items();
        let mut report = ChangeReport::default();
        for name in active.keys() {
            match previous
                .items
                .get(name)
                .filter(|_| prior.contains(name.as_str()))
            {
                None => {
                    report.added.insert(name.clone());
                }
                Some(before) => {
                    if change_value(previous, before)? != change_value(&new, &new.items[name])? {
                        report.modified.insert(name.clone());
                    }
                }
            }
        }
        report.removed.extend(
            prior
                .into_iter()
                .filter(|name| !active.contains_key(*name))
                .map(str::to_owned),
        );
        Ok(report)
    }
}

fn change_value(cache: &Cache, item: &CachedItem) -> io::Result<Vec<u8>> {
    let imports = item
        .evidence
        .callees
        .iter()
        .map(|name| {
            cache
                .items
                .get(name)
                .map(|callee| (name, callee.body.signature()))
                .ok_or_else(|| super::invalid(format!("missing typed result {name}")))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let layouts = item
        .evidence
        .layouts
        .iter()
        .map(|ty| layout_row(&cache.layouts, ty))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(serde_json::to_vec(&(
        &item.body,
        &item.instance,
        imports,
        layouts,
    ))?)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct Inputs {
        branch: bool,
        left: u8,
        right: u8,
        log: RefCell<Vec<&'static str>>,
    }

    impl Provider<&'static str, u8> for Inputs {
        fn eval_always(&self, key: &&str) -> bool {
            matches!(*key, "branch" | "left" | "right")
        }

        fn execute(
            &self,
            key: &&'static str,
            read: &mut dyn FnMut(&&'static str) -> Option<u8>,
        ) -> Option<u8> {
            self.log.borrow_mut().push(key);
            match *key {
                "parent" => read(&"child").map(|n| n + 1),
                "child" => {
                    let branch = read(&"branch")?;
                    read(if branch == 0 { &"left" } else { &"right" })
                }
                "cycle" => read(&"cycle").or(Some(0)),
                "branch" => Some(u8::from(self.branch)),
                "left" => Some(self.left),
                "right" => Some(self.right),
                _ => None,
            }
        }
    }

    fn input(branch: bool, left: u8, right: u8) -> Inputs {
        Inputs {
            branch,
            left,
            right,
            log: RefCell::default(),
        }
    }

    #[test]
    fn step29c_ordered_red_green_backdates_value_and_records_new_path() {
        let empty = BTreeMap::new();
        let mut before = Revision::new(&empty, 1);
        assert_eq!(before.read(&input(false, 2, 2), &"parent"), Some(3));

        let second = input(true, 2, 2);
        let mut after = Revision::new(&before.current, 2);
        assert_eq!(after.read(&second, &"parent"), Some(3));
        assert_eq!(*second.log.borrow(), ["branch", "child", "right"]);
        assert_eq!(after.current["child"].changed_at, 1);
        assert_eq!(after.current["child"].reads, [("branch", 1), ("right", 2)]);

        let third = input(true, 2, 7);
        let mut next = Revision::new(&after.current, 3);
        assert_eq!(next.read(&third, &"parent"), Some(8));
        assert_eq!(next.current["child"].changed_at, 3);
        assert_eq!(*third.log.borrow(), ["branch", "right", "child", "parent"]);
    }

    #[test]
    fn step29c_ordered_red_green_exhaustive_small_edits_match_cold() {
        let empty = BTreeMap::new();
        let variants = (0u8..8).map(|n| (n & 1 != 0, n >> 1 & 1, n >> 2));
        for (a, l, r) in variants.clone() {
            let mut before = Revision::new(&empty, 1);
            before.read(&input(a, l, r), &"parent").unwrap();
            for (b, l, r) in variants.clone() {
                let mut after = Revision::new(&before.current, 2);
                let mut cold = Revision::new(&empty, 2);
                assert_eq!(
                    after.read(&input(b, l, r), &"parent"),
                    cold.read(&input(b, l, r), &"parent"),
                );
                assert_eq!(after.current["child"].reads, cold.current["child"].reads);
            }
        }
    }

    #[test]
    fn step29c_ordered_red_green_rejects_unknown_and_provisional_cycle() {
        let empty = BTreeMap::new();
        let mut revision = Revision::new(&empty, 1);
        let inputs = input(false, 1, 2);
        assert_eq!(revision.read(&inputs, &"cycle"), None);
        assert_eq!(revision.read(&inputs, &"missing"), None);
        assert!(revision.current.is_empty());
    }
}
