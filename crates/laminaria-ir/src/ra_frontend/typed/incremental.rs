//! Owned input and result identities. No database IDs cross this boundary.
pub(super) mod change;
pub use change::ChangeReport;
mod impact;
pub use impact::{CallEdgeDelta, ImpactReport, TestSelection};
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

use super::super::canonical_identifier;
use super::declarations::{self, short_name, DeclarationDelta, DeclarationStamp};
use super::effective::{EffectiveFunction, EffectiveScopes};
use super::literals::LiteralStamp;
use super::reads::{source_tokens, DependencySet, Fingerprint};
use super::{
    invalid, Analysis, Artifact, ArtifactRoots, Diagnostic, LibraryRoots, OwnedCrate,
    RestampedFile, SelectedDeclaration, TARGET,
};
use crate::monomorphization::{InstantiationKey, InstantiationRequest};
use crate::rust_frontend::{item_graph::RustItemFact, RustItemGraph};
use crate::types::{FnFact, Program, Provenance, SourcePosition, ValueType};

const INPUT_SCHEMA: &str = "typed-incremental-v6/ra-0.0.374";
const RECEIPT_SCHEMA: &str = "typed-incremental-v8/ra-0.0.374";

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
    #[serde(default)]
    syntax_settings: Fingerprint,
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
    #[serde(default)]
    has_imports: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    conditional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declarations: Option<DeclarationStamp>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl FileStamp {
    fn body_at(&self, start: SourcePosition) -> Option<&BodyStamp> {
        self.bodies.iter().find(|body| body.start == start)
    }

    fn matching_body(&self, old: &BodyStamp) -> Option<&BodyStamp> {
        let key = old.key?;
        let mut matches = self.bodies.iter().filter(|body| body.key == Some(key));
        let body = matches.next()?;
        matches.next().is_none().then_some(body)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DirectFunction {
    body: usize,
    #[serde(default)]
    public: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BodyStamp {
    start: SourcePosition,
    bytes: Fingerprint,
    #[serde(default)]
    header: Fingerprint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    public_function: Option<PublicFunction>,
    #[serde(skip)]
    visibility_tokens: Option<Fingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    literals: Option<LiteralStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<Fingerprint>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    mentions: BTreeSet<String>,
}

/// Coordinates and header from the `fn` token, independent of `pub`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PublicFunction {
    function: SourcePosition,
    header: Fingerprint,
}

#[derive(Clone, Copy)]
struct SourceShift {
    from: SourcePosition,
    to: SourcePosition,
    declaration_start: Option<SourcePosition>,
}

impl BodyStamp {
    fn shift_to(&self, next: &Self) -> SourceShift {
        SourceShift {
            from: self.start,
            to: next.start,
            declaration_start: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Origin {
    #[serde(default, skip_serializing_if = "is_false")]
    conflicting_reads: bool,
    pub declaration: SelectedDeclaration,
    pub file: Option<String>,
    pub direct: bool,
    #[serde(default)]
    pub builtin_arguments: Option<BTreeMap<String, String>>,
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
    previous: Option<&FileStamp>,
) -> io::Result<FileStamp> {
    let mut stamp = FileStamp {
        content: digest,
        surface: None,
        bodies: Vec::new(),
        direct_names: None,
        opaque_reads: true,
        has_imports: false,
        conditional: false,
        declarations: None,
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
    stamp.has_imports = tree
        .syntax()
        .descendants()
        .any(|node| ast::Use::can_cast(node.kind()));
    stamp.conditional = tree
        .syntax()
        .descendants()
        .filter_map(ast::Attr::cast)
        .any(|attr| {
            attr.simple_name()
                .is_some_and(|name| name == "cfg" || name == "cfg_attr")
        });
    if !stamp.opaque_reads {
        stamp.declarations = DeclarationStamp::capture(content, &tree)?;
    }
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
    let mut prior_bodies = BTreeMap::new();
    for body in previous.into_iter().flat_map(|file| &file.bodies) {
        if let Some(key) = body.key {
            prior_bodies
                .entry(key)
                .and_modify(|matched| *matched = None)
                .or_insert(Some(body));
        }
    }
    for (slot, (function, body)) in functions.into_iter().enumerate() {
        let start = usize::from(function.syntax().text_range().start());
        let from = usize::from(body.syntax().text_range().start());
        let to = usize::from(body.syntax().text_range().end());
        let prefix = content
            .get(rest..from)
            .ok_or_else(|| invalid("overlapping source bodies"))?;
        surface.update(prefix.len().to_le_bytes());
        surface.update(prefix);
        let mentions = function
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| token.kind() == ra_ap_syntax::SyntaxKind::IDENT)
            .map(|token| canonical_identifier(token.text()).to_owned())
            .collect::<BTreeSet<_>>();
        let key = declarations::body_key(&function);
        let header = hash(&content[start..from]);
        let public_function = declarations::public_function_start(&function)
            .map(|start| {
                let start = usize::from(start);
                Ok::<_, io::Error>(PublicFunction {
                    function: position(content, start)?,
                    header: hash(&content[start..from]),
                })
            })
            .transpose()?;
        let visibility_tokens = key
            .and_then(|key| prior_bodies.get(&key).copied().flatten())
            .filter(|old| {
                if let Some(public) = &public_function {
                    old.public_function.is_none() && old.header == public.header
                } else {
                    function.visibility().is_none()
                        && old
                            .public_function
                            .as_ref()
                            .is_some_and(|public| public.header == header)
                }
            })
            .map(|_| source_tokens(function.syntax()).map(hash))
            .transpose()?;
        stamp.bodies.push(BodyStamp {
            start: position(content, start)?,
            bytes: hash(&content[from..to]),
            header,
            public_function,
            visibility_tokens,
            literals: LiteralStamp::capture(content, &function, &body),
            key,
            mentions: mentions.clone(),
        });
        if let Some((names, name)) = direct_names.as_mut().zip(function.name()) {
            let name = canonical_identifier(name.text()).to_owned();
            let signature_is_direct = function.generic_param_list().is_none()
                && function
                    .syntax()
                    .children()
                    .all(|node| !ast::WhereClause::can_cast(node.kind()))
                && function.abi().is_none();
            let old = names.insert(
                name,
                DirectFunction {
                    body: slot,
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
    pub(super) fn capture(
        crates: &[OwnedCrate],
        previous: Option<&Self>,
        restamped: &mut Vec<RestampedFile>,
    ) -> io::Result<Self> {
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
                INPUT_SCHEMA,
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
            let syntax_settings = hash(serde_json::to_vec(&(
                &source.configuration.edition,
                source.sysroot,
            ))?);
            let old = previous
                .and_then(|prior| prior.scopes.get(&source.key))
                .filter(|scope| scope.syntax_settings == syntax_settings);
            let mut files = BTreeMap::new();
            for (path, text) in &source.files {
                let content = hash(text);
                let prior = old.and_then(|scope| scope.files.get(path));
                let file = prior.filter(|file| file.content == content);
                files.insert(
                    path.clone(),
                    match file {
                        Some(stamp) => stamp.clone(),
                        None => {
                            let stamp = file_stamp(text, content, edition, source.sysroot, prior)?;
                            restamped.push(RestampedFile {
                                owner: source.key.clone(),
                                path: path.clone(),
                                opaque: stamp.opaque_reads,
                            });
                            stamp
                        }
                    },
                );
            }
            let scope = Scope {
                settings,
                syntax_settings,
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
        Ok(hash(serde_json::to_vec(&(INPUT_SCHEMA, self))?))
    }

    pub(super) fn effective_revision(&self, owner: &str) -> Option<Fingerprint> {
        let scope = self.scopes.get(owner)?;
        if scope.sysroot
            || !scope
                .files
                .values()
                .any(|file| file.conditional || file.opaque_reads)
        {
            return None;
        }
        let mut revision = Sha256::new();
        scope.hash_revision(&mut revision);
        revision.update(self.effective_dependencies(owner)?);
        Some(revision.finalize().into())
    }

    pub(super) fn effective_dependencies(&self, owner: &str) -> Option<Fingerprint> {
        let mut pending = self
            .scopes
            .get(owner)?
            .dependencies
            .iter()
            .collect::<Vec<_>>();
        let mut dependencies = BTreeSet::new();
        while let Some(dependency) = pending.pop() {
            if dependencies.insert(dependency) {
                pending.extend(&self.scopes.get(dependency)?.dependencies);
            }
        }
        let mut revision = Sha256::new();
        for dependency in dependencies {
            revision.update(dependency.len().to_le_bytes());
            revision.update(dependency.as_bytes());
            self.scopes.get(dependency)?.hash_revision(&mut revision);
        }
        Some(revision.finalize().into())
    }

    fn changes(&self, older: &Self, widened: &BTreeSet<String>) -> Changes {
        let mut narrow = BTreeMap::new();
        let mut item_changes = Vec::new();
        let mut changed: BTreeSet<String> = self
            .scopes
            .keys()
            .chain(older.scopes.keys())
            .filter(
                |name| match (self.scopes.get(*name), older.scopes.get(*name)) {
                    _ if widened.contains(*name) => {
                        let delta = DeclarationDelta {
                            exports_changed: true,
                            ..DeclarationDelta::default()
                        };
                        item_changes.push((name.as_str(), delta));
                        false
                    }
                    (Some(new), Some(old)) if !new.has_surface_change(old) => false,
                    (Some(new), Some(old)) => {
                        if let Some(delta) = new.changed_declarations(old, name) {
                            if !delta.is_empty() {
                                item_changes.push((name.as_str(), delta));
                            }
                            return false;
                        }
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
                items: BTreeMap::new(),
            };
        }
        let mut reverse = BTreeMap::<_, Vec<_>>::new();
        for (name, scope) in self.scopes.iter().chain(&older.scopes) {
            for dep in &scope.dependencies {
                reverse.entry(dep.as_str()).or_default().push(name.as_str());
            }
        }
        let mut queue = VecDeque::from_iter(changed.iter().cloned());
        while let Some(name) = queue.pop_front() {
            for &user in reverse.get(name.as_str()).into_iter().flatten() {
                narrow.remove(user);
                if changed.insert(user.to_owned()) {
                    queue.push_back(user.to_owned());
                }
            }
        }
        for name in narrow.keys() {
            changed.remove(*name);
        }
        let mut items = BTreeMap::<String, DeclarationDelta>::new();
        let mut opaque = VecDeque::new();
        for (owner, delta) in item_changes {
            let mut seen = BTreeSet::new();
            let mut queue = VecDeque::from([owner]);
            while let Some(name) = queue.pop_front() {
                if seen.insert(name) {
                    if !changed.contains(name) {
                        let needs_resolution = self
                            .scopes
                            .get(name)
                            .into_iter()
                            .chain(older.scopes.get(name))
                            .any(|scope| {
                                scope.files.values().any(|file| {
                                    file.opaque_reads || (delta.exports_changed && file.has_imports)
                                })
                            });
                        // A visibility edit can change an alias or re-export
                        // under a different name in an importing scope.
                        if needs_resolution && !widened.contains(name) {
                            opaque.push_back(name);
                        } else {
                            items.entry(name.to_owned()).or_default().extend(&delta);
                        }
                    }
                    queue.extend(reverse.get(name).into_iter().flatten().copied());
                }
            }
        }
        while let Some(name) = opaque.pop_front() {
            if changed.insert(name.to_owned()) {
                items.remove(name);
                narrow.remove(name);
                opaque.extend(reverse.get(name).into_iter().flatten().copied());
            }
        }
        Changes {
            scopes: changed,
            narrow: narrow
                .into_iter()
                .map(|(name, rows)| (name.to_owned(), rows))
                .collect(),
            items,
        }
    }
}

struct Changes {
    scopes: BTreeSet<String>,
    narrow: BTreeMap<String, DirectChanges>,
    items: BTreeMap<String, DeclarationDelta>,
}

struct DirectChanges {
    names: BTreeSet<String>,
    exports_changed: bool,
}

impl Scope {
    fn hash_revision(&self, revision: &mut Sha256) {
        revision.update(self.settings);
        revision.update(self.files.len().to_le_bytes());
        for (path, file) in &self.files {
            revision.update(path.len().to_le_bytes());
            revision.update(path.as_bytes());
            revision.update(file.content);
        }
    }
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
        let prior_file = old.files.get(path)?;
        let old = prior_file.direct_names.as_ref()?;
        let mut names = BTreeSet::new();
        let mut exports_changed = false;
        for name in new.keys().chain(old.keys()) {
            let before = old.get(name);
            let after = new.get(name);
            let previous_header = before.map(|item| prior_file.bodies[item.body].header);
            let current_header = after.map(|item| file.bodies[item.body].header);
            if previous_header != current_header {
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

    fn changed_declarations(&self, old: &Self, owner: &str) -> Option<DeclarationDelta> {
        if self.settings != old.settings || !self.files.keys().eq(old.files.keys()) {
            return None;
        }
        let mut delta = DeclarationDelta::default();
        for (path, file) in &self.files {
            let before = &old.files[path];
            if file.content != before.content {
                delta.extend(&file.declarations.as_ref()?.diff(
                    before.declarations.as_ref()?,
                    owner,
                    path,
                )?);
            }
        }
        // A different file can contain an expansion that reads the changed source.
        if self
            .files
            .values()
            .chain(old.files.values())
            .any(|file| file.opaque_reads)
        {
            return None;
        }
        Some(delta)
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
    fn relocate(&mut self, shift: Option<SourceShift>) {
        let Some(shift) = shift else {
            return;
        };
        let (old, new) = (shift.from, shift.to);
        if old == new && shift.declaration_start.is_none() {
            return;
        }
        let Some(file) = &self.origin.file else {
            return;
        };
        let source_file = Path::new(&self.origin.declaration.owner).join(file);
        let relocate = |pos: &mut SourcePosition| {
            if *pos >= old {
                if pos.line == old.line {
                    pos.column = pos.column - old.column + new.column;
                }
                pos.line = pos.line - old.line + new.line;
            }
        };
        for (index, span) in self.trace.iter_mut().enumerate() {
            if span.source_file == source_file {
                match (index, shift.declaration_start) {
                    (0, Some(start)) => span.span.start = start,
                    _ => relocate(&mut span.span.start),
                }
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
    fn reads_changed_declaration(&self, old: &FileStamp, changes: &DeclarationDelta) -> bool {
        let Some(body) = self
            .evidence
            .trace
            .first()
            .and_then(|span| old.body_at(span.span.start))
        else {
            return true;
        };
        let Some(key) = body.key else {
            return true;
        };
        let origin = &self.evidence.origin;
        (old.opaque_reads && !origin.direct)
            || !changes.signatures.is_disjoint(&body.mentions)
            || !changes.methods.is_disjoint(&body.mentions)
            || changes.visibility.iter().any(|change| {
                let callees = || {
                    self.evidence
                        .callees
                        .iter()
                        .filter(|callee| short_name(callee) == change.name)
                };
                (body.mentions.contains(&change.name) || callees().next().is_some())
                    && !(origin.direct
                        && change.retains_reader(
                            &origin.declaration.owner,
                            origin.file.as_deref(),
                            key,
                        )
                        // One file may define modules under different #[path]
                        // declarations. The selected callee and the reader
                        // must agree on the enclosing module in HIR as well.
                        && callees().all(|callee| {
                            callee.rsplit_once("::").is_some_and(|(module, _)| {
                                origin
                                    .declaration
                                    .id
                                    .strip_prefix(module)
                                    .is_some_and(|tail| tail.starts_with("::"))
                            })
                        }))
            })
            || self
                .evidence
                .callees
                .iter()
                .any(|callee| changes.signatures.contains(short_name(callee)))
            || self.evidence.requests.iter().any(|request| {
                changes
                    .signatures
                    .contains(short_name(&request.key.declaration_id))
            })
            || (!changes.receivers.is_empty()
                && DependencySet::reads_inherent(&self.observations, &changes.receivers))
    }

    fn with_literals(&self, old: &BodyStamp, new: &BodyStamp) -> Option<Self> {
        if !self.evidence.origin.direct || self.instance.is_some() {
            return None;
        }
        let stamp = new.literals.as_ref()?;
        let mut item = self.clone();
        item.evidence.relocate(Some(old.shift_to(new)));
        let mut body = item.materialize(None).ok()?.body;
        if !stamp.apply(old.literals.as_ref()?, &mut body) {
            return None;
        }
        body.visit_provenance_mut(|span| *span = Provenance::default());
        item.body = body;
        item.observations = DependencySet::with_tokens(&item.observations, stamp.tokens)?;
        Some(item)
    }

    fn with_public_visibility(&self, old: &BodyStamp, new: &BodyStamp) -> Option<Self> {
        let tokens = new.visibility_tokens?;
        if !self.evidence.origin.direct || self.instance.is_some() || old.bytes != new.bytes {
            return None;
        }
        let mut item = self.clone();
        item.observations = DependencySet::with_tokens(&self.observations, tokens)?;
        // Body spans stay relative to `fn`; the declaration includes its visibility.
        item.evidence.relocate(Some(SourceShift {
            from: old
                .public_function
                .as_ref()
                .map_or(old.start, |public| public.function),
            to: new
                .public_function
                .as_ref()
                .map_or(new.start, |public| public.function),
            declaration_start: Some(new.start),
        }));
        Some(item)
    }

    fn effective_projection(
        &self,
        old: &EffectiveFunction,
        new: &EffectiveFunction,
    ) -> Option<Option<Self>> {
        if self.instance.is_some()
            || self.evidence.trace.first()? != &old.declaration
            || old.declaration.source_file != new.declaration.source_file
        {
            return None;
        }
        let observations = DependencySet::with_tokens(&self.observations, new.tokens)?;
        if self.evidence.origin.direct {
            if old.anchor == new.anchor
                && old.declaration == new.declaration
                && observations == self.observations
            {
                return Some(None);
            }
            self.evidence.origin.file.as_ref()?;
            let mut item = self.clone();
            item.evidence.relocate(Some(SourceShift {
                from: old.anchor,
                to: new.anchor,
                declaration_start: Some(new.declaration.span.start),
            }));
            item.observations = observations;
            return Some(Some(item));
        }
        let expansion = new.expansion.as_ref()?;
        if old.expansion.is_none()
            || !DependencySet::decode(&observations)?
                .accepts(&DependencySet::decode(&expansion.reads)?)
            || expansion.trace.len() != self.evidence.trace.len()
        {
            return None;
        }
        if self.evidence.trace == expansion.trace && observations == self.observations {
            return Some(None);
        }
        let mut item = self.clone();
        item.evidence.trace.clone_from_slice(&expansion.trace);
        item.observations = observations;
        Some(Some(item))
    }

    fn materialize(&self, shift: Option<SourceShift>) -> io::Result<ReusableItem> {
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
    /// Present only when the stored graph also retains other demands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_requests: Option<BTreeSet<String>>,
    roots: BTreeMap<String, ArtifactRoots>,
    layouts: crate::types::TypeLayouts,
    diagnostics: Vec<Diagnostic>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    effective: EffectiveScopes,
    #[serde(skip)]
    items: BTreeMap<String, CachedItem>,
    #[serde(skip)]
    object_partition: ObjectPartition,
    #[serde(skip)]
    test_coverage: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct ObjectPartition {
    pub groups: Vec<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub stable_literal_returns: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativePlacement>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct NativePlacement {
    /// Missing only when all of the typed definitions were materialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub materialized: Option<BTreeSet<String>>,
    /// Projected call edges that differ from the corresponding typed body.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub calls: BTreeMap<String, BTreeSet<String>>,
    /// Logical alternatives at a shared native producer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, BTreeSet<String>>,
    /// Direct body copies indexed by provider. A reader need not have an
    /// object of its own if it supplied a copy to another item.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub body_copies: BTreeMap<String, BTreeSet<String>>,
    /// Readers of return proofs, or of copies in older placement receipts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<CopyReaders>,
    /// Compact homes emitted separately because every member was an export.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub externally_used_homes: Vec<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub stable_terminals: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub stable_body_providers: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub struct CopyReaders {
    pub inputs: BTreeSet<String>,
    pub readers: BTreeSet<String>,
}

impl NativePlacement {
    fn has_body_copies(&self, name: &str) -> bool {
        self.body_copies.contains_key(name)
            || self.copies.iter().any(|copy| copy.inputs.contains(name))
    }

    /// Follow the recorded copies with no traversal of ordinary call edges.
    /// A private copy may itself be the provider of another private copy.
    fn copy_readers(&self, changed: impl Fn(&str) -> bool) -> BTreeSet<&String> {
        let mut pending = self
            .body_copies
            .keys()
            .filter(|name| changed(name))
            .collect::<Vec<_>>();
        let mut readers = BTreeSet::new();
        while let Some(provider) = pending.pop() {
            if let Some(users) = self.body_copies.get(provider) {
                pending.extend(users.iter().filter(|reader| readers.insert(*reader)));
            }
        }
        let proofs = self
            .copies
            .iter()
            .filter(|copy| {
                copy.inputs
                    .iter()
                    .any(|name| changed(name) || readers.contains(name))
            })
            .flat_map(|copy| &copy.readers)
            .collect::<Vec<_>>();
        readers.retain(|name| {
            self.materialized
                .as_ref()
                .is_none_or(|materialized| materialized.contains(*name))
        });
        readers.extend(proofs);
        readers
    }
}

impl ObjectPartition {
    fn objects_reading_bodies(&self, mut bodies: BTreeSet<String>) -> BTreeSet<String> {
        if let Some(native) = &self.native {
            let readers = native
                .copy_readers(|name| bodies.contains(name))
                .into_iter()
                .cloned()
                .collect::<Vec<_>>();
            bodies.extend(readers);
        }
        let members = self
            .groups
            .iter()
            .filter(|group| !group.is_disjoint(&bodies))
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>();
        bodies.extend(members);
        bodies
    }
}

impl Cache {
    /// Attach the object membership fact published for this graph revision.
    pub fn restore_object_partition(&mut self, payload: &[u8]) -> io::Result<()> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum PartitionReceipt {
            WithEvidence(Box<ObjectPartition>),
            Membership(Vec<BTreeSet<String>>),
        }
        self.object_partition = match serde_json::from_slice(payload)? {
            PartitionReceipt::WithEvidence(partition) => *partition,
            PartitionReceipt::Membership(groups) => ObjectPartition {
                groups,
                ..ObjectPartition::default()
            },
        };
        Ok(())
    }

    pub fn restore_test_coverage(&mut self, payload: &[u8]) -> io::Result<()> {
        self.test_coverage = serde_json::from_slice(payload)?;
        Ok(())
    }

    pub fn recorded_test_items(&self, test: &str) -> Option<&BTreeSet<String>> {
        self.test_coverage.get(test)
    }

    /// Materialize the published graph and its active demands from owned facts.
    pub fn active_analysis(&self) -> io::Result<Analysis> {
        let requests = self
            .requests
            .iter()
            .filter(|(name, _)| self.active_request(name).is_some())
            .map(|(name, request)| (name.clone(), request.clone()))
            .collect();
        self.replay(self.inputs())
            .restore(&requests)?
            .ok_or_else(|| invalid("published typed graph cannot be restored"))
    }

    fn active_request(&self, name: &str) -> Option<&Artifact> {
        self.requests.get(name).filter(|_| {
            self.active_requests
                .as_ref()
                .is_none_or(|active| active.contains(name))
        })
    }

    fn reachable_from<'a>(&'a self, roots: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
        let mut seen = BTreeSet::new();
        let mut pending: Vec<_> = roots.into_iter().collect();
        while let Some(name) = pending.pop() {
            if seen.insert(name) {
                if let Some(item) = self.items.get(name) {
                    pending.extend(item.evidence.callees.iter().map(String::as_str));
                }
            }
        }
        seen
    }

    fn active_items(&self) -> BTreeSet<&str> {
        self.reachable_from(
            self.roots
                .iter()
                .filter(|(name, _)| self.active_request(name).is_some())
                .flat_map(|(_, roots)| roots.exports.values().map(String::as_str)),
        )
    }

    pub(super) fn inputs(&self) -> &Inputs {
        &self.input
    }

    /// Restore a manifest and its independently addressed item rows.
    pub fn decode<'a>(
        manifest: &[u8],
        items: impl IntoIterator<Item = ItemPayloads<'a>>,
    ) -> io::Result<Option<Self>> {
        let mut cache: Self = serde_json::from_slice(manifest)?;
        if cache.schema != RECEIPT_SCHEMA {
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
            schema: RECEIPT_SCHEMA.into(),
            input,
            requests,
            active_requests: None,
            roots: analysis.artifacts.clone(),
            layouts: analysis.graph.typed_layouts().clone(),
            diagnostics: analysis.diagnostics.clone(),
            effective: analysis.effective.clone(),
            items,
            object_partition: ObjectPartition::default(),
            test_coverage: BTreeMap::new(),
        }
    }

    pub(super) fn preserve_requests(&mut self, replay: &Replay<'_>) -> io::Result<()> {
        let previous = replay.cache;
        let mut pending = Vec::new();
        for (name, request) in &previous.requests {
            if !self.requests.contains_key(name) && replay.request_reusable(name, request) {
                self.active_requests
                    .get_or_insert_with(|| self.requests.keys().cloned().collect());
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
            let item = if let Some(item) = replay.updated.get(name.as_str()) {
                item.clone()
            } else {
                let mut item = previous.items[&name].clone();
                item.evidence
                    .relocate(replay.shifts.get(name.as_str()).copied());
                item
            };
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
        self.replay_with(current, &BTreeSet::new(), BTreeMap::new())
    }

    fn replay_with<'a>(
        &'a self,
        current: &Inputs,
        widened: &BTreeSet<String>,
        mut updated: BTreeMap<&'a str, CachedItem>,
    ) -> Replay<'a> {
        let changes = current.changes(&self.input, widened);
        let mut dirty = BTreeSet::new();
        let mut shifts = BTreeMap::new();
        let mut recheck = BTreeMap::new();
        let mut callers = BTreeMap::<_, Vec<_>>::new();
        let identical_inputs = current == &self.input;
        for (name, item) in &self.items {
            for callee in &item.evidence.callees {
                callers
                    .entry(callee.as_str())
                    .or_default()
                    .push(name.as_str());
            }
            let owner = &item.evidence.origin.declaration.owner;
            let old = self
                .input
                .scopes
                .get(owner)
                .and_then(|scope| scope.files.get(item.evidence.origin.file.as_ref()?));
            let new = current
                .scopes
                .get(owner)
                .and_then(|scope| scope.files.get(item.evidence.origin.file.as_ref()?));
            let observed = (|| {
                if item.evidence.origin.conflicting_reads {
                    return None;
                }
                if identical_inputs {
                    return Some(None);
                }
                if widened.contains(owner) && !changes.scopes.contains(owner) {
                    return Some(None);
                }
                let (old, new) = (old?, new?);
                if changes.scopes.contains(owner) {
                    if item.evidence.origin.direct {
                        let exact = if old.content == new.content {
                            Some(None)
                        } else {
                            old.body_at(item.evidence.trace.first()?.span.start)
                                .and_then(|before| {
                                    let after = new.matching_body(before)?;
                                    (before.header == after.header && before.bytes == after.bytes)
                                        .then_some(Some(before.shift_to(after)))
                                })
                        };
                        if let Some(shift) = exact {
                            recheck.insert(name.as_str(), shift);
                        }
                    }
                    return None;
                }
                if DependencySet::reads_selection_from(&item.observations, &changes.scopes)
                    || changes
                        .items
                        .get(owner)
                        .is_some_and(|delta| item.reads_changed_declaration(old, delta))
                {
                    return None;
                }
                let (old, new) = if let Some(changed) = changes.narrow.get(owner) {
                    let local = name.strip_prefix(owner)?.strip_prefix("::")?;
                    let before = old.direct_names.as_ref()?.get(local)?;
                    let after = new.direct_names.as_ref()?.get(local)?;
                    if !old.bodies[before.body].mentions.is_disjoint(&changed.names) {
                        return None;
                    }
                    (&old.bodies[before.body], &new.bodies[after.body])
                } else {
                    if old.content == new.content {
                        return Some(None);
                    }
                    let prior = old.body_at(item.evidence.trace.first()?.span.start)?;
                    (prior, new.matching_body(prior)?)
                };
                if old.header != new.header {
                    updated.insert(name.as_str(), item.with_public_visibility(old, new)?);
                    return Some(None);
                }
                if old.bytes == new.bytes {
                    return Some(Some(old.shift_to(new)));
                }
                updated.insert(name.as_str(), item.with_literals(old, new)?);
                Some(None)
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
        let reenter =
            if changes.scopes.is_empty() && changes.narrow.is_empty() && changes.items.is_empty() {
                dirty
                    .iter()
                    .copied()
                    .filter(|name| {
                        let item = &self.items[*name];
                        item.evidence.origin.builtin_arguments.is_some() && item.instance.is_some()
                    })
                    .collect::<BTreeSet<_>>()
            } else {
                BTreeSet::new()
            };
        let mut queue = VecDeque::from_iter(dirty.iter().copied());
        while let Some(name) = queue.pop_front() {
            let item = &self.items[name];
            if (!item.evidence.origin.direct
                || changes
                    .scopes
                    .contains(&item.evidence.origin.declaration.owner))
                && !reenter.contains(name)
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
        // Re-read only owners whose name inputs or diagnostic spans are stale.
        let mut diagnostic_owners = changes.scopes.clone();
        diagnostic_owners.extend(widened.iter().cloned());
        if !identical_inputs {
            for diagnostic in &self.diagnostics {
                let location_unchanged = diagnostic.location.as_ref().is_some_and(|location| {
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
                });
                if !location_unchanged {
                    diagnostic_owners.insert(diagnostic.owner.clone());
                }
            }
        }
        Replay {
            cache: self,
            bindings: self
                .requests
                .iter()
                .map(|(name, demand)| (demand, &self.roots[name]))
                .collect(),
            dirty,
            shifts,
            updated,
            refreshed_reads: BTreeMap::new(),
            recheck,
            reenter,
            stale_closures,
            invalidated_scopes: changes.scopes.clone(),
            changed_public_scopes: changes
                .scopes
                .into_iter()
                .chain(
                    changes
                        .items
                        .into_iter()
                        .filter_map(|(owner, change)| change.exports_changed.then_some(owner)),
                )
                .chain(
                    changes
                        .narrow
                        .into_iter()
                        .filter_map(|(owner, change)| change.exports_changed.then_some(owner)),
                )
                .collect(),
            diagnostic_owners,
        }
    }
}

pub(super) struct Replay<'a> {
    cache: &'a Cache,
    bindings: BTreeMap<&'a Artifact, &'a ArtifactRoots>,
    dirty: BTreeSet<&'a str>,
    shifts: BTreeMap<&'a str, SourceShift>,
    updated: BTreeMap<&'a str, CachedItem>,
    refreshed_reads: BTreeMap<&'a str, Vec<u8>>,
    recheck: BTreeMap<&'a str, Option<SourceShift>>,
    reenter: BTreeSet<&'a str>,
    stale_closures: BTreeSet<&'a str>,
    pub(super) invalidated_scopes: BTreeSet<String>,
    diagnostic_owners: BTreeSet<String>,
    changed_public_scopes: BTreeSet<String>,
}

impl<'a> Replay<'a> {
    pub(super) fn effective_scopes(&self) -> &EffectiveScopes {
        &self.cache.effective
    }

    pub(super) fn refine(
        &mut self,
        current: &Inputs,
        effective: &EffectiveScopes,
    ) -> Option<BTreeSet<String>> {
        let cache = self.cache;
        if current.scopes.len() != cache.input.scopes.len() {
            return None;
        }
        let mut widened = BTreeSet::new();
        for (owner, scope) in &current.scopes {
            if cache.input.scopes.get(owner)? == scope {
                continue;
            }
            let old = cache.effective.get(owner)?;
            let new = effective.get(owner)?;
            if new.revision != current.effective_revision(owner)?
                || old.revision != cache.input.effective_revision(owner)?
                || !new.widens(old)
            {
                return None;
            }
            widened.insert(owner.clone());
        }
        if widened.is_empty() {
            return None;
        }
        let mut updated = BTreeMap::new();
        let mut expanded = BTreeSet::new();
        for (name, item) in &cache.items {
            let owner = &item.evidence.origin.declaration.owner;
            if !widened.contains(owner) {
                continue;
            }
            let old = cache.effective[owner].functions.get(name)?;
            let new = effective[owner].functions.get(name)?;
            if let Some(item) = item.effective_projection(old, new)? {
                updated.insert(name.as_str(), item);
            }
            if new.expansion.is_some() {
                expanded.insert(name.clone());
            }
        }
        *self = cache.replay_with(current, &widened, updated);
        expanded.retain(|name| !self.dirty.contains(name.as_str()));
        Some(expanded)
    }

    pub(super) fn builtin_demand(
        &self,
        name: &str,
    ) -> Option<(
        InstantiationKey,
        crate::types::FnSignature,
        &BTreeMap<String, String>,
    )> {
        if !self.reenter.contains(name) {
            return None;
        }
        let item = &self.cache.items[name];
        Some((
            item.instance.clone()?,
            item.body.signature(),
            item.evidence.origin.builtin_arguments.as_ref()?,
        ))
    }

    pub(super) fn rechecks(&self) -> impl Iterator<Item = (&str, ReusableItem)> {
        self.recheck
            .keys()
            .map(|&name| (name, self.cache.items[name].materialize(self.recheck[name])))
            .filter_map(|(name, item)| Some((name, item.ok()?)))
    }

    pub(super) fn verified(&mut self, verified: BTreeMap<String, Option<Vec<u8>>>) {
        for (name, reads) in verified {
            let Some(&shift) = self.recheck.get(name.as_str()) else {
                continue;
            };
            if let Some(name) = self.dirty.take(name.as_str()) {
                if let Some(reads) = reads {
                    self.refreshed_reads.insert(name, reads);
                }
                if let Some(shift) = shift {
                    self.shifts.insert(name, shift);
                }
            }
        }
        // Keep the original closure fence for preserving unrequested roots.
        // They have not been checked against this session's demand.
    }

    pub(super) fn diagnostics(&self) -> impl Iterator<Item = &Diagnostic> {
        self.cache
            .diagnostics
            .iter()
            .filter(|diagnostic| !self.diagnostic_owners.contains(&diagnostic.owner))
    }

    pub(super) fn query_name_table(&self, owner: &str) -> bool {
        self.diagnostic_owners.contains(owner)
    }

    pub(super) fn item(&self, name: &str) -> io::Result<Option<ReusableItem>> {
        if self.dirty.contains(name) {
            return Ok(None);
        }
        if let Some(item) = self.updated.get(name) {
            return item.materialize(None).map(Some);
        }
        self.cache
            .items
            .get(name)
            .map(|item| {
                let mut reusable = item.materialize(self.shifts.get(name).copied())?;
                if let Some(reads) = self.refreshed_reads.get(name) {
                    reusable.observations.clone_from(reads);
                }
                Ok(reusable)
            })
            .transpose()
    }

    pub(super) fn layouts(&self) -> &crate::types::TypeLayouts {
        &self.cache.layouts
    }

    pub(super) fn signature(&self, name: &str) -> Option<crate::types::FnSignature> {
        if self.dirty.contains(name) {
            return None;
        }
        self.updated
            .get(name)
            .or_else(|| self.cache.items.get(name))
            .map(|item| item.body.signature())
    }

    pub(super) fn projected(&self, name: &str) -> bool {
        self.updated.contains_key(name)
    }

    fn bindings(&self, name: &str, request: &Artifact) -> Option<&ArtifactRoots> {
        if !super::artifacts::valid_name(name)
            || matches!(
                request,
                Artifact::Cdylib(LibraryRoots::Crate(owner))
                    | Artifact::Staticlib(LibraryRoots::Crate(owner))
                    if self.changed_public_scopes.contains(owner)
            )
        {
            return None;
        }
        self.bindings.get(request).copied()
    }

    pub(super) fn ready_bindings(&self, name: &str, request: &Artifact) -> Option<&ArtifactRoots> {
        self.bindings(name, request).filter(|roots| {
            roots
                .exports
                .values()
                .all(|root| !self.dirty.contains(root.as_str()))
        })
    }

    fn request_reusable(&self, name: &str, request: &Artifact) -> bool {
        self.bindings(name, request).is_some_and(|roots| {
            roots
                .exports
                .values()
                .all(|root| !self.stale_closures.contains(root.as_str()))
        })
    }

    pub(super) fn restore(
        &self,
        requests: &BTreeMap<String, Artifact>,
    ) -> io::Result<Option<Analysis>> {
        if !self.diagnostic_owners.is_empty()
            || requests.is_empty()
            || requests
                .iter()
                .any(|(name, request)| !self.request_reusable(name, request))
        {
            return Ok(None);
        }
        let roots = requests
            .iter()
            .map(|(name, request)| (name.clone(), self.bindings[request].clone()))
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
            effective: self.cache.effective.clone(),
        }))
    }
}

pub(super) fn origin(
    declaration: SelectedDeclaration,
    path: &Path,
    direct: bool,
    builtin_arguments: Option<BTreeMap<String, String>>,
    conflicting_reads: bool,
) -> Origin {
    Origin {
        conflicting_reads,
        file: path
            .strip_prefix(&declaration.owner)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned),
        direct,
        builtin_arguments,
        declaration,
    }
}
