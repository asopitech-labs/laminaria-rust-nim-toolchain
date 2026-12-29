# Verification Summary: FM-compiler-llvm-handoff (2026-12-29)

- **Command**:
  ```bash
  docker run --rm -v /tmp/tla2tools.jar:/tla2tools.jar:ro -v /tmp/laminaria-formal:/work -w /work eclipse-temurin:21-jre-alpine \
    java -XX:+UseParallelGC -cp /tla2tools.jar tlc2.TLC -workers auto -config LlvmHandoffBoundary.cfg LlvmHandoffBoundary.tla
  ```
- **Checker**: TLC2 Version `2026.12.27.014309` (rev `52a6ba2`), 12 workers on Linux x86_64 (WSL2 `hayabusa-dbook`), Eclipse Adoptium 21.0.13.1.
- **Working-tree / commit note**: Verified prior to repo commit on top of `b295546`, with deadlock checking enabled (`MaxEdits = 2`).
- **Checked invariants**:
  - `InvSingleOwnerAndAtMostOnceLlvm` — PASS
  - `InvA0GatesA9` — PASS
  - `InvBodyOnlySkipsDownstream` — PASS
  - `InvIncrementalSoundness` — PASS
  - `InvSingleConvergenceAtA12` — PASS
  - `InvCasEvictionSafety` — PASS
  - Deadlock freedom — PASS
- **Result**: `Model checking completed. No error has been found.`
  - **727,124** states generated, **110,244** distinct states found, 0 states left on queue, graph depth **69**, finished in **18s**.
- **Negative mutation checks (non-vacuity verification)**:
  1. **Mut1 (unsound skip)**: Removing downstream invalidation on `EditInterfaceCore` immediately produced a counterexample violating `InvIncrementalSoundness` (75,415 states generated, 16,296 distinct states).
  2. **Mut2 (unsafe CAS eviction)**: Removing the `entry \notin LiveCasEntries` guard in `EvictStaleCas` immediately produced a counterexample violating `InvSingleOwnerAndAtMostOnceLlvm` (3,411 states generated, 1,125 distinct states), because evicting a live artifact forces A10 to re-run LLVM for the same `(InstantiationKey, version)`.
- **Follow-up action**: Keep `llvm_handoff.rs` (Phase 2) aligned with these invariants — especially ensuring that CAS eviction checks active-closure liveness and that `#[inline]`/generic/signature edits always bump the interface digest.
