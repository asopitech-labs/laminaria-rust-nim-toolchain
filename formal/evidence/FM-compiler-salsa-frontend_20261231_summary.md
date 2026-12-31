# FM-compiler-salsa-frontend evidence

2026-12-31 JST, Step 2.6a worktree based on `e07527d`. TLC 2.19 (`5a47802`), one worker, Linux x86-64 on WSL2. The initial checks used Eclipse Adoptium 21.0.13.1. All runs reproduced in `laminaria-bootstrap:latest` with a read-only OpenJDK 17.0.2 mount and no network. The checker jar was from upstream release `v1.7.4`. [TLA+ release](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4)

Run from the repository root with `tlc_dir` pointing at a writable temporary directory containing the jar and `jdk_dir` pointing at the JDK directory. Each generated config changes only `Fault`.

```bash
for fault in none per-crate-instance invalidate-body-edit persist-salsa-id renumber-canonical-key; do
  rtk proxy sed "s/Fault = \"none\"/Fault = \"$fault\"/" \
    formal/scenarios/SalsaFrontendBoundary.cfg > "$tlc_dir/$fault.cfg"
  rtk proxy docker run --rm --network none \
    -v "$PWD/formal:/formal:ro" -v "$tlc_dir:/tlc" -v "$jdk_dir:/jdk:ro" \
    -w /formal/tla/compiler --entrypoint /jdk/bin/java laminaria-bootstrap:latest \
    -XX:+UseParallelGC -cp /tlc/tla2tools.jar tlc2.TLC -workers 1 \
    -metadir "/tlc/states-$fault" -config "/tlc/$fault.cfg" SalsaFrontendBoundary.tla
done
```

The clean run checked all four invariants below and deadlock freedom. TLC exited `0` with no states left in the queue and a complete search depth of 13. Each negative run exited `12` with the indicated invariant violation.

| `Fault` | Generated | Distinct | Result and counterexample |
|---|---:|---:|---|
| `none` | 555 | 265 | All invariants and deadlock detection passed |
| `per-crate-instance` | 13 | 12 | `InvOneA7Instance` failed as `sql` and `cli` each allocated the same instance in their own crate |
| `invalidate-body-edit` | 2 | 2 | `InvSameInterfaceKeepsDownstream` failed on a private body edit with equal published A6 rows |
| `persist-salsa-id` | 4 | 4 | `InvSalsaIdsStayEphemeral` failed when the first A7 instance persisted a Salsa declaration ID |
| `renumber-canonical-key` | 15 | 14 | `InvCanonicalKeysSurviveRebuild` failed when a recreated database produced a different canonical key for a prior request |

The original LLVM handoff scenario also passed after extracting the shared closure. With the same TLC invocation and `-config /formal/scenarios/LlvmHandoffBoundary.cfg LlvmHandoffBoundary.tla`, it generated 727,124 states, found 110,244 distinct states, and finished with an empty queue.

The next integration checkpoint must compare production A6 exports and invalidation with the adapter and derive A7 keys from canonical definitions and substitutions before publishing anything to the shared graph.
