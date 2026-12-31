# Step 2.7a Content-addressed items on the shared graph

## Goal

Build the requested alopexDB artifacts with less elapsed time and fewer
generated and retained bytes across the whole build. Use the shared LAMINARIA
graph to lower and reuse the exact items a build requests. Step 2.7a fixes the
graph and LLVM handoff contract and checks its logic. The implementation and
alopexDB efficiency measurements are later checkpoints.

## Identity, lowering and reuse

A crate supplies the A6 namespace, visibility, coherence and cfg context.
Keep its resolved package origin, edition, features, dependency aliases,
and build-script outputs as inputs to that context. Its identity can qualify
declarations and Rust linkage. The package can still be selected as a build
root. A crate produces no mandatory lowering, cache or LLVM work unit.
This keeps Rust name and type semantics while letting a change to one
declaration leave unrelated declarations in the same crate reusable.

Use two identities with distinct lifetimes.

| Identity | What it names |
| --- | --- |
| Logical declaration | The resolved package origin, module path, namespace and declaration identity. Generated declarations also carry the owning invocation and stable position in its expansion. Keep enough identity to distinguish two private items with identical text. Logical identity survives body edits and supplies linkage. |
| Content address | A domain- and schema-tagged digest of canonical item bytes. Payloads hold stable logical references and typed input projections. An action key hashes the requested operation, its tool/schema identity, the canonical input item and its sorted typed input addresses. The action receipt maps that key to verified output blob addresses. |

A6 publishes owned scope bindings, selected expansion output, function
signatures and bodies, type declarations and layouts, and trait and impl
facts as individual records. A closure may contain mutually recursive
items. Encode stable internal references within a strongly connected
component and hash the sorted members and external projections when that
component requires simultaneous resolution. Other items consume the specific
fact projection they read. The action key for such a consumer never needs
an address computed by recursively hashing itself. Source provenance
travels separately from the semantic payload. When debug data, location
macros or an include make provenance observable, add the relevant location
or file digest to the appropriate action key.

A6 expands each requested derive from canonical tokens, the provider
identity and the observed cfg, environment, hygiene or file inputs. It
publishes the expansion bytes once and associates each invocation with
its own scope and provenance. If expansion inputs cannot be tracked,
scope the result to the current snapshot. RA IDs and Salsa state live in
the adapter. The graph stores canonical definitions, facts and edges even
when RA is recreated or evicts a query.

A7 normalizes the declaration, type arguments, const arguments, target/ABI
and active features into the existing `InstantiationKey`. Every caller
requests the same logical instance. The graph owns one producer per key and
snapshot. The instance's content and action keys also include the generic
body, relevant implementation and layout facts, and substitutions. That
lets a new version use the same linkage name with a new body. Separate
function signature, layout and body edges. A private body change rebuilds
its body consumers, such as concrete instances and callers that inline it.
A caller with an ordinary resolved call reads the ABI projection. A layout,
trait-impl or visibility change invalidates every lookup that actually
depends on the affected fact or scope, including negative lookups. Removed
definitions become unresolved when a fresh snapshot recomputes reachability.

Maintain reverse edges by role. Re-evaluate a dependent only when the
projection it reads changes. Use `DirtyReason` to record the missing
artifact, changed input edge or tool identity that caused recomputation.
Use canonical length-framed encodings, stable orderings, explicit target
settings, and observed input digests. Exclude allocation and discovery
order, timestamps and transient paths from semantic keys. Coalesce
concurrent requests during a build. On a failed or interrupted action,
recover the producer claim before retry. Commit receipts atomically after
validating their blob digests. Conflicting output digests for one action
key fail publication with a diagnostic. A late result may enter CAS under
its original key. Publishing it to the active graph requires that the active request
still has that key. Pin active snapshots and link inputs against GC.

## A9 to A12

- **A9** projects one concrete function, static, vtable or A7 instance at a
  time into a relocatable LLVM IR fragment with a stable symbol and the
  declarations, layouts and constants it actually needs. A mandatory
  co-emission constraint, such as inseparable linkage data, is an explicit
  graph entity with a stable owner. Type and expansion records participate
  through edges and emit code only when the requested item needs it.
