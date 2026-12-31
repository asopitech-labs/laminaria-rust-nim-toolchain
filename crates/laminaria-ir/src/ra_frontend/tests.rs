use ra_ap_hir::Module;
use ra_ap_hir_def::{nameres::crate_def_map, DefWithBodyId, ModuleDefId};
use ra_ap_hir_ty::InferenceResult;

use super::*;

const DEP_SOURCE: &str = "
    mod hidden;
    pub use hidden::*;
    pub(crate) struct CrateOnly;
";
const DEP_MODULE: &str = "
    pub struct Packet(pub i32);
    pub trait Decode {
        type Output;
        fn read(&self) -> Self::Output;
    }
    impl Decode for Packet {
        type Output = i32;
        fn read(&self) -> i32 { self.0 }
    }
    fn private() -> i32 { 7 }
";
const APP_SOURCE: &str = "
    pub use upstream::Decode as Read;
    pub use upstream::*;
    pub mod nested { pub use upstream::Packet as Alias; }
    pub fn read(packet: Packet) -> <Packet as Read>::Output { packet.read() }
";

fn closure<'a>(app: &'a str, dep: &'a str) -> [CrateInput<'a>; 2] {
    [
        CrateInput {
            key: "app@1",
            name: "app",
            edition: "2021",
            root: "src/lib.rs",
            files: BTreeMap::from([("src/lib.rs", app)]),
            dependencies: BTreeMap::from([("upstream", "wire@2")]),
        },
        CrateInput {
            key: "wire@2",
            name: "wire",
            edition: "2021",
            root: "src/lib.rs",
            files: BTreeMap::from([("src/hidden.rs", dep), ("src/lib.rs", DEP_SOURCE)]),
            dependencies: BTreeMap::new(),
        },
    ]
}

