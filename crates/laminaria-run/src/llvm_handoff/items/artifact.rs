//! Project the typed source graph into separately requested native outputs.
use super::*;
use laminaria_ir::llvm_ir_target::LoweredModule;
use laminaria_ir::ra_frontend::typed::{self, ArtifactKind, ArtifactRoots};
use native_demand::{retained_references, NativeDemand};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Receipt {
    #[serde(with = "digest_text")]
    pub(super) emit_action: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) object: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) seal_action: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) output: Fingerprint,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) units: Vec<Unit>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Unit(
    #[serde(with = "digest_text")] pub(super) Fingerprint,
    #[serde(with = "digest_text")] pub(super) Fingerprint,
);

pub(super) mod receipts {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct IndexedReceipt {
        #[serde(flatten)]
        receipt: Receipt,
        indices: Vec<usize>,
    }

    #[derive(Serialize, Deserialize)]
    struct IndexedReceipts {
        unit_table: Vec<Unit>,
        rows: BTreeMap<String, IndexedReceipt>,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StoredReceipts {
        Indexed(IndexedReceipts),
        Inline(BTreeMap<String, Receipt>),
    }

    pub(in super::super) fn serialize<S: serde::Serializer>(
        receipts: &BTreeMap<String, Receipt>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let count = receipts
            .values()
            .map(|receipt| receipt.units.len())
            .sum::<usize>();
        if count < 64 {
            return receipts.serialize(serializer);
        }
        let unit_table = receipts
            .values()
            .flat_map(|receipt| receipt.units.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if unit_table.len() == count {
            return receipts.serialize(serializer);
        }
        let rows = receipts
            .iter()
            .map(|(name, receipt)| {
                let indices = receipt
                    .units
                    .iter()
                    .map(|unit| {
                        unit_table
                            .binary_search(unit)
                            .expect("unit in shared table")
                    })
                    .collect();
                let receipt = Receipt {
                    units: Vec::new(),
                    ..receipt.clone()
                };
                (name.clone(), IndexedReceipt { receipt, indices })
            })
            .collect();
        IndexedReceipts { unit_table, rows }.serialize(serializer)
    }

    pub(in super::super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, Receipt>, D::Error> {
        use serde::de::Error as _;
        match StoredReceipts::deserialize(deserializer)? {
            StoredReceipts::Inline(receipts) => Ok(receipts),
            StoredReceipts::Indexed(index) => index
                .rows
                .into_iter()
                .map(|(name, mut row)| {
                    row.receipt.units = row
                        .indices
                        .into_iter()
                        .map(|position| {
                            index.unit_table.get(position).cloned().ok_or_else(|| {
                                D::Error::custom("artifact unit outside shared table")
                            })
                        })
                        .collect::<Result<_, _>>()?;
                    Ok((name, row.receipt))
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DigestRow(#[serde(with = "digest_text")] pub(super) Fingerprint);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct ItemReceipt {
    #[serde(with = "digest_text")]
    pub(super) body: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) observations: Fingerprint,
    #[serde(with = "digest_text")]
    pub(super) evidence: Fingerprint,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct FrontendReceipt {
    #[serde(with = "digest_text")]
    pub(super) manifest: Fingerprint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) object_partition: Option<DigestRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) test_coverage: Option<DigestRow>,
    pub(super) items: BTreeMap<String, ItemReceipt>,
    #[serde(with = "digest_text")]
    source: Fingerprint,
    retired: BTreeSet<DigestRow>,
    #[serde(default)]
    generation: u64,
}

/// A publication claim read before the owner captures source inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypedRevision {
    generation: u64,
    epoch: u64,
}

/// The object paths owned by one artifact view. Several rows can refer to
/// the same physical object, including across different artifact views.
#[derive(Clone, Debug, Default)]
pub struct ArtifactObjects(BTreeMap<String, Arc<PathBuf>>);

impl ArtifactObjects {
    pub fn get(&self, name: &str) -> Option<&PathBuf> {
        self.0.get(name).map(Arc::as_ref)
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &PathBuf)> {
        self.into_iter()
    }

    pub fn values(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.values().map(Arc::as_ref)
    }
}

impl std::ops::Index<&str> for ArtifactObjects {
    type Output = PathBuf;

    fn index(&self, name: &str) -> &Self::Output {
        self.0[name].as_ref()
    }
}

impl<'a> IntoIterator for &'a ArtifactObjects {
    type Item = (&'a String, &'a PathBuf);
    type IntoIter = std::iter::Map<
        std::collections::btree_map::Iter<'a, String, Arc<PathBuf>>,
        fn((&'a String, &'a Arc<PathBuf>)) -> Self::Item,
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(name, path)| (name, path.as_ref()))
    }
}

#[derive(Debug)]
pub struct ArtifactBuild {
    pub path: PathBuf,
    filename: String,
    /// Object containing the native ABI entry adapters, possibly fused with the entry.
    /// Packed object paths are materialized for the lifetime of this build result.
    pub object: PathBuf,
    /// Materialized item objects, whose filenames are their content addresses.
    pub item_objects: ArtifactObjects,
    pub items: BTreeSet<String>,
    pub emitted: bool,
    pub sealed: bool,
    executable: bool,
    _object_workspace: Arc<pack::PackedObjects>,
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
    pub diagnostics: Vec<typed::Diagnostic>,
    pub metrics: ItemMetrics,
    /// Graph items sent to LLVM for this build, excluding artifact adapters.
    pub llvm_inputs: BTreeSet<String>,
    pub llvm_summary_inputs: BTreeSet<String>,
}

impl ItemHandoff {
    /// Read the previously published graph and its native object partition.
    pub fn published_typed_cache(
        &self,
        source: &typed::Snapshot,
    ) -> io::Result<Option<typed::Cache>> {
        let claim = match File::open(self.root.join("lock")) {
            Ok(claim) => claim,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        claim.lock_shared()?;
        let Some(published) = self.read_snapshot()? else {
            return Ok(None);
        };
        let scope = hex(&source.cache_scope()?);
        let Some(receipt) = published.typed.get(&scope) else {
            return Ok(None);
        };
        let packs = Packs::open(&self.root)?;
        let Some(mut cache) = restore_cache(&packs, receipt)? else {
            return Ok(None);
        };
        if let Some(address) = &receipt.object_partition {
            let payload = packs
                .payload(&address.0, "typed-object-partition")
                .ok_or_else(|| invalid("published object partition is missing"))?;
            cache.restore_object_partition(payload)?;
        }
        if let Some(address) = &receipt.test_coverage {
            if let Some(payload) = packs.payload(&address.0, "typed-test-coverage") {
                cache.restore_test_coverage(payload)?;
            }
        }
        Ok(Some(cache))
    }

    pub fn build_typed(&self, source: &typed::Snapshot, budget: u64) -> io::Result<TypedItemBuild> {
        self.build_typed_with_libraries(source, budget, &BTreeMap::new())
    }

    pub fn build_typed_with_libraries(
        &self,
        source: &typed::Snapshot,
        budget: u64,
        libraries: &BTreeMap<String, Vec<PathBuf>>,
    ) -> io::Result<TypedItemBuild> {
        self.build_typed_inner(source, budget, libraries, None)
    }

    pub fn typed_revision(&self) -> io::Result<TypedRevision> {
        let _claim = self.lock()?;
        let snapshot = self.snapshot()?;
        Ok(TypedRevision {
            generation: snapshot.typed_generation,
            epoch: snapshot.typed_epoch,
        })
    }

    pub fn build_typed_at(
        &self,
        revision: TypedRevision,
        source: &typed::Snapshot,
        budget: u64,
        libraries: &BTreeMap<String, Vec<PathBuf>>,
    ) -> io::Result<TypedItemBuild> {
        self.build_typed_inner(source, budget, libraries, Some(revision))
    }

    fn build_typed_inner(
        &self,
        source: &typed::Snapshot,
        budget: u64,
        libraries: &BTreeMap<String, Vec<PathBuf>>,
        revision: Option<TypedRevision>,
    ) -> io::Result<TypedItemBuild> {
        let _claim = self.lock()?;
        let before = self.snapshot()?;
        let scope = hex(&source.cache_scope()?);
        let previous = before.typed.get(&scope);
        if revision.is_some_and(|revision| {
            let generation = previous.map_or(0, |last| {
                if last.generation == 0 {
                    before.typed_generation
                } else {
                    last.generation
                }
            });
            revision.epoch != before.typed_epoch || revision.generation < generation
        }) {
            return Err(stale_source());
        }
        let mut metrics = ItemMetrics::default();
        pack::remove_stages(&self.root)?;
        let mut packs = Packs::open(&self.root)?;
        let (mut pending, cache) = {
            let restored = previous
                .map(|receipt| restore_cache(&packs, receipt))
                .transpose()?
                .flatten();
            source.analyze_for_cache(budget, restored.as_ref(), |digest| {
                if revision.is_none()
                    && previous.is_some_and(|last| last.retired.contains(&DigestRow(digest)))
                {
                    return Err(stale_source());
                }
                Ok(())
            })?
        };
        let analysis = std::mem::take(&mut pending.metrics);
        let typed_analysis = source.publish(pending)?;
        let artifacts = &typed_analysis.artifacts;
        let optimized = self.typed_codegen == TypedCodegenProfile::Optimized;
        let closed = self.objcopy.is_some()
            && libraries.values().all(Vec::is_empty)
            && artifacts.values().all(|view| view.kind.is_executable());
        let codegen = artifact_codegen(typed_analysis.as_ref(), optimized, closed)?;
        let graph = &codegen;
        let object_workspace = packs.pack_objects(&self.backend.scratch)?;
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
        let mut next = Snapshot {
            llvm: self.llvm,
            artifacts: before.artifacts.clone(),
            typed: before.typed.clone(),
            typed_generation: before.typed_generation,
            typed_epoch: before.typed_epoch,
            ..Snapshot::default()
        };
        // Earlier indexes did not record the scope of artifact receipts.
        // With one scope the owner is known. Other legacy receipts remain
        // reusable by action address until GC, but have no named root.
        next.artifacts = std::mem::take(&mut next.artifacts)
            .into_iter()
            .filter_map(|(name, receipt)| {
                if name.contains('/') {
                    Some((name, receipt))
                } else if before.typed.len() == 1 {
                    let (owner, _) = before.typed.first_key_value()?;
                    Some((format!("{owner}/{name}"), receipt))
                } else {
                    None
                }
            })
            .collect();
        let source_digest = cache.input_digest()?;
        let mut retired = previous
            .map(|last| last.retired.clone())
            .unwrap_or_default();
        let mut generation = previous.map_or(0, |last| last.generation);
        if previous.is_none_or(|last| last.source != source_digest) {
            if let Some(last) = previous {
                retired.insert(DigestRow(last.source));
            }
            retired.remove(&DigestRow(source_digest));
            next.typed_generation = next
                .typed_generation
                .checked_add(1)
                .ok_or_else(|| invalid("typed revision counter overflow"))?;
            generation = next.typed_generation;
        } else if generation == 0 {
            generation = before.typed_generation;
        }
        let manifest = packs.fact("typed-source-manifest", &cache.encode_manifest()?);
        let mut items = BTreeMap::new();
        for item in cache.encode_items() {
            let item = item?;
            items.insert(
                item.name.to_owned(),
                ItemReceipt {
                    body: packs.fact("body", &item.body),
                    observations: packs.fact("typed-observations", &item.observations),
                    evidence: packs.fact("typed-evidence", &item.evidence),
                },
            );
        }
        drop(cache);
        next.typed.insert(
            scope.clone(),
            FrontendReceipt {
                manifest,
                object_partition: None,
                test_coverage: None,
                items,
                source: source_digest,
                retired,
                generation,
            },
        );
        let nodes = if graph.has_projections() {
            graph.reachable_from(
                artifacts
                    .values()
                    .flat_map(|view| view.exports.values().map(String::as_str)),
            )?
        } else {
            graph.items().keys().map(String::as_str).collect()
        };
        let (mut facts, statics) = Self::describe_items(
            graph,
            &nodes,
            |kind, data| packs.fact(kind, data),
            &mut next,
        )?;
        let native_demand = if libraries.values().all(Vec::is_empty) {
            NativeDemand::prepare(
                self,
                graph,
                artifacts,
                (&before, &next),
                &mut packs,
                &mut metrics,
            )?
        } else {
            NativeDemand::default()
        };
        let source_partition = native_demand.proof_fact.is_none();
        if let Some(FactRow(kind, name, digest)) = native_demand.proof_fact {
            register_fact(&mut facts, &kind, &name, digest)?;
        }
        let mut emissions = BTreeMap::new();
        let mut pending: BTreeSet<_> = statics.iter().map(String::as_str).collect();
        let mut newly_emitted = BTreeSet::new();
        let mut llvm_inputs = BTreeSet::new();
        let private_entries = if graph.shares_bodies() && native_demand.fused.is_empty() {
            private_executable_entries(graph, &nodes, artifacts)
        } else {
            BTreeSet::new()
        };
        for (name, roots) in artifacts {
            let entry = roots
                .exports
                .get("main")
                .map(String::as_str)
                .filter(|name| private_entries.contains(name));
            let emission = Emission::new(graph, roots, &next, entry)?;
            if let Some(fused) = native_demand.fused.get(name) {
                pending.extend(fused.references.iter().copied());
                let row = next.symbols.get_mut(fused.name).expect("fused root");
                row.action = fused.action;
                row.object = fused.object;
                if fused.emitted {
                    newly_emitted.insert(fused.name);
                    llvm_inputs.insert(fused.name);
                }
            } else {
                pending.extend(
                    emission
                        .members
                        .iter()
                        .copied()
                        .filter(|name| Some(*name) != emission.entry),
                );
            }
            emissions.insert(name, emission);
        }
        // Fused roots discover native demand from emitted relocations.
        let mut externally_used_homes = Vec::new();
        let (mut shared_jobs, implementations) = if optimized && native_demand.fused.is_empty() {
            plan_shared_jobs(
                graph,
                &typed_analysis,
                &emissions,
                closed,
                &next,
                &mut externally_used_homes,
            )?
        } else {
            (Vec::new(), BTreeMap::new())
        };
        for job in &shared_jobs {
            for member in &job.members {
                pending.remove(member);
            }
        }
        let mut native_edges = BTreeMap::new();
        let mut ready = BTreeSet::new();
        while !pending.is_empty() || !shared_jobs.is_empty() {
            let mut jobs = std::mem::take(&mut shared_jobs);
            jobs.extend(
                std::mem::take(&mut pending)
                    .into_iter()
                    .filter(|name| ready.insert(*name))
                    .map(|name| Job::new(vec![name], &next, &self.llvm, Some(self.typed_codegen))),
            );
            for (job, object, emitted) in
                self.compile(graph, &mut packs, &mut metrics, &next, jobs)?
            {
                if emitted {
                    llvm_inputs.extend(job.inputs().iter().copied());
                }
                for &name in &job.members {
                    let row = next.symbols.get_mut(name).expect("planned item");
                    row.action = job.key;
                    row.object = object;
                    if emitted {
                        newly_emitted.insert(name);
                    }
                }
                let path = packs.materialize_object(&object, &mut metrics)?;
                if !native_demand.fused.is_empty() {
                    let references = retained_references(graph, &path)?;
                    pending.extend(references.difference(&ready).copied());
                    native_edges.insert(job.members[0], references);
                }
            }
        }
        let mut bindings = bindings::LinkBindings::new(graph, implementations, self.objcopy);
        let launches = AtomicU64::new(0);
        let mut sealed_artifacts = Vec::new();
        let built = (|| {
            {
                let mut worker = None;
                for (name, emission) in &mut emissions {
                    if let Some(fused) = native_demand.fused.get(name.as_str()) {
                        emission.action = fused.action;
                        emission.object = fused.object;
                        emission.emitted = fused.emitted;
                    } else {
                        emission.run(self, &mut worker, &launches, &mut packs, &mut metrics)?;
                        if let Some(root) = emission.entry {
                            let row = next.symbols.get_mut(root).expect("executable entry");
                            row.action = emission.action;
                            row.object = emission.object;
                            if emission.emitted {
                                newly_emitted.insert(root);
                                llvm_inputs.insert(root);
                                metrics.llvm_items += 1;
                            }
                        }
                    }
                }
            }
            for (name, emission) in emissions {
                let roots = emission.roots;
                let filename = match roots.kind {
                    ArtifactKind::Cdylib => format!("lib{name}.so"),
                    ArtifactKind::Staticlib => format!("lib{name}.a"),
                    _ => name.clone(),
                };
                let native = NativeLinkInputs::from_libraries(
                    libraries.get(name).map_or(&[], Vec::as_slice),
                )?;
                let native_members = native_demand.fused.get(name).map(|fused| {
                    let mut members = BTreeSet::from([fused.name]);
                    let mut pending = fused.references.iter().copied().collect::<Vec<_>>();
                    while let Some(symbol) = pending.pop() {
                        if members.insert(symbol) {
                            pending.extend(native_edges[symbol].iter().copied());
                        }
                    }
                    members
                });
                let members = native_members.as_ref().unwrap_or(&emission.members);
                packs.materialize_object(&emission.object, &mut metrics)?;
                let native_key = if native.args.is_empty() {
                    None
                } else {
                    let digest = packs.fact("native-link-inputs", &serde_json::to_vec(&native)?);
                    register_fact(&mut facts, "native-link-inputs", name, digest)?;
                    Some(digest)
                };
                let ordered_objects = members
                    .iter()
                    .copied()
                    .map(std::borrow::Cow::Borrowed)
                    .chain(
                        emission
                            .statics
                            .iter()
                            .map(|name| std::borrow::Cow::Owned(format!("static {name}"))),
                    )
                    .map(|name| {
                        let row = &next.symbols[name.as_ref()];
                        (name, Unit(row.action, row.object))
                    })
                    .collect::<BTreeMap<_, _>>();
                let mut addressed = BTreeSet::new();
                let units = ordered_objects
                    .into_values()
                    .filter(|unit| addressed.insert(unit.clone()))
                    .collect::<Vec<_>>();
                let objects = std::iter::once(emission.object)
                    .chain(
                        units
                            .iter()
                            .map(|unit| unit.1)
                            .filter(|object| *object != emission.object),
                    )
                    .collect::<Vec<_>>();
                let (seal_action, output, sealed) = self.seal_artifact(
                    (roots.kind, &filename),
                    &objects,
                    &native,
                    (native_key, &mut bindings),
                    &mut packs,
                    &mut metrics,
                )?;
                next.artifacts.insert(
                    format!("{scope}/{name}"),
                    Receipt {
                        emit_action: emission.action,
                        object: emission.object,
                        seal_action,
                        output,
                        units,
                    },
                );
                sealed_artifacts.push((name, filename, emission, native_members, (output, sealed)));
            }
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = built {
            packs.flush_actions(&mut metrics)?;
            return Err(error);
        }
        // Expand per-artifact paths for the caller after all linkers have exited.
        let mut object_paths = BTreeMap::new();
        let mut partition = BTreeMap::<Fingerprint, BTreeSet<String>>::new();
        let mut materialized = BTreeSet::new();
        let results = sealed_artifacts
            .into_iter()
            .map(
                |(name, filename, emission, native_members, (output, sealed))| {
                    let members = native_members.as_ref().unwrap_or(&emission.members);
                    let item_objects = members
                        .iter()
                        .map(|name| (*name).to_owned())
                        .chain(emission.statics.iter().map(|name| format!("static {name}")))
                        .map(|name| {
                            let row = &next.symbols[&name];
                            materialized.insert(name.clone());
                            // Independent terminal names can share the same
                            // producer without being emitted in one module.
                            if !bindings.is_terminal(&name) {
                                partition
                                    .entry(row.action)
                                    .or_default()
                                    .insert(name.clone());
                            }
                            let path = object_paths
                                .entry(row.object)
                                .or_insert_with(|| Arc::new(packs.object_location(&row.object)));
                            (name, path.clone())
                        })
                        .collect();
                    (
                        name.clone(),
                        ArtifactBuild {
                            path: self.blob_path(&output),
                            filename,
                            object: packs.object_location(&emission.object),
                            emitted: emission.emitted
                                || members.iter().any(|name| newly_emitted.contains(name)),
                            items: emission
                                .typed_members
                                .unwrap_or(emission.members)
                                .into_iter()
                                .map(str::to_owned)
                                .collect(),
                            item_objects: ArtifactObjects(item_objects),
                            sealed,
                            executable: emission.roots.kind.is_executable(),
                            _object_workspace: object_workspace.clone(),
                        },
                    )
                },
            )
            .collect();
        let stable_literal_returns = materialized
            .iter()
            .filter(|name| {
                source_partition
                    && graph.items().contains_key(name.as_str())
                    && graph.stable_literal_return(name)
            })
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut groups: Vec<_> = partition
            .into_values()
            .filter(|members| members.len() > 1)
            .collect();
        let mut native = typed::NativePlacement {
            externally_used_homes,
            ..typed::NativePlacement::default()
        };
        for name in &materialized {
            if let Some(original) = typed_analysis.graph.items().get(name) {
                let projected = graph.item(name);
                if original.callees != projected.callees {
                    native.calls.insert(name.clone(), projected.callees.clone());
                }
            }
        }
        for (name, provider) in graph.body_aliases() {
            native
                .aliases
                .entry(provider.to_owned())
                .or_default()
                .insert(name.to_owned());
        }
        let mut copies = BTreeMap::<BTreeSet<&str>, BTreeSet<String>>::new();
        for (name, provider) in graph.forwarded_bodies() {
            if materialized.contains(name) {
                copies
                    .entry(BTreeSet::from([provider]))
                    .or_default()
                    .insert(name.to_owned());
            }
        }
        for root in native_demand.fused.values() {
            copies
                .entry(native_demand.proof_reads[&root.copies].clone())
                .or_default()
                .insert(root.name.to_owned());
        }
        native.copies = copies
            .into_iter()
            .map(|(inputs, readers)| typed::CopyReaders {
                inputs: inputs.into_iter().map(str::to_owned).collect(),
                readers,
            })
            .collect();
        if source_partition {
            native.stable_body_providers = materialized
                .iter()
                .filter(|name| {
                    graph
                        .items()
                        .get(name.as_str())
                        .is_some_and(|item| !item.callees.is_empty())
                        && graph.stable_body_provider(name)
                })
                .cloned()
                .collect();
            native.stable_terminals = materialized
                .iter()
                .filter(|name| bindings.is_terminal(name) && graph.stable_terminal_arguments(name))
                .cloned()
                .collect();
        }
        if graph
            .items()
            .keys()
            .any(|name| !materialized.contains(name))
        {
            native.materialized = Some(materialized);
        }
        {
            // Membership is stable when the object changes bytes but keeps the same items.
            groups.sort_unstable();
            let partition = typed::ObjectPartition {
                groups,
                stable_literal_returns,
                native: Some(native),
            };
            let address = packs.fact("typed-object-partition", &serde_json::to_vec(&partition)?);
            next.typed
                .get_mut(&scope)
                .expect("current typed graph")
                .object_partition = Some(DigestRow(address));
        }
        if let Some(previous) = previous.filter(|previous| previous.manifest == manifest) {
            if artifacts.keys().all(|name| {
                let name = format!("{scope}/{name}");
                before.artifacts.get(&name).map(|row| row.output)
                    == next.artifacts.get(&name).map(|row| row.output)
            }) {
                next.typed
                    .get_mut(&scope)
                    .expect("current typed graph")
                    .test_coverage = previous.test_coverage.clone();
            }
        }
        next.facts = facts
            .into_iter()
            .filter(|((kind, _), _)| !matches!(kind.as_str(), "body" | "typed-observations"))
            .map(|((kind, name), blob)| FactRow(kind, name, blob))
            .collect();
        // The shared graph roots body and observation facts. Artifact
        // receipts already root each object's action and content address.
        next.symbols.clear();
        metrics.worker_launches += launches.load(Ordering::Relaxed);
        packs.flush_facts(&mut metrics)?;
        packs.flush_actions(&mut metrics)?;
        self.publish_snapshot(&before, &next, &mut metrics)?;
        if packs.needs_compaction(&next)? {
            packs.evict(&next, &mut metrics)?;
        }
        metrics.cas_allocated = physical_allocation(&self.root)?;
        Ok(TypedItemBuild {
            analysis,
            diagnostics: typed_analysis.diagnostics.clone(),
            artifacts: results,
            metrics,
            llvm_inputs: llvm_inputs.into_iter().map(str::to_owned).collect(),
            llvm_summary_inputs: native_demand
                .summary_inputs
                .into_iter()
                .map(str::to_owned)
                .collect(),
        })
    }

    fn seal_artifact(
        &self,
        (kind, filename): (ArtifactKind, &str),
        objects: &[Fingerprint],
        native: &NativeLinkInputs,
        (native_key, bindings): (Option<Fingerprint>, &mut bindings::LinkBindings<'_>),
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
        bindings.prepare(objects, packs)?;
        let mut fields = vec![tool.as_slice(), kind_key.as_slice()];
        fields.extend(objects.iter().map(|object| bindings.key(object).as_slice()));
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
        let executable = kind.is_executable();
        let strip_static_symbols = executable && self.strip_typed_executables;
        if strip_static_symbols {
            fields.push(LinuxRuntime::STRIP_STATIC_SYMBOLS.as_bytes());
        }
        let action = address(b"typed-artifact-seal-v2", &fields);
        if let Some(output) = packs.get(action, executable) {
            native.verify()?;
            return Ok((action, output, false));
        }
        let object_paths = objects
            .iter()
            .map(|object| bindings.materialize(object, &self.backend, packs, metrics))
            .collect::<io::Result<Vec<_>>>()?;
        let stage = Scratch::with_prefix(&self.root, ".stage-native")?;
        let output = stage.0.join(if archive { "artifact.a" } else { "linked" });
        if archive {
            run_command(
                Command::new(self.backend.llvm_bin.join("llvm-ar"))
                    .arg("crsD")
                    .arg(&output)
                    .args(&object_paths),
            )?;
        } else {
            metrics.link_object_inputs += object_paths.len();
            self.runtime.link_elf(
                &self.backend,
                &object_paths,
                &native.args,
                metrics,
                ElfOutput {
                    path: &output,
                    soname,
                    strip_static_symbols,
                },
            )?;
        }
        native.verify()?;
        let output = packs.put_staged(action, &output, executable, metrics)?;
        Ok((action, output, true))
    }
}

fn physical_allocation(path: &Path) -> io::Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    let mut blocks = metadata.blocks();
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            blocks += physical_allocation(&entry?.path())? / 512;
        }
    }
    Ok(blocks * 512)
}

fn stale_source() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "typed source revision has been superseded",
    )
}

pub(super) fn restore_cache(
    packs: &Packs<'_>,
    receipt: &FrontendReceipt,
) -> io::Result<Option<typed::Cache>> {
    let Some(manifest) = packs.payload(&receipt.manifest, "typed-source-manifest") else {
        return Ok(None);
    };
    let Some(items) = receipt
        .items
        .iter()
        .map(|(name, row)| {
            Some(typed::ItemPayloads {
                name,
                body: packs.payload(&row.body, "body")?.into(),
                observations: packs
                    .payload(&row.observations, "typed-observations")?
                    .into(),
                evidence: packs.payload(&row.evidence, "typed-evidence")?.into(),
            })
        })
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    typed::Cache::decode(manifest, items)
}

pub(super) fn private_executable_entries<'a>(
    graph: &'a CodegenItems<'_>,
    nodes: &BTreeSet<&str>,
    artifacts: &'a BTreeMap<String, ArtifactRoots>,
) -> BTreeSet<&'a str> {
    use laminaria_ir::types::{CollectionOp, Expr, LibraryOp};

