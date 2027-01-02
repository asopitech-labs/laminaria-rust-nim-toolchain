//! Runtime observations rooted in one published typed graph.
use std::process::Output;

use laminaria_ir::ra_frontend::typed::{self, ArtifactKind};

use super::*;

const KIND: &str = "typed-test-coverage";
const FLUSH: &str = r#"source_filename = "laminaria coverage"
declare i64 @write(i32, i8*, i64)
define hidden void @laminaria.coverage.flush(i8* %data, i64 %length) {
  call i64 @write(i32 3, i8* %data, i64 %length)
  ret void
}
"#;

#[derive(Debug, Default, Serialize)]
pub struct TestCoverageReport {
    pub recorded: BTreeSet<String>,
    pub unavailable: BTreeMap<String, String>,
}

impl ItemHandoff {
    /// Run observation executables for the published test requests. The
    /// resulting fact belongs to that revision and those executable bytes.
    pub fn record_test_coverage(&self, source: &typed::Snapshot) -> io::Result<TestCoverageReport> {
        let scratch = Scratch::new(&self.backend.scratch)?;
        let scope = hex(&source.cache_scope()?);
        let (manifest, analysis, tests) = {
            let _claim = self.lock()?;
            let published = self.snapshot()?;
            let receipt = published
                .typed
                .get(&scope)
                .ok_or_else(|| invalid("no published typed graph for the test run"))?;
            let packs = Packs::open(&self.root)?;
            let cache = artifact::restore_cache(&packs, receipt)?
                .ok_or_else(|| invalid("published typed graph cannot be restored"))?;
            let analysis = cache.active_analysis()?;
            let mut tests = Vec::new();
            for (name, roots) in &analysis.artifacts {
                if !matches!(roots.kind, ArtifactKind::Test) {
                    continue;
                }
                let key = format!("{scope}/{name}");
                let output = published
                    .artifacts
                    .get(&key)
                    .ok_or_else(|| invalid("published test artifact is missing"))?
                    .output;
                let path = scratch.0.join(format!("old-{}", tests.len()));
                let bytes = fs::read(self.blob_path(&output))?;
                atomic_write(&scratch.0, &path, &bytes, true)?;
                tests.push((name.clone(), key, output, path));
            }
            (receipt.manifest, analysis, tests)
        };
        let mut report = TestCoverageReport::default();
        if tests.is_empty() {
            return Ok(report);
        }

        let graph = analysis
            .graph
            .codegen_items(self.typed_codegen == TypedCodegenProfile::Optimized)?;
        let mut worker = None;
        let launches = AtomicU64::new(0);
        let flush = scratch.0.join("coverage-flush.o");
        fs::write(
            &flush,
            self.emit_module(FLUSH, self.typed_codegen, &mut worker, &launches)?,
        )?;
        let mut coverage = BTreeMap::new();
        for (name, _, _, previous) in &tests {
            let result = (|| {
                let roots = &analysis.artifacts[name].exports;
                let root = roots
                    .get("main")
                    .ok_or_else(|| invalid("test has no executable root"))?;
                let members = graph
                    .reachable_from([root.as_str()])?
                    .into_iter()
                    .collect::<Vec<_>>();
                let statics: BTreeSet<_> = members
                    .iter()
                    .flat_map(|name| graph.item(name).statics.iter())
                    .collect();
                let statics = statics
                    .into_iter()
                    .map(|name| (name.as_str(), graph.static_value(name)))
                    .collect::<Vec<_>>();
                let module = graph
                    .module_for(&members)?
                    .emit_test_coverage(root, &statics)?;
                let object = scratch.0.join("coverage.o");
                fs::write(
                    &object,
                    self.emit_module(&module, self.typed_codegen, &mut worker, &launches)?,
                )?;
                let observed = scratch.0.join("coverage-test");
                self.runtime.link_elf(
                    &self.backend,
                    &[object, flush.clone()],
                    &[],
                    &mut ItemMetrics::default(),
                    ElfOutput {
                        path: &observed,
                        soname: None,
                        strip_static_symbols: false,
                    },
                )?;
                let bitmap = scratch.0.join("coverage-bitmap");
                let actual = Command::new("/bin/sh")
                    .args(["-c", "exec 3>\"$1\"; exec \"$2\"", "laminaria-coverage"])
                    .arg(&bitmap)
                    .arg(observed)
                    .output()?;
                let normal = Command::new(previous).output()?;
                if !same_result(&normal, &actual) {
                    return Err(invalid("observation executable changed the test result"));
                }
                test_members(&fs::read(bitmap)?, &members, root)
            })();
            match result {
                Ok(items) => {
                    report.recorded.insert(name.clone());
                    coverage.insert(name.clone(), items);
                }
                Err(error) => {
                    report.unavailable.insert(name.clone(), error.to_string());
                }
            }
        }

        let _claim = self.lock()?;
        let before = self.snapshot()?;
        if before
            .typed
            .get(&scope)
            .is_none_or(|receipt| receipt.manifest != manifest)
            || tests.iter().any(|(_, key, output, _)| {
                before
                    .artifacts
                    .get(key)
                    .is_none_or(|receipt| &receipt.output != output)
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "test graph was superseded during coverage collection",
            ));
        }
        let mut next = self.snapshot()?;
        let mut packs = Packs::open(&self.root)?;
        next.typed
            .get_mut(&scope)
            .expect("verified graph")
            .test_coverage = if coverage.is_empty() {
            None
        } else {
            let bytes = serde_json::to_vec(&coverage)?;
            Some(artifact::DigestRow(packs.fact(KIND, &bytes)))
        };
        packs.flush_facts(&mut ItemMetrics::default())?;
        self.publish_snapshot(&before, &next, &mut ItemMetrics::default())?;
        Ok(report)
    }
}

fn same_result(left: &Output, right: &Output) -> bool {
    left.status == right.status && left.stdout == right.stdout && left.stderr == right.stderr
}

fn test_members(bitmap: &[u8], members: &[&str], root: &str) -> io::Result<BTreeSet<String>> {
    if bitmap.len() != members.len() + 1
        || bitmap.last() != Some(&1)
        || !bitmap.iter().all(|&hit| hit <= 1)
    {
        return Err(invalid("test observation is incomplete"));
    }
    let covered: BTreeSet<_> = members
        .iter()
        .zip(bitmap)
        .filter(|(_, hit)| **hit == 1)
        .map(|(&name, _)| name.to_owned())
        .collect();
    if !covered.contains(root) {
        return Err(invalid("test observation omitted its entry"));
    }
    Ok(covered)
}
