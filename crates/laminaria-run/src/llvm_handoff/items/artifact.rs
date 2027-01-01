//! Project the typed source graph into separately requested native outputs.
use super::*;
use laminaria_ir::ra_frontend::typed::{self, ArtifactKind, ArtifactRoots};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Receipt {
    #[serde(with = "digest_text")]
    pub(super) emit_action: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) object: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) seal_action: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) output: Fingerprint,
}

#[derive(Debug)]
pub struct ArtifactBuild {
    pub path: PathBuf,
    filename: String,
    pub object: PathBuf,
    pub items: BTreeSet<String>,
    pub emitted: bool,
    pub sealed: bool,
    executable: bool,
}

impl ArtifactBuild {
    /// Copy the output to a distribution directory under its ordinary filename.
    pub fn materialize(&self, directory: &Path) -> io::Result<PathBuf> {
        fs::create_dir_all(directory)?;
        let output = directory.join(&self.filename);
        atomic_write(directory, &output, &fs::read(&self.path)?, self.executable)?;
        Ok(output)
    }
}

#[derive(Debug)]
pub struct TypedItemBuild {
    pub analysis: typed::Metrics,
    pub artifacts: BTreeMap<String, ArtifactBuild>,
    pub metrics: ItemMetrics,
}

impl ItemHandoff {
    pub fn build_typed(&self, source: &typed::Snapshot, budget: u64) -> io::Result<TypedItemBuild> {
        self.build_typed_with_libraries(source, budget, &BTreeMap::new())
    }

