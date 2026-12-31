use std::{collections::BTreeMap, fmt};

use ra_ap_base_db::{
    self as base, AbsPathBuf, Crate, CrateGraphBuilder, CrateName, CrateOrigin, CrateWorkspaceData,
    CratesMap, DependencyBuilder, EditionedFileId, Env, FileId, FileSet, FileSourceRootInput,
    FileText, Nonce, SourceDatabase, SourceRoot, SourceRootId, SourceRootInput, TargetKind,
    VfsPath,
};
use ra_ap_hir_expand::{change::ChangeWithProcMacros, proc_macro::ProcMacrosBuilder};
use ra_ap_syntax::{Edition, TextSize};
use salsa::Durability;
use triomphe::Arc;

use super::derives::RustDeriveCrate;
use super::CrateInput;
use ra_ap_cfg::CfgOptions;

// SourceDatabase storage follows ra_ap_hir-ide's standalone TestDB. Its
// exported macro supplies the HIR queries on top of this source storage.
#[salsa::db]
pub(super) struct Database {
    storage: salsa::Storage<Self>,
    files: Arc<base::Files>,
    crates: Arc<CratesMap>,
    nonce: Nonce,
}

impl Database {
    fn new() -> Self {
        let mut db = Self {
            storage: salsa::Storage::default(),
            files: Arc::default(),
            crates: Arc::default(),
            nonce: Nonce::new(),
        };
        ra_ap_hir_def::set_expand_proc_attr_macros(&mut db, false);
        base::set_all_crates_with_durability(&mut db, [], Durability::HIGH);
        base::LocalRoots::new(&db, Default::default());
        base::LibraryRoots::new(&db, Default::default());
        db
    }
}

impl fmt::Debug for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Database").finish_non_exhaustive()
    }
}

#[salsa::db]
impl salsa::Database for Database {}

#[salsa::db]
impl SourceDatabase for Database {
    fn file_text(&self, id: FileId) -> FileText {
        self.files.file_text(id)
    }

    fn set_file_text(&mut self, id: FileId, text: &str) {
        Arc::clone(&self.files).set_file_text(self, id, text);
    }

    fn set_file_text_with_durability(&mut self, id: FileId, text: &str, durability: Durability) {
        Arc::clone(&self.files).set_file_text_with_durability(self, id, text, durability);
    }

    fn source_root(&self, id: SourceRootId) -> SourceRootInput {
        self.files.source_root(id)
    }

    fn file_source_root(&self, id: FileId) -> FileSourceRootInput {
        self.files.file_source_root(self, id)
    }

    fn set_file_source_root_with_durability(
        &mut self,
        id: FileId,
        root: SourceRootId,
        durability: Durability,
    ) {
        Arc::clone(&self.files).set_file_source_root_with_durability(self, id, root, durability);
    }

    fn set_source_root_with_durability(
        &mut self,
        id: SourceRootId,
        root: Arc<SourceRoot>,
        durability: Durability,
    ) {
        Arc::clone(&self.files).set_source_root_with_durability(self, id, root, durability);
    }

    fn crates_map(&self) -> Arc<CratesMap> {
        self.crates.clone()
    }

    fn nonce_and_revision(&self) -> (Nonce, salsa::Revision) {
        use salsa::plumbing::ZalsaDatabase;
        (self.nonce, self.zalsa().current_revision())
    }

    fn line_column(&self, _: FileId, _: TextSize) -> Result<(u32, u32), ()> {
        Err(())
    }
}

ra_ap_hir_ide::impl_hir_database!(Database);

pub(super) struct InputFile<'a> {
    pub(super) crate_key: &'a str,
    pub(super) path: &'a str,
    pub(super) id: EditionedFileId,
}

pub(super) struct Closure<'a> {
    pub(super) db: Database,
    pub(super) keys: BTreeMap<Crate, &'a str>,
    pub(super) files: Vec<InputFile<'a>>,
}

const DERIVE_PRELUDE_KEY: &str = "$laminaria-derive-prelude";

pub(super) fn build<'a>(
    inputs: &[CrateInput<'a>],
    derives: &BTreeMap<&str, RustDeriveCrate>,
) -> Result<Closure<'a>, String> {
    build_configured(inputs, derives, &BTreeMap::new(), None)
}

#[derive(Default)]
pub(super) struct CrateSettings {
    pub cfg: CfgOptions,
    pub env: Env,
    pub sysroot: bool,
    pub generated: bool,
}

