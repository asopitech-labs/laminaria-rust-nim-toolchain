# Research Issue Prioritization and Minimal-Hypothesis Policy

## Purpose

LAMINARIA's goal is to become a toolchain that builds all of a real project, alopexDB, quickly with minimal generated and retained disk. Each issue realizes or checks decisions on one shared graph, from dependency resolution through linking, that reduce the time and disk of the whole build. Measurement checks results and is not the purpose of the work.

Revised under the 2026-12-29 policy. Previously, each issue was a finite experiment for deciding an architectural hypothesis, rather than a request for finished product features or production-complete subsystems. Earlier experiments and judgments remain recorded for their original scope; a judgment on a small input is not a judgment on the whole design.

Closing an issue means that enough evidence exists to support, reject, reformulate, or explicitly defer its hypothesis. It does not mean that the surrounding feature area is complete.

## Project-wide decision criteria

Select the lowest-numbered open issue that is not blocked by a dependency. Within that issue, evaluate shared-graph decisions not yet realized in the build of the real project ([entity model](../02-research-areas/compiler/laminaria-entity-model.md)) in this order:

1. **Non-substitutability**: does it answer a LAMINARIA-specific question—such as resolving heterogeneous Cargo, Nimble, C, and C++ dependencies as one graph—that cannot be answered by merely composing existing compilers, build systems, schedulers, CAS products, remote execution, or OS facilities?
2. **Falsification power**: could failure change or reject a hypothesis about LAMINARIA's dependency graph, resolution algorithm, IR, semantic preservation, native target generation, or self-hosting?
3. **Architectural discrimination**: does it distinguish candidate architectures, rather than merely show that an implementation is possible?
4. **Whole-system effect**: does the shared-graph decision—unique `InstantiationKey` ownership across the dependency closure, what is passed to LLVM and in which units, incremental reuse and invalidation, retained artifacts, and single convergence at linking (A12)—show how the time and generated and retained disk of the whole alopexDB build shrink? Revised under the 2026-12-29 policy; previously this criterion was **Minimality**: the smallest source subset, workload, target, node count, and failure case needed for the decision.
5. **Leverage**: does it settle assumptions shared by multiple later issues?
6. **Engineering cost**: when the above are equal, prefer the shorter, reversible experiment that reuses existing assets.

## Whole-project optimization constraint

The unit of optimization is the requested artifact and the project progression
needed to produce, verify, and evolve it. A component, pass, cache, scheduler,
resolver, test harness, or measurement subsystem is never the objective by
itself.

Before adopting a locally improved result, evaluate it against the whole
decision boundary:

1. **Parent outcome**: identify the project outcome and active milestone that
   the change advances.
2. **End-to-end effect**: measure or reason about the requested artifact's
   correctness, completion latency, peak and retained resources, output
   quality, reproducibility, and operability—not only the edited component.
3. **Displaced cost**: include work, memory, I/O, complexity, failure risk, and
   maintenance transferred upstream, downstream, or into another research
   lane.
4. **Opportunity cost**: record which higher-leverage experiment is delayed and
   whether the decision narrows a later architecture or target without
   evidence.
5. **Trade-off position**: compare alternatives over the same boundary and
   state the accepted trade-off. Do not collapse incomparable correctness,
   time, memory, artifact quality, and maintainability effects into one scalar
   unless the project has explicitly adopted that utility function.

A better local metric is an observation, not a project conclusion. It may be
accepted when it improves the whole outcome, is neutral outside its boundary,
or makes a deliberate project-level trade-off whose costs are recorded. It is
rejected or reformulated when it merely moves cost elsewhere or consumes more
project effort than the uncertainty it resolves.

Measurement is subject to the same rule. Increase measurement precision only
until the evidence can distinguish the live architecture choices or falsify
the active hypothesis. Measurement infrastructure, benchmark coverage, and
telemetry detail have explicit implementation, runtime, storage, analysis, and
maintenance costs; optimizing them beyond the decision need is local
optimization of the evidence system.

## Evaluate the whole build of the real project

Evaluate how much the whole alopexDB build shrinks as one system: clean and incremental time from dependency resolution through build scripts, analysis, monomorphization, handoff to LLVM and LLVM itself, and linking, together with the disk of all generated and retained files. Consider time and disk together. Do not make comparisons among components (Cargo, rustc, LLVM, Nim), or fixing one phase's bottleneck after another, the way of working or an acceptance criterion. Judge each work item and checkpoint by the phase-specific conditions in the [goal-driven work instruction policy](goal-driven-work-instruction-policy.md); do not rebuild all of alopexDB after every small change.

