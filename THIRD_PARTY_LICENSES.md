# Third-Party Licenses

LAMINARIA is licensed under `MIT OR Apache-2.0`. Rust and Nim package metadata use that expression. The source repository uses registry dependencies through `Cargo.lock`. The bootstrap image also contains the Cargo registry cache, installed toolchains, `wasm-tools`, and Debian packages.

## Step 2.6a Rust dependencies

The table records the published license declarations of the packages and package versions added to the root lock in Step 2.6a. The lock records the complete workspace dependency graph and archive checksums. License, copyright and notice files shipped in each upstream archive stay with the cached archive in the bootstrap image.

| License | Package and version |
|---|---|
| `MIT OR Apache-2.0` | `ra_ap_base_db`, `ra_ap_cfg`, `ra_ap_edition`, `ra_ap_hir`, `ra_ap_hir-analysis`, `ra_ap_hir-ide`, `ra_ap_hir_def`, `ra_ap_hir_expand`, `ra_ap_hir_ty`, `ra_ap_intern`, `ra_ap_macros`, `ra_ap_mbe`, `ra_ap_parser`, `ra_ap_paths`, `ra_ap_span`, `ra_ap_stdx`, `ra_ap_syntax`, `ra_ap_syntax-bridge`, `ra_ap_tt`, `ra_ap_vfs` (all `0.0.374`) |
| `MIT OR Apache-2.0` (published as `MIT / Apache-2.0`) | `ra-ap-rustc_abi`, `ra-ap-rustc_ast_ir`, `ra-ap-rustc_hashes`, `ra-ap-rustc_index`, `ra-ap-rustc_index_macros`, `ra-ap-rustc_next_trait_solver`, `ra-ap-rustc_pattern_analysis`, `ra-ap-rustc_type_ir`, `ra-ap-rustc_type_ir_macros` (all `0.170.1`), `ra-ap-rustc_lexer`, `ra-ap-rustc_parse_format` (both `0.180.0`) |
| `MIT OR Apache-2.0` | `allocator-api2@0.2.22`, `arrayvec@0.7.9`, `borsh@1.9.0`, `countme@3.0.1`, `cov-mark@2.2.0`, `crossbeam-channel@0.5.17`, `crossbeam-deque@0.8.8`, `crossbeam-epoch@0.9.21`, `crossbeam-queue@0.3.14`, `crossbeam-utils@0.8.23`, `deranged@0.5.9`, `derive-where@1.7.0`, `drop_bomb@0.1.5`, `ena@0.14.4`, `hashlink@0.12.3`, `intrusive-collections@0.10.3`, `inventory@0.3.29`, `itertools@0.15.0`, `jod-thread@1.0.0`, `la-arena@0.3.2`, `lazy_static@1.5.1`, `libc@0.2.192`, `lock_api@0.4.14`, `lock_api@0.5.0`, `miow@0.6.1`, `num-conv@0.2.2`, `num_threads@0.1.8`, `parking_lot@0.13.0`, `parking_lot_core@0.9.12`, `parking_lot_core@0.10.0`, `powerfmt@0.2.1`, `rayon@1.12.0`, `rayon-core@1.13.0`, `rowan@0.18.0-alpha.2`, `rustversion@1.0.23`, `scopeguard@1.2.0`, `smol_str@0.3.7`, `syn@3.0.14`, `text-size@1.1.1`, `thin-vec@0.2.21`, `thread_local@1.1.10`, `time@0.3.55`, `time-core@0.1.9`, `time-macros@0.2.32`, `tracing-tree@0.4.1`, `triomphe@0.1.17` |
| `Apache-2.0 OR MIT` | `nohash-hasher@0.2.0`, `pin-project-lite@0.2.19`, `portable-atomic@1.15.0`, `rustc-hash@2.1.5`, `rustc-literal-escaper@0.0.8`, `rustc-stable-hash@0.1.2`, `salsa@0.28.7`, `salsa-macro-rules@0.28.7`, `salsa-macros@0.28.7` |
| `MIT` | `boxcar@0.2.14`, `bytes@1.12.2`, `cfg_aliases@0.2.2`, `dashmap@6.2.1`, `nu-ansi-term@0.50.3`, `oorandom@11.1.5`, `redox_syscall@0.5.18`, `redox_syscall@0.9.5`, `sharded-slab@0.1.7`, `synstructure@0.13.2`, `synstructure@0.14.0`, `tracing@0.1.45`, `tracing-attributes@0.1.32`, `tracing-core@0.1.37`, `tracing-log@0.2.0`, `tracing-subscriber@0.3.24`, `typed-arena@2.0.2`, `valuable@0.1.1` |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | `unicode-ident@1.0.27`, `unicode-properties@0.1.5` |
| `Apache-2.0 WITH LLVM-exception` | `rustc_apfloat@0.2.3+llvm-462a31f5a5ab` |
| `Unlicense OR MIT` (published as `Unlicense/MIT`) | `fst@0.4.7` |
| `Zlib` | `foldhash@0.2.0` |