    let mut imported = BTreeSet::new();
    for &name in nodes {
        let item = graph.item(name);
        imported.extend(item.callees.iter().map(String::as_str));
        // Foreign declarations can name the native symbol explicitly.
        let mut names = Vec::new();
        item.body.body.walk_exprs(&mut |expr| {
            if let Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(function)), _, _) =
                expr
            {
                if let Some(owned) = function.symbol.strip_prefix("laminaria.") {
                    names.push(owned.to_owned());
                }
            }
        });
        for name in names {
            if let Some((symbol, _)) = graph.items().get_key_value(&name) {
                imported.insert(symbol.as_str());
            }
        }
    }
    let mut requests = BTreeMap::<_, usize>::new();
    for view in artifacts.values() {
        for entry in view.exports.values() {
            *requests.entry(entry.as_str()).or_default() += 1;
        }
    }
    requests
        .into_iter()
        .filter(|(name, times)| *times == 1 && !imported.contains(name))
        .map(|(name, _)| name)
        .collect()
}

pub(super) fn artifact_codegen(
    analysis: &typed::Analysis,
    optimized: bool,
    closed: bool,
) -> io::Result<CodegenItems<'_>> {
    let mut codegen = analysis.graph.codegen_items(optimized)?;
    if optimized && closed && analysis.artifacts.len() > 1 {
        codegen.project_shared_executables(
            analysis
                .artifacts
                .values()
                .map(|view| view.exports.values().map(String::as_str)),
        )?;
    }
    Ok(codegen)
}

