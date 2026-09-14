# Containerized correctness verification

Use the repository bootstrap image for Rust/Nim correctness tests. It pins
Rust 1.96.0 and Nim 2.2.10, runs as the unprivileged `laminaria` user, and
does not read host toolchain installations or bind-mount host build outputs.

From the repository root, rebuild the image whenever Rust/Nim source, a
fixture, a lock file, `Cargo.toml`, or the Dockerfile changes:

```bash
docker build --progress plain -f docker/bootstrap.Dockerfile -t laminaria-bootstrap .
```

Run the issue #50 correctness suite only through that image:

```bash
docker run --rm --pull never --entrypoint cargo laminaria-bootstrap \
  test -p laminaria-plan -p laminaria-ir -p laminaria-run -p laminaria-experiment
```

The command must exit zero. A toolchain check is available when diagnosing a
failure:

```bash
docker run --rm --pull never laminaria-bootstrap doctor --json
```

This is a correctness-reproduction procedure, not a performance baseline.
Run resource measurements on the native host and keep their evidence separate;
the container fingerprint is intentionally not comparable to a native one.

On Windows, use the equivalent `wslc build`/`wslc run` commands in the
[Windows development procedure](windows-wslc-development.md).
