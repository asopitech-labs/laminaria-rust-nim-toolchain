# Metrics-First Research Policy

## Ownership correction (2026-09-10)

The [compiler ownership contract](compiler-ownership-contract.md) governs research objectives and acceptance.

Use one evidence infrastructure but separate independent-compilation, reference and bootstrap results. External process/native-telemetry experiments below remain useful baseline evidence. The independent path additionally needs source-to-IR provenance, IR/transform revision, in-process compiler work/analysis invalidation and scheduler ownership; a process trace alone cannot prove these. Implement the minimum evidence alongside #25/#3/#6/#8, not all measurement work as a serial prerequisite.

LAMINARIA treats performance and execution-path evidence as part of correctness for research claims about scheduling, compiler/backend integration, caching and linking.

## Rule

A change is not accepted merely because tests pass. Where an issue claims correct or improved cross-ecosystem dependency resolution, scheduling, compiler/backend decomposition, cache reuse, native linking, backend selection, optional WASM target-pipeline decomposition, or reduced work, the implementation must prove that the intended path ran and that resource behavior is consistent with the claim. Current milestone evidence must include the produced native executable and its complete resolved/link closure.

Functional correctness and execution correctness are separate requirements. Producing the correct final artifact does not prove that the intended graph, invalidation set, cache path, backend route, backend pipeline, scheduler, linker/post-link path or direct-link path was used.

## Optimization hierarchy

Prefer eliminating work over making unnecessary work faster:

1. eliminate unnecessary compiler/backend actions or stages;
2. reuse already-valid artifacts/checkpoints;
3. reduce invalidation scope;
4. expose useful parallelism;
5. schedule globally under resource constraints;
6. optimize individual remaining actions.

Parallelizing work that should not have run is not considered a sufficient optimization.

## Whole-system decision boundary

Metrics diagnose and discriminate project decisions; they do not become the
project goal. Evaluate an optimization at the boundary of the requested
artifact and its production, verification, and maintenance path. A faster
resolver, compiler action, cache lookup, test, or measurement collector is not
an accepted improvement when it increases total completion time, peak or
retained memory, I/O, recomputation, artifact size, runtime cost, failure risk,
operator burden, or maintenance elsewhere without an explicit project-level
trade-off.

Every optimization decision records:

- the parent project outcome and requested artifact;
- the local metric that changed;
- the end-to-end metrics and correctness/quality properties that could be
  affected;
- costs displaced across phases, components, platforms, and research lanes;
- regressions, uncertainty, and future options affected;
- the comparison boundary and the reason the overall trade-off is accepted.

The comparison boundary is the whole build of a real project, alopexDB: from
dependency resolution through build scripts, analysis, monomorphization, handoff
to LLVM and LLVM itself, to linking, including every generated and retained file.
The objective is to reduce, as one system, clean and incremental build time and
the disk used by generated and retained files; consider both together.
Measurements of individual components (Cargo, rustc, LLVM, Nim) are observations
within that system, not acceptance criteria, and do not define a sequence of
bottleneck fixes.

Each work item or checkpoint names the shared-graph decision it realizes or
checks: uniqueness of each `InstantiationKey` across the dependency closure,
what is handed to LLVM and in which units, incremental reuse and invalidation,
retained artifacts, or single convergence at linking (A12). Acceptance evidence
depends on the verification phase
([goal-driven work instruction policy](goal-driven-work-instruction-policy.md)):

- **Design and logic:** no build. Use existing logs and measurements, graph
  analysis, estimates, and any means of verifying the design in advance,
  including model checking with modeling languages such as TLA+ or Alloy.
- **Implementation:** tests and small counterexamples check correctness only.
- **Efficiency:** at a milestone, run a few whole alopexDB builds. Confirm that
  the requested artifact is produced, then evaluate whole-build time and
  generated and retained disk together.

