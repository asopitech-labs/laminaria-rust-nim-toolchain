# Issue #50 R2 — matched resource evidence for the locked Rust executable

## Goal

Decide whether executable-root feedback removes actual compiler work while
preserving the R0 executable behavior, and whether the resulting end-to-end
resource difference is distinguishable on Linux x86_64. This is the immediate
M1-W5 precursor enabled by the R1 native artifact graph.

## Checkpoints

| Result | Consumes | Must preserve | Evidence | Enables |
| --- | --- | --- | --- | --- |
| A matched eager/feedback pair uses the same fixture and owned graph | R0 sources and oracle, R1 action construction, Nim planner and executor | Same target, concurrency budget, source snapshots and retained action definitions. Cargo produces the reference oracle outside the timed samples. | Each worker starts with an empty artifact store, validates its plan and receipt, and directly executes the published ELF with an empty environment. Both outputs match the oracle. | Resource comparison on equivalent artifacts |
| Measure fresh workers in alternating pairs | Validated pair and existing Level 1 Run tracer | Same host, toolchain, probe, output filesystem and preparation. No resource-based assertion in routine CI. | Versioned raw Run and artifact inventory per sample, exact executable and stdout, plan and successful action IDs, and one experiment manifest. | Recover the raw resource distribution and the reason for the avoided work |
| Decide at the observed boundary | Alternating samples and successful dispatch difference | Keep process-tree totals distinct from causal dispatch evidence. Preserve the mixed-ecosystem M1 acceptance conditions. | Compare paired deltas and verify that the eager-only nodes are the test-only fold lowering and its dependent object action. State whether the samples distinguish a resource advantage. | Retain or revise early pruning for this slice and identify the next discriminating workload |

## Reproduce

From the repository root on Linux x86_64 with Cargo, Nim and the platform C
link driver available, choose a fresh directory under the ignored `runs/`
tree.

```sh
LAMINARIA_R2_RESULTS=runs/r2-fixture-bin \
  cargo test --release -p laminaria-run --test rust_cross_layer_test \
  r2_fixture_measurement::measure_r2_fixture_bin -- --ignored --exact --nocapture
```

The same command can run in `laminaria-bootstrap` for a container-class
comparison. Keep the raw batch together. The `complete` marker means every
sample exited successfully, matched the reference stdout, and passed the
paired action checks. For each pair and mode, the nested `run.json` holds
the timestamps and aggregate resources, `actions.json` holds the plan and
receipt, and `fixture-bin` and `fixture.stdout` preserve the observed artifact
and output. Compute wall time from the root process end minus start and CPU
from user plus system time. The artifact inventory gives the final ELF size
and digest.

The timed boundary includes worker startup, Cargo metadata, source discovery,
planning, dispatch, linking, execution and worker evidence writes. It excludes
compiling the harness and planner, running the Cargo oracle, and the parent
tracer's artifact inventory. Each sample gets its own scratch directory. OS
page cache state is uncontrolled. Level 1 uses `wait4` for cumulative reaped
CPU and block operation counts, and RSS is the largest process peak in that
subtree. Temporary linker files and in-memory IR/object sizes are outside the
artifact inventory. The comparison includes evidence-write costs and has no
per-action resource attribution or probe-overhead calibration.

## Linux x86_64 result

Eight alternating pairs ran on hayabusa-dbook (Intel Core i7-1260P) in
`laminaria-bootstrap` on the WSL2 kernel. The raw batch is
`runs/r2-hayabusa-dbook-container/`. Its fingerprint records the
pre-commit worktree based on `61f2e1f`, and the experiment manifest identifies
the actual harness and planner binaries by digest.

| Metric | Eager median [min, max] | Feedback median [min, max] |
| --- | ---: | ---: |
| Wall time (ms) | 36.28 [35.51, 38.13] | 36.84 [35.09, 45.07] |
| User + system CPU (ms) | 34.92 [33.20, 37.28] | 34.09 [30.52, 40.30] |
| Peak per-process RSS (MiB) | 23.32 [22.64, 23.64] | 23.33 [22.75, 23.66] |
| Block input / output ops | 0 / 112 in every run | 0 / 112 in every run |
| Published ELF size (bytes) | 16,064 in every run | 16,064 in every run |
| Successfully dispatched actions | 6 in every run | 4 in every run |

All 16 executions matched the four R0 lines, and the ELF digest was identical
across samples. The eager demand explicitly roots the test-only
`sum_generic<i32>` object. With the executable as the sole feedback root,
there is no dependency path to that object or its lowering action. The
eager receipts prove both actions ran, and the feedback receipts retain the
same four executable-chain actions. Wall time, CPU and peak RSS paired deltas
have both signs. The two avoided actions are attributable to the demand
change, while end-to-end resource savings were unresolved at this workload
size and measurement boundary.

Keep executable-root selection for this slice because it removes proven
irrelevant work while preserving the artifact. A follow-up resource decision
needs a workload with consequential avoided work and matched measurements
that account for observer cost and retained data. For M1, the fixed mixed
fixture already has obligation closure and an independent Linux execution
harness on the delegated path. The next production step is to carry the
owned Rust/Nim outputs through those same ABI, link, provenance, runtime and
exact-artifact checks, then compare strategies on that exact mixed artifact.

## Scope against current Cargo + rustc

The [#94 Cargo baseline](issue-94-cargo-feedback-evidence.md) confirms that
ordinary `cargo build -p fixture-bin` with rustc 1.98.1 in the dev profile
does not generate the test-only `sum_generic::<i32>` specialization.
GNU `nm` finds only `sum_generic::<i64>` and its closure in both the
retained objects and the executable. R2's six-to-four action reduction
therefore applies to LAMINARIA's eager and executable-root feedback
configurations. The two eliminated actions represent zero avoided work
relative to this Cargo build, and R2's end-to-end resource comparison
covers only the two LAMINARIA configurations.
