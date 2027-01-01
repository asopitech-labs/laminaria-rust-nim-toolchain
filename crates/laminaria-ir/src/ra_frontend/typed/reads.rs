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

/// Missing inputs have explicit rows. Replacing an empty bucket is therefore
/// observable without invalidating readers of its neighboring buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DependencySet(BTreeMap<Dependency, Option<Fingerprint>>);

impl DependencySet {
    pub fn record(&mut self, key: Dependency, bytes: Option<&[u8]>) {
        self.0
            .insert(key, bytes.map(|bytes| Sha256::digest(bytes).into()));
    }

    pub fn matches(&self, mut current: impl FnMut(&Dependency) -> Option<Fingerprint>) -> bool {
        self.0
            .iter()
            .all(|(dependency, value)| current(dependency) == *value)
    }

    pub fn action(&self) -> Fingerprint {
        let bytes = serde_json::to_vec(&("typed-frontend-v2", "ra-0.0.374", self.rows()))
            .expect("owned dependency rows are serializable");
        Sha256::digest(bytes).into()
    }

    pub fn rows(&self) -> Vec<(&Dependency, &Option<Fingerprint>)> {
        self.0.iter().collect()
    }

    pub(super) fn encode(&self) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(self.action(), self.rows()))?)
    }

    pub(super) fn with_tokens(payload: &[u8], digest: Fingerprint) -> Option<Vec<u8>> {
        type Rows = Vec<(Dependency, Option<Fingerprint>)>;
        let (_, mut rows): (Fingerprint, Rows) = serde_json::from_slice(payload).ok()?;
        let (_, tokens) = rows
            .iter_mut()
            .find(|(key, _)| matches!(key, Dependency::Tokens(_)))?;
        *tokens = Some(digest);
        Self(rows.into_iter().collect()).encode().ok()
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
