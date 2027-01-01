# LAMINARIA compiler ownership contract

## Purpose and authority

LAMINARIA researches and develops **its own compiler, intermediate representations, and scheduler for Rust and Nim**. It is not a toolchain orchestrator whose compilation engine is Cargo/rustc, the Nim compiler, or an existing compiler backend. This contract corrects the ambiguity identified in the [2026-09-10 audit](../05-history/research-intent-audit-2026-09-10.md). It governs research objectives, issue dependencies, and acceptance criteria; it does not claim the current implementation already meets them.

The project itself is implemented in Rust and Nim and must ultimately compile itself through that same independent path. The implementation language split is not a split into Rust-toolchain and Nim-toolchain schedulers.

The current artifact goal is an ordinary native executable that the host OS can launch directly. WebAssembly is an optional target, not this contract's default target, the current milestone, or a substitute for the native path.

## Ownership of the target compilation path

The required direction is:

```text
requested native executable
  → typed dependency closure from Cargo / Nimble / C / C++ metadata
  → package / source / artifact / toolchain / ABI / symbol / link graph
Rust source / Nim source / both + resolved Rust/Nim dependency sources
  → LAMINARIA language processing and semantic analysis
  → LAMINARIA-owned IR(s), semantic facts and provenance
  → LAMINARIA analysis / transformations / partition decisions
  → LAMINARIA planning and resource-aware compiler-work scheduling
  → LAMINARIA target lowering and code generation
  → LAMINARIA-produced native objects
declared C/C++ dependencies
  → prebuilt native artifacts or explicit C/C++ compile/adapter actions
LAMINARIA-produced objects + foreign native artifacts
  → native executable through explicit runtime / assembly / link contracts
```

This is an ownership contract, not a fixed sequence of passes. Planning, analysis and execution may interact incrementally. The number/form of IRs, SSA/CFG use, partition granularity and backend boundaries remain research questions. The build Action Graph and `PlanningInput -> ExecutionPlan` alone are not a language IR.

LAMINARIA must derive semantic facts from supported source constructs, not require precompiled MIR, Nim-generated C or merged LLVM IR as its source of meaning. Compiler work units must be owned and executable by LAMINARIA, not merely labels around another compiler's internal work.

## Separate roles; no implicit transition

| Role | Permitted use of existing tools | What it proves |
| --- | --- | --- |
| Package metadata/candidate acquisition | Cargo/Nimble/C/C++ metadata, manifests, lockfiles, source acquisition, registry and system-library facts | Inputs to the LAMINARIA resolver |
| Cross-ecosystem dependency resolution and discharge | LAMINARIA jointly solves version, feature, target, host/target, source-semantic, language/intermediate-IR, ABI, symbol, artifact, and link constraints in one typed graph | The closure required by the native executable, each obligation's discharge/externalization, and explanations for selections/rejections |
| Lexical/syntactic parsing | A parsing library, a parser generator, or reusable lexer/parser logic | Tokens, syntax trees and source positions |
| Rust frontend semantic computation | Standalone libraries may compute name resolution, type inference and trait resolution | Results for LAMINARIA to validate and convert into its shared graph |
| Reference / baseline | Existing compilers, LLVM and build systems in explicitly selected comparison experiments | Behavior and costs under the tested reference contract |
| External bootstrap | Existing tools build the initial research executable | A starting executable, not independent compiler self-hosting |
| Delegated-build baseline | Current coarse Cargo/Nim project-build and self-build experiments | Planner/process integration and baseline measurements only |
| Declared foreign-native dependency | Compile an explicitly modeled C/C++ source/adapter unit, or consume an identified object/archive/shared library, as a dependency of LAMINARIA-produced target code | The foreign artifact and link input, not delegated Rust/Nim compilation |
| Independent compilation | LAMINARIA owns source semantics, IR, transformations, code generation and compiler-work scheduling | Candidate evidence for the project goal |

