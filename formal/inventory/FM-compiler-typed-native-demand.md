# FM-compiler-typed-native-demand

Status: active

Checks the proposed A10/A12 boundary for optimized native demand. Two callers
can use or discard a shared function's result. An archive can export it.
The A10 proof is validated across a revision before deciding A12 inputs.
Reuse must preserve observable effects, divergence, unknown calls and exported
symbols. A demanded function has one producer and a dead function has none.

- [Design](../../docs/02-research-areas/compiler/step-29c-incremental-graph.md#32成果物の冷間回帰の分析)
- [Current artifact handoff](../../crates/laminaria-run/src/llvm_handoff/items/artifact.rs)
- [LLVM proof and native references](../../crates/laminaria-run/src/llvm_handoff/items/native_demand.rs)
- [Model](../tla/compiler/TypedNativeDemand.tla)
- [Scenario](../scenarios/TypedNativeDemand.cfg)
- [Evidence and TLC command](../evidence/FM-compiler-typed-native-demand_20270101.md)

The model abstracts LLVM inference into a sound summary and verifies the
handoff rules over finite revisions. It does not verify the LLVM pass,
termination inference, ELF relocation extraction or crash consistency.
Recheck the model when optimized demand or proof publication changes.
Retire it when that boundary is covered by a replacement model that preserves
all three invariants.