    pub fn build_typed_with_libraries(
        &self,
        source: &typed::Snapshot,
        budget: u64,
        libraries: &BTreeMap<String, Vec<PathBuf>>,
    ) -> io::Result<TypedItemBuild> {
        let _claim = self.lock()?;
        let mut pending = source.analyze(budget)?;
        let analysis = std::mem::take(&mut pending.metrics);
        let typed::Analysis { graph, artifacts } = &*source.publish(pending)?;
        for (name, inputs) in libraries {
            let artifact = artifacts.get(name).ok_or_else(|| {
                invalid(format!(
                    "native link inputs name an unknown artifact {name}"
                ))
            })?;
            if matches!(artifact.kind, ArtifactKind::Staticlib) && !inputs.is_empty() {
                return Err(invalid(format!(
                    "native link inputs require a linked output; {name} requests a static archive"
                )));
            }
        }
        let before = self.snapshot()?;
        let mut next = Snapshot {
            llvm: self.llvm,
            ..Snapshot::default()
        };
        let mut packs = Packs::open(&self.root)?;
        let mut metrics = ItemMetrics::default();
        let nodes = graph.items().keys().map(String::as_str).collect();
        let (mut facts, _) = Self::describe_items(graph, &nodes, &mut packs, &mut next)?;
        let launches = AtomicU64::new(0);
        let mut worker = None;
        let mut results = BTreeMap::new();
        let built = (|| {
            for (name, roots) in artifacts {
                let filename = match roots.kind {
                    ArtifactKind::Cdylib => format!("lib{name}.so"),
                    ArtifactKind::Staticlib => format!("lib{name}.a"),
                    _ => name.clone(),
                };
                let native = NativeLinkInputs::from_libraries(
                    libraries.get(name).map_or(&[], Vec::as_slice),
                )?;
                let mut emission = Emission::new(graph, roots, &next)?;
                emission.run(self, &mut worker, &launches, &mut packs, &mut metrics)?;
                let native_key = if native.args.is_empty() {
                    None
                } else {
                    let digest = packs.fact("native-link-inputs", &serde_json::to_vec(&native)?);
                    register_fact(&mut facts, "native-link-inputs", name, digest)?;
                    Some(digest)
                };
                let (seal_action, output, sealed) = self.seal_artifact(
                    (roots.kind, &filename),
                    emission.object,
                    &native,
                    native_key,
                    &mut packs,
                    &mut metrics,
                )?;
                next.artifacts.insert(
                    name.clone(),
                    Receipt {
                        emit_action: emission.action,
                        object: emission.object,
                        seal_action,
                        output,
                    },
                );
                results.insert(
                    name.clone(),
                    ArtifactBuild {
                        path: self.blob_path(&output),
                        filename,
                        object: self.blob_path(&emission.object),
                        items: emission.members.into_iter().map(str::to_owned).collect(),
                        emitted: emission.emitted,
                        sealed,
                        executable: roots.kind.is_executable(),
                    },
                );
            }
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = built {
            packs.flush_actions(&mut metrics)?;
            return Err(error);
        }
        next.facts = facts
            .into_iter()
            .map(|((kind, name), blob)| FactRow(kind, name, blob))
            .collect();
        metrics.worker_launches = launches.load(Ordering::Relaxed);
        packs.flush_facts(&mut metrics)?;
        packs.flush_actions(&mut metrics)?;
        self.publish_snapshot(&before, &next, &mut metrics)?;
        Ok(TypedItemBuild {
            analysis,
            artifacts: results,
            metrics,
        })
    }

    fn seal_artifact(
        &self,
        (kind, filename): (ArtifactKind, &str),
        object: Fingerprint,
        native: &NativeLinkInputs,
        native_key: Option<Fingerprint>,
        packs: &mut Packs<'_>,
        metrics: &mut ItemMetrics,
    ) -> io::Result<(Fingerprint, Fingerprint, bool)> {
        let archive = matches!(kind, ArtifactKind::Staticlib);
        let tool = if archive {
            tool_inputs(
                &self.backend.llvm_bin,
                &["llvm-ar"],
                &[b"crsD"],
                &mut BTreeMap::new(),
            )?
        } else {
            self.runtime.identity
        };
        let kind_key = serde_json::to_vec(&kind)?;
        let mut fields = vec![tool.as_slice(), kind_key.as_slice(), object.as_slice()];
        let soname = matches!(kind, ArtifactKind::Cdylib).then_some(filename);
        if let Some(soname) = soname {
            fields.extend(
                LinuxRuntime::SHARED_FLAGS
                    .iter()
                    .map(|flag| flag.as_bytes()),
            );
            fields.push(soname.as_bytes());
        }
        fields.extend(native_key.iter().map(Fingerprint::as_slice));
        let action = address(b"typed-artifact-seal-v1", &fields);
        let executable = kind.is_executable();
        if let Some(output) = packs.get(action, executable) {
            native.verify()?;
            return Ok((action, output, false));
        }
        let object_path = self.blob_path(&object);
        let data = if archive {
            let scratch = Scratch::new(&self.backend.scratch)?;
            let archive_path = scratch.0.join("artifact.a");
            run_command(
                Command::new(self.backend.llvm_bin.join("llvm-ar"))
                    .arg("crsD")
                    .arg(&archive_path)
                    .arg(object_path),
            )?;
            metrics.transient.record(fs::metadata(&archive_path)?);
            fs::read(archive_path)?
        } else {
            self.runtime
                .link_elf(&self.backend, &[object_path], &native.args, metrics, soname)?
        };
        native.verify()?;
        let output = packs.put(action, &data, executable, metrics)?;
        Ok((action, output, true))
    }
}

struct Emission<'a> {
    graph: &'a RustItemGraph,
    roots: &'a ArtifactRoots,
    members: BTreeSet<&'a str>,
    statics: BTreeSet<&'a str>,
    action: Fingerprint,
    object: Fingerprint,
    emitted: bool,
}

impl<'a> Emission<'a> {
    fn new(
        graph: &'a RustItemGraph,
        roots: &'a ArtifactRoots,
        snapshot: &Snapshot,
    ) -> io::Result<Self> {
        let members = graph.reachable_from(roots.exports.values().map(String::as_str))?;
        let statics = members
            .iter()
            .flat_map(|member| graph.items()[*member].statics.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let exports = serde_json::to_vec(&(roots.kind.is_executable(), &roots.exports))?;
        let mut fields = vec![snapshot.llvm.as_slice(), exports.as_slice()];
        fields.extend(
            members
                .iter()
                .map(|name| snapshot.symbols[*name].a9.as_slice()),
        );
        fields.extend(
            statics
                .iter()
                .map(|name| snapshot.symbols[&format!("static {name}")].a9.as_slice()),
        );
        Ok(Self {
            graph,
            roots,
            members,
            statics,
            action: address(b"typed-artifact-emission-v1", &fields),
            object: [0; 32],
            emitted: false,
        })
    }

    fn run(
        &mut self,
        handoff: &ItemHandoff,
        worker: &mut Option<Worker>,
        launches: &AtomicU64,
        packs: &mut Packs<'_>,
        metrics: &mut ItemMetrics,
    ) -> io::Result<()> {
        if let Some(digest) = packs.get(self.action, false) {
            self.object = digest;
            return Ok(());
        }
        let mut module = self
            .graph
            .module_for(&self.members.iter().copied().collect::<Vec<_>>())?;
        module.exports.clear();
        let statics = self
            .statics
            .iter()
            .map(|&name| (name, self.graph.static_value(name)))
            .collect::<Vec<_>>();
        let ir = module.emit_artifact_llvm_ir(
            &statics,
            &self.roots.exports,
            self.roots.kind.is_executable(),
        )?;
        let data = handoff.emit_module(&ir, worker, launches)?;
        self.object = packs.put(self.action, &data, false, metrics)?;
        self.emitted = true;
        metrics.group_misses += 1;
        Ok(())
    }
}