The source database storage in `crates/laminaria-ir/src/ra_frontend/database.rs` adapts rust-analyzer's `hir-ide` `TestDB`. The upstream project offers the [MIT license](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/LICENSE-MIT) and the [Apache License 2.0](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/LICENSE-APACHE). The adapter uses the MIT option for the adapted code. The corresponding permission and warranty text is in [LICENSE-MIT](LICENSE-MIT).

The additional Unicode licenses are included in the `unicode-ident` and `unicode-properties` archives. The `rustc_apfloat` archive contains the LLVM exception. For a release, use the dependency set of the actual artifact and include the licenses and notices required for that distribution, including those of any redistributed toolchain components.

## Step 2.6c derive sources

The host-side expansion libraries adapt the published Rust sources of
`serde_derive 1.0.228` and `thiserror-impl 1.0.69`. Both are available under
`MIT OR Apache-2.0`. The original licenses are in
[`vendor/serde_derive`](crates/laminaria-ir/vendor/serde_derive/) and
[`vendor/thiserror_impl`](crates/laminaria-ir/vendor/thiserror_impl/).

## Step 2.9c typed receipt validation

`crates/laminaria-ir/src/ra_frontend/typed/incremental/change.rs` ports the
following routines to the ordered A6/A7 receipts and their owned keys.

| Upstream | Pinned source |
| --- | --- |
| Rust compiler `alloc_and_color_node` | [`graph.rs` 791–835](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/dep_graph/graph.rs#L791-L835) |
| Rust compiler `try_mark_previous_green` | [`graph.rs` 943–1035](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/dep_graph/graph.rs#L943-L1035) |
| Salsa `verify_memo` | [`maybe_changed_after.rs` 295–332](https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/src/function/maybe_changed_after.rs#L295-L332) |
| Salsa `backdate_if_appropriate`, eligibility and backdating | [`backdate.rs` 15–59](https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/src/function/backdate.rs#L15-L59) |

The Rust source is copyright The Rust Project Contributors. Both upstreams
offer the MIT option used by the ports. The permission and warranty text is
in [LICENSE-MIT](LICENSE-MIT).

## Step 2.9c pre-build impact traversal

`crates/laminaria-ir/src/ra_frontend/typed/incremental/impact.rs` adapts
rust-analyzer's
[reverse-dependency worklist in `crates/base-db/src/input.rs` lines 543–565](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/input.rs#L543-L565),
using owned item keys in place of crate IDs. The adaptation uses the MIT
option described above. The proposed graph uses the existing A6 resolver and
selection rules factored into `crates/laminaria-ir/src/ra_frontend/typed/selection.rs`.

The native body-copy tracking adapts the Rust compiler's
[`UsageMap::record_used` and `for_each_inlined_used_item` (collector.rs 260–306)](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/collector.rs#L260-L306)
and
[`get_reachable_inlined_items` (partitioning.rs 300–312)](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L300-L312)
in `crates/laminaria-ir/src/rust_frontend/item_graph/codegen.rs` and
`crates/laminaria-ir/src/rust_frontend/item_graph/codegen/calls.rs`. The
adaptation uses the MIT option described above.
