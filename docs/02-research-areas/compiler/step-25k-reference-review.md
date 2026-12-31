# Step 2.5k reference review

The comparison uses Rust 1.92.0 (`ded5c06cf21d2b93bffd5d884aa6e96934ee4234`) and
rust-analyzer `fbe7817207cf3e3163db4a1255bd5fad30cf91bd`. Both reference
trees offer MIT or Apache-2.0. The changes adapt the algorithms to
LAMINARIA's owned representations. They introduce no upstream source files
or new workspace dependencies.
[Rust 1.92.0](https://github.com/rust-lang/rust/tree/1.92.0/compiler) ·
[rust-analyzer reference](https://github.com/rust-lang/rust-analyzer/tree/fbe7817207cf3e3163db4a1255bd5fad30cf91bd/crates)

## Names, impls, and types

| Reference | Application to the owned graph |
| --- | --- |
| rustc `rustc_resolve/src/ident.rs`, `resolve_ident_in_module_unadjusted`, and `imports.rs`, `finalize_resolutions_in`. rust-analyzer `hir-def/src/item_scope.rs`, `ItemScope::push_res_with_import`, and `nameres/collector.rs`, `resolve_imports` and `record_resolved_import`. | The existing disk resolver already computes imports by namespace and gives explicit bindings precedence over globs. A6 stores the canonical target and access through each re-export. rustc additionally records macro hygiene and its import chain, and rust-analyzer recomputes partial namespaces as expansion yields items. Those representations depend on their expansion pipelines. LAMINARIA reconstructs the glob closure from each explicit-binding snapshot and retains ambiguous public paths for downstream lookup. |
| rust-analyzer `hir-def/src/resolver.rs`, `resolve_path_in_type_ns_with_prefix_info`. | Its `GenericParams` scope resolves an unqualified type parameter before module and builtin scopes. The symbolic and concrete type lowerers now follow this order, including a reference to a parameter whose name matches a library type. Qualified names still go through module lookup. Arguments on a type parameter receive a diagnostic. |
| rustc `rustc_middle/src/ty/trait_def.rs`, `TraitImpls` and `TyCtxt::for_each_relevant_impl`. rust-analyzer `hir-ty/src/method_resolution.rs`, `TraitImpls::collect_def_map`, `for_trait_and_self_ty`, and `for_crate_and_deps_for_trait`. | The receiver's outer form is a candidate index. Each bucket can contain several impl headers, and blanket headers have a separate bucket. A6 uses the owning impl identity instead of the bucket as its key. Unlike rust-analyzer's crate-indexed Salsa queries, the existing dependency-first source graph owns the index and the method templates. |
| rustc `rustc_trait_selection/src/traits/coherence.rs`, `overlapping_trait_impls`, `fresh_impl_header`, and `overlap`. rustc `rustc_type_ir/src/fast_reject.rs`, `simplify_type`, `DeepRejectCtxt::args_may_unify`, and `types_may_unify_inner`. | The first 2.5k implementation treated a generic receiver bucket as a collision. The comparison now looks for a definite type or const mismatch inside the headers. A concrete impl uses receiver matching against the indexed candidates. Rust follows structural rejection with fresh inference variables, predicate solving, and intercrate coherence. The owned slice keeps uncertain intersections as diagnostics and does not establish disjointness through where clauses, specialization, or negative impls. |
| rustc `rustc_hir_analysis/src/coherence/orphan.rs`, `orphan_check_impl`, `collect/predicates_of.rs`, `predicates_of`, and `check/compare_impl_item.rs`, `compare_impl_method` and `compare_method_predicate_entailment`. rust-analyzer `hir-ty/src/next_solver/interner.rs`, `predicates_of`. | LAMINARIA retains the local-trait or local-receiver check for its receiver forms, lowers explicit obligations into type schemes, and compares the method after substituting the impl receiver and its associated types. The supported trait declarations have no trait parameters or method-specific generics. The compiler's entailment, lifetime and general orphan rules go beyond that subset. |
| rustc `rustc_trait_selection/src/traits/select/mod.rs`, `match_impl`, and `traits/project.rs`, `opt_normalize_projection_term` and `project`. | The frontend matches a concrete receiver against the indexed headers before checking the selected impl's obligations. Method dispatch and associated-type projection use the same selection. rustc tracks inference and environment-specific projection states. LAMINARIA materializes concrete types with the selected arguments and reports recursive projections. A7 receives an instance request only after selection succeeds. |

The impl identity includes the canonical receiver scheme, its trait, and its
owning crate. Reordering disjoint impls or re-exporting them leaves the
method declarations' identities intact. Adding a sibling impl does not
rename a pre-existing method. This keeps the declaration component of
`InstantiationKey` stable and admits one LLVM instance per concrete demand
across the dependency closure. The LLVM handoff uses IR output version 26
because its A6 keys and corresponding method instance symbols changed.

## Dependency trial

The raw lexer exposes `tokenize` and `Cursor::advance_token` in
`rustc_lexer/src/lib.rs`. These return token kinds and lengths. LAMINARIA
already receives parsed source through its frontend, so using the lexer
would need an adapter for spans and token trees. The format parser's
`Parser::next`, `argument`, and `format` in
`rustc_parse_format/src/lib.rs` separate syntax from argument binding.
rust-analyzer's `hir-def/src/hir/format_args.rs` consumes that parser and
builds its own argument and template records. The same boundary would let
LAMINARIA keep format argument evaluation and LLVM emission in its owned
IR.

The trial used an empty `probe` executable, each unmodified candidate as a
path dependency, and the candidate's lockfile. The raw compiler crates use
the Rust 1.92.0 lockfile. The packaged releases came from crates.io.
rust-analyzer's supplied checkout declares the `0.180` lexer and format
parser releases. The two published HIR packages were tested at `0.0.374`.

Both runs used `laminaria-bootstrap:latest` (`c3f9ea9945dd`), Docker
`--network none`, LLVM 14.0.6, and LLD 14.0.6. The first attempt for each
candidate used the existing local registry as its sole source for
transitive packages. The staged attempt added a temporary source directory
downloaded beforehand and verified against the lockfile checksums. Across
the six lockfile closures, the staging step fetched 131 additional
archives totaling 18,923,552 bytes, besides the four top-level published
archives. The staged source directory, including those archives, used
149,626,880 allocated bytes. The download count includes lock entries for
development dependencies and other targets.

| Candidate | Existing registry's first missing package | Staged median wall time to the first build failure | Staged stop |
| --- | --- | ---: | --- |
| `rustc_lexer` 1.92.0 | `memchr@2.7.5` | 0.220 s | Frontend cfg removes a required expression |
| `rustc_parse_format` 1.92.0 | `rustc-literal-escaper@0.0.5` | 0.067 s | Frontend cannot resolve `char` in the dependency closure |
| `ra-ap-rustc_lexer@0.180.0` | `unicode-ident@1.0.27` | 0.174 s | Frontend cfg removes a required expression |
| `ra-ap-rustc_parse_format@0.180.0` | `rustc-literal-escaper@0.0.8` | 0.028 s | Frontend cannot resolve `char` in the dependency closure |
| `ra_ap_hir_def@0.0.374` | `arrayvec@0.7.9` | 0.084 s | Manifest resolver rejects Salsa's `cfg(false)` |
| `ra_ap_hir_ty@0.0.374` | `arrayvec@0.7.9` | 0.096 s | Manifest resolver rejects Salsa's `cfg(false)` |

Each entry is the median of three runs with a cold handoff cache. All six
candidates produced zero LLVM tool calls and zero retained native build
files. The control with an empty dependency list succeeded in 0.178 s and
produced 7,801 logical bytes in the handoff cache (16 KiB allocated, state
ledger included). The trial measured time to failure and the source
staging cost. It did not yield timings or disk sizes for successful
candidate builds.

No candidate was added. The lexer and parser can be acquired and staged
offline, and their interfaces are viable adapter boundaries, but their
source graphs stopped before LLVM on the owned path. The HIR packages
also require the rust-analyzer database, span, syntax, and expansion model,
and neither reached frontend lowering through the staged Salsa manifest.
Compatibility with the owned LLVM 14 handoff is established for the
control and remains unverified for the candidates. Importing the
applications' full compiler data models would also add work outside
LAMINARIA's typed graph and A6/A7 ownership contracts.

[Published lexer](https://docs.rs/crate/ra-ap-rustc_lexer/0.180.0) ·
[Published format parser](https://docs.rs/crate/ra-ap-rustc_parse_format/0.180.0) ·
[Published hir-def](https://docs.rs/crate/ra_ap_hir_def/0.0.374) ·
[Published hir-ty](https://docs.rs/crate/ra_ap_hir_ty/0.0.374)

## Read-only regression probe

On alopexDB `ff4148c2a`, the locked local registry and the previous
candidate selection reproduce the same results before and after the
reference review. The 142 external candidates have the same status and
diagnostic messages, with 25 passes and 112 frontend diagnostics. The
96 separate alopex-core source files still emit 95 diagnostics. Crate
inspection still reaches 81 modules across 78 files and emits 55
dependency-interface diagnostics, compared with 58 in Step 2.5j.
Owned lowering still stops at `futures_core::Stream` without its dependency
interface. The improvements to selection and lexical scope are exercised
by the small native cases in `llvm_ir_backend`.
