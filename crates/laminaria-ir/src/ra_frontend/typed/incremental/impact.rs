//! Pre-build reverse lookup over the published typed graph.
use super::super::{ArtifactKind, Snapshot};
use super::*;

#[derive(Debug, Default, Serialize)]
pub struct ImpactReport {
    pub items: BTreeSet<String>,
    pub callers: BTreeSet<String>,
    pub artifacts: BTreeMap<String, ArtifactKind>,
    pub tests: BTreeSet<String>,
    pub exports: BTreeMap<String, BTreeSet<String>>,
    /// Source scopes where the previous graph cannot enumerate new items.
    pub unresolved_scopes: BTreeSet<String>,
    /// Library requests whose proposed export sets need name resolution.
    pub unresolved_exports: BTreeSet<String>,
}

impl Snapshot {
    /// Query the previous A6/A7 graph against proposed sources and demands.
    /// This projects syntax only. It neither validates cached query values
    /// nor lowers bodies or opens the native cache for publication.
    pub fn predict_impact(&self, previous: &Cache) -> io::Result<ImpactReport> {
        let proposed = Inputs::capture(&self.0.crates, Some(previous.inputs()), &mut Vec::new())?;
        Ok(predict(previous, &proposed, &self.0.artifacts))
    }
}

fn predict(
    previous: &Cache,
    proposed: &Inputs,
    requests: &BTreeMap<String, Artifact>,
) -> ImpactReport {
    let old = previous.inputs();
    let changes = proposed.changes(old, &BTreeSet::new());
    let mut reverse = BTreeMap::<&str, Vec<&str>>::new();
    let mut roots = Vec::new();
    for (name, item) in &previous.items {
        let owner = &item.evidence.origin.declaration.owner;
        if changes.scopes.contains(owner)
            || changes.narrow.contains_key(owner)
            || DependencySet::reads_selection_from(&item.observations, &changes.scopes)
            || changes.items.get(owner).is_some_and(|delta| {
                item.evidence
                    .origin
                    .file
                    .as_ref()
                    .and_then(|file| old.scopes.get(owner)?.files.get(file))
                    .is_none_or(|file| item.reads_changed_declaration(file, delta))
            })
            || source_changed(item, old, proposed)
        {
            roots.push(name.as_str());
        }
        for callee in &item.evidence.callees {
            reverse.entry(callee).or_default().push(name);
        }
    }
    let mut producers = BTreeSet::new();
    if !roots.is_empty() {
        // A9's shared executable projection reads all consumers of a
        // producer when choosing its argument and result ABI. An edited use
        // can therefore affect another executable which keeps the same call.
        let shared = shared_executable_producers(previous);
        if !shared.is_empty() {
            let callees = previous.reachable_from(roots.iter().copied());
            producers.extend(callees.intersection(&shared).copied());
        }
    }
    let mut report = ImpactReport {
        unresolved_scopes: changes.scopes.clone(),
        ..ImpactReport::default()
    };
    let reachable = reverse_reachable(&reverse, roots);
    let mut abi_readers = BTreeSet::new();
    for producer in &producers {
        abi_readers.extend(reverse.get(producer).into_iter().flatten().copied());
    }
    report.items = reachable
        .iter()
        .chain(&producers)
        .chain(&abi_readers)
        .map(|name| (*name).to_owned())
        .collect();
    report.callers = reachable
        .iter()
        .flat_map(|name| reverse.get(name).into_iter().flatten().copied())
        .chain(abi_readers)
        .map(str::to_owned)
        .collect();
    // A shared producer can alter an artifact's link inputs through a chain
    // of calls. Only its direct readers consume the projected ABI.
    let mut affected_artifact_roots = reverse_reachable(&reverse, producers.into_iter().collect());
    affected_artifact_roots.extend(reachable);

    let artifact_names: BTreeSet<_> = previous.requests.keys().chain(requests.keys()).collect();
    for name in artifact_names {
        let prior = previous.active_request(name);
        let next = requests.get(name);
        if prior.is_none() && next.is_none() {
            continue;
        }
        let request_changed = prior != next;
        let kind = kind(next.or(prior).expect("name has a request"));
        let scope = match next.or(prior) {
            Some(Artifact::Cdylib(LibraryRoots::Crate(scope)))
            | Some(Artifact::Staticlib(LibraryRoots::Crate(scope))) => Some(scope),
            _ => None,
        };
        let export_change = scope.is_some_and(|scope| {
            changes.scopes.contains(scope)
                || changes
                    .narrow
                    .get(scope)
                    .is_some_and(|delta| delta.exports_changed)
                || changes
                    .items
                    .get(scope)
                    .is_some_and(|delta| delta.exports_changed)
        });
        let prior_exports = previous.roots.get(name).map(|roots| &roots.exports);
        if export_change || (request_changed && scope.is_some()) {
            report.unresolved_exports.insert(name.clone());
        }
        if export_change
            || request_changed
            || prior_exports.is_some_and(|exports| {
                exports
                    .values()
                    .any(|root| affected_artifact_roots.contains(root.as_str()))
            })
        {
            report.artifacts.insert(name.clone(), kind);
            if matches!(next, Some(Artifact::Test(_))) {
                report.tests.insert(name.clone());
            }
        }
        if !kind.is_executable() && (request_changed || export_change) {
            report.exports.entry(name.clone()).or_default().extend(
                prior_exports
                    .into_iter()
                    .flatten()
                    .map(|(export, _)| export.clone()),
            );
        }
    }
    if previous.requests.iter().any(|(name, request)| {
        previous.active_request(name).is_some() && requests.get(name) != Some(request)
    }) || requests
        .iter()
        .any(|(name, request)| previous.active_request(name) != Some(request))
    {
        let mut requested = Vec::new();
        for request in requests.values() {
            if let Some((name, _)) = previous
                .requests
                .iter()
                .find(|(_, present)| *present == request)
            {
                requested.extend(previous.roots[name].exports.values().map(String::as_str));
            } else {
                match request {
                    Artifact::Bin(root) | Artifact::Test(root) => requested.push(root),
                    Artifact::Cdylib(LibraryRoots::Exports(exports))
                    | Artifact::Staticlib(LibraryRoots::Exports(exports)) => {
                        requested.extend(exports.values().map(String::as_str));
                    }
                    Artifact::Cdylib(LibraryRoots::Crate(owner))
                    | Artifact::Staticlib(LibraryRoots::Crate(owner)) => {
                        report.unresolved_scopes.insert(owner.clone());
                    }
                }
            }
        }
        for root in &requested {
            if !previous.items.contains_key(*root) {
                if let Some((owner, _)) = root.split_once("::") {
                    report.unresolved_scopes.insert(owner.to_owned());
                }
            }
        }
        let proposed_items = previous.reachable_from(requested);
        report.items.extend(
            previous
                .active_items()
                .symmetric_difference(&proposed_items)
                .map(|name| (*name).to_owned()),
        );
    }
    report
}

