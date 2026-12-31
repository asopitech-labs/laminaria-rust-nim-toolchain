//! Shared parsing for the foreign-discovery and owned Rust cfg predicates.
//!
//! Discovery evaluates its caller's identifiers and features. The owned
//! frontend and manifest resolver share an explicit target vocabulary.

use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{LitStr, Token};

use std::collections::{BTreeMap, BTreeSet};

/// A parsed `#[cfg(...)]` predicate tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CfgPredicate {
    /// A bare identifier, e.g. `unix`.
    Ident(String),
    /// A `key = "value"` pair, e.g. `feature = "use_nim_double"`.
    KeyValue(String, String),
    All(Vec<CfgPredicate>),
    Any(Vec<CfgPredicate>),
    Not(Box<CfgPredicate>),
}

impl Parse for CfgPredicate {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let ident: syn::Ident = input.parse()?;
        let name = ident.to_string();
        if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            let lit: LitStr = input.parse()?;
            return Ok(CfgPredicate::KeyValue(name, lit.value()));
        }
        if input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in input);
            let items: Vec<CfgPredicate> =
                Punctuated::<CfgPredicate, Token![,]>::parse_terminated(&content)?
                    .into_iter()
                    .collect();
            return match name.as_str() {
                "all" => Ok(CfgPredicate::All(items)),
                "any" => Ok(CfgPredicate::Any(items)),
                "not" => {
                    let mut it = items.into_iter();
                    let inner = it.next().ok_or_else(|| {
                        syn::Error::new(
                            ident.span(),
                            "cfg(not(...)) requires exactly one predicate",
                        )
                    })?;
                    if it.next().is_some() {
                        return Err(syn::Error::new(
                            ident.span(),
                            "cfg(not(...)) requires exactly one predicate",
                        ));
                    }
                    Ok(CfgPredicate::Not(Box::new(inner)))
                }
                other => Err(syn::Error::new(
                    ident.span(),
                    format!(
                        "unsupported cfg combinator '{other}' (only all/any/not are supported)"
                    ),
                )),
            };
        }
        Ok(CfgPredicate::Ident(name))
    }
}

/// Activation facts resolved from the target, the manifest and build-script cfg directives.
#[derive(Debug, Clone, Default)]
pub struct CfgContext {
    pub true_idents: BTreeSet<String>,
    pub active_features: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RustCustomCfg {
    active: BTreeMap<String, BTreeSet<Option<String>>>,
    expected: BTreeMap<String, Option<BTreeSet<Option<String>>>>,
}

impl RustCustomCfg {
    pub fn activate(&mut self, input: &str) -> syn::Result<()> {
        let (key, value) = match CfgPredicate::parse(input)? {
            CfgPredicate::Ident(key) => (key, None),
            CfgPredicate::KeyValue(key, value) => (key, Some(value)),
            _ => {
                return Err(syn::Error::new(
                    proc_macro2::Span::call_site(),
                    "expected a cfg name or key-value pair",
                ))
            }
        };
        self.active.entry(key).or_default().insert(value);
        Ok(())
    }

    pub fn expect(&mut self, input: &str) -> syn::Result<()> {
        use syn::parse::Parser;

        let parse = |input: ParseStream| {
            let cfg: syn::Ident = input.parse()?;
            if cfg != "cfg" {
                return Err(syn::Error::new(cfg.span(), "expected cfg(...)"));
            }
            let content;
            syn::parenthesized!(content in input);
            let mut names = Vec::new();
            let mut values = Some(BTreeSet::from([None]));
            while !content.is_empty() {
                let name: syn::Ident = content.parse()?;
                if content.peek(syn::token::Paren) {
                    let args;
                    syn::parenthesized!(args in content);
                    if name == "any" && names.is_empty() && args.is_empty() && content.is_empty() {
                        break;
                    }
                    if name != "values" || names.is_empty() {
                        return Err(syn::Error::new(
                            name.span(),
                            "expected cfg names followed by values(...)",
                        ));
                    }
                    let mut declared = BTreeSet::new();
                    let mut any = false;
                    while !args.is_empty() {
                        if args.peek(LitStr) {
                            declared.insert(Some(args.parse::<LitStr>()?.value()));
                        } else {
                            let kind: syn::Ident = args.parse()?;
                            let empty;
                            syn::parenthesized!(empty in args);
                            if !empty.is_empty()
                                || !matches!(kind.to_string().as_str(), "none" | "any")
                            {
                                return Err(syn::Error::new(
                                    kind.span(),
                                    "expected a string, none() or any()",
                                ));
                            }
                            any |= kind == "any";
                            if kind == "none" {
                                declared.insert(None);
                            }
                        }
                        if !args.is_empty() {
                            args.parse::<Token![,]>()?;
                        }
                    }
                    values = (!any).then_some(declared);
                    if !content.is_empty() {
                        content.parse::<Token![,]>()?;
                    }
                    if !content.is_empty() {
                        return Err(content.error("values(...) must be the last cfg argument"));
                    }
                    break;
                }
                names.push(name.to_string());
                if !content.is_empty() {
                    content.parse::<Token![,]>()?;
                }
            }
            for name in names {
                let expected = self.expected.entry(name).or_insert_with(|| values.clone());
                match (&mut *expected, &values) {
                    (Some(expected), Some(values)) => expected.extend(values.iter().cloned()),
                    (_, None) => *expected = None,
                    (None, Some(_)) => (),
                }
            }
            Ok(())
        };
        parse.parse_str(input)
    }

