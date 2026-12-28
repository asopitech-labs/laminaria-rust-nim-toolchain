# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this project is

LAMINARIA is a research project building a cross-ecosystem dependency resolver, compiler, IR, and
scheduler spanning Rust and Nim. The current delivery goal is a normal runnable native binary where
Cargo/Nimble/C/C++ package constraints, source semantics, IR, ABI, symbols, and link obligations are
jointly resolved. It is **not** an orchestrator over Cargo/rustc/Nim/LLVM — those are reference/
bootstrap tools, not the intended implementation.

Two halves:
- **Nim Planning Kernel** (`nim-planner/`) — deterministic graph/constraint computation.
- **Rust Runtime Scheduler** (`crates/`) — execution, OS effects, live resource accounting.

The `build`/`plan-build`/`self-build` CLI commands today are **delegated-build/bootstrap baselines**
that sequence coarse Cargo/Nim actions — explicitly not the intended owned compiler yet. Do not treat
their passing as evidence of the eventual compiler milestone.

Read `docs/near-term-research-program.md` first for the current milestone/task order before making
any non-trivial change — it is the canonical source of truth, above this file and above individual
research docs. `docs/README.md` is the map into the rest of `docs/`.

## Commands

```bash
# Environment/toolchain bootstrap
scripts/bootstrap.sh              # report missing tools against toolchains.lock.toml
scripts/bootstrap.sh --install    # also install them (macOS/Homebrew + rustup)
scripts/install-git-hooks.sh      # activate .githooks/{pre-commit,commit-msg} (bootstrap.sh runs this too)

cargo run -p laminaria-cli -- doctor          # human-readable environment/toolchain report
cargo run -p laminaria-cli -- doctor --json   # machine-readable fingerprints

# Local verification (select scope as described below)
scripts/local-ci.sh                              # fmt --check + clippy -D warnings + cargo test --workspace + nim-planner tests
scripts/local-ci.sh --fast                       # fmt + clippy only, fast inner loop
scripts/local-ci.sh --test-only "<cargo filter>" # fmt + clippy + a narrow cargo test filter

# Single test
cargo test -p <crate> <test_name>
cargo test <substring-filter>   # matches across the whole workspace

# Nim planner tests (must use this exact invocation, not `nimble test`)
cd nim-planner
nim c -r --path:src --nimcache:nimcache tests/test_planning_kernel.nim
nim c -r --path:src --nimcache:nimcache tests/test_incremental_kernel.nim

# Reference-project prior-art checkouts (pinned by SHA in reference-projects.lock.json)
python3 scripts/reference_projects.py setup <name> [<name> ...]
python3 scripts/reference_projects.py setup       # all 19
python3 scripts/reference_projects.py status       # offline verification, no network
```

### Windows

Builds/tests/lint/format/doctor initiated from Windows **must** run inside the `wslc` container —
never invoke the host Windows `cargo`, `rustc`, `nim`, `nimble`, or bootstrap script directly.

```powershell
wslc build --progress plain -f docker/bootstrap.Dockerfile -t laminaria-bootstrap .
wslc run --rm --pull never laminaria-bootstrap doctor
```

Nim tests on Windows must use the direct `nim c -r` invocation above, not `nimble test` (dependency
resolution can silently pick a compiler other than the repo-pinned 2.2.10). Full procedure:
`docs/04-guides/windows-wslc-development.md`. Container measurements are never native-performance
evidence (`docs/02-research-areas/measurement/measurement-foundation.md`).

## Local verification before pushing

This repo pushes straight to `origin main` with **no PR gate** — a pushed commit is live on trunk
immediately. `git commit` is hook-enforced:

- `pre-commit`: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- `commit-msg`: requires a `Tests-Run:` trailer and actually executes what it names, rejecting the
  commit if the named tests fail. Forms: `Tests-Run: workspace` (runs `cargo test --workspace`),
  `Tests-Run: <filter> [<filter> ...]` (runs `cargo test <filter>` per filter), or
  `Tests-Run: none (<reason>)` for changes with zero test surface (docs/comments only) — the reason is
  mandatory. See `.githooks/commit-msg` header for the full convention.

