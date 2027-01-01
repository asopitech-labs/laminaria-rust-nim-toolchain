# FM-compiler-typed-aot-demand

Status: active

Checks the typed AOT boundary after a source change or a change in requested
code generation profile. A bin and a test share an item. An archive provides
an independent demand. The model distinguishes retaining a validated A6 root
from compiling a demanded A10 item.

- [TLA+ model](../tla/compiler/TypedAotDemand.tla)
- [TLC configuration](../scenarios/TypedAotDemand.cfg)
- [Evidence](../evidence/FM-compiler-typed-aot-demand_20270101.md)
- [Typed demand validation](../../crates/laminaria-ir/src/ra_frontend/typed/incremental.rs)
- [Typed artifact handoff](../../crates/laminaria-run/src/llvm_handoff/items/artifact.rs)

The model abstracts Rust semantics into a changed trait selection or function
body. The [lookup witness](FM-compiler-typed-lookup-witness.md) covers derived
library roots and empty glob candidates. Neither model assumes that one A6
artifact root corresponds to one LLVM input.
