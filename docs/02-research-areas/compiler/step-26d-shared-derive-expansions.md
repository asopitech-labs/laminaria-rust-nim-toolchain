# Step 2.6d Shared derive expansions

The disk source graph consumes the locked Serde and thiserror expansions at
both A6 name resolution and owned lowering. The generated impl belongs to the
calling crate. Its concrete uses continue through the caller's A7 ownership
and the single LLVM link at A12.

## Expansion and lowering

Step 2.6c registered the locked providers with rust-analyzer. In Step 2.6d
the collector's `MacroCallId` identifies each configured derive on its ADT.
RA's `expand_proc_macro` Salsa query retains the token tree for that call.
DefMap reads it for analysis. Lowering reads the same call's expansion and
projects its items into the owned source tree. A cache miss on the parse query
can reparse the tree. The procedural expander still runs once in that closure.
Expansion storage ends with the closure's database. The same crate root and
its macro exports supply the generated code's aliases and module scope. The
adapter preserves the configured crate attributes, including `no_std` when
RA chooses its prelude.
[RA expansion query](https://docs.rs/crate/ra_ap_hir_expand/0.0.374/source/src/lib.rs)

The projection matches the owning item, derive attribute and entry index.
It removes only the projected entries and their consumed helper attributes.
RA's macro text renderer restores token boundaries before the existing owned
parser reads the items. Each Serde anonymous constant that contains an item
block retains its own RA block DefMap, so `_serde` and generated helper items
have the original block scope. A statement macro can disappear from the
projection when RA successfully expanded it to an empty result. Executable
statements in the wrapper require owned support. Generated locations are
anchored to the originating item. Per-token provenance remains open.
[RA block collection](https://docs.rs/crate/ra_ap_hir/0.0.374/source/src/lib.rs)

The disk source graph diagnoses an unresolved procedural derive or a
resolved call with no expansion. Step 2.5d's Serde wire and thiserror
subset generators are confined to the source-text APIs, which accept
standalone input and interface data without a resolved registry closure.
Existing callers there use the LAMINARIA wire
format and generated formatting and conversion methods. Remove those
generators when the source-text APIs can receive the provider closure and
callers have migrated off the synthetic wire API. Built-in derives such as
`Debug` remain part of owned lowering.

Sharing the result avoids a second expansion per derive and keeps the
provider's host dependencies outside the target schedule. The design adds
no persistent expansion files or target objects. Whole-build time and disk
effects remain unmeasured. Normal owned type and trait checks govern whether
generated items can proceed to LLVM.

## Diagnostics and declarative expansion

- A locked derive provider at a different release reports a version mismatch
  with both versions. The supported releases are `serde_derive 1.0.228` and
  `thiserror-impl 1.0.69`.
- The upstream thiserror impl includes `Error::source` for an explicit
  `#[source]` field, including a field with a different name. The generated
  method reaches the same source projection as the impl.
- An unresolved grouped import names the unresolved leaf. A separately
  diagnosed private leaf still has its own message.
- The derive bridge reads the string literal from `compile_error!` and
  reports its value. For example, an invalid `#[serde(borrow)]` on an `i32`
  field reports that the field has no lifetimes to borrow.
- Owned `macro_rules!` transcription preserves a variable that has no binding
  in the current expansion. A nested macro can bind it later. A variable with
  a binding at the wrong repetition depth still diagnoses. This ports the
  corresponding rustc and RA transcriber branches. It allows `serde_core`'s
  `crate_root!()` to emit both `tri!` with its own `$expr` and `pub mod de;`.
  The matcher also consumes a lifetime as one `tt` capture, even though
  `proc_macro2` represents it with two tokens. This covers the `tt` argument
  to `impl_copy_clone!` in `serde_core`.
  [rustc transcriber](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_expand/src/mbe/transcribe.rs) ·
  [RA transcriber](https://docs.rs/crate/ra_ap_mbe/0.0.374/source/src/expander/transcriber.rs)

## Implementation verification

The projection regression parses the items handed to owned lowering. It
checks the generic trait bound, flatten serializer, enum tag, untagged
content visitor, borrowed lifetime, and thiserror source method. It checks
that block-local Serde aliases resolve only in their own scopes, and counts
actual host expander executions before and after projection. The backend
regression compiles a generic consumer of the generated thiserror impl
against a reduced explicit Error trait namespace. The declarative regression
builds a small dependency graph and runs the LLVM artifact after importing
`DeserializeOwned` from a module declared by `crate_root!()` and evaluating
an expression captured by the generated inner macro. Its result depends on
the matcher taking the arm that captures the lifetime as one token tree.

The diagnostics regressions cover the version mismatch, grouped import leaf
and borrow message. IR output version 29 invalidates version 28 objects and
the old valid checksummed receipt. The cache regression checks backend
invocations, relinking and the executable result. The source-text
compatibility test also runs its LLVM program and checks a body-only relink.

The full upstream Serde impls still require owned lowering for the relevant
generic methods, associated types, visitors, and library APIs. The thiserror
source method also needs the real `std::error::Error` surface and the
generated method's local trait import and dynamic reference semantics. The
projection tests establish which implementation reaches lowering. The small
LLVM counterexamples establish execution for the supported subset.

## Read-only alopexDB probe

The probe used alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088` on Linux
`x86_64-unknown-linux-gnu`, with the Step 2.6c feature and candidate selection.
The alopexDB checkout and registry mounts were read-only. The container used
`--network none` and `CARGO_NET_OFFLINE=true`. The closure probe used a
separate registry staging directory for the lock-checksum-verified
`libc 0.2.186` archive. Only source inspection and frontend lowering ran.

| Probe | Step 2.6c | Step 2.6d |
| --- | ---: | ---: |
| alopex-core module and import diagnostics | 1 | 0 |
| alopex-core modules / physical files | 81 / 78 | 81 / 78 |
| External candidates passing | 25 / 142 | 27 / 142 |
| External frontend diagnostics | 112 | 110 |
| External resolver / target-boundary stops | 8 / 3 | 8 / 3 |

Re-running `0b8a1d8` reproduced the Step 2.6c external totals. With exported
declarative macro definitions in the resolver input, `icu_normalizer_data
2.1.1` and `icu_properties_data 2.1.2` resolve their generated macro exports
and complete frontend lowering. `either 1.15.0` resolves `super::for_both`
and reaches its next diagnostic at the `Sized` trait boundary. The other
external candidate statuses and messages matched.

Owned lowering passed the former `$expr` stop. The comparable probe inputs
have no build-script result for Serde. Lowering next stops at the
`serde_core` `include!` whose `OUT_DIR` is absent, before reaching the
alopex-core bodies.

In a separate read-only run, the probe supplied `private.rs` from the locked
Serde and serde_core build scripts' literal templates with their patch
version substituted. This passed `include!` and the lifetime capture in
`impl_copy_clone!`. The next stop was `serde_core/src/de/mod.rs:138`, where
`declare_error_trait!` uses `::` as a repetition separator. The owned
macro matcher still reads the separator as a single `proc_macro2` token.
