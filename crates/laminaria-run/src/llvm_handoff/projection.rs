use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use quote::ToTokens;
use sha2::{Digest, Sha256};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};
use syn::{Attribute, Block, Expr, Item, Lit, Meta, Signature, Token};

use super::cargo::invalid;
use super::{add_field, Fingerprint};

pub(super) fn project(
    root: &Path,
    cfg: &BTreeSet<String>,
) -> io::Result<(Fingerprint, Fingerprint)> {
    let mut input = Projection {
        cfg,
        active: BTreeSet::new(),
        interface: Sha256::new(),
        body: Sha256::new(),
    };
    let dir = root
        .parent()
        .ok_or_else(|| invalid("crate root has no parent"))?;
    input.file(root, dir)?;
    Ok((
        input.interface.finalize().into(),
        input.body.finalize().into(),
    ))
}

struct Projection<'a> {
    cfg: &'a BTreeSet<String>,
    active: BTreeSet<std::path::PathBuf>,
    interface: Sha256,
    body: Sha256,
}

impl Projection<'_> {
    fn file(&mut self, path: &Path, module_dir: &Path) -> io::Result<()> {
        let canonical = path.canonicalize()?;
        if !self.active.insert(canonical.clone()) {
            return Err(invalid(format!(
                "recursive Rust module inclusion at {}",
                path.display()
            )));
        }
        let source = fs::read_to_string(path)?;
        let mut file = syn::parse_file(&source)
            .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
        add_field(&mut self.body, path.as_os_str().as_bytes());
        add_field(&mut self.body, source.as_bytes());
        self.modules(&file.items, module_dir, path.parent().unwrap())?;
        let mut macros = InputMacros::default();
        macros.visit_file(&file);
        for include in macros.includes {
            let include = include.ok_or_else(|| {
                invalid(format!(
                    "{}: A6 requires a literal path in include!, include_str!, and include_bytes!",
                    path.display()
                ))
            })?;
            let bytes = fs::read(path.parent().unwrap().join(&include))?;
            add_field(&mut self.body, include.as_bytes());
            add_field(&mut self.body, &bytes);
            add_field(&mut self.interface, include.as_bytes());
            add_field(&mut self.interface, &bytes);
        }
        StripBodies {
            generic_impl: false,
            cfg: self.cfg,
        }
        .visit_file_mut(&mut file);
        add_field(&mut self.interface, path.as_os_str().as_bytes());
        add_field(
            &mut self.interface,
            file.to_token_stream().to_string().as_bytes(),
        );
        self.active.remove(&canonical);
        Ok(())
    }

    fn modules(
        &mut self,
        items: &[Item],
        module_dir: &Path,
        attribute_dir: &Path,
    ) -> io::Result<()> {
        for item in items {
            let Item::Mod(module) = item else { continue };
            let attrs = active_attrs(&module.attrs, self.cfg)?;
            if attrs.iter().any(|attr| attr.path().is_ident("cfg")) {
                continue;
            }
            let name = module.ident.to_string();
            let name = name.strip_prefix("r#").unwrap_or(&name);
            let explicit = attrs
                .iter()
                .find(|attr| attr.path().is_ident("path"))
                .map(|attr| literal_value(attr).ok_or_else(|| invalid("invalid #[path] attribute")))
                .transpose()?;
            add_field(&mut self.interface, name.as_bytes());
            if let Some((_, children)) = &module.content {
                let dir =
                    explicit.map_or_else(|| module_dir.join(name), |path| attribute_dir.join(path));
                self.modules(children, &dir, &dir)?;
            } else if let Some(path) = explicit {
                let path = attribute_dir.join(path);
                self.file(&path, path.parent().unwrap())?;
            } else {
                let dir = module_dir.join(name);
                let flat = module_dir.join(format!("{name}.rs"));
                let nested = dir.join("mod.rs");
                let source = if flat.is_file() { flat } else { nested };
                self.file(&source, &dir)?;
            }
        }
        Ok(())
    }
}

fn literal_value(meta: &Meta) -> Option<String> {
    let Meta::NameValue(value) = meta else {
        return None;
    };
    let Expr::Lit(expr) = &value.value else {
        return None;
    };
    let Lit::Str(value) = &expr.lit else {
        return None;
    };
    Some(value.value())
}

fn arguments(list: &syn::MetaList) -> io::Result<Punctuated<Meta, Token![,]>> {
    Punctuated::parse_terminated
        .parse2(list.tokens.clone())
        .map_err(|error| invalid(error.to_string()))
}