Run `scripts/local-ci.sh` before pushing anything with non-trivial blast radius — it mirrors CI's
early always-run gate but is **not** a full CI mirror (no Windows job, no Docker job, no fixture-build
steps). Never bypass hooks (`--no-verify`) as a routine workaround.

## Workspace layout

Cargo workspace members (`Cargo.toml`), each a distinct concern:

- **`laminaria-fingerprint`** — environment/toolchain identity: `EnvironmentFingerprint`,
  `ToolchainFingerprint`, doctor report generation, Rust/Nim toolchain and requirement detection.
- **`laminaria-ir`** — owned intermediate representation and cross-ecosystem discovery/frontends:
  Rust and Nim frontends, Cargo/Nimble manifest and lockfile discovery, C header discovery, foreign
  symbol discovery, `cfg` predicate evaluation, IR validation/diagnostics, an interpreter, and WASM
  target handling. This is where "package constraints ↔ owned source semantics" gets built.
- **`laminaria-plan`** — planning/scheduling logic: dependency graph construction, incremental
  planning, compiler-work modeling, plan integrity checks, the Nim planner client (talks to
  `nim-planner`), and the Rust cross-layer contract.
- **`laminaria-run`** — execution layer: command running, Cargo/Nim wrapper invocation, incremental
  executor, artifact inventory, cross-ecosystem ingest, telemetry/tracing, caching (`store.rs`,
  `reuse.rs`), self-build orchestration, and scenario execution.
- **`laminaria-cli`** — the `laminaria` binary; thin `clap`-based command surface over the above
  crates (`doctor`, `build`, `plan-build`, `self-build`, `run`, scenario subcommands).
- **`laminaria-experiment`** — evidence/baseline code for specific research milestones (e.g.
  `m3_baseline.rs`, `m8_baseline.rs`, `d1b1_*`, `d1b2_*`, `rust_cross_layer_baseline.rs`,
  `owned_identity.rs`) — treat these as milestone-scoped evidence generators, not general library code.

`nim-planner/` (separate Nimble package, `laminaria_planner`): the deterministic planning kernel.
`src/planning_kernel.nim` and `src/incremental_kernel.nim` are the core graph/constraint logic;
`contract.nim`/`incremental_contract.nim` define the Rust↔Nim data contract consumed by
`laminaria-plan`'s `nim_planner_client.rs`. Tests live in `nim-planner/tests/` and must be run with
the direct `nim c -r` invocation shown above.

`fixtures/` — hand-authored inputs/states/counterexamples/workloads/artifact subjects consumed by
tests; see `docs/01-foundations/fixture-policy.md` and `fixtures/STATE-CONTRACTS.md` before adding
one. `toolchains.lock.toml` names research-target toolchain variants under measurement (distinct from
`rust-toolchain.toml`, which only pins the toolchain LAMINARIA's own code is built with).
`reference-projects.lock.json` pins 19 prior-art repos by exact commit SHA for offline comparison.

## Working rules specific to this repo (`AGENTS.md`, condensed)

- **Goal-driven instructions**: lead with the externally observable project goal, then an ordered
  checkpoint path, using structured fields when needed for a complex handoff. Engineering choices
  between fixed checkpoints are the implementer's; a new owner-level decision must be surfaced, not
  silently reinterpreted. See `docs/01-foundations/goal-driven-work-instruction-policy.md`.
- **Fixtures are not a second spec**: don't encode one behavior contract redundantly as a hand-written
  fixture *and* a fixture-only validator *and* unit tests for that validator. Prefer direct executable
  tests against the production implementation; keep a fixture only if it has an independent runtime
  consumer. Don't repeat a checked-in lock/config's full names/counts/revisions in a test — the
  declaration is the sole authority for its own values. Freeze an expected value only when it has an
  independent oracle (external standard, documented manual derivation, reduced real failure) — output
  captured from the implementation under test is not independent evidence. Full policy:
  `docs/01-foundations/fixture-policy.md`.
- **Whole-project optimization boundary**: a local improvement is accepted only after its end-to-end
  effect, cross-lane costs, displaced work, regressions, and effect on later options are evaluated.
  More telemetry/measurement is not itself a project outcome.
