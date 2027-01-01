use std::collections::BTreeMap;
use std::{fmt, io};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::Namespace;

pub type Fingerprint = [u8; 32];

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Dependency {
    Tokens(String),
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
