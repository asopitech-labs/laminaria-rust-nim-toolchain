//! Bind logical terminal references in temporary ELF link inputs.
use super::*;

pub(super) struct LinkBindings<'a> {
    graph: &'a RustItemGraph,
    implementations: BTreeMap<&'a str, Fingerprint>,
    tool: Option<Fingerprint>,
    inputs: BTreeMap<Fingerprint, Option<BoundInput>>,
}

struct BoundInput {
    key: Fingerprint,
    symbols: String,
}

impl<'a> LinkBindings<'a> {
    pub(super) fn new(
        graph: &'a RustItemGraph,
        implementations: BTreeMap<&'a str, Fingerprint>,
        tool: Option<Fingerprint>,
    ) -> Self {
        Self {
            graph,
            implementations,
            tool,
            inputs: BTreeMap::new(),
        }
    }

    pub(super) fn prepare(&mut self, objects: &[Fingerprint], packs: &Packs<'_>) -> io::Result<()> {
        use std::fmt::Write as _;

        if self.implementations.is_empty() {
            return Ok(());
        }
        let tool = self
            .tool
            .as_ref()
            .expect("terminal bindings require llvm-objcopy");
        for object in objects {
            let std::collections::btree_map::Entry::Vacant(input) = self.inputs.entry(*object)
            else {
                continue;
            };
            let imports =
                native_demand::retained_references(self.graph, &packs.object_location(object))?;
            let mut symbols = String::new();
            for name in imports {
                if let Some(implementation) = self.implementations.get(name) {
                    writeln!(
                        symbols,
                        "laminaria.{name} laminaria.{}",
                        terminal_name(implementation)
                    )
                    .unwrap();
                }
            }
            input.insert((!symbols.is_empty()).then(|| BoundInput {
                key: address(
                    b"typed-link-object-binding-v1",
                    &[tool, object, symbols.as_bytes()],
                ),
                symbols,
            }));
        }
        Ok(())
    }

    pub(super) fn is_terminal(&self, name: &str) -> bool {
        self.implementations.contains_key(name)
    }

    pub(super) fn key<'b>(&'b self, object: &'b Fingerprint) -> &'b Fingerprint {
        self.inputs
            .get(object)
            .and_then(Option::as_ref)
            .map_or(object, |input| &input.key)
    }

    pub(super) fn materialize(
        &self,
        object: &Fingerprint,
        backend: &LlvmIrBackend,
        packs: &Packs<'_>,
        metrics: &mut ItemMetrics,
    ) -> io::Result<PathBuf> {
        let original = packs.object_location(object);
        let Some(input) = self.inputs.get(object).and_then(Option::as_ref) else {
            return Ok(original);
        };
        let workspace = packs.object_scratch();
        let path = workspace.join(format!("bound-{}.o", hex(&input.key)));
        if !path.try_exists()? {
            let map = path.with_extension("syms");
            fs::write(&map, &input.symbols)?;
            metrics.transient.record(fs::metadata(&map)?);
            run_command(
                Command::new(backend.llvm_bin.join("llvm-objcopy"))
                    .arg("--redefine-syms")
                    .arg(&map)
                    .arg(&original)
                    .arg(&path),
            )?;
            metrics.transient.record(fs::metadata(&path)?);
        }
        Ok(path)
    }
}
