# Step 2.6a Rust analyzer adapter

Step 2.6a checks that rust-analyzer can resolve one LAMINARIA dependency closure and hand canonical values back to the shared graph. In the future production path, A6 can use these values to avoid invalidating consumers after private body edits, and A7 can use canonical declarations and substitutions to avoid handing duplicate instances to LLVM. This checkpoint covers the model and the host-side adapter. Whole-alopexDB build time and disk effects are reserved for the efficiency phase.

## Dependency selection

`laminaria-ir` pins its direct `ra_ap_*` dependencies to `=0.0.374`. The published manifests pin the other rust-analyzer crates to the same release, and `Cargo.lock` resolves them together. Both the workspace MSRV and the published HIR crates declare Rust 1.98. The Linux bootstrap verification uses Rust 1.98.1. The root lock includes `unicode-ident 1.0.27`.

The published `ra_ap_hir_ty` and `ra_ap_hir-ide` 0.0.374 manifests constrain their ABI and solver dependencies to `^0.170.1`, which excludes `0.180.0`. The published lexer and format-parser requirements allow `0.180.0`. The approved registry lock uses `0.170.1` for the ABI and solver family and `0.180.0` for the lexer and format parser. The lock contains no `0.193` helpers, and `in-rust-tree` is disabled. [hir-ty index entry](https://index.crates.io/ra/_a/ra_ap_hir_ty) · [hir-ide index entry](https://index.crates.io/ra/_a/ra_ap_hir-ide) · [hir-def index entry](https://index.crates.io/ra/_a/ra_ap_hir_def)

A temporary manifest-only trial changed five 0.0.374 packages to request `0.180.0`. Cargo resolved that graph, and the Rust 1.98.1 host build reached `ra_ap_hir_def`, where exhaustive matching failed on the solver language items `Freeze`, `TryAsDyn` and `OwnedBox`. Using the 0.180 solver with this HIR release requires upstream code changes as well as dependency edits.

## Offline bootstrap

The bootstrap image includes its Cargo registry cache. During the online image build, `cargo fetch --locked` uses the root lock to fetch archives for all targets. A subsequent host build in the Dockerfile uses `--locked --offline`. The image includes rustfmt and Clippy for local CI. [Cargo fetch reference](https://doc.rust-lang.org/cargo/commands/cargo-fetch.html)

| Consideration | Cargo registry in the image | `cargo vendor` in Git |
|---|---|---|
| Git size | The lock and Dockerfile describe the dependencies. Source bytes stay in Docker layers. | The measured vendor tree for the root lock contained 240,645,985 bytes (258 MiB allocated). Committing it would add the checked-in sources and their history. |
| Reproducibility | The same image ID carries the same cached archives and toolchain. `Cargo.lock` fixes archive versions and checksums on rebuild. Debian packages and the stable Rust selector can change when rebuilding the image. | A checkout carries the exact source tree and `.cargo-checksum.json` files. The toolchain still needs to be provisioned. |
| Offline coverage | A matching image supports a fresh host build with an empty `target/` under `--network none`. A changed lock requires a refreshed image with the new archives. | Cargo can use the checkout offline after configuring the vendored source. Each unlock requires regenerating and distributing the vendor tree. |
| Disk | Docker can share the image layers among checkouts. The registry includes compressed archives, the index, and unpacked sources. | A source tree uses fewer bytes than storing both archives and their unpacked copies. Each checkout or image that copies the vendor tree retains its own working copy. |

Use the image cache because the verification workflow already uses the bootstrap image, and a shared image moves dependency source storage out of Git and worktrees. The image remains a networked provisioning step. To reproduce the offline check with an empty workspace `target/`, mount the checkout over `/workspace` and mount an empty, writable directory for `CARGO_TARGET_DIR`.

```bash
rtk proxy docker build -t laminaria-bootstrap:latest -f docker/bootstrap.Dockerfile .
rtk proxy docker run --rm --network none \
  -v "$PWD:/workspace" -v "$empty_target:/ci-target" \
  -e CARGO_TARGET_DIR=/ci-target -e CARGO_NET_OFFLINE=true \
  --entrypoint bash laminaria-bootstrap:latest scripts/local-ci.sh
```

The clean Linux x86-64 run on `sha256:64562e124a0db123a4b74c6cb4786d75408c58be603341712c25f400a3b0f1de` passed fmt, Clippy, 731 Rust tests (including 3 adapter tests), and 43 Nim tests. The existing workspace test harness ignored 2 opt-in measurements. The container used `--network none`, `CARGO_NET_OFFLINE=true`, Rust 1.98.1, and Nim 2.2.10. The root lock checksum matched before and after the run.

The clean validation checkout's `target/` occupied 29,674,820 KiB at the end, including workspace tests and host self-build artifacts. The image's prebuilt `/workspace/target` occupied 9,084,452 KiB. The image's Cargo registry occupied 331,712 KiB (34,992 KiB archives, 33,816 KiB index, and 262,904 KiB unpacked sources), including the existing bootstrap tool dependencies.

## Frontend handoff

`ra_frontend::analyze` takes caller-owned crate identities, editions, files and dependency aliases. The adapter registers all roots and dependencies using `CrateGraphBuilder::add_crate_root` and `add_dep`, applies the graph to one database, and projects `crate_def_map`, `ItemScope`, and the module resolver into sorted export rows. Exported spellings are separated by namespace and point to declaration paths in the owning crate. The module graph uses canonical targets, so forwarding a module under multiple aliases adds edges without expanding the same module repeatedly. Trait rows include declared associated item names and kinds. The returned data holds no Salsa IDs, and the database lifetime ends at the adapter call.

The diagnostics result combines parse errors with HIR diagnostics from the supplied crates. `has_errors()` checks diagnostic severity. The unresolved-field regression exercises a real inference result whose `is_erroneous()` flag is false while its diagnostic list rejects the field access. The prototype is limited to caller-supplied sources and editions with empty cfg and environment inputs, and collects HIR-level diagnostics at module granularity.

The current compiler retains its original A6, A7, CAS and LLVM handoff entry points. `IR_OUTPUT_VERSION` stays `26`. The [formal inventory](../../../formal/inventory/FM-compiler-salsa-frontend.md) records the ownership, invalidation and identity contracts. Their [TLC evidence](../../../formal/evidence/FM-compiler-salsa-frontend_20261231_summary.md) precedes the adapter trial.

## Next stage

Use the resolver from `rust_frontend/modules.rs` once the call site supplies the resolved source roots, crate identities, feature and target cfg, environment and sysroot information. Compare both implementations at the `PublicInterface` boundary for visibility and ambiguous globs, callable signatures, associated type projections and public impls. This adapter's export graph covers names and trait-member shape. Full interface fingerprints also require normalized types, impls and the existing rules for inline and generic bodies. Agree those rows with the existing A6 consumers before replacing the production frontend.

The later A7 conversion should use `InferenceResult`, `TraitImpls` and `lookup_impl_method` to obtain the resolved declaration, concrete substitutions and method target, then build LAMINARIA's `InstantiationKey` with its ABI target and features. The shared graph owns interning, invalidation, CAS and LLVM handoff. Cover cross-crate requests for the same key and changes in instance ownership with a production entry-point test when that conversion is wired in.
