//! A10 optimizes shared definitions as IR before materializing native demand.
use super::*;
use laminaria_ir::llvm_ir_target::ScalarReturn;
use laminaria_ir::ra_frontend::typed::ArtifactRoots;
use laminaria_ir::types::{CollectionOp, Expr, LibraryOp, ValueType};
use object::{Object, ObjectSection, ObjectSymbol, RelocationTarget};

#[derive(Default)]
pub(super) struct NativeDemand<'g> {
    pub(super) fused: BTreeMap<String, NativeRoot<'g>>,
    pub(super) proof_fact: Option<FactRow>,
    pub(super) summary_inputs: BTreeSet<&'g str>,
    pub(super) proof_reads: BTreeMap<Vec<&'g str>, BTreeSet<&'g str>>,
}

pub(super) struct NativeRoot<'g> {
    pub(super) name: &'g str,
    pub(super) action: Fingerprint,
    pub(super) object: Fingerprint,
    pub(super) emitted: bool,
    pub(super) references: BTreeSet<&'g str>,
    pub(super) copies: Vec<&'g str>,
}

pub(super) struct FusionInputs<'a> {
    roots: BTreeMap<&'a str, &'a str>,
    sought: BTreeSet<&'a str>,
    members: BTreeSet<&'a str>,
}

impl<'a> FusionInputs<'a> {
    pub(super) fn possible_roots<'b>(
        &'b self,
        graph: &'b CodegenItems<'_>,
    ) -> impl Iterator<Item = (&'a str, &'a str)> + 'b {
        self.roots.iter().filter_map(move |(&artifact, &root)| {
            graph
                .item(root)
                .callees
                .iter()
                .any(|callee| self.sought.contains(callee.as_str()))
                .then_some((artifact, root))
        })
    }
}

/// Find the LLVM-proof consumers from the owned graph, before asking LLVM.
pub(super) fn fusion_inputs<'a>(
    graph: &'a CodegenItems<'_>,
    artifacts: &'a BTreeMap<String, ArtifactRoots>,
) -> io::Result<Option<FusionInputs<'a>>> {
    if artifacts.len() < 2 || graph.items().values().any(|item| !item.statics.is_empty()) {
        return Ok(None);
    }
    let mut roots = BTreeMap::new();
    for (artifact, view) in artifacts {
        let Some(root) = view.exports.get("main") else {
            continue;
        };
        if view.kind.is_executable()
            && view.exports.len() == 1
            && graph.signature(root).result == ValueType::I32
        {
            roots.insert(artifact.as_str(), root.as_str());
        }
    }
    if roots.len() < 2 {
        return Ok(None);
    }
    // A fused definition is private to the corresponding native main.
    // Exclude a root requested by any other artifact (even an archive).
    let mut users = BTreeMap::<&str, usize>::new();
    let mut library_exports = BTreeSet::new();
    for view in artifacts.values() {
        for member in graph.reachable_from(view.exports.values().map(String::as_str))? {
            *users.entry(member).or_default() += 1;
        }
        if !view.kind.is_executable() {
            library_exports.extend(view.exports.values().map(String::as_str));
        }
    }
    roots.retain(|_, root| users[root] == 1);
    let mut sought: BTreeSet<_> = roots
        .values()
        .flat_map(|root| &graph.item(root).callees)
        .map(String::as_str)
        .filter(|callee| users[callee] > 1 && !library_exports.contains(callee))
        .collect();
    if sought.is_empty() {
        return Ok(None);
    }
    let mut members = graph.reachable_from(sought.iter().copied())?;
    let opaque = callers_of_foreign_functions(graph, &members);
    if !sought.is_disjoint(&opaque) {
        sought.retain(|name| !opaque.contains(name));
        if sought.is_empty() {
            return Ok(None);
        }
        members = graph.reachable_from(sought.iter().copied())?;
    }
    if members.iter().any(|name| {
        let signature = graph.signature(name);
        signature.result != ValueType::I32
            || signature.params.iter().any(|ty| *ty != ValueType::I32)
            || !graph.item(name).layouts.is_empty()
    }) {
        return Ok(None);
    }
    Ok(Some(FusionInputs {
        roots,
        sought,
        members,
    }))
}

