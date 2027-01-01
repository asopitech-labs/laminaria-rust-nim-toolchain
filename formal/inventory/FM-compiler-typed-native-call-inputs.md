# FM-compiler-typed-native-call-inputs

Status: active

The model checks two readers of a private scalar parameter across an edit.
The call projection retains an exported ABI and arguments with effects.
Readers may share a constant argument only when all values agree. The reuse
decision compares the effective reader inputs across revisions.

- [Design and evidence](../../docs/02-research-areas/compiler/step-29c-native-producers.md#呼び出し辺と-abi-の編集を局所化する設計)
- [Model](../tla/compiler/TypedNativeCallInputs.tla)
- [Scenario](../scenarios/TypedNativeCallInputs.cfg)

The model abstracts argument effects and does not check the owned-IR
traversal, LLVM emission, or region layout. Recheck it when the set of
observable arguments or inputs to the reader cache changes.
