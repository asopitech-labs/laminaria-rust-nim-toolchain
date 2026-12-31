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

    let database::Closure { db, keys, .. } = database::build(&inputs).unwrap();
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