- **A10** uses LLVM for verification, optimization and object emission.
  Workers can service multiple ready fragments per invocation, with
  independent per-item outputs and receipts. An explicit cross-item
  optimization reads the donor body by content address. Its decision and
  donor changes affect the recipient key. Key the A10 action by the A9
  address and the LLVM build, target triple/data layout, CPU/features,
  optimization settings, relocation/code model and debug settings. Share
  identical CAS blobs by byte digest. Retain the owned IR needed for
  incremental use and useful native objects. LLVM IR and intermediate
  bitcode are transient unless a measured reuse case justifies retention.
- **A11** publishes a symbol manifest with one producer per stable symbol
  and linkage. Repeated registrations of the same producer are idempotent.
  Conflicting definitions diagnose before linking. Rust, Nim and foreign
  objects contribute through the same link manifest with their ABI
  requirements.
- **A12** consumes the sorted, reachable object references and the
  explicitly ordered runtime, foreign library, linker script and CRT
  inputs. LAMINARIA invokes `ld.lld` directly, using the resolved sysroot
  and startup files, once per requested linked artifact. Preserve any
  semantically significant input ordering from the link contract. Hash the
  normalized ordered manifest, linker identity, and flags for the link
  action. Pin its inputs until it finishes, and publish the executable and
  receipt only after success.

## Migration checkpoints

| Result | Consumes | Must preserve | Evidence | Enables |
| --- | --- | --- | --- | --- |
| **1. Design and logic.** Select per-item contents, dependency projections and LLVM outputs that can reduce repeated work and retained bytes. | Step 2.6e closure, [entity model](laminaria-entity-model.md) and existing timing and artifact evidence. | One A7 owner and A12 as the convergence point. | Bounded TLC checks, mutation counterexamples and cost estimate below. | Build a canonical graph projection. |
| **2. Implementation.** Project A6 facts to the item graph, substitute item lookups for interface aggregation, and route A7, A9, A10 and A11 over the same graph. Add direct A12 linking and a versioned item receipt. | Checkpoint 1, owned IR, resolved target/runtime inputs. | Visibility, coherence, ABI/layout, requested artifact behavior, deterministic identity and failure recovery. Old unit receipts cannot satisfy an item request. | Small production-path comparisons of resolved declarations, ABI, symbols, behavior and work performed. Exercise two callers, same-named items, interface and body edits, cfg and derive edits, cyclic definitions, failed publication and CAS eviction. Test cold and incremental results against a fresh build of the same small program. | Select the item path for the milestone build. |
| **3. Efficiency.** Switch the real project to the item path and retire unit lowering and unit receipts once artifact correctness and both system metrics pass. | Checkpoint 2 and a comparable executable-producing reference for the same alopexDB revision, feature selection and target. | Requested executable/test behavior, direct LLD convergence, and a single semantic owner. | A few matched native Linux runs at the milestone. Compare clean, no-op and representative body, ABI and derive edits. Record end-to-end wall time and total generated bytes, including scratch, plus retained bytes after cleanup. Measure logical and allocated bytes and identify link materialization, IR/object headers, CAS indices and file allocation overhead. | Remove unit adapters and invalidate the legacy receipt namespace. |

During implementation, a bounded shadow comparison may produce item rows
and legacy outputs for small fixtures. Keep one output-producing path per
real application build. Remove the old path once all supported production
entry points emit from signed-off item facts, the clean and edited
artifacts satisfy the same contract, and the milestone records both
whole-build improvements. Migrate any remaining explicit fixture callers
or keep them confined to the comparison harness. If either metric fails,
hold the cutover and account for displaced work before changing scope.

