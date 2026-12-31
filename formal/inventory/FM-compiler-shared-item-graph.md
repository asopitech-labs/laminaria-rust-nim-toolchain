# FM-compiler-shared-item-graph

- **Status** — Active design model for Step 2.7a.
- **Purpose** — Check that shared content keys coalesce cross-crate requests,
  preserve reuse across private changes, reject stale results after edits,
  and produce deterministic link inputs.
- **Implementation boundary** — The item selector replaces unit interface
  assembly in `crates/laminaria-ir/src/rust_frontend/generics.rs` and
  the unit-name receipt and object selection in
  `crates/laminaria-run/src/llvm_handoff.rs`.
- **Tool** — TLC checks the bounded interleavings of requests, work claims
  and completion, one edit, registration and linking.
- **Invariants** — `UniqueWork`, `CurrentRegistration`,
  `ReuseUnchangedItems` and `DeterministicLink`.
- **Model and scenario** — [SharedItemGraph.tla](../tla/compiler/SharedItemGraph.tla)
  and [SharedItemGraph.cfg](../scenarios/SharedItemGraph.cfg).
- **Command and evidence** — [TLC check and mutation results](../evidence/FM-compiler-shared-item-graph_20261231_summary.md).
- **Change policy** — Update the model and mutation sites with changes to
  action identity, edit publication or the ordering of link inputs.
- **Retirement condition** — Replace this model when a successor covers
  these invariants and the additional lifecycle rules of the implementing
  graph. Keep the evidence with the Step 2.7a design record.
