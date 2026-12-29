use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};

use quote::ToTokens;
use sha2::{Digest, Sha256};
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::visit_mut::{self, VisitMut};
use syn::{Attribute, Block, Expr, Item, Lit, Meta, Signature, Token};

use super::cargo::invalid;
use super::{add_field, Fingerprint};

pub(super) struct ProjectedInputs {
    pub interface: Fingerprint,
    pub body: Fingerprint,
    pub files: BTreeSet<PathBuf>,
    pub may_read_source_as_data: bool,
    pub has_invocation: bool,
}

pub(super) fn project(
    root: &Path,
    cfg: &BTreeSet<String>,
    binary: bool,
) -> io::Result<ProjectedInputs> {
    let mut input = Projection {
        cfg,
        binary,
        files: BTreeSet::new(),
        macros: InputMacros::default(),
        active: BTreeSet::new(),
        interface: Sha256::new(),
        body: Sha256::new(),
    };
    let dir = root
        .parent()
        .ok_or_else(|| invalid("crate root has no parent"))?;
    input.file(root, dir)?;
    Ok(ProjectedInputs {
        interface: input.interface.finalize().into(),
        body: input.body.finalize().into(),
        files: input.files,
        may_read_source_as_data: input.macros.may_read_source_as_data,
        has_invocation: input.macros.has_invocation,
    })
}

struct Projection<'a> {
    cfg: &'a BTreeSet<String>,
    active: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
    binary: bool,
    macros: InputMacros,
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
        let mut macros = ActiveMacros {
            cfg: self.cfg,
            inputs: &mut self.macros,
        };
        macros.visit_file(&file);
        for include in self.macros.includes.drain(..) {
            add_tokens(&mut self.interface, include, &BTreeSet::new());
        }
        self.files.insert(canonical.clone());
        let mut strip = StripBodies {
            generic_impl: false,
            cfg: self.cfg,
            binary: self.binary,
            stripped_braces: BTreeSet::new(),
        };
        strip.visit_file_mut(&mut file);
        add_field(&mut self.interface, path.as_os_str().as_bytes());
        add_tokens(
            &mut self.interface,
            file.to_token_stream(),
            &strip.stripped_braces,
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

fn add_tokens(
    digest: &mut Sha256,
    tokens: TokenStream,
    stripped_braces: &BTreeSet<(usize, usize)>,
) {
    fn position(digest: &mut Sha256, span: proc_macro2::Span, ignore_columns: bool) {
        let position = span.start();
        add_field(digest, &position.line.to_le_bytes());
        if !ignore_columns {
            add_field(digest, &position.column.to_le_bytes());
        }
    }

    fn positions(
        digest: &mut Sha256,
        tokens: TokenStream,
        stripped_braces: &BTreeSet<(usize, usize)>,
    ) {
        for token in tokens {
            if let TokenTree::Group(group) = token {
                let open = group.span_open().start();
                // A stripped function body cannot expose its closing column
                // to downstream code. Keep its line and all retained spans.
                let stripped = group.delimiter() == proc_macro2::Delimiter::Brace
                    && stripped_braces.contains(&(open.line, open.column));
                position(digest, group.span_open(), false);
                positions(digest, group.stream(), stripped_braces);
                position(digest, group.span_close(), stripped);
            } else {
                position(digest, token.span(), false);
            }
        }
    }
    add_field(digest, tokens.to_string().as_bytes());
    positions(digest, tokens, stripped_braces);
}

#[derive(Default)]
struct InputMacros {
    includes: Vec<TokenStream>,
    may_read_source_as_data: bool,
    has_invocation: bool,
}

fn is_include(name: &proc_macro2::Ident) -> bool {
    let name = name.unraw();
    ["include", "include_str", "include_bytes"]
        .iter()
        .any(|kind| name == kind)
}

fn enabled(attrs: &[Attribute], cfg: &BTreeSet<String>) -> bool {
    active_attrs(attrs, cfg).map_or(true, |attrs| {
        !attrs.iter().any(|attr| attr.path().is_ident("cfg"))
    })
}

fn active(node: &impl ToTokens, cfg: &BTreeSet<String>) -> bool {
    let parse = |input: syn::parse::ParseStream<'_>| {
        let attrs = Attribute::parse_outer(input)?;
        input.parse::<TokenStream>()?;
        Ok(attrs)
    };
    parse
        .parse2(node.to_token_stream())
        .map_or(true, |attrs| enabled(&attrs, cfg))
}

struct ActiveMacros<'a> {
    cfg: &'a BTreeSet<String>,
    inputs: &'a mut InputMacros,
}

