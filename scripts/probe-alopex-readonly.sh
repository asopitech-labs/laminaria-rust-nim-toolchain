#!/usr/bin/env bash
# Reproduce the frontend-only workload on Linux x86_64.
set -euo pipefail

if [[ $# != 3 ]]; then
  echo "Usage: $0 <alopex-checkout> <registry-source-directory> <libc-0.2.186.crate>" >&2
  exit 2
fi

repo=$(cd "$(dirname "$0")/.." && pwd -P)
alopex=$(realpath "$1")
registry=$(realpath "$2")
libc_archive=$(realpath "$3")
revision=ff4148c2a906bfa221a1123a209549f22ee32088
image=${LAMINARIA_BOOTSTRAP_IMAGE:-laminaria-bootstrap:latest}
if [[ $(git -C "$alopex" rev-parse HEAD) != "$revision" ]] ||
   [[ -n $(git -C "$alopex" status --porcelain --untracked-files=no) ]]; then
  echo "Expected clean tracked alopexDB sources at $revision" >&2
  exit 2
fi
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

# This builds the LAMINARIA probe executable only, in the development image.
docker run --rm --network none --platform linux/amd64 \
  -v "$repo:/src:ro" -v "$scratch:/probe" -w /src \
  -e CARGO_NET_OFFLINE=true -e CARGO_TARGET_DIR=/workspace/target \
  --entrypoint bash "$image" -c '
    cargo build --locked -p laminaria-run --example probe_alopex_readonly &&
    cp /workspace/target/debug/examples/probe_alopex_readonly /probe/probe
  '

mounts=(--rm --network none --read-only --platform linux/amd64
  -v "$alopex:/alopex:ro" -v "$registry:/registry:ro")
docker run "${mounts[@]}" -i -v "$scratch:/probe" -v "$libc_archive:/libc.crate:ro" \
  --entrypoint python3 "$image" - <<'PY'
import hashlib
from pathlib import Path, PurePosixPath
import tarfile
import tomllib

root = Path('/probe/inputs')
alopex = Path('/alopex')
lock = (alopex / 'Cargo.lock').read_text()
packages = tomllib.loads(lock)['package']
by_name = {}
for package in packages:
    by_name.setdefault(package['name'], []).append(package)

def identity(package):
    return package['name'], package['version']

def visit(package):
    key = identity(package)
    if key in closure:
        return
    closure[key] = package
    for edge in package.get('dependencies', ()):
        name, *version = edge.split()
        dependency, = [p for p in by_name[name] if not version or version[0] == p['version']]
        visit(dependency)

closure = {}
for package in by_name['alopex-core']:
    visit(package)
requested = {'cfg-if', 'hex', 'crc32fast', 'bitflags', 'once_cell', 'smallvec', 'bytes'}
candidates = {
    key for key, package in closure.items()
    if package.get('source', '').startswith('registry+') and not package.get('dependencies')
}
candidates.update(identity(package) for package in packages if package['name'] in requested)

def workspace(directory, dependencies, edge, workspace_fields=''):
    directory.mkdir(parents=True)
    (directory / 'app.rs').write_text('fn main() {}\n')
    (directory / 'Cargo.toml').write_text(
        '[package]\nname = "step-probe"\nversion = "0.0.0"\n'
        '[[bin]]\nname = "step-probe"\npath = "app.rs"\n'
        f'[dependencies]\n{dependencies}\n{workspace_fields}'
    )
    (directory / 'Cargo.lock').write_text(
        lock + '\n[[package]]\nname = "step-probe"\nversion = "0.0.0"\n'
        f'dependencies = ["{edge}"]\n'
    )

names = []
for name, version in sorted(candidates):
    candidate = f'{name}@{version}'
    edge = name if len(by_name[name]) == 1 else f'{name} {version}'
    workspace(root / candidate, f'{name} = "={version}"', edge)
    names.append(candidate)
(root / 'candidates').write_text('\n'.join(names) + '\n')

# Preserve the missing-source cases from the original external probe even on
# a registry that has since acquired these packages.
external_missing = {
    'android-tzdata-0.1.1', 'arrow-schema-53.4.1', 'libc-0.2.186', 'linux-raw-sys-0.11.0',
}
core_registry = root / 'core-registry'
external_registry = root / 'external-registry'
core_registry.mkdir()
external_registry.mkdir()
for source in Path('/registry').iterdir():
    if not (source / 'Cargo.toml').is_file():
        continue
    if source.name != 'libc-0.2.186':
        (core_registry / source.name).symlink_to(source, target_is_directory=True)
    if source.name not in external_missing:
        (external_registry / source.name).symlink_to(source, target_is_directory=True)
for name, version in sorted(candidates):
    source = f'{name}-{version}'
    if source not in external_missing and not (external_registry / source).is_dir():
        raise SystemExit(f'Registry source is missing: {source}')

archive = Path('/libc.crate')
checksum = next(p['checksum'] for p in by_name['libc'] if p['version'] == '0.2.186')
if hashlib.sha256(archive.read_bytes()).hexdigest() != checksum:
    raise SystemExit('libc 0.2.186 archive differs from the alopexDB lock checksum')
with tarfile.open(archive) as package:
    for member in package.getmembers():
        path = PurePosixPath(member.name)
        if path.parts[0] != 'libc-0.2.186' or '..' in path.parts or not (
            member.isfile() or member.isdir()
        ):
            raise SystemExit(f'Unexpected archive member: {member.name}')
    package.extractall(core_registry)

workspace_package = (alopex / 'Cargo.toml').read_text().split('[workspace.package]', 1)[1]
workspace_package = workspace_package.split('\n[profile.', 1)[0]
workspace(
    root / 'core-closure',
    'alopex-core = { path = "/alopex/crates/alopex-core" }',
    'alopex-core',
    '[workspace]\n[workspace.package]' + workspace_package,
)
PY

docker run "${mounts[@]}" -v "$scratch:/probe:ro" \
  --tmpfs /generated:rw,nosuid,nodev,noexec,mode=1777 --entrypoint /probe/probe "$image"
