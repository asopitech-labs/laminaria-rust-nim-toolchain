use super::*;
use crate::cfg_predicate::{combined_cfg_predicate, CfgContext, CfgPredicate, RustTarget};
use macros::Definition;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use syn::parse::Parser;
use syn::visit_mut::{self, VisitMut};

/// Feature activation for a single source unit. A disk binary is built with
/// `test` off. Other frontend clients may configure test and target builds.
#[derive(Debug, Clone)]
pub struct RustConfiguration {
    pub target_os: String,
    pub features: BTreeSet<String>,
    pub test: bool,
}

impl RustConfiguration {
    pub fn for_target(target: &str) -> Self {
        Self {
            target_os: RustTarget::for_target(target).os,
            features: BTreeSet::new(),
            test: false,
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
        CfgContext {
            true_idents,
            active_features: self.features.clone(),
        }
    }

    /// Match a manifest target condition with the same predicates as source cfg.
    pub fn matches_host_cfg(input: &str) -> Result<bool, String> {
        let target = RustTarget::host();
        CfgPredicate::parse(input)
            .map_err(|error| error.to_string())?
            .evaluate_rust(&Self::host().context(&target), &target, true)
    }
}

pub(super) type Exports = BTreeMap<String, Definition>;

#[derive(Clone, Default)]
pub(super) struct Scope {
    local: BTreeMap<String, (Definition, syn::Ident)>,
}

pub(super) struct Preprocessor<'a> {
    context: CfgContext,
    target: RustTarget,
    aliases: &'a [(&'a str, &'a str)],
    dependencies: &'a BTreeMap<String, Exports>,
    pub exports: Exports,
    selected: Option<&'a [&'a str]>,
    scope: Scope,
    depth: usize,
    errors: Vec<LoweringError>,
    source_path: PathBuf,
    includes: BTreeMap<PathBuf, Vec<u8>>,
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
        Self {
            context: configuration.context(&target),
            target,
            aliases,
            dependencies,
            exports: Exports::new(),
            selected: None,
            scope: Scope::default(),
            depth: 0,
            errors: Vec::new(),
            source_path: PathBuf::new(),
            includes: BTreeMap::new(),
        }
    }

    pub fn set_source_path(&mut self, path: &Path) {
        self.source_path = path.to_owned();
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
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("cfg")) {
            let result = combined_cfg_predicate(std::slice::from_ref(attr)).and_then(|predicate| {
                predicate
                    .unwrap()
                    .evaluate_rust(&self.context, &self.target, false)
                    .map_err(|error| syn::Error::new(attr.span(), error))
            });
            match result {
                Ok(value) => active &= value,
                Err(error) => {
                    self.error(error);
                    active = false;
                }
            }
        }
        attrs.retain(|attr| !attr.path().is_ident("cfg"));
        active
    }

    pub fn save_scope(&self) -> Scope {
        self.scope.clone()
    }

    pub fn restore_scope(&mut self, scope: Scope) {
        self.scope = scope;
    }

    fn declare(&mut self, item: &syn::ItemMacro) -> syn::Result<()> {
        let name = item.ident.as_ref().unwrap().to_string();
        let definition = syn::parse2::<Definition>(item.mac.tokens.clone())?;
        let mut exported = false;
        for attr in &item.attrs {
            if attr.path().is_ident("macro_export") && matches!(attr.meta, syn::Meta::Path(_)) {
                exported = true;
            } else if !attr.path().is_ident("doc") {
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
        self.scope
            .local
            .insert(name, (definition, syn::Ident::new("crate", item.span())));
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

    fn import(&mut self, item: &syn::ItemUse) -> bool {
        if !matches!(item.vis, syn::Visibility::Inherited) || !item.attrs.is_empty() {
            return false;
        }
        let syn::UseTree::Path(path) = &item.tree else {
            return false;
        };
        let (name, alias) = match path.tree.as_ref() {
            syn::UseTree::Name(name) => (&name.ident, &name.ident),
            syn::UseTree::Rename(rename) => (&rename.ident, &rename.rename),
            _ => return false,
        };
        let Some(binding) = self.lookup(&[path.ident.clone(), name.clone()]) else {
            return false;
        };
        self.scope.local.insert(alias.to_string(), binding);
        true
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
            Some((definition, owner)) => definition.expand(call, owner),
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
        items.into_iter().flat_map(|item| self.item(item)).collect()
    }

    pub fn item(&mut self, mut item: Item) -> Vec<Item> {
        if item_attrs(&mut item).is_some_and(|attrs| !self.configured(attrs)) {
            return Vec::new();
        }
        match &mut item {
            Item::Macro(mac) if mac.ident.is_some() && mac.mac.path.is_ident("macro_rules") => {
                if let Err(error) = self.declare(mac) {
                    self.error(error);
                }
                Vec::new()
            }
            Item::Macro(mac) => self
                .expand(&mac.mac, |tokens, this| {
                    Ok(this.items(syn::parse2::<syn::File>(tokens)?.items))
                })
                .unwrap_or_default(),
            Item::Use(item) if self.import(item) => Vec::new(),
            // The module loader owns module scopes and file discovery.
            Item::Mod(_) => vec![item],
            Item::Fn(function)
                if self
                    .selected
                    .is_some_and(|items| !items.iter().any(|name| function.sig.ident == *name)) =>
            {
                vec![item]
            }
            Item::Impl(_) if self.selected.is_some() => vec![item],
            _ => {
                self.visit_item_mut(&mut item);
                vec![item]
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
                    expr_attrs(expr).map_or(true, |attrs| self.configured(attrs))
                }
                SynStmt::Macro(mac) => self.configured(&mut mac.attrs),
                SynStmt::Item(_) => true,
            };
            if !active {
                continue;
            }
            match stmt {
                SynStmt::Item(item) => {
                    result.extend(self.item(item).into_iter().map(SynStmt::Item))
                }
                SynStmt::Macro(mac)
                    if self.builtin_format(&mac.mac) || self.builtin_include(&mac.mac) =>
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

    fn builtin_format(&self, mac: &syn::Macro) -> bool {
        mac.path.is_ident("format") && self.lookup(&[mac.path.segments[0].ident.clone()]).is_none()
    }

    fn builtin_include(&self, mac: &syn::Macro) -> bool {
        (mac.path.is_ident("include_str") || mac.path.is_ident("include_bytes"))
            && self.lookup(&[mac.path.segments[0].ident.clone()]).is_none()
    }

    fn include(&mut self, mac: &syn::Macro) -> syn::Result<Lit> {
        let span = mac.span();
        let name = &mac.path.segments[0].ident;
        let args = syn::punctuated::Punctuated::<syn::LitStr, syn::Token![,]>::parse_terminated
            .parse2(mac.tokens.clone())
            .map_err(|_| syn::Error::new(span, format!("{name}! expects one literal file path")))?;
        let arg = args
            .first()
            .filter(|_| args.len() == 1 && !args[0].value().is_empty())
            .ok_or_else(|| {
                syn::Error::new(span, format!("{name}! expects one literal file path"))
            })?;
        let path = self
            .source_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(arg.value());
        let error = |error: &dyn std::fmt::Display| {
            syn::Error::new(
                span,
                format!("{name}! cannot read {}: {error}", path.display()),
            )
        };
        let canonical = path.canonicalize().map_err(|cause| error(&cause))?;
        let bytes = match self.includes.entry(canonical) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(std::fs::read(&path).map_err(|cause| error(&cause))?)
            }
        };
        if name == "include_bytes" {
            Ok(Lit::ByteStr(syn::LitByteStr::new(bytes, span)))
        } else {
            let value = std::str::from_utf8(bytes).map_err(|cause| error(&cause))?;
            Ok(Lit::Str(syn::LitStr::new(value, span)))
        }
    }
}

impl VisitMut for Preprocessor<'_> {
    fn visit_block_mut(&mut self, block: &mut Block) {
        let scope = self.save_scope();
        block.stmts = self.statements(std::mem::take(&mut block.stmts));
        self.restore_scope(scope);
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
            if self.builtin_include(&mac.mac) {
                match self.include(&mac.mac) {
                    Ok(lit) => {
                        *expr = SynExpr::Lit(syn::ExprLit {
                            attrs: std::mem::take(&mut mac.attrs),
                            lit,
                        })
                    }
                    Err(error) => self.error(error),
                }
                return;
            }
            if self.builtin_format(&mac.mac) {
                match syn::punctuated::Punctuated::<SynExpr, syn::Token![,]>::parse_terminated
                    .parse2(mac.mac.tokens.clone())
                {
                    Ok(mut args) => {
                        self.expressions(&mut args);
                        mac.mac.tokens = args.into_token_stream();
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
    attr.path().get_ident().is_some_and(|name| {
        matches!(
            name.to_string().as_str(),
            "allow"
                | "warn"
                | "deny"
                | "expect"
                | "inline"
                | "must_use"
                | "non_exhaustive"
                | "cold"
                | "track_caller"
                | "repr"
                | "doc"
        )
    })
}
