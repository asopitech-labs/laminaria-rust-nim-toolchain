# FM-compiler-typed-native-bindings

Status: active

An ELF link input reads the implementation bindings of the undefined imports
it uses. Two of the imports can initially share an implementation and resolve
to different implementations after an edit. The model compares the reused
input with the same input prepared from a clean build. It also checks that a
binding outside an input's import set cannot invalidate the input.

- [Design and verification](../../docs/02-research-areas/compiler/step-29c-native-bindings.md#束縛キーのモデル)
- [Implementation](../../crates/laminaria-run/src/llvm_handoff/items/bindings.rs)
- [Model](../tla/compiler/TypedNativeBindings.tla)
- [Scenario](../scenarios/TypedNativeBindings.cfg)

The model assumes a fixed import set. ELF relocation extraction, LLVM inputs,
and changes to the import set are checked separately using actual builds.