pub(super) fn plan_shared_jobs<'a>(
    graph: &'a CodegenItems<'a>,
    analysis: &'a typed::Analysis,
    emissions: &BTreeMap<&String, Emission<'a>>,
    closed: bool,
    snapshot: &Snapshot,
    externally_used_homes: &mut Vec<BTreeSet<String>>,
) -> io::Result<(Vec<Job<'a>>, BTreeMap<&'a str, Fingerprint>)> {
    let placement = cluster::shared_regions(
        graph,
        emissions
            .values()
            .map(|emission| (&emission.members, emission.roots)),
        closed,
        |name| analysis.declaration_scope(name),
    );
    externally_used_homes.extend(
        placement
            .externally_used
            .into_iter()
            .map(|members| members.into_iter().map(str::to_owned).collect()),
    );
    let mut implementations = BTreeMap::new();
    let mut bodies = BTreeMap::<_, Vec<_>>::new();
    for name in placement.terminals {
        let body = &graph.item(name).body;
        let ir = serde_json::to_vec(&(&body.params, &body.return_type, &body.body))?;
        let key = address(
            b"typed-A10-terminal-v2",
            &[&snapshot.llvm, &snapshot.symbols[name].abi_inputs, &ir],
        );
        implementations.insert(name, key);
        bodies.entry(key).or_default().push(name);
    }
    let mut jobs = bodies
        .into_iter()
        .map(|(key, names)| Job::terminal(names, key))
        .collect::<Vec<_>>();
    for region in placement.regions {
        jobs.push(Job::shared_region(region, snapshot, &snapshot.llvm)?);
    }
    Ok((jobs, implementations))
}