    fn evaluate(&self, name: &str, value: Option<String>) -> Result<bool, String> {
        if let Some(Some(expected)) = self.expected.get(name) {
            if !expected.contains(&value) {
                return Err(format!("unexpected cfg value for '{name}': {value:?}"));
            }
        }
        Ok(self
            .active
            .get(name)
            .is_some_and(|active| active.contains(&value)))
    }
}

impl CfgPredicate {
    /// Parse the condition inside a manifest's `cfg(...)` target selector.
    pub fn parse(input: &str) -> syn::Result<Self> {
        syn::parse_str(input)
    }

    /// Evaluate the owned Rust frontend's declared vocabulary. Validate every
    /// operand, including operands whose truth value cannot affect the result.
    pub(crate) fn evaluate_rust(
        &self,
        ctx: &CfgContext,
        custom: &RustCustomCfg,
        target: &RustTarget,
        manifest: bool,
    ) -> Result<bool, String> {
        match self {
            Self::Ident(name)
                if matches!(
                    name.as_str(),
                    "unix" | "windows" | "test" | "debug_assertions"
                ) =>
            {
                Ok(ctx.true_idents.contains(name))
            }
            Self::KeyValue(key, value) if key == "feature" => {
                Ok(ctx.active_features.contains(value))
            }
            Self::KeyValue(key, value) if key == "target_feature" => {
                Ok(target.has_baseline_feature(value))
            }
            Self::KeyValue(key, value) if key == "target_has_atomic" => {
                Ok(target.atomic_widths().contains(&value.as_str()))
            }
            Self::KeyValue(key, value) if key == "target_os" => Ok(value == &target.os),
            Self::KeyValue(key, value) if key == "target_arch" => Ok(value == &target.arch),
            Self::KeyValue(key, value) if key == "target_endian" => Ok(value == target.endian),
            Self::KeyValue(key, value) if key == "target_pointer_width" => {
                Ok(value == target.pointer_width)
            }
            Self::KeyValue(key, value) if key == "target_family" => Ok(value == target.family),
            Self::KeyValue(key, value) if key == "target_env" => Ok(value == target.environment),
            Self::KeyValue(key, value) if key == "target_vendor" => Ok(value == target.vendor),
            Self::All(items) | Self::Any(items) => {
                let all = matches!(self, Self::All(_));
                let mut result = all;
                for item in items {
                    let value = item.evaluate_rust(ctx, custom, target, manifest)?;
                    result = if all {
                        result && value
                    } else {
                        result || value
                    };
                }
                Ok(result)
            }
            Self::Not(item) => Ok(!item.evaluate_rust(ctx, custom, target, manifest)?),
            // Manifest selectors test the host's declared cfg set. Custom
            // cfgs that were never supplied have no activation there.
            _ if manifest => Ok(false),
            Self::Ident(key) => custom.evaluate(key, None),
            Self::KeyValue(key, value) => custom.evaluate(key, Some(value.clone())),
        }
    }

