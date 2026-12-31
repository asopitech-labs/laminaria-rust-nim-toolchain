# FM-compiler-salsa-frontend

- **Purpose** — Check the Step 2.6a handoff from one transient Salsa database to LAMINARIA's shared graph. A6 uses the exported interface to decide downstream reuse. A7 owns shared instances, and CAS uses the same canonical identity.
- **Targets** — `crates/laminaria-ir/src/ra_frontend.rs`, `crates/laminaria-ir/src/ra_frontend/database.rs`, `crates/laminaria-ir/src/types.rs`, `crates/laminaria-ir/src/monomorphization.rs`, `crates/laminaria-ir/src/invalidation.rs` and `crates/laminaria-run/src/llvm_handoff.rs`.
- **Model** — `formal/tla/compiler/SalsaFrontendBoundary.tla` uses the same `CompilerClosure.tla` as `LlvmHandoffBoundary.tla`. It models `core` and two consumers (`sql` and `cli`), a shared declaration and substitution, two edits to `core`, and one database recreation. The edit action publishes the new normalized A6 row before deciding which consumers to invalidate. A7 requests and CAS materialization can interleave with edits and recreation. The model abstracts types, canonical names and interface contents. It checks the boundary contract, with Rust tests covering the prototype's normalization and diagnostics.
- **Invariants**
  1. `InvOneA7Instance` — Once requested, the shared instance exists once. Both consumers converge on the declaration's owner in A7.
  2. `InvSameInterfaceKeepsDownstream` — A previously ready consumer stays ready when the newly published A6 row equals the previous row.
  3. `InvSalsaIdsStayEphemeral` — Published A6 names, A7 keys and CAS keys use the canonical namespace.
  4. `InvCanonicalKeysSurviveRebuild` — Current queries agree with the persisted names and keys even after the Salsa database is recreated with different IDs.
- **Tool choice** — TLC exhausts the bounded orderings of edits, A7 requests, CAS writes and database recreation. Deadlock detection is enabled.
- **Scenario** — `formal/scenarios/SalsaFrontendBoundary.cfg` sets `MaxEdits = 2` and `Fault = "none"`. Temporary configs each set a single `Fault` value for a negative run.
- **Command and evidence** — [TLC run and mutation checks](../evidence/FM-compiler-salsa-frontend_20261231_summary.md).
- **Status** — `active`.
- **Change policy** — Update this model and rerun its clean and negative cases when canonical declaration identity, the downstream invalidation decision, or the Salsa lifetime changes.
- **Retirement** — Retire when the transient frontend handoff is replaced or another active model covers all four invariants.
