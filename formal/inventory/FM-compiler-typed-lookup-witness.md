# FM-compiler-typed-lookup-witness

Status: active

The model checks the pre-RA decision for known explicit roots, roots derived
from a crate's public surface, and a lookup that has a second potential glob
provider. It extends the acceptance cases of the [incremental typed
graph](FM-compiler-incremental-typed-graph.md) with request-dependent reads.

- [TLA+ model](../tla/compiler/TypedLookupWitness.tla)
- [TLC configuration](../scenarios/TypedLookupWitness.cfg)
- [Evidence](../evidence/FM-compiler-typed-lookup-witness_20270101.md)
- [Demand validation](../../crates/laminaria-ir/src/ra_frontend/typed/incremental.rs)
- [Shared name lookup](../../crates/laminaria-ir/src/ra_frontend/resolution.rs)

Keep the represented reads aligned with the pre-RA certificate and extend
the model when a new kind of root is admitted. Replace the model once a
successor covers these request-dependent reads and detects the same mutations.
