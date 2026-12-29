# LAMINARIA Formal Verification Workspace

This workspace holds bounded formal models (TLA+ / Alloy) used in **Phase 1 (方式・論理の検証)** before heavy builds or benchmarks.
Formal models are verification artifacts that make invariants explicit and expose counterexamples; the source of truth remains the implementation and design specs.

## Layout
- `inventory/`: Model registry (`FM-<domain>-<short-name>.md`)
- `tla/`: TLA+ state-transition and concurrency models
- `alloy/`: Alloy structural/ownership models (as added)
- `scenarios/`: TLC `.cfg` files and failure-injection scenarios
- `evidence/`: Compact verification summaries and negative-mutation checks (large TLC dumps/traces ignored)
