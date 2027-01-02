use std::collections::BTreeMap;
use std::{fmt, io};

use ra_ap_syntax::SyntaxNode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::Namespace;

pub type Fingerprint = [u8; 32];

/// Stable identity of a selected definition and the context that selected it.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct SelectedDeclaration {
    pub(super) id: String,
    pub(super) owner: String,
    pub(super) implementation_owner: Option<String>,
}

pub(super) fn source_tokens(node: &SyntaxNode) -> io::Result<Vec<u8>> {
    let tokens = node
        .descendants_with_tokens()
        .filter_map(|node| node.into_token())
        .filter(|token| !token.kind().is_trivia())
        .map(|token| token.text().to_owned())
        .collect::<Vec<_>>();
    Ok(serde_json::to_vec(&tokens)?)
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Dependency {
    Tokens(String),
    Selected(SelectedDeclaration),
    Cfg {
        owner: String,
        name: String,
        value: Option<String>,
    },
    Environment {
        owner: String,
        name: String,
    },
    Generated {
        owner: String,
        path: String,
    },
    Name {
        module: String,
        namespace: Namespace,
        name: String,
    },
    LookupBinding {
        module: String,
        namespace: Namespace,
        name: String,
    },
    ExternPrelude {
        module: String,
        name: String,
        absolute: bool,
    },
    Impl {
        trait_id: String,
        self_head: String,
    },
    Blanket {
        trait_id: String,
    },
    Inherent {
        self_head: String,
    },
}

pub(super) fn lookup_key(
    module: String,
    read: &super::super::resolution::LookupRead,
) -> Dependency {
    let name = read.name.as_str().into();
    match read.extern_root {
        Some(absolute) => Dependency::ExternPrelude {
            module,
            name,
            absolute,
        },
        None => Dependency::LookupBinding {
            module,
            namespace: read.namespace,
            name,
        },
    }
}

type ReadRow = (Dependency, Option<Fingerprint>);

/// Missing inputs have explicit rows. Order is the order of first observation.
/// An ambiguous key can describe a completed analysis, but cannot certify reuse.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DependencySet {
    ordered: Vec<ReadRow>,
    positions: BTreeMap<Dependency, usize>,
    conflicting: bool,
}

impl DependencySet {
    pub fn record(&mut self, key: Dependency, bytes: Option<&[u8]>) {
        self.record_fingerprint(key, bytes.map(|bytes| Sha256::digest(bytes).into()));
    }

    fn record_fingerprint(&mut self, key: Dependency, value: Option<Fingerprint>) {
        if let Some(&position) = self.positions.get(&key) {
            if self.ordered[position].1 != value {
                self.conflicting = true;
                self.ordered.push((key, value));
            }
            return;
        }
        self.positions.insert(key.clone(), self.ordered.len());
        self.ordered.push((key, value));
    }

    pub fn matches(&self, mut current: impl FnMut(&Dependency) -> Option<Fingerprint>) -> bool {
        self.verify(|key| Some(current(key)))
    }

    // Unknown and an observed absence must remain distinct.
    pub(super) fn verify(
        &self,
        mut current: impl FnMut(&Dependency) -> Option<Option<Fingerprint>>,
    ) -> bool {
        !self.conflicting
            && self
                .ordered
                .iter()
                .all(|(key, expected)| current(key) == Some(*expected))
    }

    pub fn action(&self) -> Fingerprint {
        let version = if self.conflicting {
            "typed-frontend-conflict-v3"
        } else {
            "typed-frontend-v3"
        };
        let bytes = serde_json::to_vec(&(version, "ra-0.0.374", &self.ordered))
            .expect("owned dependency rows are serializable");
        Sha256::digest(bytes).into()
    }

    pub fn rows(&self) -> Vec<(&Dependency, &Option<Fingerprint>)> {
        self.ordered
            .iter()
            .map(|(key, value)| (key, value))
            .collect()
    }

