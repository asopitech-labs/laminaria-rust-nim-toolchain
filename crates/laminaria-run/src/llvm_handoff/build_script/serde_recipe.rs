//! The reviewed Linux build effect of Serde 1.0.228 with RUSTC absent.
//! Match the exact upstream script before using its literal template.

use super::*;

pub(super) struct Recipe {
    template: String,
    is_serde: bool,
}

impl Recipe {
    pub(super) fn select(
        unit: &RustWorkspaceCrate,
        script_source: &[u8],
    ) -> io::Result<Option<Self>> {
        let is_serde = match (unit.package_name.as_str(), unit.package_version.as_str()) {
            ("serde", "1.0.228") => true,
            ("serde_core", "1.0.228") => false,
            _ => return Ok(None),
        };
        let expected = if is_serde {
            "c99c25e1a11f3e51b61dd8c25bdbfbd090e43e5f1f2014f41f28e214dd8310d5"
        } else {
            "a5fdacb9913eeede5fc08f39acbd31b2508483fdc20c79d6bc274d74407a1816"
        };
        if format!("{:x}", Sha256::digest(script_source)) != expected
            || !unit.build_dependencies.is_empty()
        {
            return Ok(None);
        }
        let items = syn::parse_file(
            std::str::from_utf8(script_source).map_err(|error| llvm_invalid(error.to_string()))?,
        )
        .map_err(|error| llvm_invalid(error.to_string()))?
        .items;
        for item in items {
            let syn::Item::Const(item) = item else {
                continue;
            };
            if item.ident != "PRIVATE" {
                continue;
            }
            let syn::Expr::Lit(literal) = *item.expr else {
                break;
            };
            let syn::Lit::Str(template) = literal.lit else {
                break;
            };
            return Ok(Some(Self {
                template: template.value(),
                is_serde,
            }));
        }
        Err(llvm_invalid("reviewed Serde script has no PRIVATE literal"))
    }

    pub(super) fn run(
        self,
        out: &Path,
        script: &Path,
        unit: &RustWorkspaceCrate,
        fixed: &BTreeMap<String, String>,
    ) -> io::Result<Directives> {
        let patch = &fixed["CARGO_PKG_VERSION_PATCH"];
        fs::write(out.join("private.rs"), self.template.replace("$$", patch))?;
        Ok(Directives {
            cfg: if self.is_serde {
                vec!["if_docsrs_then_no_serde_core".into()]
            } else {
                Vec::new()
            },
            paths: BTreeSet::from([script
                .strip_prefix(unit.manifest.parent().unwrap())
                .map_err(|error| llvm_invalid(error.to_string()))?
                .to_owned()]),
            ..Directives::default()
        })
    }
}
