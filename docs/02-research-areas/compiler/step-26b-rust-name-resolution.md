# Step 2.6b Rust name resolution in A6

A disk source graph passes the complete resolved Rust dependency closure to one rust-analyzer database. The crate key remains the LAMINARIA unit identity, including the locked package identity for registry crates. Dependency aliases, manifest editions, and the module tree after LAMINARIA's cfg, include, and item macro processing are inputs to the database. Original files, spans, and source fingerprints remain with the owned frontend.

## A6 and A7

`rust_frontend/modules.rs` reads type and value names from the adapter and publishes its public rows and ambiguous spellings through `PublicInterface`. Re-export edges refer to the declaration's crate and module path. Module aliases point to a single row for the target module. The same resolver supplies canonical paths during lowering, including inside a generic instance's defining scope.

LAMINARIA continues to lower signatures, layouts, trait and impl schemes, constants, and bodies. The existing A7 worklist takes canonical declarations and concrete substitutions from owned lowering. Changing a forwarding module or declaration order leaves those keys intact. The LLVM handoff uses IR output version 27 because namespace exports now use rust-analyzer's visibility, including tuple constructors with restricted fields. The cache regression supplies a version 26 receipt with its original object files and checks that version 27 rebuilds it.

## Import validation

`DefMap` supplies item resolution, `PerNs` supplies namespace bindings and their visibility, and `Visibility` checks access from the originating module at every path prefix. Explicit re-exports also check that the requested visibility fits the resolved item.

The pinned `ItemScope` retains one candidate after a glob collision. The adapter follows the scopes and RA's import provenance to compare the declaring identities of visible candidates. The module's RA syntax supplies glob leaves that lost every binding and therefore have no surviving provenance entry. An explicit binding shadows a glob within its namespace. Distinct candidates suppress the export and cause an error on use. Multiple globs to one declaration and cycles through the same scopes are covered by the existing native tests.

## Legacy boundary

Disk source graphs use RA for Rust source declarations and imports. The legacy tables still provide the owned standard-library catalogue, the compatibility path for unresolved catalogue names and associated-member lookup, and duplicate-binding diagnostics. Source-only and interface-only entry points still use the existing resolver because their inputs can include external interface data without dependency sources. The standalone crate inspection with a supplied `PublicInterface` also uses that path. The closure inspection uses the disk graph adapter and stops before type and body lowering.

Remove the disk graph's legacy import resolution when the RA input includes the library surface needed by the owned subset and the native import, module, and A7 regressions pass with the compatibility import tables removed. Remove the source-only path when those callers carry a complete source closure or the adapter can represent their supplied interfaces. Keep LAMINARIA's module discovery, preprocessing, and owned lowering at their current boundaries.

## Read-only alopexDB probe

The probe mounted alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088` and its locked registry sources read-only. It used the existing Step 2.5k candidate selection and an offline bootstrap container. It ran source inspection and frontend lowering without LLVM or a whole-project build.

| Probe | Before | Step 2.6b |
| --- | ---: | ---: |
| External candidates passing | 25 / 142 | 25 / 142 |
| External frontend diagnostics | 112 | 112 |
| alopex-core modules / physical files | 81 / 78 | 81 / 78 |
| alopex-core module and import diagnostics | 55 | 38 |

External candidate statuses and diagnostic messages matched individually. Eight resolver stops and three target-boundary stops were counted separately. The most frequent external diagnostics still concern trait declarations (14), associated type bounds, arguments, or defaults (8), and unsupported library traits, including `Sized` (3). Unsupported attributes and cfg removing an expression account for three each.

The alopex-core comparison kept local macro processing fixed and supplied the resolved dependency sources to the name resolver. It resolved eight `crc32fast` imports, five `bincode` imports, two `regex` imports, and one import each from `futures_core` and `memmap2`. The remaining imports are from `serde` (35) and `thiserror` (3). For the closure probe, the locked `libc@0.2.186` source was staged separately and checksum-verified. The external-candidate comparison used the original registry. The inspection excluded the `serde_derive`, `thiserror-impl`, and `tracing-attributes` proc macro targets. Enabling dependency macro inputs in a separate inspection added 40 diagnostics for `tracing::metadata!` and `tracing::__macro_support::format_args!`. Owned lowering with resolved dependencies stops at an unbound macro capture `$expr`.

## Bootstrap disk use

The same `laminaria-bootstrap:latest` image ran `scripts/local-ci.sh` with empty target directories and `--network none` at `e07527d` and Step 2.6b. The pre-2.6a run used the old lock and three checksum-matched archives from the local registry. The measurements count allocated bytes and count hard-linked copies once. They include the release artifacts written by the workspace's self-build tests.


| Allocated GiB | Before 2.6a | Step 2.6b |
| --- | ---: | ---: |
| Whole target | 10.66 | 28.65 |
| Debug deps executables | 5.92 | 21.11 |
| Debug deps rlib | 1.32 | 2.80 |
| Debug deps rmeta | 0.24 | 0.40 |
| Debug incremental | 2.47 | 2.59 |
| RA-named dependency files across profiles | 0.00 | 1.76 |

Step 2.6a previously recorded 28.30 GiB after local CI. The RA-named files in the table are part of the target total. The executable row includes copies of linked RA code and debug data.

The `llvm_ir_backend` executable grew from 219,557,560 to 597,118,376 bytes. Its DWARF sections account for 284,184,111 of the 377,560,816 added bytes. RA brings debug information into each separately linked test executable that uses it. A dev or test profile with line-table-only debug information would reduce that duplication. Consolidating test executables that link the same frontend would reduce repeated links and copies of its debug sections.

The clean run passed 735 Rust tests, including 85 LLVM backend tests, and 43 Nim tests. It reported 2 ignored Rust tests.