    pub fn evaluate(&self, ctx: &CfgContext) -> bool {
        match self {
            CfgPredicate::Ident(name) => ctx.true_idents.contains(name),
            CfgPredicate::KeyValue(key, value) => {
                key == "feature" && ctx.active_features.contains(value)
            }
            CfgPredicate::All(items) => items.iter().all(|p| p.evaluate(ctx)),
            CfgPredicate::Any(items) => items.iter().any(|p| p.evaluate(ctx)),
            CfgPredicate::Not(inner) => !inner.evaluate(ctx),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RustTarget {
    pub os: String,
    pub arch: String,
    pub endian: &'static str,
    pub pointer_width: &'static str,
    pub family: &'static str,
    environment: &'static str,
    vendor: &'static str,
}

// Serde's older branch avoids the CStr/CString re-exports stabilized in 1.64.
// The owned library can resolve their names but cannot lower their values yet.
const UNSUPPORTED_CORE_FFI_MINOR: u8 = 64;
pub(crate) const BUILD_SCRIPT_RUST_RELEASE: (u8, u8, u8) = (1, UNSUPPORTED_CORE_FFI_MINOR - 1, 0);
const TARGET_HAS_ATOMIC_SINCE: (u8, u8, u8) = (1, 60, 0);

impl RustTarget {
    pub fn has_baseline_feature(&self, feature: &str) -> bool {
        self.baseline_features().contains(&feature)
    }

    fn baseline_features(&self) -> &'static [&'static str] {
        match self.arch.as_str() {
            "x86_64" => &["sse", "sse2"],
            _ => &[],
        }
    }

    fn atomic_widths(&self) -> &'static [&'static str] {
        if BUILD_SCRIPT_RUST_RELEASE < TARGET_HAS_ATOMIC_SINCE {
            return &[];
        }
        match (self.arch.as_str(), self.os.as_str(), self.environment) {
            ("x86_64", "linux", "gnu") => &["8", "16", "32", "64", "ptr"],
            _ => &[],
        }
    }

    pub fn cfg_environment(&self) -> BTreeMap<String, String> {
        let mut variables = [
            ("TARGET_ARCH", self.arch.clone()),
            ("TARGET_OS", self.os.clone()),
            ("TARGET_ENV", self.environment.into()),
            ("TARGET_VENDOR", self.vendor.into()),
            ("TARGET_FAMILY", self.family.into()),
            ("TARGET_ENDIAN", self.endian.into()),
            ("TARGET_POINTER_WIDTH", self.pointer_width.into()),
            ("TARGET_FEATURE", self.baseline_features().join(",")),
            ("TARGET_HAS_ATOMIC", self.atomic_widths().join(",")),
        ]
        .into_iter()
        .map(|(key, value)| (format!("CARGO_CFG_{key}"), value))
        .collect::<BTreeMap<_, _>>();
        if matches!(self.family, "unix" | "windows") {
            variables.insert(
                format!("CARGO_CFG_{}", self.family.to_ascii_uppercase()),
                String::new(),
            );
        }
        variables
    }

    pub fn host() -> Self {
        Self {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            endian: if cfg!(target_endian = "little") {
                "little"
            } else {
                "big"
            },
            pointer_width: if cfg!(target_pointer_width = "64") {
                "64"
            } else {
                "32"
            },
            family: std::env::consts::FAMILY,
            environment: if cfg!(target_env = "gnu") {
                "gnu"
            } else if cfg!(target_env = "musl") {
                "musl"
            } else if cfg!(target_env = "msvc") {
                "msvc"
            } else {
                ""
            },
            vendor: if cfg!(target_vendor = "apple") {
                "apple"
            } else if cfg!(target_vendor = "pc") {
                "pc"
            } else {
                "unknown"
            },
        }
    }

    pub fn set_os(&mut self, os: &str) {
        self.os = os.into();
        self.family = match os {
            host if host == std::env::consts::OS => std::env::consts::FAMILY,
            "linux" | "macos" | "freebsd" => "unix",
            "windows" => "windows",
            _ if self.arch.starts_with("wasm") => "wasm",
            _ => "",
        };
    }

    pub fn for_target(target: &str) -> Self {
        let mut result = Self::host();
        let first = target.split('-').next().unwrap_or_default();
        let arch = match first {
            "i386" | "i586" | "i686" => "x86",
            "aarch64_be" => "aarch64",
            "powerpc64le" => "powerpc64",
            arch if arch.starts_with("arm") || arch.starts_with("thumb") => "arm",
            arch if target.contains('-') => arch,
            _ => std::env::consts::ARCH,
        };
        let os = target
            .split('-')
            .find(|part| {
                matches!(
                    *part,
                    "linux" | "windows" | "darwin" | "macos" | "freebsd" | "wasi"
                )
            })
            .unwrap_or(if arch.starts_with("wasm") {
                "unknown"
            } else {
                std::env::consts::OS
            });
        let os = if os == "darwin" { "macos" } else { os };
        if arch != result.arch || matches!(first, "aarch64_be" | "powerpc64le" | "powerpc64") {
            result.endian = match first {
                "aarch64_be" | "powerpc" | "powerpc64" | "s390x" => "big",
                _ => "little",
            };
            result.pointer_width = if arch.contains("64") || arch == "s390x" {
                "64"
            } else {
                "32"
            };
        }
        result.arch = arch.into();
        result.set_os(os);
        if result.os != std::env::consts::OS {
            result.environment = "";
            result.vendor = if result.os == "macos" {
                "apple"
            } else {
                "unknown"
            };
        }
        for (index, part) in target.split('-').enumerate().skip(1) {
            match part {
                "apple" => result.vendor = "apple",
                "pc" => result.vendor = "pc",
                "uwp" => result.vendor = "uwp",
                "unknown" if index == 1 => result.vendor = "unknown",
                "gnu" => result.environment = "gnu",
                "musl" => result.environment = "musl",
                "msvc" => result.environment = "msvc",
                "p1" => result.environment = "p1",
                "p2" => result.environment = "p2",
                _ => {}
            }
        }
        result
    }
}

/// Parses the single `#[cfg(...)]` predicate a real attribute carries,
/// or `None` when the attribute is not `cfg` at all.
fn cfg_predicate_from_attr(attr: &syn::Attribute) -> Option<syn::Result<CfgPredicate>> {
    if !attr.path().is_ident("cfg") {
        return None;
    }
    Some(attr.parse_args::<CfgPredicate>())
}

/// Combines every real `#[cfg(...)]` attribute on one item into a
/// single predicate -- multiple stacked `#[cfg(...)]` attributes are
/// Rust's own AND semantics, not an invented convention. `None` means
/// no `#[cfg(...)]` attribute is present at all (unconditionally
/// active).
pub fn combined_cfg_predicate(attrs: &[syn::Attribute]) -> syn::Result<Option<CfgPredicate>> {
    let mut combined: Option<CfgPredicate> = None;
    for attr in attrs {
        if let Some(parsed) = cfg_predicate_from_attr(attr) {
            let predicate = parsed?;
            combined = Some(match combined {
                None => predicate,
                Some(existing) => CfgPredicate::All(vec![existing, predicate]),
            });
        }
    }
    Ok(combined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse::Parser;

    fn ctx(true_idents: &[&str], features: &[&str]) -> CfgContext {
        CfgContext {
            true_idents: true_idents.iter().map(|s| s.to_string()).collect(),
            active_features: features.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn parse_one(attr_src: &str) -> CfgPredicate {
        let attrs: Vec<syn::Attribute> = syn::Attribute::parse_outer
            .parse_str(attr_src)
            .expect("must parse attribute");
        combined_cfg_predicate(&attrs)
            .expect("must parse cfg predicate")
            .expect("must find a cfg predicate")
    }

    #[test]
    fn a_bare_ident_evaluates_against_true_idents() {
        let p = parse_one("#[cfg(unix)]");
        assert!(p.evaluate(&ctx(&["unix"], &[])));
        assert!(!p.evaluate(&ctx(&[], &[])));
    }

    #[test]
    fn a_feature_key_value_evaluates_against_active_features() {
        let p = parse_one(r#"#[cfg(feature = "use_nim_double")]"#);
        assert!(p.evaluate(&ctx(&[], &["use_nim_double"])));
        assert!(!p.evaluate(&ctx(&[], &[])));
    }

    #[test]
    fn all_requires_every_branch_true() {
        let p = parse_one(r#"#[cfg(all(unix, feature = "use_nim_double"))]"#);
        assert!(p.evaluate(&ctx(&["unix"], &["use_nim_double"])));
        assert!(!p.evaluate(&ctx(&["unix"], &[])));
        assert!(!p.evaluate(&ctx(&[], &["use_nim_double"])));
    }

    #[test]
    fn not_inverts_its_inner_predicate() {
        let p = parse_one(r#"#[cfg(not(feature = "use_nim_double"))]"#);
        assert!(p.evaluate(&ctx(&[], &[])));
        assert!(!p.evaluate(&ctx(&[], &["use_nim_double"])));
    }

    #[test]
    fn multiple_stacked_cfg_attributes_combine_as_and() {
        let attrs: Vec<syn::Attribute> = syn::Attribute::parse_outer
            .parse_str("#[cfg(unix)] #[cfg(feature = \"use_nim_double\")]")
            .expect("must parse");
        let p = combined_cfg_predicate(&attrs).unwrap().unwrap();
        assert!(p.evaluate(&ctx(&["unix"], &["use_nim_double"])));
        assert!(!p.evaluate(&ctx(&["unix"], &[])));
    }

    #[test]
    fn no_cfg_attribute_means_unconditionally_active() {
        let attrs: Vec<syn::Attribute> = syn::Attribute::parse_outer
            .parse_str(r#"#[link(name = "cadd")]"#)
            .expect("must parse");
        assert_eq!(combined_cfg_predicate(&attrs).unwrap(), None);
    }
}