impl<'ast> Visit<'ast> for ActiveMacros<'_> {
    fn visit_file(&mut self, file: &'ast syn::File) {
        if enabled(&file.attrs, self.cfg) {
            syn::visit::visit_file(self, file);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if active(item, self.cfg) {
            syn::visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if active(item, self.cfg) {
            syn::visit::visit_trait_item(self, item);
        }
    }

    fn visit_item(&mut self, item: &'ast Item) {
        if active(item, self.cfg) {
            syn::visit::visit_item(self, item);
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if active(stmt, self.cfg) {
            syn::visit::visit_stmt(self, stmt);
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        // An alias can call an include builtin without naming it at the
        // invocation site, even in a downstream crate.
        self.inputs
            .scan_arguments(item.tree.to_token_stream(), false);
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        let name = &invocation.path.segments.last().unwrap().ident;
        self.inputs.has_invocation |= name != "macro_rules";
        if is_include(name) {
            self.inputs.may_read_source_as_data = true;
            self.inputs.includes.push(invocation.to_token_stream());
        }
        let segments = &invocation.path.segments;
        let standard = (segments.len() == 1
            || matches!(
                segments[0].ident.to_string().as_str(),
                "std" | "core" | "alloc"
            ))
            && matches!(
                name.to_string().as_str(),
                "println"
                    | "eprintln"
                    | "print"
                    | "eprint"
                    | "format"
                    | "format_args"
                    | "vec"
                    | "assert"
                    | "assert_eq"
                    | "assert_ne"
                    | "debug_assert"
                    | "debug_assert_eq"
                    | "debug_assert_ne"
                    | "panic"
                    | "todo"
                    | "unimplemented"
                    | "unreachable"
                    | "write"
                    | "writeln"
                    | "cfg"
                    | "matches"
                    | "concat"
                    | "stringify"
            );
        self.inputs.scan_arguments(
            invocation.tokens.clone(),
            !standard && name != "macro_rules",
        );
    }
}

impl InputMacros {
    fn scan_arguments(&mut self, tokens: TokenStream, check_paths: bool) {
        let mut tokens = tokens.into_iter().peekable();
        while let Some(token) = tokens.next() {
            match token {
                TokenTree::Ident(name) if is_include(&name) => {
                    self.may_read_source_as_data = true;
                    // Keep include calls in stripped bodies even if their path
                    // changes without modifying a previously observed input.
                    if matches!(tokens.peek(), Some(TokenTree::Punct(bang)) if bang.as_char() == '!')
                    {
                        let bang = tokens.next().unwrap();
                        if let Some(TokenTree::Group(args)) = tokens.peek() {
                            self.includes.push(
                                [TokenTree::Ident(name), bang, TokenTree::Group(args.clone())]
                                    .into_iter()
                                    .collect(),
                            );
                        }
                    }
                }
                TokenTree::Group(group) => self.scan_arguments(group.stream(), check_paths),
                TokenTree::Literal(literal) if check_paths => {
                    if let Ok(Lit::Str(path)) = syn::parse2(TokenTree::Literal(literal).into()) {
                        let path = path.value();
                        self.may_read_source_as_data |= path.ends_with(".rs") || path.contains('/');
                    }
                }
                _ => (),
            }
        }
    }
}

struct StripBodies<'a> {
    generic_impl: bool,
    cfg: &'a BTreeSet<String>,
    binary: bool,
    stripped_braces: BTreeSet<(usize, usize)>,
}

struct NestedDefinitions {
    found: bool,
    binary: bool,
}

impl<'ast> Visit<'ast> for NestedDefinitions {
    fn visit_item(&mut self, _: &'ast Item) {
        self.found = true;
    }

    fn visit_macro(&mut self, _: &'ast syn::Macro) {
        // A library macro invocation can expand to an item.
        self.found |= !self.binary;
    }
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

    fn strip(&mut self, sig: &Signature, attrs: &[Attribute], block: &mut Block) {
        if !self.retains_body(sig, attrs) {
            let open = block.brace_token.span.open().start();
            self.stripped_braces.insert((open.line, open.column));
            block.stmts.retain(|statement| {
                if !active(statement, self.cfg) {
                    return false;
                }
                let mut definitions = NestedDefinitions {
                    found: false,
                    binary: self.binary,
                };
                definitions.visit_stmt(statement);
                definitions.found
            });
            // Keep each statement's scope and attributes. Nested ordinary
            // functions can still have their own bodies stripped.
            self.visit_block_mut(block);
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