pub(super) fn build_configured<'a>(
    inputs: &[CrateInput<'a>],
    derives: &BTreeMap<&str, RustDeriveCrate>,
    settings: &BTreeMap<&str, CrateSettings>,
    target: Option<&str>,
) -> Result<Closure<'a>, String> {
    // A6 has no sysroot yet. Supply the builtin attribute that RA's derive
    // collector normally finds in the edition prelude.
    let prelude =
        (!derives.is_empty() && !settings.values().any(|setting| setting.sysroot)).then(|| {
            CrateInput {
                key: DERIVE_PRELUDE_KEY,
                name: "core",
                edition: "2021",
                root: "lib.rs",
                files: [(
                    "lib.rs",
                    "
            #[rustc_builtin_macro]
            pub macro derive($item:item) {}
            pub mod prelude {
                pub mod rust_2015 { pub use crate::derive; }
                pub mod rust_2018 { pub use crate::derive; }
                pub mod rust_2021 { pub use crate::derive; }
                pub mod rust_2024 { pub use crate::derive; }
            }
        ",
                )]
                .into(),
                dependencies: BTreeMap::new(),
            }
        });
    let mut db = Database::new();
    let mut graph = CrateGraphBuilder::default();
    let mut builder_ids = BTreeMap::new();
    let mut change = ChangeWithProcMacros::default();
    let mut proc_macros = ProcMacrosBuilder::default();
    let mut root_keys = BTreeMap::new();
    let mut roots = Vec::new();
    let mut files = Vec::new();
    // Required by the upstream API. The in-process expanders do not read it.
    let cwd =
        std::env::current_dir().map_err(|err| format!("cannot read current directory: {err}"))?;
    let cwd: AbsPathBuf = cwd
        .to_str()
        .and_then(|path| path.parse().ok())
        .ok_or("current directory must be an absolute UTF-8 path")?;
    let cwd = Arc::new(cwd);
    let workspace = Arc::new(CrateWorkspaceData {
        target: target.map_or_else(
            || Err("no target layout supplied".into()),
            |data_layout| {
                Ok(base::target::TargetData {
                    data_layout: data_layout.into(),
                    arch: base::target::Arch::Other,
                })
            },
        ),
        toolchain: None,
    });

    let defaults = CrateSettings::default();
    for (index, input) in inputs.iter().chain(&prelude).enumerate() {
        if input.key.is_empty() || builder_ids.contains_key(input.key) {
            return Err(format!("empty or duplicate crate key `{}`", input.key));
        }
        let edition: Edition = input
            .edition
            .parse()
            .map_err(|_| format!("unsupported Rust edition `{}`", input.edition))?;
        let name = CrateName::normalize_dashes(input.name);
        let setting = settings.get(input.key).unwrap_or(&defaults);
        let mut env = setting.env.clone();
        if setting.generated {
            env.set("OUT_DIR", format!("/__laminaria_snapshot/{index}/$out"));
        }
        let mut file_set = FileSet::default();
        let mut root = None;
        for (&path, &source) in &input.files {
            if path.contains(['\\', '\0'])
                || path
                    .split('/')
                    .any(|segment| matches!(segment, "" | "." | ".."))
            {
                return Err(format!(
                    "crate `{}` has a non-normalized file path `{path}`",
                    input.key
                ));
            }
            let raw = u32::try_from(files.len())
                .ok()
                .filter(|&id| id <= ra_ap_span::EditionedFileId::MAX_FILE_ID)
                .ok_or("too many source files in Rust closure")?;
            let id = FileId::from_raw(raw);
            let vfs_path = if setting.generated {
                // Absolute VFS paths let RA resolve include!(concat!(env!("OUT_DIR"), ...)).
                // FileLoader only resolves names against this snapshot's FileSet.
                let absolute: AbsPathBuf = format!("/__laminaria_snapshot/{index}/{path}")
                    .parse()
                    .map_err(|_| format!("invalid absolute source path {path}"))?;
                VfsPath::from(absolute)
            } else {
                VfsPath::new_virtual_path(format!("/{index}/{path}"))
            };
            file_set.insert(id, vfs_path);
            change.change_file(id, Some(source.to_owned()));
            files.push(InputFile {
                crate_key: input.key,
                path,
                id: EditionedFileId::new(&db, id, edition),
            });
            if path == input.root {
                root = Some(id);
            }
        }
        let root = root.ok_or_else(|| {
            format!(
                "crate `{}` has no supplied root file `{}`",
                input.key, input.root
            )
        })?;
        root_keys.insert(root, input.key);
        let derive = derives.get(input.key);
        roots.push(SourceRoot::new_local(file_set));
        let id = graph.add_crate_root(
            root,
            edition,
            Some(name.clone().into()),
            None,
            setting.cfg.clone(),
            None,
            env,
            if setting.sysroot {
                CrateOrigin::Lang(input.name.into())
            } else {
                CrateOrigin::Local {
                    repo: None,
                    name: Some(name.symbol().clone()),
                }
            },
            Vec::new(),
            TargetKind::Lib {
                is_proc_macro: derive.is_some(),
            },
            cwd.clone(),
            workspace.clone(),
        );
        if let Some(derive) = derive {
            proc_macros.insert(id, Ok(derive.expansions()));
        }
        builder_ids.insert(input.key, id);
    }

    for input in inputs {
        for (&alias, &key) in &input.dependencies {
            let name = CrateName::new(alias)
                .map_err(|_| format!("invalid extern-prelude alias `{alias}`"))?;
            let dependency = builder_ids.get(key).ok_or_else(|| {
                format!("crate `{}` depends on missing crate key `{key}`", input.key)
            })?;
            graph
                .add_dep(
                    builder_ids[input.key],
                    DependencyBuilder::with_prelude(
                        name,
                        *dependency,
                        !settings.get(key).is_some_and(|setting| setting.sysroot)
                            || matches!(alias, "std" | "core"),
                        settings.get(key).is_some_and(|setting| setting.sysroot),
                    ),
                )
                .map_err(|error| error.to_string())?;
        }
        if prelude.is_some()
            && !derives.contains_key(input.key)
            && !input.dependencies.contains_key("core")
        {
            graph
                .add_dep(
                    builder_ids[input.key],
                    DependencyBuilder::new(
                        CrateName::normalize_dashes("core"),
                        builder_ids[DERIVE_PRELUDE_KEY],
                    ),
                )
                .map_err(|error| error.to_string())?;
        }
    }

    change.set_roots(roots);
    change.set_crate_graph(graph);
    change.set_proc_macros(proc_macros);
    change.apply(&mut db);
    let keys = base::all_crates(&db)
        .iter()
        .map(|&id| (id, root_keys[&id.data(&db).root_file_id]))
        .collect();
    Ok(Closure { db, keys, files })
}