fn path(krate: &str, segments: &[&str]) -> DefinitionPath {
    DefinitionPath {
        crate_key: Some(krate.to_owned()),
        segments: segments.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn step29a_projects_type_and_selected_impl_without_ra_ids() {
    use ra_ap_hir::{AssocItemContainer, Semantics};
    use ra_ap_syntax::{ast, Edition};

    // Keep the Serde supertrait and the two build-script call shapes. The
    // small declarations provide only the signatures needed for inference.
    let mut inputs = [
        CrateInput {
            key: "app@1",
            name: "app",
            edition: "2021",
            root: "lib.rs",
            files: [(
                "lib.rs",
                "
                use api::{marker::Sized, env, Text, ToString, Word};
                pub trait Deserialize<'de>: Sized {}
                fn message(word: Word) -> Text { word.to_string() }
                fn cargo_env_var() -> env::OsString {
                    env::var_os(\"CARGO\").unwrap_or_default()
                }
            ",
            )]
            .into(),
            dependencies: [("api", "surface@1")].into(),
        },
        CrateInput {
            key: "surface@1",
            name: "surface",
            edition: "2021",
            root: "lib.rs",
            files: [(
                "lib.rs",
                "
                pub mod marker { #[lang = \"sized\"] pub trait Sized {} }
                pub struct Text;
                pub struct Word;
                pub trait ToString { fn to_string(&self) -> Text; }
                impl ToString for Word { fn to_string(&self) -> Text { Text } }
                pub mod env {
                    pub struct OsString;
                    pub trait Default { fn default() -> Self; }
                    impl Default for OsString { fn default() -> Self { OsString } }
                    pub struct Option<T>(T);
                    impl<T: Default> Option<T> {
                        pub fn unwrap_or_default(self) -> T { T::default() }
                    }
                    pub fn var_os(_: &str) -> Option<OsString> { Option(OsString) }
                }
            ",
            )]
            .into(),
            dependencies: BTreeMap::new(),
        },
    ];

    for _ in 0..2 {
        let database::Closure { db, keys, files } =
            database::build(&inputs, &BTreeMap::new()).unwrap();
        let file = files.iter().find(|file| file.crate_key == "app@1").unwrap();
        let sem = Semantics::new(&db);
        let syntax = sem.parse(file.id);
        let stable_def = |def: ModuleDef| {
            let owner = Crate::from(def.module(&db).unwrap().krate(&db));
            (
                keys[&owner],
                def.canonical_path(&db, Edition::Edition2021).unwrap(),
            )
        };

        let declaration = syntax
            .syntax()
            .descendants()
            .find_map(ast::Trait::cast)
            .unwrap();
        let declaration = sem.to_def(&declaration).unwrap();
        let [sized] = declaration.direct_supertraits(&db).try_into().unwrap();
        assert_eq!(
            stable_def(ModuleDef::Trait(sized)),
            ("surface@1", "marker::Sized".into())
        );

        let calls: Vec<_> = syntax
            .syntax()
            .descendants()
            .filter_map(ast::MethodCallExpr::cast)
            .collect();
        let [display, env] = calls.as_slice() else {
            panic!("expected two method calls")
        };
        let receiver = sem.type_of_expr(&display.receiver().unwrap()).unwrap();
        assert!(receiver.adjusted.as_ref().unwrap().as_reference().is_some());
        let selected = sem.resolve_method_call(display).unwrap();
        let AssocItemContainer::Impl(owner) = AssocItem::Function(selected).container(&db) else {
            panic!("trait item without a concrete implementation")
        };
        assert_eq!(
            stable_def(ModuleDef::Trait(owner.trait_(&db).unwrap())),
            ("surface@1", "ToString".into())
        );
        assert_eq!(
            stable_def(ModuleDef::Adt(owner.self_ty(&db).as_adt().unwrap())),
            ("surface@1", "Word".into())
        );
        assert_eq!(selected.name(&db).as_str(), "to_string");

        let method = sem.resolve_method_call(env).unwrap();
        assert_eq!(method.name(&db).as_str(), "unwrap_or_default");
        let callable = sem.resolve_method_call_as_callable(env).unwrap();
        let result = callable.return_type(&db).as_adt().unwrap();
        assert_eq!(
            stable_def(ModuleDef::Adt(result)),
            ("surface@1", "env::OsString".into())
        );
        inputs.reverse();
    }
}

#[test]
fn exports_preserve_namespace_and_declaration_across_crates() {
    let result = analyze(&closure(APP_SOURCE, DEP_MODULE)).unwrap();
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let rows = &result.exports[&path("app@1", &[])];
    for alias in ["Decode", "Read"] {
        let exported = rows.iter().find(|item| item.name == alias).unwrap();
        assert_eq!(exported.kind, ItemKind::Trait);
        assert_eq!(exported.target, path("wire@2", &["hidden", "Decode"]));
        assert_eq!(
            exported.trait_items,
            [
                ("Output".into(), ItemKind::TypeAlias),
                ("read".into(), ItemKind::Function),
            ]
        );
    }
    for namespace in [Namespace::Type, Namespace::Value] {
        let packet = rows
            .iter()
            .find(|row| row.name == "Packet" && row.namespace == namespace)
            .unwrap();
        assert_eq!(packet.target, path("wire@2", &["hidden", "Packet"]));
    }
    assert!(rows
        .iter()
        .all(|row| !matches!(row.name.as_str(), "CrateOnly" | "private" | "hidden")));
    let nested = &result.exports[&path("app@1", &["nested"])];
    assert!(nested
        .iter()
        .any(|row| row.name == "Alias" && row.target == path("wire@2", &["hidden", "Packet"])));
}

#[test]
fn rebuilt_database_and_private_body_edits_keep_the_same_exports() {
    let original = analyze(&closure(APP_SOURCE, DEP_MODULE)).unwrap();
    let edited_body = DEP_MODULE.replace("{ 7 }", "{ 9 }");
    let mut input = closure(APP_SOURCE, &edited_body);
    input.reverse();
    let rebuilt = analyze(&input).unwrap();
    assert_eq!(original, rebuilt);

    let changed_interface = DEP_MODULE.replace("Output", "Value");
    let changed_app = APP_SOURCE.replace("Output", "Value");
    let changed = analyze(&closure(&changed_app, &changed_interface)).unwrap();
    assert!(!changed.has_errors(), "{:?}", changed.diagnostics);
    assert_ne!(rebuilt.exports, changed.exports);
}

#[test]
fn missing_field_blocks_analysis_even_when_inference_is_not_erroneous() {
    let app = "pub fn bad(packet: upstream::Packet) { let _ = packet.missing; }";
    let inputs = closure(app, DEP_MODULE);
    let result = analyze(&inputs).unwrap();
    assert!(result.has_errors());
    assert!(result.diagnostics.iter().any(|item| {
        item.code == "unresolved-field" && item.message.contains("`missing`") && item.is_error
    }));

    let database::Closure { db, keys, .. } = database::build(&inputs, &BTreeMap::new()).unwrap();
    let (&app, _) = keys.iter().find(|(_, key)| **key == "app@1").unwrap();
    let root = Module::from(crate_def_map(&db, app).crate_root(&db));
    let def = root
        .declarations(&db)
        .into_iter()
        .find_map(|def| match ModuleDefId::try_from(def).ok()? {
            ModuleDefId::FunctionId(id) => Some(DefWithBodyId::FunctionId(id)),
            _ => None,
        })
        .unwrap();
    assert!(!InferenceResult::of(&db, def).is_erroneous());
}

#[test]
fn private_external_intermediate_module_cannot_be_reexported() {
    let mut input = closure(
        "pub use upstream::hidden::Secret as Stolen;
         pub use upstream::PubSecret as Legitimate;",
        DEP_MODULE,
    );
    input[1].files = BTreeMap::from([(
        "src/lib.rs",
        "mod hidden { pub struct Secret; } pub use hidden::Secret as PubSecret;",
    )]);
    let result = analyze(&input).unwrap();
    assert!(
        result.diagnostics.iter().any(|diagnostic| {
            diagnostic.is_error
                && diagnostic.code == "private-import"
                && diagnostic.message.contains("upstream::hidden::Secret")
        }),
        "{:?}",
        result.diagnostics
    );
    let rows = &result.exports[&path("app@1", &[])];
    assert!(!rows.iter().any(|row| row.name == "Stolen"));
    assert!(
        rows.iter()
            .any(|row| row.name == "Legitimate"
                && row.target == path("wire@2", &["hidden", "Secret"]))
    );
}

#[test]
fn private_import_replaces_only_its_unresolved_leaf() {
    let mut inputs = closure("use upstream::inner::{Secret, Missing};", DEP_MODULE);
    inputs[1].files = [("src/lib.rs", "pub mod inner { pub(self) struct Secret; }")].into();
    let analysis = analyze(&inputs).unwrap();
    let errors = analysis
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.is_error)
        .map(|diagnostic| diagnostic.code)
        .collect::<Vec<_>>();
    assert_eq!(
        errors,
        ["private-import", "unresolved-import"],
        "{:?}",
        analysis.diagnostics
    );
    let missing = analysis
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "unresolved-import")
        .unwrap();
    assert_eq!(missing.message, "unresolved import `Missing`");
}

#[test]
fn accessible_module_restrictions_cap_public_reexports() {
    let inputs = closure(
        "mod domain {
             mod outer {
                 mod inner {
                     pub(super) struct Parent;
                     pub(in crate::domain) struct Domain;
                 }
                 pub use inner::{Parent as ParentAlias, Domain as DomainAlias};
                 pub(super) fn allowed(_: ParentAlias) {}
             }
             use outer::DomainAlias;
             use outer::ParentAlias as Escaped;
         }
         pub use domain::outer::DomainAlias as Outside;",
        DEP_MODULE,
    );
    let resolution = Resolution::for_sources(&inputs, &BTreeMap::new()).unwrap();
    assert_eq!(
        resolution.lookup("app@1", "domain::outer", "ParentAlias", Namespace::Type),
        Ok(Some(path("app@1", &["domain", "outer", "inner", "Parent"])))
    );
    assert_eq!(
        resolution.lookup("app@1", "domain", "DomainAlias", Namespace::Type),
        Ok(Some(path("app@1", &["domain", "outer", "inner", "Domain"])))
    );
    let diagnostics = resolution.import_diagnostics();
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(diagnostics
        .iter()
        .all(|diagnostic| diagnostic.code == "private-import"));
    assert!(!resolution.exports().0[&path("app@1", &[])]
        .iter()
        .any(|row| row.name == "Outside"));
}

#[test]
fn registered_derives_expand_through_reexports_and_aliases() {
    let providers = BTreeMap::from([
        ("serde_derive@1.0.228", derives::RustDeriveCrate::Serde),
        ("thiserror-impl@1.0.69", derives::RustDeriveCrate::Thiserror),
    ]);
    let mut inputs: Vec<_> = providers
        .iter()
        .map(|(&key, kind)| kind.source(key))
        .collect();
    inputs.push(CrateInput {
        key: "facade",
        name: "facade",
        edition: "2021",
        root: "lib.rs",
        files: [(
            "lib.rs",
            "pub use derive_impl::{Deserialize as Read, Serialize}; pub use error_impl::*;",
        )]
        .into(),
        dependencies: [
            ("derive_impl", "serde_derive@1.0.228"),
            ("error_impl", "thiserror-impl@1.0.69"),
        ]
        .into(),
    });
    inputs.push(CrateInput {
        key: "app",
        name: "app",
        edition: "2021",
        root: "lib.rs",
        files: [(
            "lib.rs",
            r#"
            use facade::{Read as Decode, Serialize as Encode, Error as Failure};
            #[derive(Encode, Decode)]
            #[serde(crate = "crate::wire")]
            struct Packet<T> { #[serde(rename = "wire_value")] value: T }

            #[derive(Failure)]
            #[error("broken packet")]
            struct Broken { #[from] cause: Cause }
        "#,
        )]
        .into(),
        dependencies: [("facade", "facade")].into(),
    });
    let resolution = Resolution::for_sources(&inputs, &providers).unwrap();
    assert!(resolution.import_diagnostics().is_empty());
    assert!(
        resolution.derives_diagnostics().is_empty(),
        "{:?}",
        resolution.derives_diagnostics()
    );
    let db = resolution.database();
    let (_, app) = resolution
        .modules()
        .find(|(path, _)| path.crate_key.as_deref() == Some("app"))
        .unwrap();
    let outputs: Vec<_> = app.def_map(db)[app]
        .scope
        .all_macro_calls()
        .filter(|call| call.loc(db).def.is_proc_macro())
        .map(|call| {
            call.parse_macro_expansion(db)
                .value
                .0
                .syntax_node()
                .text()
                .to_string()
        })
        .map(|text| text.split_whitespace().collect::<String>())
        .collect();
    assert_eq!(outputs.len(), 3, "{outputs:?}");
    assert!(
        outputs.iter().any(|out| out.contains("T:_serde::Serialize")
            && out.contains("_serde::SerializeforPacket<T>")
            && out.contains("\"wire_value\"")),
        "{outputs:?}"
    );
    assert!(outputs
        .iter()
        .any(|out| out.contains("_serde::Deserialize<'de>forPacket<T>")
            && out.contains("\"wire_value\"")));
    assert!(outputs.iter().any(|out| out.contains("ErrorforBroken")
        && out.contains("From<Cause>forBroken")
        && out.contains("\"brokenpacket\"")));

    inputs.last_mut().unwrap().files = [(
        "lib.rs",
        r#"
        #[derive(facade::Serialize)]
        #[serde(nonexistent)]
        struct InvalidSerde;
        #[derive(facade::Error)]
        #[error(transparent)]
        struct InvalidError;
    "#,
    )]
    .into();
    let resolution = Resolution::for_sources(&inputs, &providers).unwrap();
    assert!(resolution.import_diagnostics().is_empty());
    let diagnostics = resolution.derives_diagnostics();
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(diagnostics
        .iter()
        .any(|error| error.message.contains("unknown serde container attribute")));
    assert!(diagnostics
        .iter()
        .any(|error| error.message.contains("requires exactly one field")));
}

#[test]
fn derive_projection_reuses_the_cached_expansion_and_its_scopes() {
    use super::derives::RustDeriveCrate;

    let input = r#"
        #[macro_export]
        macro_rules! __require_serde_not_serde_core { () => {} }
        mod wire {
            pub use crate::__require_serde_not_serde_core;
            pub trait Serialize {}
            pub trait Deserialize<'de> {}
        }

        #[derive(derive_impl::Serialize, derive_impl::Deserialize)]
        #[serde(crate = "crate::wire", tag = "kind")]
        enum Message<'a, T> {
            Record { #[serde(flatten)] data: T },
            #[serde(untagged)]
            Text(#[serde(borrow)] &'a str),
        }

        #[derive(error_impl::Error)]
        #[error("message error")]
        struct Broken { #[source] detail: Cause }
    "#;
    let providers = BTreeMap::from([
        ("derive", RustDeriveCrate::Serde),
        ("error", RustDeriveCrate::Thiserror),
    ]);
    let sources = [
        RustDeriveCrate::Serde.source("derive"),
        RustDeriveCrate::Thiserror.source("error"),
        CrateInput {
            key: "app",
            name: "app",
            root: "lib.rs",
            edition: "2021",
            files: [("lib.rs", input)].into(),
            dependencies: [("derive_impl", "derive"), ("error_impl", "error")].into(),
        },
    ];
    let mut resolution = Resolution::for_sources(&sources, &providers).unwrap();
    assert!(
        resolution.derives_diagnostics().is_empty(),
        "{:?}",
        resolution.derives_diagnostics()
    );
    let mut outputs = resolution.project_derives();
    let mut all = Vec::new();
    let mut serde_scopes = Vec::new();
    for (_, output) in outputs.remove("app").unwrap() {
        for item in output.items {
            all.push(match item {
                DeriveItem::Item(text) => {
                    syn::parse_str::<syn::Item>(&text)
                        .unwrap_or_else(|error| panic!("{error}\n{text}"));
                    text
                }
                DeriveItem::Block { module, text } => {
                    syn::parse_str::<syn::Block>(&text)
                        .unwrap_or_else(|error| panic!("{error}\n{text}"));
                    assert_eq!(
                        resolution.lookup("app", &module, "_serde::Serialize", Namespace::Type),
                        Ok(Some(path("app", &["wire", "Serialize"])))
                    );
                    serde_scopes.push(module);
                    text
                }
            });
        }
    }
    assert_eq!(serde_scopes.len(), 2, "{all:?}");
    assert_ne!(serde_scopes[0], serde_scopes[1]);
    assert_eq!(
        resolution.lookup("app", "", "_serde::Serialize", Namespace::Type),
        Ok(None)
    );
    let all = all.join(" ").split_whitespace().collect::<String>();
    assert!(!all.contains("__require_serde_not_serde_core"));
    for meaning in [
        "T:_serde::Serialize",
        "_serde::SerializeforMessage<'a,T>",
        "_serde::Deserialize<'de>forMessage<'a,T>",
        "'de:'a",
        "FlatMapSerializer",
        "\"kind\"",
        "ContentRefDeserializer",
        "ErrorforBroken",
        "fnsource(&self)",
        "::core::option::Option::Some(self.detail.as_dyn_error())",
    ] {
        assert!(all.contains(meaning), "{meaning} is missing from {all}");
    }
}

#[test]
fn invalid_serde_borrow_reports_the_upstream_message() {
    use super::derives::RustDeriveCrate;

    let source = CrateInput {
        key: "app",
        name: "app",
        root: "lib.rs",
        edition: "2021",
        files: [(
            "lib.rs",
            "#[derive(derive_impl::Deserialize)] struct Packet { #[serde(borrow)] data: i32 }",
        )]
        .into(),
        dependencies: [("derive_impl", "derive")].into(),
    };
    let provider = RustDeriveCrate::Serde;
    let resolution = Resolution::for_sources(
        &[provider.source("derive"), source],
        &[("derive", provider)].into(),
    )
    .unwrap();
    let diagnostics = resolution.derives_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "field `data` has no lifetimes to borrow"
    );
}

#[test]
fn restricted_declaration_cannot_be_reexported_publicly() {
    let input = closure(
        "mod private { pub(crate) struct Internal; }
         pub use private::Internal as Leaked;
         pub(crate) use private::Internal as Allowed;",
        DEP_MODULE,
    );
    let result = analyze(&input).unwrap();
    assert!(
        result.diagnostics.iter().any(|diagnostic| {
            diagnostic.is_error
                && diagnostic.code == "restricted-reexport"
                && diagnostic.message.contains("private::Internal")
        }),
        "{:?}",
        result.diagnostics
    );
    assert!(!result.exports[&path("app@1", &[])]
        .iter()
        .any(|row| row.name == "Leaked"));
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "restricted-reexport")
            .count(),
        1
    );
}

#[test]
fn external_glob_collision_is_diagnosed_when_used() {
    let dependencies = ["a", "b"].map(|name| CrateInput {
        key: name,
        name,
        edition: "2021",
        root: "lib.rs",
        files: BTreeMap::from([("lib.rs", "pub struct Same; pub struct Generic<T>(pub T);")]),
        dependencies: BTreeMap::new(),
    });
    let mut inputs = Vec::from(dependencies);
    inputs.push(CrateInput {
        key: "app",
        name: "app",
        edition: "2021",
        root: "lib.rs",
        files: BTreeMap::from([("lib.rs", "pub use a::*; pub use b::*;")]),
        dependencies: BTreeMap::from([("a", "a"), ("b", "b")]),
    });
    let unused = analyze(&inputs).unwrap();
    assert!(!unused.has_errors(), "{:?}", unused.diagnostics);
    assert_eq!(unused.ambiguous_exports.len(), 4);
    assert!(!unused.exports[&path("app", &[])]
        .iter()
        .any(|row| row.name == "Same"));

    let source = "pub use a::*; pub use b::*;
        pub fn read(_: Same, _: Generic<i32>) { let _ = Same; }";
    inputs[2].files.insert("lib.rs", source);
    let used = analyze(&inputs).unwrap();
    assert!(
        used.diagnostics.iter().any(|diagnostic| {
            diagnostic.is_error
                && diagnostic.code == "ambiguous-glob"
                && diagnostic.message.contains("'Same'")
        }),
        "{:?}",
        used.diagnostics
    );
    assert!(
        used.diagnostics.iter().any(|diagnostic| {
            diagnostic.is_error
                && diagnostic.code == "ambiguous-glob"
                && diagnostic.message.contains("'Generic<i32>'")
        }),
        "{:?}",
        used.diagnostics
    );
    inputs[2].files.insert(
        "lib.rs",
        "pub use b::*; pub use a::*; pub use a::{Same, Generic}; pub fn read(_: Same) {}",
    );
    let shadowed = analyze(&inputs).unwrap();
    assert!(!shadowed.has_errors(), "{:?}", shadowed.diagnostics);
    assert!(shadowed.ambiguous_exports.is_empty());
    assert!(shadowed.exports[&path("app", &[])]
        .iter()
        .any(|row| row.name == "Same" && row.target == path("a", &["Same"])));
}