pub(super) struct Emission<'a> {
    graph: &'a CodegenItems<'a>,
    roots: &'a ArtifactRoots,
    pub(super) entry: Option<&'a str>,
    pub(super) members: BTreeSet<&'a str>,
    typed_members: Option<BTreeSet<&'a str>>,
    pub(super) statics: BTreeSet<&'a str>,
    pub(super) action: Fingerprint,
    object: Fingerprint,
    emitted: bool,
}

impl<'a> Emission<'a> {
    pub(super) fn new(
        graph: &'a CodegenItems<'_>,
        roots: &'a ArtifactRoots,
        snapshot: &Snapshot,
        entry: Option<&'a str>,
    ) -> io::Result<Self> {
        let members = graph.reachable_from(roots.exports.values().map(String::as_str))?;
        let entry = entry.filter(|_| {
            members
                .iter()
                .any(|member| graph.is_shared_producer(member))
        });
        let typed_members = graph
            .has_projections()
            .then(|| {
                RustItemGraph::reachable_from(graph, roots.exports.values().map(String::as_str))
            })
            .transpose()?;
        let statics = members
            .iter()
            .flat_map(|member| graph.item(member).statics.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let exports = serde_json::to_vec(&(roots.kind.is_executable(), &roots.exports))?;
        let mut fields = vec![snapshot.llvm.as_slice(), exports.as_slice()];
        let signatures = serde_json::to_vec(
            &roots
                .exports
                .values()
                .map(|name| (name, graph.signature(name)))
                .collect::<Vec<_>>(),
        )?;
        fields.push(&signatures);
        let action = match entry {
            Some(root) => address(
                b"typed-executable-entry-adapter",
                &[&snapshot.llvm, &snapshot.symbols[root].a9],
            ),
            None => address(b"typed-artifact-adapter-v1", &fields),
        };
        Ok(Self {
            graph,
            roots,
            entry,
            members,
            typed_members,
            statics,
            action,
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
        let ir = if let Some(root) = self.entry {
            self.graph
                .module_for(&[root])?
                .emit_typed_executable_root(root, &BTreeMap::new())?
        } else {
            let module = LoweredModule {
                program: Default::default(),
                imports: self
                    .roots
                    .exports
                    .values()
                    .map(|name| (name.clone(), self.graph.signature(name).clone()))
                    .collect(),
                exports: Default::default(),
            };
            module.emit_artifact_adapters(&self.roots.exports, self.roots.kind.is_executable())?
        };
        let data = handoff.emit_module(&ir, TypedCodegenProfile::Optimized, worker, launches)?;
        self.object = packs.put_object(self.action, &data, metrics)?;
        self.emitted = true;
        metrics.group_misses += 1;
        Ok(())
    }
}
