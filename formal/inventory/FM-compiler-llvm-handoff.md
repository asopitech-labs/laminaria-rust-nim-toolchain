# FM-compiler-llvm-handoff

- **Purpose**: Verify the core safety and soundness properties of LAMINARIA's #71/#74/#83 LLVM handoff boundary before implementation and before any heavy alopexDB whole builds (Phase 1: 方式・論理の検証).
- **Target implementation paths**:
  - `docs/02-research-areas/compiler/laminaria-entity-model_ja.md`
  - `docs/03-work-items/design/alopexdb-owned-pipeline-blockers-and-plan.md`
  - `crates/laminaria-ir/src/monomorphization.rs` (#86 `InstantiationKey`)
  - `crates/laminaria-ir/src/invalidation.rs` (#87 `DirtyReason`)
  - `crates/laminaria-run/src/llvm_handoff.rs`
- **Invariants**:
  1. `InvSingleOwnerAndAtMostOnceLlvm`: Every `InstantiationKey` across the dependency closure has a single global A7 owner and A10 (LLVM) executes at most once per `(key, ifaceVer, bodyVer)`.
  2. `InvA0GatesA9`: A0 (`BuildStrategyContext`) launches in parallel with A1/N1/F1 (#83) and gates only A9.
  3. `InvBodyOnlySkipsDownstream`: A non-inlined body-only edit (`DirtyReason::BodyOnly`) in `core` never triggers downstream (`sql`, `cli`) A6 or A10 re-runs.
  4. `InvIncrementalSoundness`: Whenever A12 publishes a `LinkedArtifact`, every crate's A6 and every A11 `LinkSymbol` matches the current upstream `ifaceVer` and own `bodyVer` (zero stale reuse on interface/`#[inline]`/generic edits).
  5. `InvSingleConvergenceAtA12`: Rust (A1–A11), Nim (N1–N9), and foreign-native (F1–F6) chains converge only at A12 with idempotent A11 registration (#74/#82).
  6. `InvCasEvictionSafety`: Pull-driven CAS eviction never removes any live artifact materialized by A10, referenced by A11, or required by the active closure for A12 (#62/#67).
  7. Deadlock freedom (checked by TLC with deadlock detection enabled).
- **Tool choice and reason**: TLA+ (TLC) because the core risks are concurrent phase ordering (A0/A1/N1/F1), incremental edit interleavings, A11 idempotence, and CAS eviction racing with A10/A12.
- **Model files**: `formal/tla/compiler/LlvmHandoffBoundary.tla` and `formal/tla/compiler/CompilerClosure.tla` (closure and ownership shared with [FM-compiler-salsa-frontend](FM-compiler-salsa-frontend.md)).
- **Scenario/config files**: `formal/scenarios/LlvmHandoffBoundary.cfg`
- **Verification command**:
  ```bash
  docker run --rm -v /tmp/tla2tools.jar:/tla2tools.jar:ro -v "$PWD/formal:/work" -w /work eclipse-temurin:21-jre-alpine \
    java -XX:+UseParallelGC -cp /tla2tools.jar tlc2.TLC -workers auto -config scenarios/LlvmHandoffBoundary.cfg tla/compiler/LlvmHandoffBoundary.tla
  ```
- **Evidence path**: `formal/evidence/FM-compiler-llvm-handoff_20261229_summary.md`
- **Current status**: `active`
- **Change policy**: Update whenever A0–A12 / N1–N9 / F1–F6 boundaries, `DirtyReason` semantics, or CAS eviction rules change.
- **Retirement condition**: Retire only if the #71/#74/#83 shared-graph LLVM handoff architecture is replaced.