For a change to one of four independent code-emitting items in the same
legacy unit, the body-only dependency case requires one A10 action plus
the link, with three object hits. Today the changed unit re-enters
lowering and LLVM for all four bodies. This predicts a saving of up to
three body preparations in that case, before accounting for cache lookups
and object emission overhead. Cold-build gains depend on removing repeated
type and interface payloads across consumers, skipping undemanded bodies,
and lowering retained bitcode volume. Count each shared immutable row once
with one edge per read. The earlier 45 s of duplication in the 215 s Rust
reference experiment illustrates the size of a previous bottleneck and
provides no timing estimate for this migration. Extra object headers,
relocations, indexes, LLVM contexts and A12 inputs can erase either saving.
Measure the total cost of the complete requested artifacts at checkpoint 3.
Replay the changed-item set on the dependency graph for each edit
scenario. Estimate the time saving from the reduction in scheduled work
along the old critical path under the same worker budget, less new
serialization, scheduler and link work. For a fact of size `B` copied
into `N` consumer interfaces, the retained payload estimate changes from
`N × B` to `B + N × reference_size`. Sum these deltas and the removed
bitcode across the closure, then subtract extra object headers, indexes
and materialized link inputs. Use allocated bytes for the retention
decision, so small files account for their filesystem block cost.
[Measurement foundation](../measurement/measurement-foundation.md)

## Unit assumptions at the Step 2.6e boundary

The inventory counts 17 implementation sites in the owned Rust path and
its compiler-work entry point. A site groups adjacent code with one
obligation. The comparison backends that explicitly call external Rust
toolchains are outside this migration. Paths are relative to the
repository root. Line numbers refer to `70be12ffb199879809692ce8f51685176f686ede`.