fn reverse_reachable<'a>(
    reverse: &BTreeMap<&'a str, Vec<&'a str>>,
    mut pending: Vec<&'a str>,
) -> BTreeSet<&'a str> {
    let mut reached = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if reached.insert(name) {
            pending.extend(reverse.get(name).into_iter().flatten().copied());
        }
    }
    reached
}

fn kind(request: &Artifact) -> ArtifactKind {
    match request {
        Artifact::Bin(_) => ArtifactKind::Bin,
        Artifact::Test(_) => ArtifactKind::Test,
        Artifact::Cdylib(_) => ArtifactKind::Cdylib,
        Artifact::Staticlib(_) => ArtifactKind::Staticlib,
    }
}

fn shared_executable_producers(previous: &Cache) -> BTreeSet<&str> {
    let mut uses = BTreeMap::<&str, usize>::new();
    let mut entry = BTreeSet::new();
    for (name, roots) in &previous.roots {
        if !previous
            .active_request(name)
            .is_some_and(|request| kind(request).is_executable())
        {
            continue;
        }
        let exports = roots.exports.values().map(String::as_str);
        entry.extend(exports.clone());
        for item in previous.reachable_from(exports) {
            *uses.entry(item).or_default() += 1;
        }
    }
    uses.into_iter()
        .filter_map(|(name, count)| {
            (count > 1
                && !entry.contains(name)
                && previous
                    .items
                    .get(name)
                    .is_some_and(|item| item.instance.is_none()))
            .then_some(name)
        })
        .collect()
}

fn source_changed(item: &CachedItem, old: &Inputs, proposed: &Inputs) -> bool {
    let owner = &item.evidence.origin.declaration.owner;
    let changed = || {
        let file = item.evidence.origin.file.as_ref()?;
        let before = old.scopes.get(owner)?.files.get(file)?;
        let after = proposed.scopes.get(owner)?.files.get(file)?;
        if before.content == after.content {
            return Some(false);
        }
        let origin = &item.evidence.origin;
        if !origin.direct {
            return Some(true);
        }
        let body = before.body_at(item.evidence.trace.first()?.span.start)?;
        let next = after.matching_body(body)?;
        Some(body.header != next.header || body.bytes != next.bytes)
    };
    changed().unwrap_or(true)
}