    pub(super) fn encode(&self) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(self.action(), &self.ordered))?)
    }

    pub(super) fn decode(payload: &[u8]) -> Option<Self> {
        let (action, rows): (Fingerprint, Vec<ReadRow>) = serde_json::from_slice(payload).ok()?;
        let mut reads = Self::default();
        for (key, value) in rows {
            reads.record_fingerprint(key, value);
        }
        (action == reads.action()).then_some(reads)
    }

    pub(super) fn reusable(&self) -> bool {
        !self.conflicting
    }

    pub(super) fn accepts(&self, current: &Self) -> bool {
        !current.conflicting
            && self.ordered.len() == current.ordered.len()
            && !self.conflicting
            && super::incremental::change::verify_observations(
                self.ordered.iter().map(|(key, value)| (key, *value)),
                |key| {
                    current
                        .positions
                        .get(key)
                        .map(|&index| current.ordered[index].1)
                },
            )
    }

    pub(super) fn verify_closed_resolution(&self, current: &Self) -> Option<bool> {
        // Resolution captures only lookup evidence and the selected value.
        // Other facts must still agree for a closed body to remain valid.
        fn partition(
            reads: &DependencySet,
            lookup: bool,
        ) -> impl Iterator<Item = (&Dependency, &Option<Fingerprint>)> {
            reads.positions.iter().filter_map(move |(key, &index)| {
                (lookup
                    == matches!(
                        key,
                        Dependency::LookupBinding { .. } | Dependency::ExternPrelude { .. }
                    ))
                .then_some((key, &reads.ordered[index].1))
            })
        }
        fn fingerprint(
            rows: impl Iterator<Item = (impl Serialize, impl Serialize)>,
        ) -> Option<Fingerprint> {
            let bytes = serde_json::to_vec(&rows.collect::<Vec<_>>()).ok()?;
            Some(Sha256::digest(bytes).into())
        }
        if !self.reusable() || !current.reusable() {
            return None;
        }
        Some(super::incremental::change::verify_closed_resolution(
            fingerprint(partition(self, true))?,
            fingerprint(partition(self, false))?,
            fingerprint(partition(current, true))?,
            fingerprint(partition(current, false))?,
        ))
    }

    pub(super) fn with_tokens(payload: &[u8], digest: Fingerprint) -> Option<Vec<u8>> {
        let mut reads = Self::decode(payload)?;
        if reads.conflicting {
            return None;
        }
        let (_, tokens) = reads
            .ordered
            .iter_mut()
            .find(|(key, _)| matches!(key, Dependency::Tokens(_)))?;
        *tokens = Some(digest);
        reads.encode().ok()
    }

    pub(super) fn reads_inherent(
        payload: &[u8],
        receivers: &std::collections::BTreeSet<String>,
    ) -> bool {
        type Rows = Vec<(Dependency, Option<Fingerprint>)>;
        let Ok((_, rows)) = serde_json::from_slice::<(Fingerprint, Rows)>(payload) else {
            return true;
        };
        rows.iter().any(|(key, _)| {
            matches!(key, Dependency::Inherent { self_head }
                if receivers.contains(super::declarations::short_name(self_head)))
        })
    }

    pub(super) fn reads_selection_from(
        payload: &[u8],
        changed: &std::collections::BTreeSet<String>,
    ) -> bool {
        if changed.is_empty() {
            return false;
        }
        type Rows = Vec<(Dependency, Option<Fingerprint>)>;
        let Ok((_, rows)) = serde_json::from_slice::<(Fingerprint, Rows)>(payload) else {
            return true;
        };
        rows.iter().any(|(key, _)| {
            matches!(key, Dependency::Selected(declaration)
                if declaration.implementation_owner.as_ref().is_some_and(|owner| changed.contains(owner)))
        })
    }
}

/// A rejected demand can explain negative lookups without publishing a body
/// or leaving a reusable cache receipt.
#[derive(Debug)]
pub struct RejectedDemand {
    pub symbol: String,
    pub reads: DependencySet,
    pub cause: io::Error,
}

impl fmt::Display for RejectedDemand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.symbol, self.cause)
    }
}

impl std::error::Error for RejectedDemand {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step29c_ordered_receipt_round_trip_and_conflicting_key() {
        let first = Dependency::Tokens("z".into());
        let second = Dependency::Tokens("a".into());
        let mut receipt = DependencySet::default();
        receipt.record(first.clone(), None);
        receipt.record(second.clone(), Some(b"current"));
        receipt.record(first.clone(), None);
        let restored = DependencySet::decode(&receipt.encode().unwrap()).unwrap();
        assert_eq!(receipt, restored);
        assert_eq!(
            receipt
                .rows()
                .iter()
                .map(|(key, _)| *key)
                .collect::<Vec<_>>(),
            [&first, &second],
        );
        let mut visited = Vec::new();
        assert!(!restored.verify(|key| {
            visited.push(key.clone());
            None
        }));
        assert_eq!(visited.as_slice(), std::slice::from_ref(&first));
        assert!(restored.verify(|key| {
            restored
                .positions
                .get(key)
                .map(|&index| restored.ordered[index].1)
        }));

        receipt.record(first, Some(b"conflicting"));
        let restored = DependencySet::decode(&receipt.encode().unwrap()).unwrap();
        assert!(!restored.reusable());
        assert!(!restored.accepts(&restored));
    }

    #[test]
    #[ignore = "explicit timing of the ordered receipt validation loop"]
    fn step29c_ordered_receipt_validation_cost() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut receipt = DependencySet::default();
        for n in 0..8 {
            receipt.record(
                Dependency::LookupBinding {
                    module: "entry::module".into(),
                    namespace: Namespace::Value,
                    name: format!("binding_{n}"),
                },
                Some(&[n]),
            );
        }
        let encoded = receipt.encode().unwrap();
        let mut timings = Vec::new();
        for _ in 0..5 {
            let started = Instant::now();
            for _ in 0..134_000 {
                let cached = DependencySet::decode(black_box(&encoded)).unwrap();
                assert!(cached.accepts(black_box(&receipt)));
            }
            timings.push(started.elapsed());
        }
        timings.sort_unstable();
        println!(
            "134000 receipts × 8 reads, {} bytes/receipt, median {:?}",
            encoded.len(),
            timings[2]
        );
    }
}
