use ra_ap_base_db::{Env, SourceDatabase};
use ra_ap_hir_expand::{
    intern::Symbol,
    proc_macro::{ProcMacro, ProcMacroExpander, ProcMacroExpansionError, ProcMacroKind},
    tt,
};
use ra_ap_span::Span;
use ra_ap_syntax::Edition;
use std::sync::Arc;

use super::CrateInput;

/// Host-side expansion code available for a resolved proc-macro dependency.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub enum RustDeriveCrate {
    Serde,
    Thiserror,
}

#[cfg(test)]
thread_local! {
    pub(crate) static EXPANSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl RustDeriveCrate {
    pub fn for_package_name(name: &str) -> Option<Self> {
        match name {
            "serde_derive" => Some(Self::Serde),
            "thiserror-impl" => Some(Self::Thiserror),
            _ => None,
        }
    }

    pub fn version(self) -> &'static str {
        match self {
            Self::Serde => "1.0.228",
            Self::Thiserror => "1.0.69",
        }
    }

    pub fn for_package(name: &str, version: &str) -> Option<Self> {
        Self::for_package_name(name).filter(|kind| kind.version() == version)
    }

    pub(super) fn expansions(self) -> Vec<ProcMacro> {
        let derives: &[(&str, Derive)] = match self {
            Self::Serde => &[
                ("Serialize", Derive::Serialize),
                ("Deserialize", Derive::Deserialize),
            ],
            Self::Thiserror => &[("Error", Derive::Error)],
        };
        derives
            .iter()
            .map(|&(name, derive)| ProcMacro {
                name: Symbol::intern(name),
                kind: ProcMacroKind::CustomDerive,
                expander: Arc::new(derive),
                disabled: false,
            })
            .collect()
    }

    pub(crate) fn source(self, key: &str) -> CrateInput<'_> {
        let (name, source) = match self {
            Self::Serde => (
                "serde_derive",
                "#[proc_macro_derive(Serialize, attributes(serde))] pub fn serialize() {}\n\
                 #[proc_macro_derive(Deserialize, attributes(serde))] pub fn deserialize() {}",
            ),
            Self::Thiserror => (
                "thiserror_impl",
                "#[proc_macro_derive(Error, attributes(backtrace, error, from, source))]\n\
                 pub fn error() {}",
            ),
        };
        CrateInput {
            key,
            name,
            edition: "2021",
            root: "lib.rs",
            files: [("lib.rs", source)].into(),
            dependencies: Default::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Derive {
    Serialize,
    Deserialize,
    Error,
}

impl Derive {
    fn expand_tokens(self, input: &str) -> syn::Result<proc_macro2::TokenStream> {
        #[cfg(test)]
        EXPANSIONS.set(EXPANSIONS.get() + 1);
        let input = syn::parse_str(input)?;
        match self {
            Self::Serialize => laminaria_serde_derive::derive_serialize(input),
            Self::Deserialize => laminaria_serde_derive::derive_deserialize(input),
            Self::Error => Ok(laminaria_thiserror_derive::derive_error(input)),
        }
    }
}

impl ProcMacroExpander for Derive {
    fn expand(
        &self,
        _: &dyn SourceDatabase,
        input: &tt::TopSubtree,
        _: Option<&tt::TopSubtree>,
        _: &Env,
        _: Span,
        call_site: Span,
        _: Span,
        _: String,
    ) -> Result<tt::TopSubtree, ProcMacroExpansionError> {
        let output = self
            .expand_tokens(&input.to_string())
            .unwrap_or_else(syn::Error::into_compile_error);
        ra_ap_syntax_bridge::parse_to_token_tree_static_span(
            Edition::CURRENT,
            call_site,
            &output.to_string(),
        )
        .ok_or_else(|| ProcMacroExpansionError::System("invalid derive output tokens".into()))
    }

    fn eq_dyn(&self, other: &dyn ProcMacroExpander) -> bool {
        (other as &dyn std::any::Any).downcast_ref::<Self>() == Some(self)
    }
}