| Site | Current boundary | Migration |
| --- | --- | --- |
| [`crates/laminaria-run/src/llvm_handoff/workspace.rs:185`](../../../crates/laminaria-run/src/llvm_handoff/workspace.rs#L185) | Workspace resolution emits ordered crate records with alias, feature and target data. | Keep as scope and source selection input. |
| [`crates/laminaria-run/src/llvm_handoff/build_script.rs:130`](../../../crates/laminaria-run/src/llvm_handoff/build_script.rs#L130) | The workspace adapter constructs configured sources and passes a crate closure to lowering and compilation. | Publish discovered inputs and request roots; pass item addresses to A9. |
| [`crates/laminaria-run/src/llvm_handoff/build_script.rs:350`](../../../crates/laminaria-run/src/llvm_handoff/build_script.rs#L350) | Host build-script state is addressed from the package manifest path. | Keep package-scoped observations as inputs and address actual script actions and outputs. |
| [`crates/laminaria-ir/src/rust_frontend/generics.rs:44`](../../../crates/laminaria-ir/src/rust_frontend/generics.rs#L44) | `LoweredRustGraph` carries dependency-ordered `(PublicInterface, RustGraphModule)` unit pairs and a separate instance map. | Return a graph snapshot and root requests. |
| [`crates/laminaria-ir/src/rust_frontend/generics.rs:346`](../../../crates/laminaria-ir/src/rust_frontend/generics.rs#L346) | Preparation validates unit positions and constructs one source tree per crate. | Keep the crate inputs for RA and discovery; schedule typed facts by edges after projection. |
| [`crates/laminaria-ir/src/rust_frontend/generics.rs:444`](../../../crates/laminaria-ir/src/rust_frontend/generics.rs#L444) | Lowering clones and merges dependency interfaces into each unit and publishes another interface. | Resolve specific facts through the A6 graph. |
| [`crates/laminaria-ir/src/rust_frontend/generics.rs:521`](../../../crates/laminaria-ir/src/rust_frontend/generics.rs#L521) | A7 uses one global worklist but obtains the template from a unit owner and definition scope. | Preserve the worklist's uniqueness and look up the declaring item in the shared graph. Carry actual active features into the instance identity. Today the worklist constructs an empty feature field and workspace codegen carries feature data separately. |
| [`crates/laminaria-ir/src/rust_frontend/generics.rs:607`](../../../crates/laminaria-ir/src/rust_frontend/generics.rs#L607) | Module projection computes imports and layouts from a lowered program bundle. | Emit the actual ABI edges of each item. |
| [`crates/laminaria-ir/src/rust_frontend.rs:306`](../../../crates/laminaria-ir/src/rust_frontend.rs#L306) | `lower_file` constructs one program and published interface from a unit's declarations and incoming interface. | Schedule bodies and facts independently over one scope index. |
| [`crates/laminaria-ir/src/types.rs:847`](../../../crates/laminaria-ir/src/types.rs#L847) | `PublicInterface` bundles exported names, signatures, generic definitions and layouts for handoff. | Expose fact projections as references. |
| [`crates/laminaria-run/src/llvm_handoff.rs:45`](../../../crates/laminaria-run/src/llvm_handoff.rs#L45) | The native backend contract takes a `RustUnit` and dependency interface blobs. | Pass a versioned item task and its typed direct inputs. |
| [`crates/laminaria-run/src/llvm_handoff.rs:126`](../../../crates/laminaria-run/src/llvm_handoff.rs#L126) | The persisted graph state stores unit-name rows and a separate structural instance table. | Store action receipts by content addresses and index live snapshots by logical identity. |
| [`crates/laminaria-run/src/llvm_handoff.rs:420`](../../../crates/laminaria-run/src/llvm_handoff.rs#L420) | Build validates dependency-first unit positions and collects their objects for the link result. | Schedule unique ready item actions and assemble the reachable A11 symbol manifest. |
| [`crates/laminaria-run/src/llvm_handoff.rs:612`](../../../crates/laminaria-run/src/llvm_handoff.rs#L612) | `compile_unit` hashes aggregate body/interface inputs and looks up the previous object by unit name. Instances use a separate path keyed by `InstantiationKey`. | Select an object with the A10 action address and validate the referenced CAS bytes. |
| [`crates/laminaria-run/src/llvm_handoff.rs:906`](../../../crates/laminaria-run/src/llvm_handoff.rs#L906) | The source and configured-workspace adapters serialize one body/interface pair per module and support prepared unit callers. | Use the item handoff as the common entry point. |
| [`crates/laminaria-run/src/llvm_handoff.rs:1315`](../../../crates/laminaria-run/src/llvm_handoff.rs#L1315) | The backend aggregates exports and derives unit and instance ABI inputs. `compile` hands one unit module to LLVM. `link` assembles that inventory via the Clang driver. | Validate per-item ABI edges before A10 and give the combined A11 manifest directly to LLD. |
| [`crates/laminaria-run/src/compiler_work_executor.rs:1143`](../../../crates/laminaria-run/src/compiler_work_executor.rs#L1143) | The compiler-work adapter uses unit names and dependency unit outputs as LLVM action IDs and inputs. | Consume the graph's item actions and explicit link input manifest. |

## Model and checker

`SharedItemGraph` models two caller scopes requesting one instance,
two code-emitting callers and one independent item. The type/ABI,
private body and expansion facts have distinct dependencies. TLC
explores any order of starts, finishes, requests and A11 registrations
and one edit of any fact, including edits during work. Old CAS
objects may still finish or remain readable under their old address.
The clean-build oracle specifies each item's inputs independently of the
candidate address construction and fixes the A12 order.

`UniqueWork` checks one claim or completed action per content address.
`CurrentRegistration` checks that A11 accepts only current content.
`ReuseUnchangedItems` checks that an unchanged projection preserves its
address. `DeterministicLink` compares each reached link against the same
clean-build manifest. Thus two schedules reaching A12 at the same input
snapshot must have the same result. The checker also tests for deadlock.
The model abstracts item payloads as collision-free tuples. It bounds the
workload to a single edit and does not exercise real serialization,
recursive layouts, eviction, backend optimization or the LLD runtime.
Those remain implementation checks.

Run [the checker](../../../scripts/check-shared-item-graph.sh) with
[TLA+ tools v1.7.4](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4) in the
bootstrap container. The checker applies one mutation at a time to a
temporary model. It matches the exit code and the violated invariant.

| Check | Generated / distinct states | Result |
| --- | ---: | --- |
| Clean | 691,799 / 41,838 | Four invariants and deadlock detection passed. Search depth 23 and zero states left in the queue. |
| Per-caller owner | 374 / 162 | `UniqueWork` rejected two simultaneous claims for the same instance address. |
| Omit interface edge | 1,047 / 343 | `CurrentRegistration` rejected a caller object with interface revision 0 after revision 1 was published. |
| Include private body in caller key | 8 / 8 | `ReuseUnchangedItems` rejected changing a caller's address when its ABI projection was unchanged. |
| Use registration order at link | 536,414 / 31,579 | `DeterministicLink` rejected a manifest ordered by arrival at the same input revision. |

[TLC environment and command](../../../formal/evidence/FM-compiler-shared-item-graph_20261231_summary.md)
