use super::*;
use crate::cfg_predicate::{CfgContext, CfgPredicate, RustCustomCfg, RustTarget};
use macros::Definition;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use syn::parse::Parser;
use syn::visit_mut::{self, VisitMut};

/// Feature activation for a single source unit. A disk binary is built with
/// `test` off. Other frontend clients may configure test and target builds.
#[derive(Debug, Clone)]
pub struct RustConfiguration {
    pub edition: String,
    pub target_os: String,
    pub features: BTreeSet<String>,
    pub test: bool,
    pub environment: BTreeMap<String, String>,
    pub custom_cfg: Vec<String>,
    pub check_cfg: Vec<String>,
    /// Canonical roots allowed for disk reads during frontend expansion.
    /// The host-script caller sets this for package and generated inputs.
    pub source_roots: Option<Vec<PathBuf>>,
    /// Extern aliases for resolved, host-side derives. These edges participate
    /// in name resolution but have no target objects or build scripts.
    pub derive_dependencies: BTreeMap<String, (String, RustDeriveCrate)>,
}

impl RustConfiguration {
    pub fn for_target(target: &str) -> Self {
        Self {
            edition: "2021".into(),
            target_os: RustTarget::for_target(target).os,
            features: BTreeSet::new(),
            test: false,
            environment: BTreeMap::new(),
            custom_cfg: Vec::new(),
            check_cfg: Vec::new(),
            source_roots: None,
            derive_dependencies: BTreeMap::new(),
        }
    }

    pub fn host() -> Self {
        Self::for_target(&format!(
            "{}-{}",
            std::env::consts::ARCH,
            std::env::consts::OS
        ))
    }

    fn context(&self, target: &RustTarget) -> CfgContext {
        let mut true_idents = BTreeSet::new();
        if matches!(target.family, "unix" | "windows") {
            true_idents.insert(target.family.into());
        }
        if self.test {
            true_idents.insert("test".into());
        }
        if self.custom_cfg.iter().any(|cfg| cfg == "debug_assertions") {
            true_idents.insert("debug_assertions".into());
        }
        CfgContext {
            true_idents,
            active_features: self.features.clone(),
        }
    }

    /// Project the same target predicates used by source cfg into a build
    /// script's environment.
    pub fn target_cfg_environment(target: &str) -> BTreeMap<String, String> {
        RustTarget::for_target(target).cfg_environment()
    }

    /// Match a manifest target condition with the same predicates as source cfg.
    pub fn matches_host_cfg(input: &str) -> Result<bool, String> {
        let target = RustTarget::host();
        Self::matches_cfg(&target, input)
    }

    pub fn matches_target_cfg(triple: &str, input: &str) -> Result<bool, String> {
        Self::matches_cfg(&RustTarget::for_target(triple), input)
    }

    fn matches_cfg(target: &RustTarget, input: &str) -> Result<bool, String> {
        CfgPredicate::parse(input)
            .map_err(|error| error.to_string())?
            .evaluate_rust(
                &Self::host().context(target),
                &RustCustomCfg::default(),
                target,
                true,
            )
    }
}

pub(super) type Exports = BTreeMap<String, Definition>;
type MacroBinding = (Definition, syn::Ident);

#[derive(Clone, Copy)]
enum BuiltinMacro {
    X86Feature,
    Try,
    AddressOf { mutable: bool },
    Logging(logging::Logging),
}

fn pointer_macro(name: &syn::Ident) -> Option<BuiltinMacro> {
    match name.to_string().as_str() {
        "addr_of" => Some(BuiltinMacro::AddressOf { mutable: false }),
        "addr_of_mut" => Some(BuiltinMacro::AddressOf { mutable: true }),
        _ => None,
    }
}

#[derive(Clone, Default)]
pub(super) struct Scope {
    local: BTreeMap<String, MacroBinding>,
    builtins: BTreeMap<String, BuiltinMacro>,
    pointer_modules: BTreeSet<String>,
    declarations_for_parent: Option<BTreeMap<String, MacroBinding>>,
}

pub(super) struct Preprocessor<'a> {
    context: CfgContext,
    custom: RustCustomCfg,
    environment: BTreeMap<String, String>,
    target: RustTarget,
    aliases: &'a [(&'a str, &'a str)],
    dependencies: &'a BTreeMap<String, Exports>,
    pub exports: Exports,
    pub resolver_macros: Vec<syn::ItemMacro>,
    selected: Option<&'a [&'a str]>,
    scope: Scope,
    depth: usize,
    errors: Vec<LoweringError>,
    source_path: PathBuf,
    source_roots: Option<Vec<PathBuf>>,
    includes: BTreeMap<PathBuf, Vec<u8>>,
    include_aliases: BTreeMap<PathBuf, PathBuf>,
    stringify_spacing: stringify::Spacing,
}

impl<'a> Preprocessor<'a> {
    pub fn new(
        configuration: &RustConfiguration,
        target: &str,
        aliases: &'a [(&'a str, &'a str)],
        dependencies: &'a BTreeMap<String, Exports>,
    ) -> Self {
        let mut target = RustTarget::for_target(target);
        target.set_os(&configuration.target_os);
        let context = configuration.context(&target);
        let mut custom = RustCustomCfg::default();
        let mut errors = Vec::new();
        for (kind, directives) in [
            ("rustc-cfg", &configuration.custom_cfg),
            ("rustc-check-cfg", &configuration.check_cfg),
        ] {
            for directive in directives {
                let result = if kind == "rustc-cfg" {
                    custom.activate(directive)
                } else {
                    custom.expect(directive)
                };
                if let Err(error) = result {
                    errors.push(unsupported_shape(
                        format!("{kind}={directive}: {error}"),
                        error.span(),
                    ));
                }
            }
        }
        Self {
            context,
            custom,
            environment: configuration.environment.clone(),
            target,
            aliases,
            dependencies,
            exports: Exports::new(),
            resolver_macros: Vec::new(),
            selected: None,
            scope: Scope::default(),
            depth: 0,
            errors,
            source_path: PathBuf::new(),
            source_roots: configuration.source_roots.clone(),
            includes: BTreeMap::new(),
            include_aliases: BTreeMap::new(),
            stringify_spacing: stringify::Spacing::default(),
        }
    }

    pub fn set_source_path(&mut self, path: &Path) {
        self.source_path = path.to_owned();
    }

