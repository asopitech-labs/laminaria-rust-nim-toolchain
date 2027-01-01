//! Owned input and result identities. No database IDs cross this boundary.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::{io, mem};

use ra_ap_syntax::{
    ast::{self, HasAttrs, HasGenericParams, HasModuleItem, HasName, HasVisibility},
    AstNode, Edition, SourceFile,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::reads::Fingerprint;
use super::{
    invalid, Analysis, Artifact, ArtifactRoots, Diagnostic, LibraryRoots, OwnedCrate, TARGET,
};
use crate::monomorphization::{InstantiationKey, InstantiationRequest};
use crate::rust_frontend::{item_graph::RustItemFact, RustItemGraph};
use crate::types::{FnFact, Program, Provenance, SourcePosition, ValueType};

const SCHEMA: &str = "typed-incremental-v2/ra-0.0.374";

pub(super) fn hash(bytes: impl AsRef<[u8]>) -> Fingerprint {
    Sha256::digest(bytes).into()
}

#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Inputs {
    scopes: BTreeMap<String, Scope>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Scope {
    settings: Fingerprint,
    dependencies: BTreeSet<String>,
    files: BTreeMap<String, FileStamp>,
    sysroot: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    content: Fingerprint,
    surface: Option<Fingerprint>,
    bodies: Vec<BodyStamp>,
    direct_names: Option<BTreeMap<String, DirectFunction>>,
    opaque_reads: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DirectFunction {
    body: usize,
    header: Fingerprint,
    mentions: BTreeSet<String>,
    #[serde(default)]
    public: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BodyStamp {
    start: SourcePosition,
    bytes: Fingerprint,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Origin {
    pub owner: String,
    pub file: Option<String>,
    pub direct: bool,
}

pub(super) fn position(content: &str, offset: usize) -> io::Result<SourcePosition> {
    let prefix = content
        .get(..offset)
        .ok_or_else(|| invalid("invalid source offset"))?;
    Ok(SourcePosition {
        line: prefix.bytes().filter(|&byte| byte == b'\n').count() as u32 + 1,
        column: prefix
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .chars()
            .count() as u32
            + 1,
    })
}

fn file_stamp(
    content: &str,
    digest: Fingerprint,
    edition: Edition,
    opaque: bool,
) -> io::Result<FileStamp> {
    let mut stamp = FileStamp {
        content: digest,
        surface: None,
        bodies: Vec::new(),
        direct_names: None,
        opaque_reads: true,
    };
    if opaque {
        return Ok(stamp);
    }
    let parsed = SourceFile::parse(content, edition);
    if !parsed.errors().is_empty() {
        return Ok(stamp);
    }
    let tree = parsed.tree();
    // An expansion in this file can read other files in the same VFS root,
    // including a body whose syntax otherwise has a private effect.
    stamp.opaque_reads = tree
        .syntax()
        .descendants()
        .any(|node| ast::MacroCall::can_cast(node.kind()));
    let mut functions = Vec::new();
    for function in tree.syntax().descendants().filter_map(ast::Fn::cast) {
        let Some(body) = function.body() else {
            continue;
        };
        // Discard the body from the name/impl surface only when it cannot
        // contribute a declaration, expansion, cfg or compile-time file read.
        if function.const_token().is_some()
            || function.async_token().is_some()
            || function.attrs().next().is_some()
            || function.ret_type().is_some_and(|ret| {
                ret.syntax().descendants().any(|node| {
                    ast::ImplTraitType::can_cast(node.kind())
                        || ast::MacroCall::can_cast(node.kind())
                })
            })
            || body.syntax().descendants().skip(1).any(|node| {
                ast::Item::can_cast(node.kind())
                    || ast::MacroCall::can_cast(node.kind())
                    || ast::Attr::can_cast(node.kind())
            })
        {
            continue;
        }
        functions.push((function, body));
    }
    let mut surface = Sha256::new();
    surface.update((functions.len() as u64).to_le_bytes());
    let mut rest = 0;
    let direct_module = tree.attrs().next().is_none()
        && tree.items().count() == functions.len()
        && tree.items().all(|item| matches!(item, ast::Item::Fn(_)));
    let mut direct_names = direct_module.then(BTreeMap::new);
    for (slot, (function, body)) in functions.into_iter().enumerate() {
        let start = usize::from(function.syntax().text_range().start());
        let from = usize::from(body.syntax().text_range().start());
        let to = usize::from(body.syntax().text_range().end());
        let prefix = content
            .get(rest..from)
            .ok_or_else(|| invalid("overlapping source bodies"))?;
        surface.update(prefix.len().to_le_bytes());
        surface.update(prefix);
        stamp.bodies.push(BodyStamp {
            start: position(content, start)?,
            bytes: hash(&content[from..to]),
        });
        if let Some((names, name)) = direct_names.as_mut().zip(function.name()) {
            let name = name.text().to_string();
            let signature_is_direct = function.generic_param_list().is_none()
                && function
                    .syntax()
                    .children()
                    .all(|node| !ast::WhereClause::can_cast(node.kind()))
                && function.abi().is_none();
            let mentions = function
                .syntax()
                .descendants_with_tokens()
                .filter_map(|element| element.into_token())
                .filter(|token| token.kind() == ra_ap_syntax::SyntaxKind::IDENT)
                .map(|token| token.text().trim_start_matches("r#").to_owned())
                .collect();
            let old = names.insert(
                name,
                DirectFunction {
                    body: slot,
                    header: hash(&content[start..from]),
                    mentions,
                    public: function.visibility().is_some_and(|visibility| {
                        matches!(visibility.kind(), ast::VisibilityKind::Pub)
                    }),
                },
            );
            if !signature_is_direct || old.is_some() {
                direct_names = None;
            }
        } else {
            direct_names = None;
        }
        rest = to;
    }
    surface.update(&content.as_bytes()[rest..]);
    stamp.surface = Some(surface.finalize().into());
    stamp.direct_names = direct_names;
    Ok(stamp)
}

impl Inputs {
    pub(super) fn capture(crates: &[OwnedCrate], previous: Option<&Self>) -> io::Result<Self> {
        let mut scopes = BTreeMap::new();
        for source in crates {
            if source.configuration.target_os != "linux" {
                return Err(invalid("typed frontend only supports the Linux GNU view"));
            }
            let edition: Edition = source
                .configuration
                .edition
                .parse()
                .map_err(|_| invalid("unsupported Rust edition"))?;
            let generated = source.files.keys().any(|path| path.starts_with("$out/"));
            let env = source
                .configuration
                .environment
                .iter()
                .map(|(key, value)| {
                    (
                        key.as_str(),
                        if generated && key == "OUT_DIR" {
                            "$out"
                        } else {
                            value.as_str()
                        },
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let settings = hash(serde_json::to_vec(&(
                SCHEMA,
                TARGET,
                super::DATA_LAYOUT,
                &source.name,
                &source.root,
                &source.configuration.edition,
                source.cfg_atoms()?,
                env,
                &source.dependencies,
                source.sysroot,
                generated,
            ))?);
            let old = previous
                .and_then(|prior| prior.scopes.get(&source.key))
                .filter(|scope| scope.settings == settings);
            let mut files = BTreeMap::new();
            for (path, text) in &source.files {
                let content = hash(text);
                let file = old
                    .and_then(|scope| scope.files.get(path))
                    .filter(|file| file.content == content);
                files.insert(
                    path.clone(),
                    match file {
                        Some(stamp) => stamp.clone(),
                        None => file_stamp(text, content, edition, source.sysroot)?,
                    },
                );
            }
            let scope = Scope {
                settings,
                dependencies: source.dependencies.values().cloned().collect(),
                files,
                sysroot: source.sysroot,
            };
            if scopes.insert(source.key.clone(), scope).is_some() || source.key.is_empty() {
                return Err(invalid("empty or duplicate typed crate key"));
            }
        }
        Ok(Self { scopes })
    }

    pub(super) fn digest(&self) -> io::Result<Fingerprint> {
        // The manifest points to a source revision. Individual read validation
        // compares file/body rows, never a crate archive or compiler metadata.
        Ok(hash(serde_json::to_vec(&(SCHEMA, self))?))
    }

    fn changes(&self, older: &Self) -> Changes {
        let mut narrow = BTreeMap::new();
        let mut changed: BTreeSet<String> = self
            .scopes
            .keys()
            .chain(older.scopes.keys())
            .filter(
                |name| match (self.scopes.get(*name), older.scopes.get(*name)) {
                    (Some(new), Some(old)) if !new.has_surface_change(old) => false,
                    (Some(new), Some(old)) => {
                        if let Some(names) = new.changed_direct_names(old) {
                            narrow.insert(name.as_str(), names);
                        }
                        true
                    }
                    _ => true,
                },
            )
            .cloned()
            .collect();
        if changed.iter().any(|name| {
            self.scopes
                .get(name)
                .or_else(|| older.scopes.get(name))
                .is_some_and(|scope| scope.sysroot)
        }) {
            // Prelude and lang-item lookups can cross explicit extern aliases.
            return Changes {
                scopes: self
                    .scopes
                    .keys()
                    .chain(older.scopes.keys())
                    .cloned()
                    .collect(),
                narrow: BTreeMap::new(),
            };
        }
        let mut reverse = BTreeMap::<_, Vec<_>>::new();
        for (name, scope) in self.scopes.iter().chain(&older.scopes) {
            for dep in &scope.dependencies {
                reverse.entry(dep).or_default().push(name);
            }
        }
        let mut queue = VecDeque::from_iter(changed.iter().cloned());
        while let Some(name) = queue.pop_front() {
            for &user in reverse.get(&name).into_iter().flatten() {
                narrow.remove(user.as_str());
                if changed.insert(user.clone()) {
                    queue.push_back(user.clone());
                }
            }
        }
        for name in narrow.keys() {
            changed.remove(*name);
        }
        Changes {
            scopes: changed,
            narrow: narrow
                .into_iter()
                .map(|(name, rows)| (name.to_owned(), rows))
                .collect(),
        }
    }
}

struct Changes {
    scopes: BTreeSet<String>,
    narrow: BTreeMap<String, DirectChanges>,
}

struct DirectChanges {
    names: BTreeSet<String>,
    exports_changed: bool,
}

impl Scope {
    fn changed_direct_names(&self, old: &Self) -> Option<DirectChanges> {
        if self.settings != old.settings
            || self.files.len() != 1
            || old.files.len() != 1
            || self.files.values().any(|file| file.opaque_reads)
            || old.files.values().any(|file| file.opaque_reads)
        {
            return None;
        }
        let (path, file) = self.files.first_key_value()?;
        let new = file.direct_names.as_ref()?;
        let old = old.files.get(path)?.direct_names.as_ref()?;
        let mut names = BTreeSet::new();
        let mut exports_changed = false;
        for name in new.keys().chain(old.keys()) {
            let before = old.get(name);
            let after = new.get(name);
            if before.map(|item| item.header) != after.map(|item| item.header) {
                names.insert(name.clone());
                exports_changed |=
                    before.is_some_and(|item| item.public) != after.is_some_and(|item| item.public);
            }
        }
        Some(DirectChanges {
            names,
            exports_changed,
        })
    }

    fn has_surface_change(&self, old: &Self) -> bool {
        self.settings != old.settings
            || self.files.len() != old.files.len()
            || (self.files != old.files
                && (self
                    .files
                    .values()
                    .chain(old.files.values())
                    .any(|file| file.opaque_reads)
                    || self.files.iter().any(|(path, file)| {
                        old.files
                            .get(path)
                            .is_none_or(|prior| file.surface != prior.surface)
                    })))
    }
}

/// Each body has its own normalized result and original source trace. ABI
/// hashes remain in A9. Replaying a body does not change its A7 owner.
#[derive(Clone)]
struct CachedItem {
    body: FnFact,
    instance: Option<InstantiationKey>,
    observations: Vec<u8>,
    evidence: ItemEvidence,
}

#[derive(Clone, Serialize, Deserialize)]
struct ItemEvidence {
    trace: Vec<Provenance>,
    callees: BTreeSet<String>,
    layouts: Vec<ValueType>,
    origin: Origin,
    requests: Vec<InstantiationRequest>,
}

impl ItemEvidence {
    fn relocate(&mut self, shift: Option<(SourcePosition, SourcePosition)>) {
        let Some((old, new)) = shift.filter(|(old, new)| old != new) else {
            return;
        };
        let Some(file) = &self.origin.file else {
            return;
        };
        let source_file = Path::new(&self.origin.owner).join(file);
        let relocate = |pos: &mut SourcePosition| {
            if *pos >= old {
                if pos.line == old.line {
                    pos.column = pos.column - old.column + new.column;
                }
                pos.line = pos.line - old.line + new.line;
            }
        };
        for span in &mut self.trace {
            if span.source_file == source_file {
                relocate(&mut span.span.start);
                relocate(&mut span.span.end);
            }
        }
    }
}

/// The body and observations have the same payloads as the A9 fact rows.
/// GC can root these addresses from either the frontend or the handoff.
pub struct ItemPayloads<'a> {
    pub name: &'a str,
    pub body: Cow<'a, [u8]>,
    pub observations: Cow<'a, [u8]>,
    pub evidence: Cow<'a, [u8]>,
}

pub(super) struct ReusableItem {
    pub body: FnFact,
    pub instance: Option<InstantiationKey>,
    pub origin: Origin,
    pub callees: BTreeSet<String>,
    pub observations: Vec<u8>,
    pub layouts: Vec<ValueType>,
    pub requests: Vec<InstantiationRequest>,
}

impl CachedItem {
    fn materialize(
        &self,
        shift: Option<(SourcePosition, SourcePosition)>,
    ) -> io::Result<ReusableItem> {
        let mut body = self.body.clone();
        let mut evidence = self.evidence.clone();
        evidence.relocate(shift);
        let mut trace = evidence.trace.into_iter();
        let mut missing = false;
        body.visit_provenance_mut(|span| {
            if let Some(original) = trace.next() {
                *span = original;
            } else {
                missing = true;
            }
        });
        if missing || trace.next().is_some() {
            return Err(invalid("invalid cached source trace"));
        }
        Ok(ReusableItem {
            body,
            instance: self.instance.clone(),
            origin: evidence.origin,
            callees: evidence.callees,
            observations: self.observations.clone(),
            layouts: evidence.layouts,
            requests: evidence.requests,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct Cache {
    schema: String,
    input: Inputs,
    requests: BTreeMap<String, Artifact>,
    roots: BTreeMap<String, ArtifactRoots>,
    layouts: crate::types::TypeLayouts,
    diagnostics: Vec<Diagnostic>,
    #[serde(skip)]
    items: BTreeMap<String, CachedItem>,
}

impl Cache {
    pub(super) fn inputs(&self) -> &Inputs {
        &self.input
    }

    /// Restore a manifest and its independently addressed item rows.
    pub fn decode<'a>(
        manifest: &[u8],
        items: impl IntoIterator<Item = ItemPayloads<'a>>,
    ) -> io::Result<Option<Self>> {
        let mut cache: Self = serde_json::from_slice(manifest)?;
        if cache.schema != SCHEMA {
            return Ok(None);
        }
        for item in items {
            let (body, instance) = serde_json::from_slice(&item.body)?;
            cache.items.insert(
                item.name.to_owned(),
                CachedItem {
                    body,
                    instance,
                    observations: item.observations.into_owned(),
                    evidence: serde_json::from_slice(&item.evidence)?,
                },
            );
        }
        Ok(Some(cache))
    }

    pub fn encode_manifest(&self) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn encode_items(&self) -> impl Iterator<Item = io::Result<ItemPayloads<'_>>> {
        self.items.iter().map(|(name, item)| {
            Ok(ItemPayloads {
                name,
                body: serde_json::to_vec(&(&item.body, &item.instance))?.into(),
                observations: item.observations.as_slice().into(),
                evidence: serde_json::to_vec(&item.evidence)?.into(),
            })
        })
    }

    pub fn input_digest(&self) -> io::Result<Fingerprint> {
        self.input.digest()
    }

    pub(super) fn new(
        input: Inputs,
        requests: BTreeMap<String, Artifact>,
        analysis: &Analysis,
    ) -> Self {
        let mut outgoing = BTreeMap::<_, Vec<_>>::new();
        for request in &analysis.graph.requests {
            outgoing
                .entry(request.requesting_declaration.as_str())
                .or_default()
                .push(request.clone());
        }
        let mut items = BTreeMap::new();
        for fact in &analysis.graph.facts {
            let name = &fact.declaration;
            let item = &analysis.graph.items()[name];
            let mut body = item.body.clone();
            let mut trace = Vec::new();
            body.visit_provenance_mut(|span| trace.push(mem::take(span)));
            items.insert(
                name.clone(),
                CachedItem {
                    body,
                    instance: item.instance.clone(),
                    observations: fact.payload.clone(),
                    evidence: ItemEvidence {
                        trace,
                        callees: item.callees.clone(),
                        layouts: item.layouts.clone(),
                        origin: analysis.origins[name].clone(),
                        requests: outgoing.remove(name.as_str()).unwrap_or_default(),
                    },
                },
            );
        }
        Self {
            schema: SCHEMA.into(),
            input,
            requests,
            roots: analysis.artifacts.clone(),
            layouts: analysis.graph.typed_layouts().clone(),
            diagnostics: analysis.diagnostics.clone(),
            items,
        }
    }

    pub(super) fn preserve_requests(&mut self, replay: &Replay<'_>) -> io::Result<()> {
        let previous = replay.cache;
        let mut pending = Vec::new();
        for (name, request) in &previous.requests {
            if !self.requests.contains_key(name) && replay.request_reusable(name, request) {
                let roots = &previous.roots[name];
                pending.extend(roots.exports.values().cloned());
                self.requests.insert(name.clone(), request.clone());
                self.roots.insert(name.clone(), roots.clone());
            }
        }
        while let Some(name) = pending.pop() {
            // Requested items already include their transitive dependencies.
            if self.items.contains_key(&name) {
                continue;
            }
            let mut item = previous.items[&name].clone();
            item.evidence
                .relocate(replay.shifts.get(name.as_str()).copied());
            for ty in &item.evidence.layouts {
                if !self.layouts.types().any(|present| present == *ty) {
                    self.layouts
                        .include(ty, &previous.layouts)
                        .map_err(invalid)?;
                }
            }
            pending.extend(item.evidence.callees.iter().cloned());
            self.items.insert(name, item);
        }
        Ok(())
    }

    pub(super) fn replay<'a>(&'a self, current: &Inputs) -> Replay<'a> {
        let changes = current.changes(&self.input);
        let mut dirty = BTreeSet::new();
        let mut shifts = BTreeMap::new();
        let mut callers = BTreeMap::<_, Vec<_>>::new();
        let identical_inputs = current == &self.input;
        for (name, item) in &self.items {
            for callee in &item.evidence.callees {
                callers
                    .entry(callee.as_str())
                    .or_default()
                    .push(name.as_str());
            }
            let old = self
                .input
                .scopes
                .get(&item.evidence.origin.owner)
                .and_then(|scope| scope.files.get(item.evidence.origin.file.as_ref()?));
            let new = current
                .scopes
                .get(&item.evidence.origin.owner)
                .and_then(|scope| scope.files.get(item.evidence.origin.file.as_ref()?));
            let observed = (|| {
                if identical_inputs {
                    return Some(None);
                }
                let (old, new) = (old?, new?);
                if changes.scopes.contains(&item.evidence.origin.owner) {
                    return None;
                }
                if let Some(changed) = changes.narrow.get(&item.evidence.origin.owner) {
                    let local = name
                        .strip_prefix(&item.evidence.origin.owner)?
                        .strip_prefix("::")?;
                    let before = old.direct_names.as_ref()?.get(local)?;
                    let after = new.direct_names.as_ref()?.get(local)?;
                    if !before.mentions.is_disjoint(&changed.names) {
                        return None;
                    }
                    let (old, new) = (&old.bodies[before.body], &new.bodies[after.body]);
                    return (old.bytes == new.bytes).then_some(Some((old.start, new.start)));
                }
                if old.content == new.content {
                    return Some(None);
                }
                let start = item.evidence.trace.first()?.span.start;
                let slot = old.bodies.iter().position(|body| body.start == start)?;
                let (old, new) = (&old.bodies[slot], new.bodies.get(slot)?);
                (old.bytes == new.bytes).then_some(Some((old.start, new.start)))
            })();
            match observed {
                Some(Some(shift)) => {
                    shifts.insert(name.as_str(), shift);
                }
                Some(None) => {}
                None => {
                    dirty.insert(name.as_str());
                }
            }
        }
        // Re-enter generic/associated bodies through their existing demand
        // edges when an owned key cannot recover a local HIR substitution.
        let mut queue = VecDeque::from_iter(dirty.iter().copied());
        while let Some(name) = queue.pop_front() {
            let item = &self.items[name];
            if !item.evidence.origin.direct || changes.scopes.contains(&item.evidence.origin.owner)
            {
                for &caller in callers.get(name).into_iter().flatten() {
                    if dirty.insert(caller) {
                        queue.push_back(caller);
                    }
                }
            }
        }
        // A ready artifact requires every reachable item to be current.
        // A caller can still reuse its own body when only a callee changed.
        let mut stale_closures = dirty.clone();
        let mut queue = VecDeque::from_iter(dirty.iter().copied());
        while let Some(name) = queue.pop_front() {
            for &caller in callers.get(name).into_iter().flatten() {
                if stale_closures.insert(caller) {
                    queue.push_back(caller);
                }
            }
        }
        // A certified narrow scope contains only direct functions. Those
        // declarations cannot add or remove the recorded import diagnostics.
        let name_inputs_unchanged = changes.scopes.is_empty();
        let locations_unchanged = self.diagnostics.iter().all(|diagnostic| {
            diagnostic.location.as_ref().is_some_and(|location| {
                let file = location
                    .source_file
                    .strip_prefix(&diagnostic.owner)
                    .ok()
                    .and_then(Path::to_str);
                let get = |inputs: &Inputs| -> Option<Fingerprint> {
                    Some(
                        inputs
                            .scopes
                            .get(&diagnostic.owner)?
                            .files
                            .get(file?)?
                            .content,
                    )
                };
                get(&self.input)
                    .zip(get(current))
                    .is_some_and(|(old, new)| old == new)
            })
        });
        Replay {
            cache: self,
            dirty,
            shifts,
            stale_closures,
            changed_public_scopes: changes
                .scopes
                .into_iter()
                .chain(
                    changes
                        .narrow
                        .into_iter()
                        .filter_map(|(owner, change)| change.exports_changed.then_some(owner)),
                )
                .collect(),
            diagnostics: (name_inputs_unchanged && (locations_unchanged || identical_inputs))
                .then_some(&self.diagnostics),
        }
    }
}

pub(super) struct Replay<'a> {
    cache: &'a Cache,
    dirty: BTreeSet<&'a str>,
    shifts: BTreeMap<&'a str, (SourcePosition, SourcePosition)>,
    stale_closures: BTreeSet<&'a str>,
    diagnostics: Option<&'a [Diagnostic]>,
    changed_public_scopes: BTreeSet<String>,
}

impl Replay<'_> {
    pub(super) fn diagnostics(&self) -> Option<&[Diagnostic]> {
        self.diagnostics
    }

    pub(super) fn item(&self, name: &str) -> io::Result<Option<ReusableItem>> {
        if self.dirty.contains(name) {
            return Ok(None);
        }
        self.cache
            .items
            .get(name)
            .map(|item| item.materialize(self.shifts.get(name).copied()))
            .transpose()
    }

    pub(super) fn layouts(&self) -> &crate::types::TypeLayouts {
        &self.cache.layouts
    }

    fn request_reusable(&self, name: &str, request: &Artifact) -> bool {
        self.cache.requests.get(name) == Some(request)
            && !matches!(
                request,
                Artifact::Cdylib(LibraryRoots::Crate(owner))
                    | Artifact::Staticlib(LibraryRoots::Crate(owner))
                    if self.changed_public_scopes.contains(owner)
            )
            && self.cache.roots[name]
                .exports
                .values()
                .all(|root| !self.stale_closures.contains(root.as_str()))
    }

    pub(super) fn restore(
        &self,
        requests: &BTreeMap<String, Artifact>,
    ) -> io::Result<Option<Analysis>> {
        if self.diagnostics.is_none()
            || requests
                .iter()
                .any(|(name, request)| !self.request_reusable(name, request))
        {
            return Ok(None);
        }
        let roots = requests
            .keys()
            .map(|name| (name.clone(), self.cache.roots[name].clone()))
            .collect::<BTreeMap<_, _>>();
        let mut program = Program::default();
        let mut origins = BTreeMap::new();
        let mut instances = BTreeMap::new();
        let mut facts = Vec::new();
        let mut requests = Vec::new();
        let mut pending: Vec<_> = roots
            .values()
            .flat_map(|root| root.exports.values())
            .cloned()
            .collect();
        while let Some(name) = pending.pop() {
            if program.functions.contains_key(&name) {
                continue;
            }
            let Some(item) = self.item(&name)? else {
                return Ok(None);
            };
            pending.extend(item.callees);
            for ty in item.layouts {
                program
                    .layouts
                    .include(&ty, self.layouts())
                    .map_err(invalid)?;
            }
            program.insert(item.body);
            origins.insert(name.clone(), item.origin);
            if let Some(instance) = item.instance {
                instances.insert(name.clone(), instance);
            }
            requests.extend(item.requests);
            facts.push(RustItemFact {
                kind: "typed-observations",
                declaration: name,
                payload: item.observations,
            });
        }
        let graph = RustItemGraph::from_typed_bodies(program, instances, requests, facts)?;
        Ok(Some(Analysis {
            graph,
            artifacts: roots,
            origins,
            diagnostics: self.cache.diagnostics.clone(),
        }))
    }
}

pub(super) fn origin(owner: &str, path: &Path, direct: bool) -> Origin {
    Origin {
        owner: owner.into(),
        file: path
            .strip_prefix(owner)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned),
        direct,
    }
}
