# Issue #94 — cross-layer feedback against current Cargo + rustc

## Decision — reformulate #50

Current Cargo + rustc emits one redundant cross-crate specialization in the
fixed workload. Removing that emission has an optimistic clean-build wall
budget of at most 6.50 ms in the sampled compiler runs, against a typical
12.10 ms difference between repeated clean builds. In the ordinary
incremental build after the chosen edit, Cargo already reuses both copies.
Stop at checkpoint B for this workload.

For M1-W5 and O3, require a candidate to identify work that Cargo actually
executes for the same requested artifact, prove it can be shared, and show
that its cost on the critical path is large enough to justify a comparison.
For an incremental claim, also show that Cargo reruns that work after the
controlled edit. R2's executable-root pruning stays valid within the owned
planner. The Cargo baseline already excludes its test-only specialization.

## A — one duplicate in the requested production dependency graph

The [fixed workspace](issue-94-evidence/workload/Cargo.toml) requests the
native `probe` executable in Cargo's default dev profile, using only local
dependencies and default features. The sibling libraries `left` and `right`
both call the same `#[inline(never)]` definition in `kernel`, instantiated
with `u32`. Both callers contribute to the printed result. The controlled
edit changes the final addend in `probe` from zero to one, leaving both
callers and the generic definition intact. The arithmetic oracle is
`(17 XOR 4) + ((17 XOR 4) + 1)`, so stdout is `result=43` before the edit
and `result=44` after it.

In an ordinary clean `cargo build`, GNU `nm` reports one 13-byte definition
in each sibling archive and two different addresses in the final ELF.
`objdump -dr` shows the same 13 instruction bytes in both definitions,
with no relocation in either body. Both take the same argument, XOR it
with four, and return it. The callers use return values and never observe
the function address. One definition could therefore serve both callers
for the executable's required behavior. The identified work is compilation
and emission of one extra specialization. Both callers are required, and
the symbol count is distinct from any change in the ELF's total size.
No tests or unrelated targets are included.

[#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)
and [#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52)
identified cross-archive duplicates in the Alopex workload. This smaller
workload checks one known specialization with machine bytes and relocations
in addition to symbol names. [#51](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/51)
showed that aggregate compiler costs and CGU-count sensitivity vary by
workload. [#58](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/58)
records when dependency metadata unblocks downstream work. Here the siblings
can run concurrently, so measured compiler work cannot be assumed to
translate directly to elapsed build time.

## B — the clean opportunity is smaller than observed variation

Linux x86_64, `laminaria-bootstrap` image
`sha256:c3f9ea9945dd289b261696cb466b76a766cae634f189d4bc7f3550324830073d`,
Cargo and rustc 1.98.1, LLVM 22.1.8. Each of 12 baseline pairs builds the
same edited source in an empty target directory and incrementally in a
second target directory seeded by an ordinary pre-edit build. Clean and
incremental order alternates. Paths and local build state are isolated.
OS page caches are uncontrolled. Wall time covers the complete Cargo build
process, excluding artifact execution and preparation. CPU is child user
plus system time as reported by `os.times()`, at its clock-tick resolution.

| Post-edit build | Wall median [min, max], ms | CPU median [min, max], ms | Median absolute difference between adjacent repeats, wall ms | Optimistic wall budget median [min, max], ms |
| --- | ---: | ---: | ---: | ---: |
| Clean | 168.95 [161.15, 189.49] | 220 [200, 260] | 12.10 | 5.21 [4.46, 6.50] |
| Ordinary incremental | 89.89 [84.84, 119.00] | 105 [90, 130] | 6.06 | 0 [0, 0] |

For a separate six-pair instrumented series, retain `left` as the hypothetical
provider and credit elimination of every nanosecond from `right`'s
`generate_crate_metadata` (including the mono-item graph walk and partition),
`codegen_crate`, `finish_ongoing_codegen` and `link_crate` spans combined.
This deliberately includes still-required metadata, other functions' codegen,
waiting for backend workers, and archive production. Treat all those spans as
serial critical-path savings, leaving other stages and scheduling fixed. The
sum estimates an upper bound on end-to-end savings from directly skipping
that compiler work under this model. It is based on instrumented elapsed
times and does not estimate changes in downstream linking, cache format, or
scheduler contention. The source edit rebuilds only `probe` in every
incremental sample, so the direct opportunity for this duplicate is zero.

The clean budget is within both the observed 28.34 ms baseline range and the
12.10 ms median repeat difference. These descriptive comparisons do not
establish a confidence interval or rule out a smaller clean effect. Sharing
would require a stable specialization key and a provider/reference contract
across crates, plus correct handling of invalidation and symbol resolution.
The demonstrated opportunity does not justify that implementation for this
slice. Checkpoint C and #50 R3 are left unrun for this candidate. The result
does not decide larger workloads, edits that invalidate both consumers,
optimized profiles, or cross-language artifact paths.

## Reproduce and reaggregate

From the repository root, run the collector in a fresh container with the
repository mounted read-only. The checked-in [raw samples](issue-94-evidence/raw.json)
include per-build wall and CPU measurements, observed compiler crate names,
compiler timing records for the candidate provider's peer, symbol and
disassembly records, toolchain versions, source fingerprints, and output.
The collector extracts those fields directly and omits verbose commands,
absolute paths, environment dumps, and host identifiers.

```sh
docker run --rm --entrypoint python3 -v "$PWD:/workspace:ro" laminaria-bootstrap \
  docs/03-work-items/design/issue-94-evidence/collect.py > /tmp/issue-94-raw.json
python3 docs/03-work-items/design/issue-94-evidence/collect.py /tmp/issue-94-raw.json
python3 docs/03-work-items/design/issue-94-evidence/collect.py \
  docs/03-work-items/design/issue-94-evidence/raw.json
```

The same collector audits the unmodified R0 production fixture once to
calibrate R2's scope. Cargo builds only `fixture-bin` and its dependencies.
The retained incremental object symbols and the ELF symbols contain
`sum_generic::<i64>` and its closure. Neither contains an `i32` instance.
