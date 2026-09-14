//! Shallow, owned discovery of external Rust crate references for issue #50.
//!
//! This is deliberately a source-fact collector, not a type checker.  The
//! planner conservatively rejects an unresolved or ambiguous reference before
//! it schedules candidate compiler work.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;
use syn::UseTree;

fn is_builtin_root(name: &str) -> bool {
    matches!(name, "crate" | "self" | "super" | "std" | "core" | "alloc")
}

fn record_root(name: &str, aliases: &BTreeMap<String, String>, references: &mut BTreeSet<String>) {
    if is_builtin_root(name) {
        return;
    }
    references.insert(
        aliases
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string()),
    );
}

fn collect_use_tree(
    tree: &UseTree,
    prefix: &mut Vec<String>,
    aliases: &mut BTreeMap<String, String>,
    references: &mut BTreeSet<String>,
) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            collect_use_tree(&path.tree, prefix, aliases, references);
            prefix.pop();
        }
        UseTree::Name(name) => {
            let root = prefix
                .first()
                .cloned()
                .unwrap_or_else(|| name.ident.to_string());
            if !is_builtin_root(&root) {
                let local = if name.ident == "self" {
                    root.clone()
                } else {
                    name.ident.to_string()
                };
                aliases.insert(local, root.clone());
                references.insert(root);
            }
        }
        UseTree::Rename(rename) => {
            let root = prefix
                .first()
                .cloned()
                .unwrap_or_else(|| rename.ident.to_string());
            if !is_builtin_root(&root) {
                aliases.insert(rename.rename.to_string(), root.clone());
                references.insert(root);
            }
        }
        UseTree::Glob(_) => {
            if let Some(root) = prefix.first().filter(|root| !is_builtin_root(root)) {
                references.insert(root.clone());
            }
        }
        UseTree::Group(group) => {
            for item in &group.items {
                collect_use_tree(item, prefix, aliases, references);
            }
        }
    }
}

fn collect_macro_token_roots(
    tokens: &TokenStream,
    aliases: &BTreeMap<String, String>,
    references: &mut BTreeSet<String>,
) {
    let tokens: Vec<TokenTree> = tokens.clone().into_iter().collect();
    for window in tokens.windows(3) {
        if let [TokenTree::Ident(root), TokenTree::Punct(first), TokenTree::Punct(second)] = window
        {
            if first.as_char() == ':' && second.as_char() == ':' {
                record_root(&root.to_string(), aliases, references);
            }
        }
    }
    for token in tokens {
        if let TokenTree::Group(group) = token {
            collect_macro_token_roots(&group.stream(), aliases, references);
        }
    }
}

/// Returns crate roots needed by the parsed source. `use` imports are recorded
/// conservatively even when their short names are not called: Rust still needs
/// the imported dependency to type check the module.
pub fn discover_external_crate_references(
    source_text: &str,
) -> Result<BTreeSet<String>, syn::Error> {
    struct Collector<'a> {
        aliases: &'a BTreeMap<String, String>,
        references: BTreeSet<String>,
    }

    impl<'a> Collector<'a> {
        fn record_path(&mut self, path: &syn::Path) {
            let Some(first) = path.segments.first() else {
                return;
            };
            let name = first.ident.to_string();
            if self.aliases.contains_key(&name) || path.segments.len() >= 2 {
                record_root(&name, self.aliases, &mut self.references);
            }
        }
    }

    impl<'ast> Visit<'ast> for Collector<'_> {
        fn visit_path(&mut self, path: &'ast syn::Path) {
            self.record_path(path);
            syn::visit::visit_path(self, path);
        }

        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            self.record_path(&mac.path);
            collect_macro_token_roots(&mac.tokens, self.aliases, &mut self.references);
            syn::visit::visit_macro(self, mac);
        }
    }

    let file = syn::parse_file(source_text)?;
    struct UseCollector<'a> {
        aliases: &'a mut BTreeMap<String, String>,
        references: &'a mut BTreeSet<String>,
    }

    impl<'ast> Visit<'ast> for UseCollector<'_> {
        fn visit_item_use(&mut self, item_use: &'ast syn::ItemUse) {
            collect_use_tree(
                &item_use.tree,
                &mut Vec::new(),
                self.aliases,
                self.references,
            );
            syn::visit::visit_item_use(self, item_use);
        }
    }

    let mut aliases = BTreeMap::new();
    let mut references = BTreeSet::new();
    UseCollector {
        aliases: &mut aliases,
        references: &mut references,
    }
    .visit_file(&file);
    let mut collector = Collector {
        aliases: &aliases,
        references,
    };
    collector.visit_file(&file);
    Ok(collector.references)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_qualified_external_calls() {
        let references = discover_external_crate_references(
            "fn main() { local(); crate::local(); std::hint::black_box(0); used_core::value(); used_util::value(); }",
        )
        .expect("valid Rust source");
        assert_eq!(
            references,
            ["used_core", "used_util"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
    }

    #[test]
    fn use_imported_short_name_calls_are_detected() {
        let refs = discover_external_crate_references(
            "use used_core::value; fn main() { let _ = value(); }",
        )
        .unwrap();
        assert!(refs.contains("used_core"));
    }

    #[test]
    fn aliased_imports_and_non_call_paths_are_detected() {
        let refs = discover_external_crate_references(
            "use used_core::value as core_value; \
             fn f<T: used_util::Trait>(x: used_util::Thing) { \
                 let _ = core_value(); \
                 let _ = used_util::Thing { field: 0 }; \
             }",
        )
        .unwrap();
        assert_eq!(
            refs,
            ["used_core", "used_util"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
    }

    #[test]
    fn imports_in_nested_modules_are_detected() {
        let refs = discover_external_crate_references(
            "mod private { use used_core::value; pub fn call() { value(); } }",
        )
        .unwrap();
        assert_eq!(refs, BTreeSet::from(["used_core".to_string()]));
    }

    #[test]
    fn qualified_paths_inside_macro_arguments_are_detected() {
        let refs = discover_external_crate_references(
            "fn main() { println!(\"{}\", used_core::value()); }",
        )
        .unwrap();
        assert_eq!(refs, BTreeSet::from(["used_core".to_string()]));
    }
}