    pub fn can_read(&self, canonical: &Path) -> bool {
        self.source_roots
            .as_ref()
            .is_none_or(|roots| roots.iter().any(|root| canonical.starts_with(root)))
    }

    pub fn include_paths(&self) -> &BTreeMap<PathBuf, PathBuf> {
        &self.include_aliases
    }

    pub fn included_files(&self) -> BTreeMap<PathBuf, [u8; 32]> {
        self.includes
            .iter()
            .map(|(path, bytes)| (path.clone(), Sha256::digest(bytes).into()))
            .collect()
    }

    pub fn select_functions(&mut self, selected: Option<&'a [&'a str]>) {
        self.selected = selected;
    }

    pub fn take_errors(&mut self) -> Result<(), Vec<LoweringError>> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(std::mem::take(&mut self.errors))
        }
    }

    fn error(&mut self, error: syn::Error) {
        self.errors
            .push(unsupported_shape(error.to_string(), error.span()));
    }

    pub fn configured(&mut self, attrs: &mut Vec<syn::Attribute>) -> bool {
        let mut active = true;
        let mut pending = std::mem::take(attrs);
        pending.reverse();
        while let Some(attr) = pending.pop() {
            if attr.path().is_ident("cfg") {
                match attr
                    .parse_args()
                    .and_then(|predicate| self.predicate(predicate, attr.span()))
                {
                    Ok(value) => active &= value,
                    Err(error) => {
                        self.error(error);
                        active = false;
                    }
                }
            } else if attr.path().is_ident("cfg_attr") {
                let result = attr.parse_args_with(|input: syn::parse::ParseStream| {
                    let predicate = input.parse()?;
                    if !input.is_empty() {
                        input.parse::<syn::Token![,]>()?;
                    }
                    let generated = input
                        .parse_terminated(|input| input.parse::<syn::Meta>(), syn::Token![,])?;
                    Ok((predicate, generated))
                });
                match result.and_then(|(predicate, generated)| {
                    Ok(self.predicate(predicate, attr.span())?.then_some(generated))
                }) {
                    Ok(Some(generated)) => {
                        pending.extend(generated.into_iter().rev().map(|meta| syn::Attribute {
                            meta,
                            ..attr.clone()
                        }))
                    }
                    Ok(None) => (),
                    Err(error) => {
                        self.error(error);
                        active = false;
                    }
                }
            } else {
                attrs.push(attr);
            }
        }
        active
    }

    fn predicate(&self, predicate: CfgPredicate, span: Span) -> syn::Result<bool> {
        predicate
            .evaluate_rust(&self.context, &self.custom, &self.target, false)
            .map_err(|error| syn::Error::new(span, error))
    }

    pub fn save_scope(&self) -> Scope {
        self.scope.clone()
    }

    pub fn restore_scope(&mut self, scope: Scope) {
        self.scope = scope;
    }

    pub fn enter_module(&mut self, macro_use: bool) -> Scope {
        let parent = self.save_scope();
        self.scope.declarations_for_parent = macro_use.then(BTreeMap::new);
        parent
    }

    pub fn leave_module(&mut self, parent: Scope) {
        let declarations = self.scope.declarations_for_parent.take();
        self.restore_scope(parent);
        for (name, binding) in declarations.into_iter().flatten() {
            self.bind_declaration(name, binding);
        }
    }

    fn bind_declaration(&mut self, name: String, binding: MacroBinding) {
        if let Some(declarations) = &mut self.scope.declarations_for_parent {
            declarations.insert(name.clone(), binding.clone());
        }
        self.scope.local.insert(name, binding);
    }

    fn declare(&mut self, item: &syn::ItemMacro) -> syn::Result<()> {
        let name = item.ident.as_ref().unwrap().to_string();
        let mut definition = syn::parse2::<Definition>(item.mac.tokens.clone())?;
        let mut exported = false;
        for attr in &item.attrs {
            if attr.path().is_ident("macro_export") {
                match &attr.meta {
                    syn::Meta::Path(_) => (),
                    syn::Meta::List(_)
                        if attr
                            .parse_args::<syn::Ident>()
                            .is_ok_and(|name| name == "local_inner_macros") =>
                    {
                        definition.qualify_inner_macros()
                    }
                    _ => {
                        return Err(syn::Error::new(
                            attr.span(),
                            "unsupported macro_export arguments",
                        ))
                    }
                }
                exported = true;
            } else if !accepted_metadata(attr) {
                return Err(syn::Error::new(
                    attr.span(),
                    "unsupported macro definition attribute",
                ));
            }
        }
        if exported
            && self
                .exports
                .insert(name.clone(), definition.clone())
                .is_some()
        {
            return Err(syn::Error::new(
                item.span(),
                format!("duplicate exported macro '{name}'"),
            ));
        }
        if exported {
            self.resolver_macros.push(item.clone());
        }
        self.bind_declaration(name, (definition, syn::Ident::new("crate", item.span())));
        Ok(())
    }

    fn lookup(&self, path: &[syn::Ident]) -> Option<(Definition, syn::Ident)> {
        match path {
            [name] => self.scope.local.get(&name.to_string()).cloned(),
            [alias, name] => {
                let exported = if alias == "crate" || alias == "self" {
                    &self.exports
                } else {
                    let (_, owner) = self.aliases.iter().find(|(name, _)| *alias == *name)?;
                    self.dependencies.get(*owner)?
                };
                Some((exported.get(&name.to_string())?.clone(), alias.clone()))
            }
            _ => None,
        }
    }

    fn native_macro(&self, path: &[syn::Ident]) -> Option<BuiltinMacro> {
        if self.lookup(path).is_some() {
            return None;
        }
        match path {
            [name] => self
                .scope
                .builtins
                .get(&name.to_string())
                .copied()
                .or_else(|| match name.to_string().as_str() {
                    "is_x86_feature_detected" => Some(BuiltinMacro::X86Feature),
                    "try" | "r#try" => Some(BuiltinMacro::Try),
                    _ => None,
                }),
            [root, name] if root == "std" && name == "is_x86_feature_detected" => {
                Some(BuiltinMacro::X86Feature)
            }
            [root, arch, name]
                if root == "std" && arch == "arch" && name == "is_x86_feature_detected" =>
            {
                Some(BuiltinMacro::X86Feature)
            }
            [root, name]
                if modules::library_root(&root.to_string())
                    && matches!(name.to_string().as_str(), "try" | "r#try") =>
            {
                Some(BuiltinMacro::Try)
            }
            [root, module, name] if modules::library_root(&root.to_string()) && module == "ptr" => {
                pointer_macro(name)
            }
            [module, name] if self.scope.pointer_modules.contains(&module.to_string()) => {
                pointer_macro(name)
            }
            [root, name] => logging::Logging::named(&root.to_string(), &name.to_string())
                .map(BuiltinMacro::Logging),
            _ => None,
        }
    }

    fn import(&mut self, item: &mut syn::ItemUse) -> bool {
        if !matches!(item.vis, syn::Visibility::Inherited) || !item.attrs.is_empty() {
            return false;
        }
        self.import_tree(&mut item.tree, &mut Vec::new())
    }

    fn import_tree(&mut self, tree: &mut syn::UseTree, path: &mut Vec<syn::Ident>) -> bool {
        let (name, alias) = match tree {
            syn::UseTree::Path(item) => {
                path.push(item.ident.clone());
                let consumed = self.import_tree(&mut item.tree, path);
                path.pop();
                return consumed;
            }
            syn::UseTree::Group(group) => {
                group.items = std::mem::take(&mut group.items)
                    .into_iter()
                    .filter_map(|mut item| (!self.import_tree(&mut item, path)).then_some(item))
                    .collect();
                return group.items.is_empty();
            }
            syn::UseTree::Name(item) => (&item.ident, &item.ident),
            syn::UseTree::Rename(item) => (&item.ident, &item.rename),
            syn::UseTree::Glob(_) => return false,
        };
        if path.is_empty() {
            return false;
        }
        if name == "self" {
            if matches!(path.as_slice(), [root, module] if modules::library_root(&root.to_string()) && module == "ptr")
            {
                self.scope.pointer_modules.insert(if alias == "self" {
                    "ptr".into()
                } else {
                    alias.to_string()
                });
            }
            return false;
        }
        path.push(name.clone());
        if matches!(path.as_slice(), [root, module] if modules::library_root(&root.to_string()) && module == "ptr")
        {
            self.scope.pointer_modules.insert(alias.to_string());
        }
        let imported = if let Some(binding) = self.lookup(path) {
            self.scope.local.insert(alias.to_string(), binding);
            true
        } else if let Some(binding) = self.native_macro(path) {
            self.scope.builtins.insert(alias.to_string(), binding);
            true
        } else {
            false
        };
        path.pop();
        imported
    }

    fn invocation_kind(&self, mac: &syn::Macro) -> Option<BuiltinMacro> {
        let path = mac
            .path
            .segments
            .iter()
            .map(|part| part.ident.clone())
            .collect::<Vec<_>>();
        self.native_macro(&path)
    }

    fn x86_feature(&self, mac: &syn::Macro) -> syn::Result<SynExpr> {
        let args = Self::arguments(mac)?;
        let [SynExpr::Lit(syn::ExprLit {
            lit: Lit::Str(name),
            ..
        })] = args.as_slice()
        else {
            return Err(syn::Error::new(
                mac.span(),
                "is_x86_feature_detected! requires one feature string",
            ));
        };
        let feature = name.value();
        crate::x86_features::X86Feature::named(&feature).ok_or_else(|| {
            syn::Error::new(
                name.span(),
                format!("unknown or unsupported x86 feature '{feature}'"),
            )
        })?;
        let span = mac.span();
        if !matches!(self.target.arch.as_str(), "x86" | "x86_64")
            || self.target.has_baseline_feature(&feature)
        {
            let value = syn::LitBool::new(self.target.has_baseline_feature(&feature), span);
            Ok(syn::parse_quote_spanned!(span=> #value))
        } else {
            Ok(syn::parse_quote_spanned!(span=> is_x86_feature_detected!(#name)))
        }
    }

    fn expand<T>(
        &mut self,
        call: &syn::Macro,
        parse: impl FnOnce(proc_macro2::TokenStream, &mut Self) -> syn::Result<T>,
    ) -> Option<T> {
        if self.depth == 64 {
            self.error(syn::Error::new(
                call.span(),
                "macro expansion exceeded its recursion limit",
            ));
            return None;
        }
        let path = call
            .path
            .segments
            .iter()
            .map(|part| part.ident.clone())
            .collect::<Vec<_>>();
        let definition = self.lookup(&path);
        let builtin = call.path.is_ident("matches");
        if definition.is_none() && !builtin {
            self.error(syn::Error::new(
                call.span(),
                format!(
                    "undefined macro '{}!'",
                    path.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("::")
                ),
            ));
            return None;
        }
        self.depth += 1;
        let tokens = match definition {
            Some((definition, owner)) => {
                definition.expand(call, owner, &mut self.stringify_spacing)
            }
            None => super::patterns::expand_matches(call),
        };
        let result = tokens.and_then(|tokens| parse(tokens, self));
        self.depth -= 1;
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error(error);
                None
            }
        }
    }

    pub fn items(&mut self, items: Vec<Item>) -> Vec<Item> {
        items
            .into_iter()
            .flat_map(|item| self.item(item).into_iter().map(|(item, _)| item))
            .collect()
    }

    pub fn item(&mut self, mut item: Item) -> Vec<(Item, PathBuf)> {
        if item_attrs(&mut item).is_some_and(|attrs| !self.configured(attrs)) {
            return Vec::new();
        }
        match &mut item {
            Item::Fn(function)
                if !self.context.true_idents.contains("test")
                    && function.sig.inputs.is_empty()
                    && function.attrs.iter().any(|attr| {
                        attr.path().is_ident("test") && matches!(attr.meta, syn::Meta::Path(_))
                    }) =>
            {
                Vec::new()
            }
            Item::Macro(mac) if mac.ident.is_some() && mac.mac.path.is_ident("macro_rules") => {
                if let Err(error) = self.declare(mac) {
                    self.error(error);
                }
                Vec::new()
            }
            Item::Macro(mac) if self.builtin(&mac.mac, "include") => self
                .expand_include(&mac.mac, |this, text| {
                    let mut file = syn::parse_file(text)?;
                    Ok(if this.configured(&mut file.attrs) {
                        let mut errors = Vec::new();
                        reject_unsupported_attrs(&file.attrs, &mut errors);
                        this.errors.extend(errors);
                        file.items
                            .into_iter()
                            .flat_map(|item| this.item(item))
                            .collect()
                    } else {
                        Vec::new()
                    })
                })
                .unwrap_or_default(),
            Item::Macro(mac) => self
                .expand(&mac.mac, |tokens, this| {
                    Ok(syn::parse2::<syn::File>(tokens)?
                        .items
                        .into_iter()
                        .flat_map(|item| this.item(item))
                        .collect())
                })
                .unwrap_or_default(),
            Item::Use(import) => {
                if self.import(import) {
                    Vec::new()
                } else {
                    vec![(item, self.source_path.clone())]
                }
            }
            Item::ExternCrate(item) if modules::library_root(&item.ident.to_string()) => {
                let root = &item.ident;
                let visibility = &item.vis;
                let attrs = &item.attrs;
                let name = item.rename.as_ref().map_or(root, |(_, name)| name);
                let imported: syn::ItemUse = syn::parse_quote_spanned!(item.span()=>
                    #(#attrs)* #visibility use ::#root as #name;
                );
                vec![(Item::Use(imported), self.source_path.clone())]
            }
            // The module loader owns module scopes and file discovery.
            Item::Mod(_) => vec![(item, self.source_path.clone())],
            Item::Fn(function)
                if self
                    .selected
                    .is_some_and(|items| !items.iter().any(|name| function.sig.ident == *name)) =>
            {
                vec![(item, self.source_path.clone())]
            }
            Item::Impl(_) if self.selected.is_some() => vec![(item, self.source_path.clone())],
            _ => {
                self.visit_item_mut(&mut item);
                vec![(item, self.source_path.clone())]
            }
        }
    }

    fn expressions(&mut self, values: &mut syn::punctuated::Punctuated<SynExpr, syn::Token![,]>) {
        *values = std::mem::take(values)
            .into_iter()
            .filter_map(|mut expr| {
                if expr_attrs(&mut expr).is_some_and(|attrs| !self.configured(attrs)) {
                    None
                } else {
                    self.visit_expr_mut(&mut expr);
                    Some(expr)
                }
            })
            .collect();
    }

    fn statements(&mut self, statements: Vec<SynStmt>) -> Vec<SynStmt> {
        let mut result = Vec::new();
        for mut stmt in statements {
            let active = match &mut stmt {
                SynStmt::Local(local) => self.configured(&mut local.attrs),
                SynStmt::Expr(expr, _) => {
                    expr_attrs(expr).is_none_or(|attrs| self.configured(attrs))
                }
                SynStmt::Macro(mac) => self.configured(&mut mac.attrs),
                SynStmt::Item(_) => true,
            };
            if !active {
                continue;
            }
            match stmt {
                SynStmt::Item(item) => result.extend(
                    self.item(item)
                        .into_iter()
                        .map(|(item, _)| SynStmt::Item(item)),
                ),
                SynStmt::Macro(mac) if self.builtin(&mac.mac, "include") => {
                    let statements = self.expand_include(&mac.mac, |this, text| {
                        let tokens = text
                            .parse()
                            .map_err(|error| syn::Error::new(mac.span(), error))?;
                        let mut statements = Block::parse_within.parse2(tokens)?;
                        if let Some(SynStmt::Expr(_, semi @ None)) = statements.last_mut() {
                            *semi = mac.semi_token;
                        }
                        Ok(this.statements(statements))
                    });
                    result.extend(statements.into_iter().flatten());
                }
                SynStmt::Macro(mac)
                    if self.argument_macro(&mac.mac)
                        || self.invocation_kind(&mac.mac).is_some()
                        || [
                            "include_str",
                            "include_bytes",
                            "env",
                            "option_env",
                            "concat",
                            "stringify",
                            "cfg",
                            "vec",
                        ]
                        .iter()
                        .any(|name| self.builtin(&mac.mac, name)) =>
                {
                    let mut expr = SynExpr::Macro(syn::ExprMacro {
                        attrs: mac.attrs,
                        mac: mac.mac,
                    });
                    self.visit_expr_mut(&mut expr);
                    result.push(SynStmt::Expr(expr, mac.semi_token));
                }
                SynStmt::Macro(mac) => {
                    let statements = self.expand(&mac.mac, |tokens, this| {
                        let mut statements = Block::parse_within.parse2(tokens)?;
                        // A semicolon on the invocation terminates an expanded tail.
                        if let Some(SynStmt::Expr(_, semi @ None)) = statements.last_mut() {
                            *semi = mac.semi_token;
                        }
                        Ok(this.statements(statements))
                    });
                    result.extend(statements.into_iter().flatten());
                }
                mut stmt => {
                    visit_mut::visit_stmt_mut(self, &mut stmt);
                    result.push(stmt);
                }
            }
        }
        result
    }

    fn function_features(&mut self, attrs: &mut Vec<syn::Attribute>) {
        attrs.retain(|attr| {
            if !attr.path().is_ident("target_feature") {
                return true;
            }
            let mut enabled = false;
            let parsed = attr.parse_nested_meta(|meta| {
                if !meta.path.is_ident("enable") {
                    return Err(meta.error("expected target_feature(enable = \"...\")"));
                }
                let features = meta.value()?.parse::<syn::LitStr>()?;
                if features.value().split(',').any(|feature| {
                    feature.is_empty()
                        || !feature
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
                }) {
                    return Err(meta.error("invalid target feature list"));
                }
                enabled = true;
                Ok(())
            });
            if let Err(error) = parsed {
                self.error(error);
            } else if !enabled {
                self.error(syn::Error::new(
                    attr.span(),
                    "missing target feature enable list",
                ));
            }
            false
        });
    }

    fn argument_macro(&self, mac: &syn::Macro) -> bool {
        [
            "format",
            "format_args",
            "println",
            "eprintln",
            "write",
            "writeln",
            "panic",
            "unreachable",
            "unimplemented",
            "todo",
            "assert",
            "assert_eq",
            "assert_ne",
            "debug_assert",
            "debug_assert_eq",
            "debug_assert_ne",
        ]
        .iter()
        .any(|name| {
            self.builtin(mac, name)
                || (mac.path.segments.len() == 2
                    && matches!(
                        mac.path.segments[0].ident.to_string().as_str(),
                        "std" | "core"
                    )
                    && mac.path.segments[1].ident == *name)
        })
    }

    fn builtin(&self, mac: &syn::Macro, name: &str) -> bool {
        (mac.path.is_ident(name) && self.lookup(&[mac.path.segments[0].ident.clone()]).is_none())
            || (matches!(name, "concat" | "stringify" | "env" | "option_env" | "cfg")
                && mac.path.segments.len() == 2
                && matches!(
                    mac.path.segments[0].ident.to_string().as_str(),
                    "std" | "core"
                )
                && mac.path.segments[1].ident == name)
    }

    fn arguments(mac: &syn::Macro) -> syn::Result<Vec<SynExpr>> {
        Ok(
            syn::punctuated::Punctuated::<SynExpr, syn::Token![,]>::parse_terminated
                .parse2(mac.tokens.clone())?
                .into_iter()
                .collect(),
        )
    }

    fn environment(&self, mac: &syn::Macro, optional: bool) -> syn::Result<Option<syn::LitStr>> {
        let args = Self::arguments(mac)?;
        let literal = |arg: &SynExpr| match arg {
            SynExpr::Lit(syn::ExprLit {
                lit: Lit::Str(value),
                ..
            }) => Some(value.value()),
            _ => None,
        };
        let (key, message) = match args.as_slice() {
            [key] => (literal(key), None),
            [key, message] if !optional => (
                literal(key).filter(|_| literal(message).is_some()),
                literal(message),
            ),
            _ => (None, None),
        };
        let key = key.ok_or_else(|| syn::Error::new(mac.span(), "env! expects a string key and an optional string diagnostic, option_env! expects one string key"))?;
        if let Some(value) = self.environment.get(&key) {
            return Ok(Some(syn::LitStr::new(value, mac.span())));
        }
        if optional {
            return Ok(None);
        }
        let detail = format!("env!: environment variable '{key}' is not defined");
        Err(syn::Error::new(
            mac.span(),
            match message {
                Some(message) => format!("{detail}: {message}"),
                None => detail,
            },
        ))
    }

    fn concat(&mut self, mac: &syn::Macro) -> syn::Result<SynExpr> {
        if self.depth >= 64 {
            return Err(syn::Error::new(
                mac.span(),
                "concat! exceeded its recursion limit",
            ));
        }
        let mut args = syn::punctuated::Punctuated::<SynExpr, syn::Token![,]>::parse_terminated
            .parse2(mac.tokens.clone())?;
        self.depth += 1;
        self.expressions(&mut args);
        self.depth -= 1;
        let pieces = args
            .iter()
            .map(concat_literal)
            .collect::<syn::Result<Vec<_>>>()?;
        let span = mac.span();
        if pieces.iter().all(Option::is_some) {
            let value = pieces.into_iter().flatten().collect::<String>();
            let value = syn::LitStr::new(&value, span);
            Ok(syn::parse_quote_spanned!(span=> #value))
        } else {
            // Named constants resolve after item collection, in the lexical
            // scope where this expression will be lowered.
            Ok(syn::parse_quote_spanned!(span=> concat!(#args)))
        }
    }

    fn include_file(&mut self, mac: &syn::Macro) -> syn::Result<PathBuf> {
        let span = mac.span();
        let name = &mac.path.segments[0].ident;
        let mut args = Self::arguments(mac)?;
        if let [arg] = args.as_mut_slice() {
            self.visit_expr_mut(arg);
        }
        let [SynExpr::Lit(syn::ExprLit {
            lit: Lit::Str(value),
            ..
        })] = args.as_slice()
        else {
            return Err(syn::Error::new(
                span,
                format!("{name}! expects one literal file path"),
            ));
        };
        let path = value.value();
        if path.is_empty() || path.contains('\0') {
            return Err(syn::Error::new(span, format!("{name}! invalid file path")));
        }
        let path = self
            .source_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path);
        let error = |error: &std::io::Error| {
            syn::Error::new(
                span,
                format!("{name}! cannot read {}: {error}", path.display()),
            )
        };
        let canonical = path.canonicalize().map_err(|cause| error(&cause))?;
        if !self.can_read(&canonical) {
            return Err(syn::Error::new(
                span,
                format!(
                    "{name}! path is outside the compiler input roots: {}",
                    path.display()
                ),
            ));
        }
        if !self.includes.contains_key(&canonical) {
            if !canonical.is_file() {
                return Err(syn::Error::new(
                    span,
                    format!("{name}! invalid file path {}", path.display()),
                ));
            }
            self.includes.insert(
                canonical.clone(),
                std::fs::read(&canonical).map_err(|cause| error(&cause))?,
            );
        }
        self.include_aliases.insert(path, canonical.clone());
        Ok(canonical)
    }

    fn expand_include<T>(
        &mut self,
        mac: &syn::Macro,
        parse: impl FnOnce(&mut Self, &str) -> syn::Result<T>,
    ) -> Option<T> {
        let result = (|| {
            if self.depth >= 64 {
                return Err(syn::Error::new(
                    mac.span(),
                    "include! exceeded its recursion limit",
                ));
            }
            let path = self.include_file(mac)?;
            if self.source_path.canonicalize().ok().as_ref() == Some(&path) {
                return Err(syn::Error::new(
                    mac.span(),
                    format!("recursive include! of {}", path.display()),
                ));
            }
            let bytes = &self.includes[&path];
            let text = std::str::from_utf8(bytes)
                .map_err(|cause| {
                    syn::Error::new(mac.span(), format!("include! {}: {cause}", path.display()))
                })?
                .to_owned();
            let previous = std::mem::replace(&mut self.source_path, path.clone());
            self.depth += 1;
            let result = parse(self, &text);
            self.depth -= 1;
            self.source_path = previous;
            result.map_err(|cause| {
                syn::Error::new(mac.span(), format!("include! {}: {cause}", path.display()))
            })
        })();
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error(error);
                None
            }
        }
    }

    fn builtin_expression(&mut self, mac: &syn::Macro) -> Option<syn::Result<SynExpr>> {
        let span = mac.span();
        let result = if self.builtin(mac, "cfg") {
            mac.parse_body()
                .and_then(|predicate| self.predicate(predicate, span))
                .map(|value| {
                    let value = syn::LitBool::new(value, span);
                    syn::parse_quote_spanned!(span=> #value)
                })
        } else if self.builtin(mac, "env") {
            self.environment(mac, false).map(|value| {
                let value = value.unwrap();
                syn::parse_quote_spanned!(span=> #value)
            })
        } else if self.builtin(mac, "option_env") {
            self.environment(mac, true).map(|value| match value {
                Some(value) => syn::parse_quote_spanned!(span=> Some::<&str>(#value)),
                None => syn::parse_quote_spanned!(span=> None::<&str>),
            })
        } else if self.builtin(mac, "concat") {
            self.concat(mac)
        } else if self.builtin(mac, "stringify") {
            let value = syn::LitStr::new(&self.stringify_spacing.render(mac.tokens.clone()), span);
            Ok(syn::parse_quote_spanned!(span=> #value))
        } else if self.builtin(mac, "include_str") || self.builtin(mac, "include_bytes") {
            self.include_file(mac).and_then(|path| {
                let bytes = &self.includes[&path];
                let lit = if mac.path.is_ident("include_bytes") {
                    Lit::ByteStr(syn::LitByteStr::new(bytes, span))
                } else {
                    let value = std::str::from_utf8(bytes).map_err(|cause| {
                        syn::Error::new(span, format!("include_str! {}: {cause}", path.display()))
                    })?;
                    Lit::Str(syn::LitStr::new(value, span))
                };
                Ok(SynExpr::Lit(syn::ExprLit {
                    attrs: Vec::new(),
                    lit,
                }))
            })
        } else {
            return None;
        };
        Some(result)
    }
}

pub(super) fn concat_literal(expr: &SynExpr) -> syn::Result<Option<String>> {
    let value = match expr {
        SynExpr::Paren(expr) => return concat_literal(&expr.expr),
        SynExpr::Group(expr) => return concat_literal(&expr.expr),
        SynExpr::Lit(expr) => match &expr.lit {
            Lit::Str(value) => value.value(),
            Lit::Int(value) => value.base10_digits().into(),
            Lit::Float(value) => value.base10_digits().into(),
            Lit::Bool(value) => value.value.to_string(),
            Lit::Char(value) => value.value().to_string(),
            _ => return Err(syn::Error::new(expr.span(), "unsupported concat! literal")),
        },
        SynExpr::Unary(expr) if matches!(expr.op, syn::UnOp::Neg(_)) => {
            let SynExpr::Lit(literal) = expr.expr.as_ref() else {
                return Ok(None);
            };
            let digits = match &literal.lit {
                Lit::Int(value) => value.base10_digits(),
                Lit::Float(value) => value.base10_digits(),
                _ => return Ok(None),
            };
            format!("-{digits}")
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

impl VisitMut for Preprocessor<'_> {
    fn visit_block_mut(&mut self, block: &mut Block) {
        let scope = self.save_scope();
        block.stmts = self.statements(std::mem::take(&mut block.stmts));
        self.restore_scope(scope);
    }

    fn visit_item_fn_mut(&mut self, function: &mut ItemFn) {
        self.function_features(&mut function.attrs);
        visit_mut::visit_item_fn_mut(self, function);
    }

    fn visit_impl_item_fn_mut(&mut self, function: &mut syn::ImplItemFn) {
        self.function_features(&mut function.attrs);
        visit_mut::visit_impl_item_fn_mut(self, function);
    }

    fn visit_trait_item_fn_mut(&mut self, function: &mut syn::TraitItemFn) {
        if function.sig.unsafety.is_some() {
            self.function_features(&mut function.attrs);
        }
        visit_mut::visit_trait_item_fn_mut(self, function);
    }

    fn visit_expr_mut(&mut self, expr: &mut SynExpr) {
        if expr_attrs(expr).is_some_and(|attrs| !self.configured(attrs)) {
            self.error(syn::Error::new(
                expr.span(),
                "cfg removes a required expression",
            ));
            return;
        }
        if let SynExpr::Macro(mac) = expr {
            if let Some(kind) = self.invocation_kind(&mac.mac) {
                let result = match kind {
                    BuiltinMacro::X86Feature => self.x86_feature(&mac.mac),
                    BuiltinMacro::Try | BuiltinMacro::AddressOf { .. } => {
                        let span = mac.span();
                        Self::arguments(&mac.mac).and_then(|args| {
                            let [arg] = args.as_slice() else {
                                return Err(syn::Error::new(span, "expected one macro argument"));
                            };
                            let mut arg = arg.clone();
                            self.visit_expr_mut(&mut arg);
                            Ok(match kind {
                                BuiltinMacro::Try => {
                                    syn::parse_quote_spanned!(span=> __laminaria_try!(#arg))
                                }
                                BuiltinMacro::AddressOf { mutable: true } => {
                                    syn::parse_quote_spanned!(span=> &raw mut #arg)
                                }
                                BuiltinMacro::AddressOf { mutable: false } => {
                                    syn::parse_quote_spanned!(span=> &raw const #arg)
                                }
                                _ => unreachable!(),
                            })
                        })
                    }
                    BuiltinMacro::Logging(logging) => {
                        logging.expand(&mac.mac).map(|mut expanded| {
                            self.visit_expr_mut(&mut expanded);
                            expanded
                        })
                    }
                };
                match result {
                    Ok(expanded) => *expr = expanded,
                    Err(error) => self.error(error),
                }
                return;
            }
            if self.builtin(&mac.mac, "include") {
                if let Some(expanded) = self.expand_include(&mac.mac, |this, text| {
                    let mut inner = syn::parse_str(text)?;
                    this.visit_expr_mut(&mut inner);
                    Ok(inner)
                }) {
                    *expr = expanded;
                }
                return;
            }
            if let Some(result) = self.builtin_expression(&mac.mac) {
                match result {
                    Ok(expanded) => *expr = expanded,
                    Err(error) => self.error(error),
                }
                return;
            }
            if self.builtin(&mac.mac, "vec") {
                match collections::vec_arguments(&mac.mac) {
                    Ok(mut arguments) => {
                        self.visit_expr_mut(&mut arguments);
                        mac.mac.tokens = match arguments {
                            SynExpr::Array(array) => array.elems.into_token_stream(),
                            SynExpr::Repeat(repeat) => {
                                let syn::ExprRepeat { expr, len, .. } = repeat;
                                quote::quote!(#expr; #len)
                            }
                            _ => unreachable!("vector arguments parse as array syntax"),
                        };
                    }
                    Err(error) => self.error(error),
                }
                return;
            }
            if self.argument_macro(&mac.mac) {
                match syn::punctuated::Punctuated::<SynExpr, syn::Token![,]>::parse_terminated
                    .parse2(mac.mac.tokens.clone())
                {
                    Ok(mut args) => {
                        self.expressions(&mut args);
                        mac.mac.tokens = args.into_token_stream();
                        mac.mac.path = mac.mac.path.segments.last().unwrap().ident.clone().into();
                        // Carry the target's cfg into lowering without using the
                        // profile that built the frontend itself.
                        if !self.context.true_idents.contains("debug_assertions")
                            && ["debug_assert", "debug_assert_eq", "debug_assert_ne"]
                                .iter()
                                .any(|name| mac.mac.path.is_ident(name))
                        {
                            let inner = expr.clone();
                            *expr =
                                syn::parse_quote_spanned!(inner.span()=> if false { (#inner); });
                        }
                    }
                    Err(error) => self.error(error),
                }
                return;
            }
            if let Some(expanded) = self.expand(&mac.mac, |tokens, this| {
                let mut inner = syn::parse2(tokens)?;
                this.visit_expr_mut(&mut inner);
                Ok(inner)
            }) {
                *expr = expanded;
            }
        } else {
            visit_mut::visit_expr_mut(self, expr);
        }
    }

    fn visit_expr_call_mut(&mut self, call: &mut syn::ExprCall) {
        self.visit_expr_mut(&mut call.func);
        self.expressions(&mut call.args);
    }

    fn visit_expr_method_call_mut(&mut self, call: &mut syn::ExprMethodCall) {
        self.visit_expr_mut(&mut call.receiver);
        if let Some(turbofish) = &mut call.turbofish {
            self.visit_angle_bracketed_generic_arguments_mut(turbofish);
        }
        self.expressions(&mut call.args);
    }

    fn visit_expr_array_mut(&mut self, array: &mut syn::ExprArray) {
        self.expressions(&mut array.elems);
    }

    fn visit_expr_tuple_mut(&mut self, tuple: &mut syn::ExprTuple) {
        self.expressions(&mut tuple.elems);
    }

    fn visit_expr_struct_mut(&mut self, expr: &mut syn::ExprStruct) {
        expr.fields = std::mem::take(&mut expr.fields)
            .into_iter()
            .filter_map(|mut field| {
                if !self.configured(&mut field.attrs) {
                    return None;
                }
                visit_mut::visit_field_value_mut(self, &mut field);
                Some(field)
            })
            .collect();
        if let Some(rest) = &mut expr.rest {
            self.visit_expr_mut(rest);
        }
    }

    fn visit_expr_match_mut(&mut self, expr: &mut syn::ExprMatch) {
        self.visit_expr_mut(&mut expr.expr);
        expr.arms.retain_mut(|arm| {
            if !self.configured(&mut arm.attrs) {
                return false;
            }
            visit_mut::visit_arm_mut(self, arm);
            true
        });
    }

    fn visit_fields_named_mut(&mut self, fields: &mut syn::FieldsNamed) {
        fields.named = self.fields(std::mem::take(&mut fields.named));
    }

    fn visit_fields_unnamed_mut(&mut self, fields: &mut syn::FieldsUnnamed) {
        fields.unnamed = self.fields(std::mem::take(&mut fields.unnamed));
    }

    fn visit_item_enum_mut(&mut self, item: &mut syn::ItemEnum) {
        item.variants = std::mem::take(&mut item.variants)
            .into_iter()
            .filter_map(|mut variant| {
                if !self.configured(&mut variant.attrs) {
                    return None;
                }
                Some(variant)
            })
            .collect();
        visit_mut::visit_item_enum_mut(self, item);
    }

    fn visit_item_impl_mut(&mut self, item: &mut syn::ItemImpl) {
        item.items.retain_mut(|member| {
            let attrs = match member {
                syn::ImplItem::Fn(fun) => &mut fun.attrs,
                syn::ImplItem::Const(item) => &mut item.attrs,
                syn::ImplItem::Type(item) => &mut item.attrs,
                syn::ImplItem::Macro(item) => &mut item.attrs,
                _ => return true,
            };
            self.configured(attrs)
        });
        visit_mut::visit_item_impl_mut(self, item);
    }

    // The owned reference representation carries mutability and referent
    // type. Lifetime annotations do not contribute to its identity.
    fn visit_generics_mut(&mut self, generics: &mut syn::Generics) {
        generics.params = std::mem::take(&mut generics.params)
            .into_iter()
            .filter(|parameter| !matches!(parameter, syn::GenericParam::Lifetime(_)))
            .collect();
        for parameter in generics.type_params_mut() {
            erase_lifetime_bounds(&mut parameter.bounds);
        }
        if let Some(clause) = &mut generics.where_clause {
            clause.predicates = std::mem::take(&mut clause.predicates)
                .into_iter()
                .filter_map(|mut predicate| {
                    if let syn::WherePredicate::Type(ty) = &mut predicate {
                        erase_lifetime_bounds(&mut ty.bounds);
                        if !ty.bounds.is_empty() {
                            return Some(predicate);
                        }
                    }
                    None
                })
                .collect();
            if clause.predicates.is_empty() {
                generics.where_clause = None;
            }
        }
        visit_mut::visit_generics_mut(self, generics);
    }

    fn visit_item_trait_mut(&mut self, item: &mut syn::ItemTrait) {
        erase_lifetime_bounds(&mut item.supertraits);
        visit_mut::visit_item_trait_mut(self, item);
    }

    fn visit_angle_bracketed_generic_arguments_mut(
        &mut self,
        arguments: &mut syn::AngleBracketedGenericArguments,
    ) {
        arguments.args = std::mem::take(&mut arguments.args)
            .into_iter()
            .filter(|argument| !matches!(argument, syn::GenericArgument::Lifetime(_)))
            .collect();
        visit_mut::visit_angle_bracketed_generic_arguments_mut(self, arguments);
    }

    fn visit_path_segment_mut(&mut self, segment: &mut syn::PathSegment) {
        visit_mut::visit_path_segment_mut(self, segment);
        if matches!(&segment.arguments, syn::PathArguments::AngleBracketed(args) if args.args.is_empty())
        {
            segment.arguments = syn::PathArguments::None;
        }
    }

    fn visit_type_reference_mut(&mut self, reference: &mut syn::TypeReference) {
        reference.lifetime = None;
        visit_mut::visit_type_reference_mut(self, reference);
    }

    fn visit_receiver_mut(&mut self, receiver: &mut syn::Receiver) {
        if let Some((_, lifetime)) = &mut receiver.reference {
            *lifetime = None;
        }
        visit_mut::visit_receiver_mut(self, receiver);
    }

    fn visit_type_mut(&mut self, ty: &mut Type) {
        if let Type::Macro(mac) = ty {
            if let Some(expanded) = self.expand(&mac.mac, |tokens, this| {
                let mut inner = syn::parse2(tokens)?;
                this.visit_type_mut(&mut inner);
                Ok(inner)
            }) {
                *ty = expanded;
            }
        } else {
            visit_mut::visit_type_mut(self, ty);
        }
    }
}

fn erase_lifetime_bounds(
    bounds: &mut syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>,
) {
    *bounds = std::mem::take(bounds)
        .into_iter()
        .filter(|bound| !matches!(bound, syn::TypeParamBound::Lifetime(_)))
        .collect();
}

impl Preprocessor<'_> {
    fn fields(
        &mut self,
        fields: syn::punctuated::Punctuated<syn::Field, syn::Token![,]>,
    ) -> syn::punctuated::Punctuated<syn::Field, syn::Token![,]> {
        fields
            .into_iter()
            .filter_map(|mut field| {
                if !self.configured(&mut field.attrs) {
                    return None;
                }
                visit_mut::visit_field_mut(self, &mut field);
                Some(field)
            })
            .collect()
    }
}

fn item_attrs(item: &mut Item) -> Option<&mut Vec<syn::Attribute>> {
    Some(match item {
        Item::Const(x) => &mut x.attrs,
        Item::Enum(x) => &mut x.attrs,
        Item::ExternCrate(x) => &mut x.attrs,
        Item::Fn(x) => &mut x.attrs,
        Item::ForeignMod(x) => &mut x.attrs,
        Item::Impl(x) => &mut x.attrs,
        Item::Macro(x) => &mut x.attrs,
        Item::Mod(x) => &mut x.attrs,
        Item::Static(x) => &mut x.attrs,
        Item::Struct(x) => &mut x.attrs,
        Item::Trait(x) => &mut x.attrs,
        Item::TraitAlias(x) => &mut x.attrs,
        Item::Type(x) => &mut x.attrs,
        Item::Union(x) => &mut x.attrs,
        Item::Use(x) => &mut x.attrs,
        _ => return None,
    })
}

fn expr_attrs(expr: &mut SynExpr) -> Option<&mut Vec<syn::Attribute>> {
    Some(match expr {
        SynExpr::Array(x) => &mut x.attrs,
        SynExpr::Assign(x) => &mut x.attrs,
        SynExpr::Async(x) => &mut x.attrs,
        SynExpr::Await(x) => &mut x.attrs,
        SynExpr::Binary(x) => &mut x.attrs,
        SynExpr::Block(x) => &mut x.attrs,
        SynExpr::Break(x) => &mut x.attrs,
        SynExpr::Call(x) => &mut x.attrs,
        SynExpr::Cast(x) => &mut x.attrs,
        SynExpr::Closure(x) => &mut x.attrs,
        SynExpr::Const(x) => &mut x.attrs,
        SynExpr::Continue(x) => &mut x.attrs,
        SynExpr::Field(x) => &mut x.attrs,
        SynExpr::ForLoop(x) => &mut x.attrs,
        SynExpr::Group(x) => &mut x.attrs,
        SynExpr::If(x) => &mut x.attrs,
        SynExpr::Index(x) => &mut x.attrs,
        SynExpr::Infer(x) => &mut x.attrs,
        SynExpr::Let(x) => &mut x.attrs,
        SynExpr::Lit(x) => &mut x.attrs,
        SynExpr::Loop(x) => &mut x.attrs,
        SynExpr::Macro(x) => &mut x.attrs,
        SynExpr::Match(x) => &mut x.attrs,
        SynExpr::MethodCall(x) => &mut x.attrs,
        SynExpr::Paren(x) => &mut x.attrs,
        SynExpr::Path(x) => &mut x.attrs,
        SynExpr::Range(x) => &mut x.attrs,
        SynExpr::RawAddr(x) => &mut x.attrs,
        SynExpr::Reference(x) => &mut x.attrs,
        SynExpr::Repeat(x) => &mut x.attrs,
        SynExpr::Return(x) => &mut x.attrs,
        SynExpr::Struct(x) => &mut x.attrs,
        SynExpr::Try(x) => &mut x.attrs,
        SynExpr::TryBlock(x) => &mut x.attrs,
        SynExpr::Tuple(x) => &mut x.attrs,
        SynExpr::Unary(x) => &mut x.attrs,
        SynExpr::Unsafe(x) => &mut x.attrs,
        SynExpr::While(x) => &mut x.attrs,
        SynExpr::Yield(x) => &mut x.attrs,
        _ => return None,
    })
}

// These annotations do not change lowering in the supported language subset.
pub(super) fn accepted_metadata(attr: &syn::Attribute) -> bool {
    if attr.path().segments.len() == 2 && attr.path().segments[0].ident == "diagnostic" {
        return match attr.path().segments[1].ident.to_string().as_str() {
            "do_not_recommend" => matches!(attr.meta, syn::Meta::Path(_)),
            "on_unimplemented" => matches!(attr.meta, syn::Meta::List(_)),
            _ => false,
        };
    }
    if attr.path().segments.len() == 2
        && attr.path().segments[0].ident == "clippy"
        && attr.path().segments[1].ident == "format_args"
    {
        return matches!(attr.meta, syn::Meta::Path(_));
    }
    if attr.path().is_ident("no_std") {
        return matches!(attr.style, syn::AttrStyle::Inner(_))
            && matches!(attr.meta, syn::Meta::Path(_));
    }
    if let Some(accepted) = symbol_metadata(&attr.meta) {
        return accepted;
    }
    if attr.path().is_ident("unsafe") {
        return attr
            .parse_args::<syn::Meta>()
            .is_ok_and(|meta| symbol_metadata(&meta) == Some(true));
    }
    attr.path().get_ident().is_some_and(|name| {
        matches!(
            name.to_string().as_str(),
            "allow"
                | "warn"
                | "deny"
                | "forbid"
                | "expect"
                | "inline"
                | "must_use"
                | "non_exhaustive"
                | "cold"
                | "track_caller"
                | "automatically_derived"
                | "macro_use"
                | "deprecated"
                | "repr"
                | "doc"
        )
    })
}

fn symbol_metadata(meta: &syn::Meta) -> Option<bool> {
    if meta.path().is_ident("no_mangle") {
        Some(matches!(meta, syn::Meta::Path(_)))
    } else if meta.path().is_ident("export_name") {
        Some(
            matches!(meta, syn::Meta::NameValue(value) if matches!(&value.value, SynExpr::Lit(lit) if matches!(lit.lit, Lit::Str(_)))),
        )
    } else {
        None
    }
}