A package manager producing a lockfile inside one ecosystem is not the same as LAMINARIA discharging package-choice, source-semantic, language/intermediate-IR, ABI, symbol, and link obligations across Cargo, Nimble, C, and C++ into the final artifact. Nor is this merely copying the original graph into a deployment closure. Resolution must not silently run compilation through a build script, procedural macro, plugin or transitive tool invocation. Such work needs an explicit LAMINARIA-supported implementation contract; unsupported constructs/dependencies return a diagnostic. Dependency acquisition is not permission to invoke `cargo build`, `rustc`, `nim c`, `nim cpp`, nlvm or Nimony for Rust/Nim target compilation, nor to route LAMINARIA-owned Rust/Nim semantics through generated C/C++ or another existing compiler backend.

This restriction does **not** prohibit C/C++ compilation required by a declared foreign-native library dependency. LAMINARIA must preserve the distinction: an external C/C++ compiler may compile an identified foreign source or generated adapter unit, but it must not compile C/C++ emitted as the implementation of the Rust/Nim target unit. The foreign inputs, headers, flags, toolchain, outputs and link edges must be visible in the Program/Action Graph rather than hidden inside package resolution or an opaque outer build.

## C/C++ library reuse is a first-class requirement

Nim's practical ecosystem advantage includes direct use of C and C++ libraries. LAMINARIA must preserve that advantage even when its owned Nim path lowers source directly to LAMINARIA IR and skips Nim-generated C/C++.

LAMINARIA's own Rust/Nim implementation should prefer an established, suitable C/C++ library over reimplementing equivalent functionality when the dependency's correctness, portability, licensing, maintenance, security and measured cost satisfy the project requirements. This is a design decision subject to evidence, not a requirement to rewrite the library in Nim or Rust merely to keep all source in those languages.

For target projects, supported `importc`/`importcpp`-style declarations must lower to explicit foreign declarations and calls while retaining symbol identity, type/layout, calling convention, ownership/lifetime, exception/unwind and runtime obligations. The resulting LAMINARIA-produced object must be linkable with separately produced or prebuilt foreign objects, archives and shared libraries.

Some C++ facilities have no pre-existing linkable symbol. Templates, inline/header-only APIs, overload resolution, constructors/destructors and ABI-specific calls may require an explicit C++ instantiation or adapter unit. LAMINARIA may generate and compile that unit as a foreign dependency action. The generated source, reason, compiler/standard-library ABI, flags and output object remain inspectable; it is not an implicit fallback for Nim target compilation.

The canonical requirements, graph model and vertical-slice acceptance are defined in [Nim C/C++ library integration](../02-research-areas/compiler/nim-c-cpp-library-integration.md).

## Frontend component reuse and semantic ownership

LAMINARIA may use standalone components such as `rustc_lexer` and `ra_ap_*` as library
dependencies, including for name resolution, type inference and trait
resolution. LAMINARIA supplies source and configuration and controls the
work unit, parallelism and memory lifetime. Study existing implementations
and reuse or port suitable parts on their merits.

LAMINARIA owns acceptance of supported source semantics and diagnostics,
incremental invalidation, lowering to owned IR, and the LLVM handoff (A9).
The authoritative state is the shared graph's content-addressed A6 semantic
items and A7 instantiations, with one producer per `InstantiationKey` across
the closure. Convert external results and identities at the A6 boundary.
rust-analyzer IDs and Salsa state are disposable analysis state. The
canonical facts, dependency edges and A7 ownership survive their disposal.
Analyze and instantiate the source closure once for the requested outputs.
Crate boundaries identify language scopes. Each LLVM input contains the
shared items reachable from one requested artifact's roots. An explicit
library distribution request may select the public roots of a crate.
The graph owns those items across all requests. A prebuilt native library
supplies an identified input to the artifact's link action.

Macro expansion and compile-time execution require explicit implementation
contracts. Unsupported input produces a LAMINARIA diagnostic. Reused
libraries remain part of the eventual self-build target.

The product build pipeline must never invoke `rustc` or Cargo, load
`rustc_driver`, or use `RUSTC_WRAPPER`. LLVM owns optimization and code
generation (A10), and `ld.lld` is the single convergence linker (A12).
Runtime, assembler and linker boundaries require explicit contracts.

