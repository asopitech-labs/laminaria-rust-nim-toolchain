//! Ownership proofs for source changes that leave the module bindings intact.
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;
use std::sync::Arc;

use ra_ap_syntax::{
    ast::{self, HasAttrs, HasGenericParams, HasModuleItem, HasName, HasVisibility},
    AstNode, TextSize,
};
use serde::{Deserialize, Serialize};

use super::super::canonical_identifier;
use super::{incremental::hash, reads::Fingerprint};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DeclarationStamp {
    context: Fingerprint,
    functions: BTreeMap<String, FunctionHeader>,
    inherent: Vec<InherentImpl>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FunctionHeader {
    visibility: Option<String>,
    signature: Fingerprint,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct InherentImpl {
    body: Fingerprint,
    receiver: String,
    methods: BTreeSet<String>,
}

#[derive(Clone, Default)]
pub(super) struct DeclarationDelta {
    pub signatures: BTreeSet<String>,
    pub visibility: Vec<VisibilityChange>,
    pub methods: BTreeSet<String>,
    pub receivers: BTreeSet<String>,
    pub exports_changed: bool,
}

#[derive(Clone)]
pub(super) struct VisibilityChange {
    pub name: String,
    retained_readers: Option<Arc<Readers>>,
}

struct Readers {
    owner: String,
    file: String,
    bodies: BTreeSet<Fingerprint>,
}

impl VisibilityChange {
    pub(super) fn retains_reader(
        &self,
        owner: &str,
        file: Option<&str>,
        body: Fingerprint,
    ) -> bool {
        self.retained_readers.as_ref().is_some_and(|readers| {
            readers.owner == owner
                && Some(readers.file.as_str()) == file
                && readers.bodies.contains(&body)
        })
    }
}

impl DeclarationDelta {
    pub(super) fn is_empty(&self) -> bool {
        self.signatures.is_empty()
            && self.visibility.is_empty()
            && self.methods.is_empty()
            && self.receivers.is_empty()
            && !self.exports_changed
    }

    pub(super) fn extend(&mut self, other: &Self) {
        self.signatures.extend(other.signatures.iter().cloned());
        self.visibility.extend(other.visibility.iter().cloned());
        self.methods.extend(other.methods.iter().cloned());
        self.receivers.extend(other.receivers.iter().cloned());
        self.exports_changed |= other.exports_changed;
    }
}

impl DeclarationStamp {
    pub(super) fn capture(text: &str, file: &ast::SourceFile) -> io::Result<Option<Self>> {
        let mut stamp = Self {
            context: [0; 32],
            functions: BTreeMap::new(),
            inherent: Vec::new(),
        };
        let mut covered = Vec::new();
        if !stamp.items(file.items().collect(), "", &mut covered) {
            return Ok(None);
        }
        stamp.inherent.sort_unstable();
        let mut methods = BTreeSet::new();
        if !stamp.inherent.iter().all(|item| {
            item.methods
                .iter()
                .all(|name| methods.insert((&item.receiver, name)))
        }) {
            return Ok(None);
        }
        covered.sort_unstable_by_key(|range| range.start);
        // Use the parser's tokens to ignore only actual trivia. Re-lexing a
        // concatenation could fuse adjacent tokens across a removed item.
        let mut regions = covered.iter().peekable();
        let mut tokens = Vec::new();
        for token in file
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| !token.kind().is_trivia())
        {
            let start = usize::from(token.text_range().start());
            while regions.peek().is_some_and(|range| range.end <= start) {
                regions.next();
            }
            if !regions.peek().is_some_and(|range| range.contains(&start)) {
                tokens.push(text[start..usize::from(token.text_range().end())].to_owned());
            }
        }
        stamp.context = hash(serde_json::to_vec(&tokens)?);
        Ok(Some(stamp))
    }

    fn items(
        &mut self,
        items: Vec<ast::Item>,
        prefix: &str,
        covered: &mut Vec<Range<usize>>,
    ) -> bool {
        let structs = items
            .iter()
            .filter_map(|item| match item {
                ast::Item::Struct(record)
                    if record.attrs().next().is_none() && record.generic_param_list().is_none() =>
                {
                    record
                        .name()
                        .map(|name| canonical_identifier(name.text()).to_owned())
                }
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        for item in items {
            match item {
                ast::Item::Fn(function) if plain_func(&function) => {
                    let Some((name, body)) = function.name().zip(function.body()) else {
                        continue;
                    };
                    if body
                        .syntax()
                        .descendants()
                        .any(|node| ast::Item::can_cast(node.kind()))
                        || function.ret_type().is_some_and(|ret| {
                            ret.syntax()
                                .descendants()
                                .any(|node| ast::ImplTraitType::can_cast(node.kind()))
                        })
                    {
                        continue;
                    }
                    let visibility = function.visibility();
                    let at = visibility.as_ref().map_or_else(
                        || function.syntax().text_range().start(),
                        |vis| vis.syntax().text_range().end(),
                    );
                    let header = function.syntax().text().slice(
                        at - function.syntax().text_range().start()
                            ..body.syntax().text_range().start()
                                - function.syntax().text_range().start(),
                    );
                    let key = format!("{prefix}{}", canonical_identifier(name.text()));
                    if self
                        .functions
                        .insert(
                            key,
                            FunctionHeader {
                                visibility: visibility.map(|vis| vis.syntax().text().to_string()),
                                signature: hash(header.to_string().trim_start()),
                            },
                        )
                        .is_some()
                    {
                        return false;
                    }
                    covered.push(range(function.syntax()));
                }
                ast::Item::Impl(implementation) => {
                    if let Some(owned) = owned_inherent(&implementation, &structs, prefix) {
                        self.inherent.push(owned);
                        covered.push(range(implementation.syntax()));
                    } else if implementation.trait_().is_none() {
                        return false;
                    }
                }
                ast::Item::Module(module) if module.attrs().next().is_none() => {
                    if let Some((name, list)) = module.name().zip(module.item_list()) {
                        if !self.items(
                            list.items().collect(),
                            &format!("{prefix}{}::", canonical_identifier(name.text())),
                            covered,
                        ) {
                            return false;
                        }
                    }
                }
                _ => {}
            }
        }
        true
    }

    pub(super) fn diff(&self, old: &Self, owner: &str, file: &str) -> Option<DeclarationDelta> {
        if self.context != old.context || !self.functions.keys().eq(old.functions.keys()) {
            return None;
        }
        let mut delta = DeclarationDelta::default();
        let mut modules = BTreeMap::new();
        for (name, current) in &self.functions {
            let before = &old.functions[name];
            if current.visibility != before.visibility {
                delta.exports_changed = true;
                // A private free function already participated in lexical
                // lookup. Widening to pub preserves existing direct readers.
                // Imports, re-exports and expansions still use the enclosing
                // scope's conservative checks for a changed public surface.
                if before.visibility.is_some() || current.visibility.as_deref() != Some("pub") {
                    let retained_readers = (before.visibility.as_deref() == Some("pub")
                        && current.visibility.is_none())
                    .then(|| {
                        let (module, _) = name.rsplit_once("::").unwrap_or(("", name));
                        modules
                            .entry(module)
                            .or_insert_with(|| Arc::new(self.retained_readers(module, owner, file)))
                            .clone()
                    });
                    delta.visibility.push(VisibilityChange {
                        name: short_name(name).to_owned(),
                        retained_readers,
                    });
                }
            }
            if current.signature != before.signature {
                delta.signatures.insert(short_name(name).to_owned());
            }
        }
        for row in self
            .inherent
            .iter()
            .filter(|row| old.inherent.binary_search(row).is_err())
            .chain(
                old.inherent
                    .iter()
                    .filter(|row| self.inherent.binary_search(row).is_err()),
            )
        {
            delta.methods.extend(row.methods.iter().cloned());
            delta.receivers.insert(short_name(&row.receiver).to_owned());
        }
        Some(delta)
    }

    fn retained_readers(&self, module: &str, owner: &str, file: &str) -> Readers {
        let prefix = format!("{module}::");
        Readers {
            owner: owner.to_owned(),
            file: file.to_owned(),
            bodies: self
                .functions
                .keys()
                .filter(|path| module.is_empty() || path.starts_with(&prefix))
                .map(|path| {
                    let mut parts = path.rsplit("::");
                    let mut key = vec![parts.next().unwrap().to_owned()];
                    key.extend(parts.map(|module| format!("mod {module}")));
                    body_key_digest(&key)
                })
                .collect(),
        }
    }
}

fn range(node: &ra_ap_syntax::SyntaxNode) -> Range<usize> {
    let span = node.text_range();
    usize::from(span.start())..usize::from(span.end())
}

pub(super) fn short_name(path: &str) -> &str {
    canonical_identifier(path.rsplit("::").next().unwrap_or(path))
}

pub(super) fn body_key(function: &ast::Fn) -> Option<Fingerprint> {
    let mut key = vec![canonical_identifier(function.name()?.text()).to_owned()];
    for ancestor in function.syntax().ancestors().skip(1) {
        if ast::BlockExpr::can_cast(ancestor.kind()) {
            return None;
        }
        if let Some(module) = ast::Module::cast(ancestor.clone()) {
            key.push(format!(
                "mod {}",
                canonical_identifier(module.name()?.text())
            ));
        } else if let Some(trait_) = ast::Trait::cast(ancestor.clone()) {
            key.push(format!(
                "trait {}",
                canonical_identifier(trait_.name()?.text())
            ));
        } else if let Some(impl_) = ast::Impl::cast(ancestor) {
            let header = impl_.syntax().text().slice(
                ..impl_.assoc_item_list()?.syntax().text_range().start()
                    - impl_.syntax().text_range().start(),
            );
            key.push(header.to_string());
        }
    }
    Some(body_key_digest(&key))
}

fn body_key_digest(key: &[String]) -> Fingerprint {
    hash(serde_json::to_vec(key).expect("serializable body path"))
}

pub(super) fn plain_func(function: &ast::Fn) -> bool {
    function.attrs().next().is_none()
        && function.generic_param_list().is_none()
        && function.where_clause().is_none()
        && function.abi().is_none()
        && function.const_token().is_none()
        && function.async_token().is_none()
        && function.unsafe_token().is_none()
        && function.gen_token().is_none()
}

/// Only the unrestricted `pub` of an ordinary free function can be moved
/// independently of its body. Restricted paths still need name resolution.
pub(super) fn public_function_start(function: &ast::Fn) -> Option<TextSize> {
    if !plain_func(function)
        || !function.syntax().parent().is_some_and(|parent| {
            ast::SourceFile::can_cast(parent.kind()) || ast::ItemList::can_cast(parent.kind())
        })
        || !matches!(function.visibility()?.kind(), ast::VisibilityKind::Pub)
    {
        return None;
    }
    Some(function.fn_token()?.text_range().start())
}

fn owned_inherent(
    implementation: &ast::Impl,
    structs: &BTreeSet<String>,
    prefix: &str,
) -> Option<InherentImpl> {
    if implementation.trait_().is_some()
        || implementation.attrs().next().is_some()
        || implementation.generic_param_list().is_some()
        || implementation.where_clause().is_some()
        || implementation.unsafe_token().is_some()
        || implementation.const_token().is_some()
    {
        return None;
    }
    let target = implementation.self_ty()?.syntax().text().to_string();
    let target = canonical_identifier(&target);
    if !structs.contains(target) {
        return None;
    }
    let mut methods = BTreeSet::new();
    for item in implementation.assoc_item_list()?.assoc_items() {
        let ast::AssocItem::Fn(function) = item else {
            return None;
        };
        if !plain_func(&function)
            || function.param_list()?.self_param().is_none()
            || function
                .body()?
                .syntax()
                .descendants()
                .any(|node| ast::Item::can_cast(node.kind()))
        {
            return None;
        }
        if !methods.insert(canonical_identifier(function.name()?.text()).to_owned()) {
            return None;
        }
    }
    Some(InherentImpl {
        body: hash(implementation.syntax().text().to_string()),
        receiver: format!("{prefix}{target}"),
        methods,
    })
}
