# Formal Verification Evidence: FM-compiler-llvm-handoff (2026-12-29)

- **Command**:
  ```bash
  docker run --rm -v /tmp/tla2tools.jar:/tla2tools.jar:ro -v "$PWD/formal:/work" -w /work eclipse-temurin:21-jre-alpine \
    java -XX:+UseParallelGC -cp /tla2tools.jar tlc2.TLC -workers auto -config scenarios/LlvmHandoffBoundary.cfg tla/compiler/LlvmHandoffBoundary.tla
  ```
- **Checker**: TLC2 Version `2026.12.27.014309` (rev `52a6ba2`), 12 workers on Linux x86_64 (WSL2 `hayabusa-dbook`), Eclipse Adoptium 21.0.13.1.
- **Working-tree / commit note**: Verified on top of `98b413b` after strengthening `InvCasEvictionSafety` so live CAS entries are protected across all states (materialized by A10, referenced by A11, and required at A12), with deadlock checking enabled (`MaxEdits = 2`).
- **Checked invariants (clean model)**:
  - `InvSingleOwnerAndAtMostOnceLlvm` — PASS
  - `InvA0GatesA9` — PASS
  - `InvBodyOnlySkipsDownstream` — PASS
  - `InvIncrementalSoundness` — PASS
  - `InvSingleConvergenceAtA12` — PASS
  - `InvCasEvictionSafety` — PASS
  - Deadlock freedom — PASS
- **Result**: `Model checking completed. No error has been found.`
  - **727,124** states generated, **110,244** distinct states found, 0 states left on queue, finished in **05s**.
- **Targeted negative mutation checks (1 mutation per invariant, non-vacuity verification)**:

| Mutation | Injected Fault | Target Invariant | Detected By | States Generated / Distinct | Time |
|---|---|---|---|---|---|
| `Mut_SingleOwner` | Remove `entry \notin cas` guard in `RunA10(k)` (allow duplicate LLVM execution for same key/version) | `InvSingleOwnerAndAtMostOnceLlvm` | `InvSingleOwnerAndAtMostOnceLlvm` | 1,849 / 643 | 00s |
| `Mut_A0GatesA9` | Remove `a0Done` guard in `RunA9(k)` | `InvA0GatesA9` | `InvA0GatesA9` | 377 / 188 | 00s |
| `Mut_BodyOnly` | Invalidate downstream `sql` `a6Ready` inside `EditBodyOnlyCore` | `InvBodyOnlySkipsDownstream` | `InvBodyOnlySkipsDownstream` | 39,750 / 9,088 | 01s |
| `Mut1_IncrementalSoundness` | Remove downstream invalidation in `EditInterfaceCore` (invalidate only `core` / `k_core_body`) | `InvIncrementalSoundness` | `InvIncrementalSoundness` | 47,460 / 10,622 | 01s |
| `Mut_SingleConvergence` | Remove `\A e \in ExtChains : a11ExtReady[e]` guard in `RunA12` | `InvSingleConvergenceAtA12` | `InvSingleConvergenceAtA12` | 37,929 / 8,670 | 01s |
| `Mut2_CasEviction` | Remove `entry \notin LiveCasEntries` guard in `EvictStaleCas(entry)` | `InvCasEvictionSafety` | `InvCasEvictionSafety` | 1,721 / 619 | 00s |

- **Follow-up action**: Implement active-closure liveness guard in CAS eviction (`crates/laminaria-run/src/llvm_handoff.rs`) matching `InvCasEvictionSafety`, alongside A7 cross-crate `--emit=llvm-bc` deduplication and automatic A6 public interface extraction for Cargo crates (Phase 2).