impl<'g> NativeDemand<'g> {
    pub(super) fn prepare(
        handoff: &ItemHandoff,
        graph: &'g CodegenItems<'_>,
        artifacts: &'g BTreeMap<String, ArtifactRoots>,
        (previous, snapshot): (&Snapshot, &Snapshot),
        packs: &mut Packs<'_>,
        metrics: &mut ItemMetrics,
    ) -> io::Result<Self> {
        let mut result = Self::default();
        if handoff.typed_codegen != TypedCodegenProfile::Optimized {
            return Ok(result);
        }
        let Some(FusionInputs {
            roots,
            sought,
            members,
        }) = fusion_inputs(graph, artifacts)?
        else {
            return Ok(result);
        };
        let launches = AtomicU64::new(0);
        let wanted = serde_json::to_vec(&sought)?;
        let mut fields = vec![handoff.llvm.as_slice(), wanted.as_slice()];
        fields.extend(
            members
                .iter()
                .map(|name| snapshot.symbols[*name].a9.as_slice()),
        );
        let key = hex(&address(b"typed-native-return-proofs-v1", &fields));
        let proofs = match previous
            .facts
            .iter()
            .find(|FactRow(kind, name, _)| kind == "native-return-proofs" && name == &key)
            .and_then(|FactRow(_, _, blob)| packs.payload(blob, "native-return-proofs"))
        {
            Some(data) => serde_json::from_slice(data)?,
            None => {
                let members = members.into_iter().collect::<Vec<_>>();
                let module = graph.module_for(&members)?;
                let ir = target_ir(&module.emit_typed_item_llvm_ir(&[])?);
                let bytes = Worker::start_summary(&handoff.worker, &launches)?.summarize(&ir)?;
                metrics.llvm_summary_items += members.len();
                result.summary_inputs.extend(members);
                decode_proofs(&bytes, &sought)?
            }
        };
        let digest = packs.fact("native-return-proofs", &serde_json::to_vec(&proofs)?);
        result.proof_fact = Some(FactRow("native-return-proofs".into(), key, digest));
        let mut worker = None;
        for (artifact, root) in roots {
            let applicable = graph
                .item(root)
                .callees
                .iter()
                .filter_map(|callee| {
                    let proof = *proofs.get(callee)?;
                    let proof = if !graph.reads_result_of(root, callee) {
                        // The result is dead. The proof already establishes
                        // that execution returns and has no observable effect.
                        ScalarReturn::Constant(0)
                    } else if matches!(proof, ScalarReturn::Constant(_)) {
                        return None;
                    } else {
                        proof
                    };
                    Some((callee.as_str(), proof))
                })
                .collect::<BTreeMap<_, _>>();
            if applicable.is_empty() {
                continue;
            }
            let copies = applicable.keys().copied().collect::<Vec<_>>();
            if let std::collections::btree_map::Entry::Vacant(reads) =
                result.proof_reads.entry(copies.clone())
            {
                reads.insert(graph.reachable_from(copies.iter().copied())?);
            }
            let evidence = serde_json::to_vec(&applicable)?;
            let action = address(
                b"typed-native-executable-root-v1",
                &[&handoff.llvm, &snapshot.symbols[root].a9, &evidence],
            );
            let (object, emitted) = if let Some(object) = packs.get(action, false) {
                (object, false)
            } else {
                let ir = graph
                    .module_for(&[root])?
                    .emit_typed_executable_root(root, &applicable)?;
                let bytes = handoff.emit_module(
                    &ir,
                    TypedCodegenProfile::Optimized,
                    &mut worker,
                    &launches,
                )?;
                metrics.llvm_items += 1;
                metrics.group_misses += 1;
                (packs.put_object(action, &bytes, metrics)?, true)
            };
            result.fused.insert(
                artifact.into(),
                NativeRoot {
                    name: root,
                    action,
                    object,
                    emitted,
                    references: retained_references(
                        graph,
                        &packs.materialize_object(&object, metrics)?,
                    )?,
                    copies,
                },
            );
        }
        metrics.worker_launches += launches.load(Ordering::Relaxed);
        Ok(result)
    }
}

