# FM-compiler-incremental-typed-graph

Status: active

The model checks selection and early cutoff in the persistent A6/A7 graph.
A leaf publishes its interface separately from its body result. Lookup nodes
observe a direct name, the source of a glob, and the presence of an impl.
Dispatch distinguishes the concrete impl and the selected declaration, including
the trait crate's default body and the impl crate's override. The leaf models
header edits under both ordinary and raw identifier spelling. TLC enumerates
the bounded combinations of edits from the initial graph.

- [Model](../tla/compiler/IncrementalTypedGraph.tla)
- [Configuration](../scenarios/IncrementalTypedGraph.cfg)
- [TLC evidence and mutation commands](../evidence/FM-compiler-incremental-typed-graph_20270101.md)
- [Input comparison and replay](../../crates/laminaria-ir/src/ra_frontend/typed/incremental.rs)

The model owns no Rust semantics. It assumes the declared read relations
are correct and checks reuse against a fresh result from the current inputs.
The implementation must also validate that each source reader is covered.
Keep the graph and the read/output relations aligned when changing the
invalidation contract. Retire the model when a replacement covers the same
properties and its corresponding mutations.