This boundary follows the owner's directions of 2026-12-31 at **08:42 JST**
(study, reuse or port existing implementations), **08:43 JST** (allow
standalone library components such as `rustc_lexer` and `ra_ap_*`, with
`rustc_driver` and `rustc` still prohibited), and **17:46 JST** (avoid
recreating Cargo + rustc, keep authoritative state in LAMINARIA's shared
graph, and convert foreign IDs and state at the boundary).

Reference behavior is not an oracle for undefined behavior or an unsupported language contract. Record the semantic contract first and preserve discrepancies and uncertainty.

## Single-language projects

Rust-only, Nim-only and mixed projects all use the same LAMINARIA compiler/IR/planner/scheduler substrate. The requested language capabilities and transitive dependencies determine work; no dummy sources or unused-language compiler installation is required.

A delivered compiler must not need rustc to compile a supported Rust-only project or Nim's compiler to compile a supported Nim-only project. LAMINARIA's own Nim planner/runtime remains present for either input language. An external bootstrap needing both toolchains is a separate preparation operation.

Single-language speed/memory improvements are an evaluation opportunity, not a promise or a prerequisite for mixed-language research. This is not a rustc-only redevelopment project.

## Self-build milestones

Keep these milestones separate:

1. External tools produce stage0.
2. A delegated driver rebuilds the Rust host and Nim planner using external compilers: **bootstrap/delegated-driver evidence only**, even if repeated through stage2.
3. A LAMINARIA compiler processes a declared supported source subset through its own IR, transformations, scheduler and target generation without existing compilers.
4. That coverage grows to the actual Rust + Nim implementation and its dependency closure. Stage0's independent compiler produces stage1; stage1's own independent compiler produces stage2.

Only milestone 4 proves the intended compiler self-hosting. Verify isolated outputs, input/dependency/producer identities, actual compiler path, conformance and canonical plan/artifact comparisons. A copied binary, unused Nim component, or externally compiled generation cannot satisfy it. Unsupported dependencies remain an explicit coverage gap.

Current `self-build` and `build` command names do not change this classification. Renaming or gating the CLI requires a subsequent code change; documentation must not imply that has happened.

## Research order and acceptance

Center the current work on **#8 + #22 + #44**, connecting only the required parts of #3/#4/#5/#6/#7. Resolve a small closure containing a Cargo crate, Nimble package, C library, and C++ library; compile/link it through the production Nim planner/Rust runtime; and launch the resulting native executable. A single source call or hand-transcribed IR interpreter is useful earlier evidence but is not cross-ecosystem dependency resolution or binary delivery.

Use the necessary portions of #10/#11/#18–#21 for identity, semantics, path and resource evidence in parallel. #7/#12 add sound reuse and invalidation on this same path. #26 exposes Rust-only/Nim-only/mixed inputs without changing compiler ownership. #4 studies runtime/ABI integration; linking the Nim planner is not the prerequisite that replaces compiler research.

Full language coverage, distributed execution, WASM, every LLVM concept, and all profile matrices need not finish before this experiment. Conversely, the dependency graph must not collapse into opaque package-manager command sequences, and an ordinary runnable native binary belongs in the current vertical slice.

Evidence must distinguish source-derived IR from hand-authored IR, legal/rejected transformations, logical dependencies from runtime placement, and actual in-process compiler events from process-level observations. Negative tests prevent existing compiler invocation or silent fallback. Correctness and executed/non-executed work are checked independently of speedup.

## Hardware, persistence and heterogeneous nodes

Vertical integration and horizontal partitioning are joint design choices from the outset. Preserve analyses and intermediates in memory when useful; split or materialize work only when justified by correctness, reuse, locality, recovery and resource costs.

Research physical/logical cores, core classes, caches/NUMA, memory capacity/bandwidth, storage/network latency and bandwidth rather than scheduling by a single core count. Neither “always write to disk” nor “network is always faster” is a rule.

Windows, macOS and Linux/Raspberry Pi participation must distinguish execution host from compilation target, ISA/ABI, SDK/sysroot, runtime, target features and trust. Concurrent cross-compilation does not imply the producing node can run or validate the target artifact. These requirements shape the IR/partition and persistence contracts; see [horizontal distribution](../02-research-areas/execution/horizontal-distribution-research.md).