fn callers_of_foreign_functions<'g>(
    graph: &'g CodegenItems<'_>,
    members: &BTreeSet<&'g str>,
) -> BTreeSet<&'g str> {
    let mut callers = BTreeMap::<_, Vec<_>>::new();
    let mut pending = Vec::new();
    for &name in members {
        let item = graph.item(name);
        for callee in &item.callees {
            callers.entry(callee.as_str()).or_default().push(name);
        }
        let mut foreign = false;
        item.body.body.walk_exprs(&mut |expr| {
            foreign |= matches!(
                expr,
                Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(_)), _, _)
            );
        });
        if foreign {
            pending.push(name);
        }
    }
    // A return proof must also establish that the call can be dropped. An
    // external call has no owned effect summary. Leave its callers native.
    let mut opaque = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if opaque.insert(name) {
            pending.extend(callers.get(name).into_iter().flatten().copied());
        }
    }
    opaque
}

/// Only owned ELF symbols matter here. CRT and undefined foreign names
/// continue through the ordinary native linker.
pub(super) fn retained_references<'g>(
    graph: &'g RustItemGraph,
    path: &Path,
) -> io::Result<BTreeSet<&'g str>> {
    let data = fs::read(path)?;
    let file = object::read::elf::ElfFile64::<object::Endianness>::parse(data.as_slice())
        .map_err(|error| invalid(error.to_string()))?;
    let mut references = BTreeSet::new();
    for section in file.sections() {
        for (_, relocation) in section.relocations() {
            let RelocationTarget::Symbol(index) = relocation.target() else {
                continue;
            };
            let symbol = file
                .symbol_by_index(index)
                .map_err(|error| invalid(error.to_string()))?;
            if !symbol.is_undefined() {
                continue;
            }
            let name = symbol.name().map_err(|error| invalid(error.to_string()))?;
            if let Some((owned, _)) = name
                .strip_prefix("laminaria.")
                .and_then(|name| graph.items().get_key_value(name))
            {
                references.insert(owned.as_str());
            }
        }
    }
    Ok(references)
}

fn decode_proofs(
    mut bytes: &[u8],
    wanted: &BTreeSet<&str>,
) -> io::Result<BTreeMap<String, ScalarReturn>> {
    let mut proofs = BTreeMap::new();
    while !bytes.is_empty() {
        let (head, tail) = bytes
            .split_at_checked(9)
            .ok_or_else(|| invalid("proof header"))?;
        let value = i32::from_le_bytes(head[1..5].try_into().unwrap());
        let length = u32::from_le_bytes(head[5..9].try_into().unwrap()) as usize;
        let (name, remaining) = tail
            .split_at_checked(length)
            .ok_or_else(|| invalid("proof name"))?;
        bytes = remaining;
        let name = std::str::from_utf8(name).map_err(|error| invalid(error.to_string()))?;
        if let Some(name) = name
            .strip_prefix("laminaria.")
            .filter(|name| wanted.contains(name))
        {
            let value = match head[0] {
                1 => ScalarReturn::Constant(value),
                2 => ScalarReturn::Argument(
                    usize::try_from(value).map_err(|error| invalid(error.to_string()))?,
                ),
                _ => return Err(invalid("proof kind")),
            };
            if proofs.insert(name.into(), value).is_some() {
                return Err(invalid("duplicate proof"));
            }
        }
    }
    Ok(proofs)
}