Do not rebuild all of alopexDB after every small change. The existing
Cargo-plus-rustc pipeline is reference data for understanding the whole build;
start from existing alopexDB logs and measurements, such as those in
[#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59).
Beating `cargo build` is not an acceptance criterion. If a milestone needs
additional reference data, use the same revision, target, feature set and
qualified environment.

A fix for a correctness defect or a broken build may be accepted on correctness
evidence alone, separately from whole-system optimization.

Revised under the 2026-12-29 policy. Previously, `0049b62` (2026-10-02) required
every Rust-build experiment to compare artifact behavior, wall/CPU time, peak
and retained memory, disk/I/O, executed/recomputed work and operational
prerequisites with the current Cargo-plus-rustc pipeline for the same revision,
target, feature set and qualified environment. For an edit-driven claim, it
required both a clean build and the ordinary incremental build after the same
edit. That rule prevented comparisons among internal LAMINARIA candidates from
being treated as evidence of an advantage; earlier judgments remain recorded
under it.

Prefer a Pareto comparison over an invented universal score. A scalar objective
is valid only when its weights and tolerances are part of the experiment's
declared decision contract.

Measurement depth also has a budget. Stop adding instrumentation, benchmark
dimensions, repetitions, or precision when the evidence is sufficient to
choose, reject, or reformulate the active hypothesis. Record uncertainty that
does not change the decision instead of indefinitely optimizing the
measurement system. Instrumentation overhead and analysis/maintenance effort
belong in the cost side of the decision.

## Backend checkpoint economics

Backend white-boxing does not imply that every logical pass boundary becomes a process or cache artifact.

For every proposed checkpoint, measure both sides:

```text
benefit =
  eliminated work
+ reusable work
+ reduced invalidation
+ scheduling/distribution gain

cost =
  serialization/deserialization
+ hashing and I/O
+ process/IPC overhead
+ lost compiler analysis state
+ cache-locality degradation
+ increased memory traffic
+ generated-code-quality risk
```

A finer graph is not a success criterion by itself. A checkpoint must be rejected from the default path when measured cost exceeds the demonstrated benefit.

## No-op invariant

When source content, relevant configuration, toolchain identity and compatible environment inputs are unchanged, the requested build should converge to a true no-op for execution actions.

No-op evaluation must measure more than cache-hit percentage. As applicable, record:

- no-op wall time and CPU time;
- graph nodes inspected;
- dynamic graph expansions performed;
- filesystem metadata operations;
- bytes hashed/read/written/serialized/deserialized;
- process launches;
- compiler/codegen/backend/link/post-link actions executed;
- reasons for any non-zero execution work.

A nominal 100% cache-hit result that still performs substantial hashing, I/O, process startup, graph expansion or redundant graph work is not a satisfactory no-op result.

## Required observations

As applicable, record:

- wall-clock duration;
- CPU time/utilization;
- peak and time-weighted memory;
- disk/network I/O and wait;
- graph/action counts;
- logical/observation/checkpoint/execution boundary counts;
- dynamic graph-expansion time and child-action counts;
- critical-path length;
- per-action queue wait, dependency wait and execution time;
- cache hits/misses and their reasons;
- generated IR/bitcode/object/module/component artifacts and sizes;
- compiler/backend/linker/post-link path actually selected;
- LLVM pass-group timing and optimization remarks where available;
- ThinLTO backend-job count/index/invalidation evidence;
- Binaryen pass timing/module metrics where available;
- WIT/adaptation/componentization timing and artifacts;
- invalidation set and work avoided;
- fallback/delegation use;
- reference-project baseline and ratio;
- checkpoint benefit versus checkpoint cost.

## Execution-correctness evidence

For changes to incremental execution, caching, scheduling or compiler/backend decomposition, tests should assert the expected execution set where feasible. Examples include:

- which compiler/backend stages must rerun after a controlled edit;
- which unaffected stages must not rerun;
- which artifacts/checkpoints must be reused;
- which ThinLTO backend jobs should or should not run;
- whether `wasm-ld`, Binaryen or componentization should rerun;
- whether an action waited because of dependencies, scheduler policy or resource saturation;
- whether a direct/native/backend-specific path was actually selected;
- whether dynamic child actions actually entered LAMINARIA scheduling rather than a hidden nested executor.

A test that rebuilds everything and merely verifies the final binary/module is insufficient evidence for an incremental or scheduling claim.

## Generated-code quality

Compile-time improvements that change backend pipeline structure must also check generated-code quality where relevant. Depending on the experiment, record runtime performance, code size, optimization remarks, LTO/import evidence or other target-appropriate quality signals.

LAMINARIA must not accept a compile-time optimization that silently damages the generated artifact beyond the defined experiment tolerance without explicitly recording the trade-off.

## Failure semantics

If an implementation is functionally correct but materially slower, more resource-hungry, performs materially more work, damages generated-code quality, or is structurally inconsistent with the intended execution model, the implementation remains incomplete.

If the intended optimized/direct/white-box path is not selected and the system silently falls back to an opaque tool invocation or hidden nested scheduler, the research claim is not satisfied even when outputs are correct.

Benchmarks must not be weakened after a regression simply to make the implementation pass. Unexpected results should change the implementation or the hypothesis.
