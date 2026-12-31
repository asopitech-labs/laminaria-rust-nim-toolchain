# FM-compiler-shared-item-graph evidence

2026-12-31 JST, Step 2.7a working tree based on `70be12ffb199879809692ce8f51685176f686ede`. The run used
the Linux x86-64 `laminaria-bootstrap` image `64562e124a0d` with networking
disabled, Eclipse Adoptium 21.0.13.1, and TLC 2.19 (`5a47802`) from
`tla2tools.jar` release v1.7.4. SHA-256 of the jar is
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
[TLA+ release](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4)

With Java on the bootstrap container's PATH and the jar mounted, run from
the repository root.

```bash
scripts/check-shared-item-graph.sh /path/to/tla2tools.jar
```

The verification used a copied Temurin JDK with its shared-library
directory on the loader path.

```bash
JAVA=/tmp/openjdk/bin/java LD_LIBRARY_PATH=/tmp/openjdk/lib \
  scripts/check-shared-item-graph.sh /tmp/tla2tools.jar
```

The checker runs one
worker, leaves deadlock detection enabled and checks the exit code and
invariant name for every mutant. Models, configurations and traces generated
by the checker are temporary. See the
[design's result table](../../docs/02-research-areas/compiler/step-27a-content-addressed-items.md#model-and-checker)
for state counts and the four counterexamples. The result bounds the design
contract. The migration's correctness and efficiency checkpoints remain
separate.
