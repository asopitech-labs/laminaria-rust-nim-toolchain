# Step 2.6e Unified derive projection

Disk and source-text graphs use the same A6 resolver and hand the resulting
procedural derive items to owned lowering before A7. The graph invokes the
embedded serde_derive 1.0.228 and thiserror-impl 1.0.69 libraries through RA.
The source-text entry points take provider aliases via
`RustConfiguration::derive_dependencies` in their configured forms. Library
trait declarations and functions needed by the expansion come from the
source closure. The previous synthetic Serde wire methods and thiserror
implementation generator have been removed. Owned built-ins such as
`Debug` and `Default` still use their existing implementation.

RA analysis and projection use a single immutable-input database for the
closure. RA's non-LRU `expand_proc_macro` query owns the result for each
`MacroCallId`. The projection consumes the owned resolver wrapper to
produce shared name lookup and a separate owned map of expansion records.
Each unit removes its records from the map and moves them into its source
tree once. Lowering has no provider invocation path. The nested-module
counterexample compiles and runs two `Broken` types, requires the generated
`Error` impl for each, and observes two distinct A7 keys.
[RA expansion query](https://docs.rs/crate/ra_ap_hir_expand/0.0.374/source/src/lib.rs)

Resolved package name and exact version select the native provider for
registry, path and locked Git sources. The Git case uses a unique lock edge
with the repository URL and commit and a locally staged package manifest
under `<source-root>/<package>-<version>` or `<source-root>/<package>`. The resolver registers the embedded
provider without fetching or running Git package code. The historical
resolver already rejected raw Git dependencies. Step 2.6e enables this
locked, locally staged workflow for the registered derive packages.

The import check runs before owned declarations are lowered even in a unit
with no expansion. The regression combines an inaccessible import with an
unsupported union and checks that the import error comes first. The LLVM cache output version
advances to 30 so v29-derived objects cannot satisfy a v30 build.

## Read-only alopexDB probe

Run from the LAMINARIA root with the Linux x86-64 `laminaria-bootstrap`
image, a clean checkout of alopexDB
`ff4148c2a906bfa221a1123a209549f22ee32088`, a local registry source directory
containing the selected lock releases, and the libc 0.2.186 archive.
`LAMINARIA_BOOTSTRAP_IMAGE` selects the image when its local tag differs.
For bind mounts, build the image with a UID that can write the invoking
user's temporary directory.

```bash
scripts/probe-alopex-readonly.sh /path/to/alopex /path/to/registry-sources /path/to/libc-0.2.186.crate
```

The script selects the locked registry leaves reachable from alopex-core
and the seven previously selected packages. It recreates the previous four
missing-source cases in the external run. For the alopex-core closure it
verifies the libc archive against the lock and stages it separately. The
development container builds the LAMINARIA probe executable. The target
probe runs offline in a read-only container and performs manifest
resolution, crate inspection and frontend lowering. It produces no
alopexDB objects or executable and runs no target build scripts.

| Measurement | Result |
| --- | ---: |
| alopex-core modules / physical files | 81 / 78 |
| alopex-core module and import diagnostics | 0 |
| External candidates passing | 27 / 142 |
| External candidates with frontend diagnostics | 104 |
| External frontend diagnostic messages | 110 |
| External resolver / target-boundary stops | 8 / 3 |

As in Step 2.6d, the alopex-core dependency closure stops in serde_core
lowering at the absent `OUT_DIR`. It emits the missing environment variable
and consequent non-literal `include!` diagnostics. Both ICU data candidates
that passed in Step 2.6d still pass.

## Implementation verification

`scripts/local-ci.sh` passed inside the Linux x86-64
`laminaria-bootstrap` image `64562e124a0d`. Rust formatting and Clippy
passed. The workspace ran 657 other Rust tests and 91 owned LLVM backend
integration tests successfully, with 6 Rust tests ignored by their own
configuration. The pinned Nim 2.2.10 planning and incremental suites
passed 43 cases.
