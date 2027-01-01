# FM-compiler-typed-native-producers

Status: active

Two owned definitions supply effects and scalar results to a shared call
sequence. The result reader can switch to a different producer after an edit.
The model pins an exported ABI and projects away other unobserved results.
It checks the selected producer of each call against the cold projection and
requires that code generation run only for distinct, unavailable projections.

- [Design](../../docs/02-research-areas/compiler/step-29c-native-producers.md)
- [Model](../tla/compiler/TypedNativeProducers.tla)
- [Scenario](../scenarios/TypedNativeProducers.cfg)

The model abstracts the owned IR and does not check the Rust traversal, LLVM
optimization, region packing or linker behavior. The cold-build evaluation
tests those boundaries on executable inputs. Recheck this model when result
demand or the set of inputs that identifies a producer changes.