fn matches_cfg(meta: &Meta, cfg: &BTreeSet<String>) -> io::Result<bool> {
    match meta {
        Meta::Path(_) | Meta::NameValue(_) => Ok(cfg.contains(&meta.to_token_stream().to_string())),
        Meta::List(list) => {
            let values = arguments(list)?
                .iter()
                .map(|meta| matches_cfg(meta, cfg))
                .collect::<io::Result<Vec<_>>>()?;
            if list.path.is_ident("all") {
                Ok(values.into_iter().all(|value| value))
            } else if list.path.is_ident("any") {
                Ok(values.into_iter().any(|value| value))
            } else if list.path.is_ident("not") && values.len() == 1 {
                Ok(!values[0])
            } else {
                Err(invalid(format!(
                    "unsupported cfg predicate: {}",
                    list.to_token_stream()
                )))
            }
        }
    }
}

fn active_attrs(attrs: &[Attribute], cfg: &BTreeSet<String>) -> io::Result<Vec<Meta>> {
    fn expand(meta: &Meta, cfg: &BTreeSet<String>, output: &mut Vec<Meta>) -> io::Result<()> {
        if let Meta::List(list) = meta {
            if list.path.is_ident("cfg_attr") {
                let values = arguments(list)?;
                let mut values = values.iter();
                let predicate = values.next().ok_or_else(|| invalid("empty cfg_attr"))?;
                if matches_cfg(predicate, cfg)? {
                    for nested in values {
                        expand(nested, cfg, output)?;
                    }
                }
                return Ok(());
            }
            if list.path.is_ident("cfg") {
                let predicate = list
                    .parse_args()
                    .map_err(|error: syn::Error| invalid(error.to_string()))?;
                if matches_cfg(&predicate, cfg)? {
                    return Ok(());
                }
            }
        }
        output.push(meta.clone());
        Ok(())
    }
    let mut output = Vec::new();
    for attr in attrs {
        expand(&attr.meta, cfg, &mut output)?;
    }
    Ok(output)
}

#[derive(Default)]
struct InputMacros {
    includes: Vec<Option<String>>,
}

impl<'ast> Visit<'ast> for InputMacros {
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if ["include", "include_str", "include_bytes"]
            .iter()
            .any(|name| node.path.is_ident(name))
        {
            self.includes.push(
                syn::parse2::<syn::LitStr>(node.tokens.clone())
                    .ok()
                    .map(|path| path.value()),
            );
        }
        visit::visit_macro(self, node);
    }
}

struct StripBodies<'a> {
    generic_impl: bool,
    cfg: &'a BTreeSet<String>,
}

impl StripBodies<'_> {
    fn retains_body(&self, sig: &Signature, attrs: &[Attribute]) -> bool {
        self.generic_impl
            || !sig.generics.params.is_empty()
            || sig.constness.is_some()
            || sig.asyncness.is_some()
            || active_attrs(attrs, self.cfg)
                .map(|attrs| attrs.iter().any(|attr| attr.path().is_ident("inline")))
                .unwrap_or(true)
            || {
                #[derive(Default)]
                struct Opaque(bool);
                impl<'ast> Visit<'ast> for Opaque {
                    fn visit_type_impl_trait(&mut self, _: &'ast syn::TypeImplTrait) {
                        self.0 = true;
                    }
                }
                let mut opaque = Opaque::default();
                opaque.visit_signature(sig);
                opaque.0
            }
    }

    fn strip(&self, sig: &Signature, attrs: &[Attribute], block: &mut Block) {
        if !self.retains_body(sig, attrs) {
            block.stmts.clear();
        }
    }
}

impl VisitMut for StripBodies<'_> {
    fn visit_item_fn_mut(&mut self, item: &mut syn::ItemFn) {
        self.strip(&item.sig, &item.attrs, &mut item.block);
    }

    fn visit_item_impl_mut(&mut self, item: &mut syn::ItemImpl) {
        let previous = self.generic_impl;
        self.generic_impl = !item.generics.params.is_empty();
        visit_mut::visit_item_impl_mut(self, item);
        self.generic_impl = previous;
    }

    fn visit_impl_item_fn_mut(&mut self, item: &mut syn::ImplItemFn) {
        self.strip(&item.sig, &item.attrs, &mut item.block);
    }
}