Use existing alopexDB build logs and past measurements, such as [#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59), as reference data for the existing pipeline. If an efficiency milestone needs additional reference data, use the same source revision, manifest/lock configuration, target, feature set, and qualified environment, and first confirm that both paths produce the requested artifact. Reference data serves to understand the whole build; beating `cargo build` is not an acceptance criterion. Comparisons only among internal LAMINARIA candidates, or a local speedup alone, also do not establish a whole-system improvement.

Revised under the 2026-12-29 policy. The section "Current Rust pipeline as the reality baseline", introduced by `0049b62` (2026-10-02), required every experiment claiming a Rust-build improvement to compare with the current Cargo-plus-rustc pipeline under the same conditions. For controlled edits it recorded both a clean build and the ordinary incremental build after the same edit, checked artifact or test behavior first, and then compared end-to-end wall time, CPU time, peak and retained memory, disk and I/O, executed and recomputed work, and operational prerequisites. That rule prevented internal comparisons from being treated as proof of an advantage. Earlier judgments remain recorded under it.

## Priority classes

### P0 — LAMINARIA-specific hypotheses

- Jointly resolve Cargo/Nimble/C/C++ version, feature, target, source, and header constraints with source semantics, language/intermediate IR, ABIs, symbols, toolchains, and links in one demand-driven typed graph, so every dependency obligation is discharged, externalized, or rejected.
- Find the correct closure quickly, with low memory and incremental recomputation, without materializing the candidate Cartesian product; explain both selection and rejection.
- Produce an ordinary OS-runnable native executable from the resolved closure.
- Manage Rust/Nim source semantics on the shared graph, using existing representations such as Rust MIR and LLVM IR where appropriate, and own each `InstantiationKey` once across the dependency closure.
- Preserve and compose semantic facts across the language boundary, explaining both legal transformations and rejections.
- Use semantic facts to decide together on the shared graph what to pass to LLVM and in which units, what to reuse incrementally, and what to retain on disk.
- Feed composed/selected IR into LLVM for code generation and optimization, and produce an executable artifact that converges only at linking (A12).
- Extend the same owned path to Rust-only, Nim-only, mixed inputs, and eventually LAMINARIA itself.

The P0 items on the handoff to LLVM were revised under the 2026-12-29 policy. LAMINARIA continues to use LLVM for code generation and optimization. The previous items asked to derive LAMINARIA-owned representations without requiring existing compiler IR as input, to demonstrate partitions different from existing translation-unit, LLVM-module, or generic Action boundaries, and to feed composed/selected IR into LAMINARIA-owned target lowering. Earlier research and evidence remain as limited experiments.

### P1 — Enablers required to decide P0

Identity, minimal measurement, planner/runtime connectivity, diagnostics, and runtime/ABI contracts only to the extent required to keep a P0 experiment valid. Completeness of the enabler is not the objective.

### P2 — Substitutable engineering and baselines

Generic thread pools, general CPU/RAM admission, CAS, atomic publication, remote transport, CLI polish, exhaustive platform support, and existing-toolchain matrices have prior-art feasibility. Implement only the minimum required by a P0/P1 experiment; do not independently pursue product completeness.

## Decision contract for every issue

At the current research stage, work on each issue requires:

1. **Shared-graph decision**: one sentence naming the decision to realize or check, and where and how it should reduce the time and generated and retained disk of the whole alopexDB build.
2. **Phase and verification**: one of the three phases in the [goal-driven work instruction policy](goal-driven-work-instruction-policy.md). For design and logic, use existing logs, measurements, graph analysis and estimates, and any means of verifying the design in advance, including model checking with modeling languages such as TLA+ or Alloy.
3. **Observation**: only the evidence directly needed for that phase's acceptance condition. Do not require complete general telemetry.
4. **Stop condition**: enough evidence to adopt, reject, reformulate, or defer the work under that phase's conditions, while preserving its connection to the whole-system objective.
5. **Non-goals**: full feature coverage, all targets/OSes/failures, and production operations. During research, work on Linux only; macOS and Windows support do not block progress.

A fix for a correctness defect or a broken build may be accepted on a partial correctness check alone. Record it separately from whole-system optimization. Use small inputs only as counterexamples for one shared-graph decision.

Revised under the 2026-12-29 policy. The previous "Minimal decision contract for every issue" required a minimal hypothesis, a minimal experiment with the smallest positive case and, when needed, one counterexample, observation, a stop condition, and non-goals. Contracts and judgments already recorded in issues remain; interpret the next work under the contract above.

Long acceptance lists, extensions, and future requirements already present in issue bodies remain a research backlog and evidence menu. They are not a requirement to satisfy every item in one pass. Items selected for the next work must be named in this decision contract before implementation starts.

## Review rule

A review finding blocks the current experiment only when:

- the evidence does not actually decide the hypothesis;
- a correctness, identity, provenance, or comparison defect could change the conclusion;
- the work violates research ownership, such as hidden fallback to an existing compiler; or
- success is vacuous because the required counterexample is absent.
- a reported local improvement transfers material cost or risk elsewhere in
  the project and the end-to-end trade-off has not been evaluated.

Generality, completeness, extensibility, tuning, API polish, and additional platform support are non-blocking unless the current hypothesis requires them. Record them as later candidates instead of silently adding them to the issue.

## Current project-wide priority

The canonical statement of current evidence, the near-term stopping condition, and later phases is [LAMINARIA Project Progression and Near-Term Research Goal](../near-term-research-program.md). This policy defines how work is selected; that roadmap records which decision is currently selected.

1. Jointly resolve Cargo/Nimble/C/C++ package constraints, source semantics, language/intermediate IR, artifacts, toolchains, ABIs, symbols, and links in one typed graph that records dependency-obligation discharge state.
2. Demand-expand only the closure of a requested native executable; show one consistent result and one pre-compilation rejection.
3. Execute the resolved closure through the production planner/runtime and build and run an ordinary native binary.
4. Pass monomorphized instances owned by the shared graph to LLVM, deciding incremental reuse and retained artifacts together, and at an efficiency-verification milestone check that the whole alopexDB build takes less time and generates and retains less disk as a system.
5. Add semantic IR, fusion/partition, identity, persistence, and heterogeneous placement only where counterexamples to that graph require them.
6. Expand the surviving path to LAMINARIA's own transitive dependency closure and self-hosting.

WebAssembly may be compared later as an optional target, but it is neither the goal nor a required gate in this ordering.

The list above shows the relationships among shared-graph decisions. Select the next work from the lowest-numbered issue that is not blocked by a dependency, and advance a shared-graph decision not yet realized in the real project's build. Update the list when new evidence changes the architecture's uncertainty.

Revised under the 2026-12-29 policy. Previously, item 4 was to compare eager and demand-driven resolution by wall time, peak memory, explored states, and recomputation, and this paragraph stated that the list was not issue-number order or unchecked-box order.
