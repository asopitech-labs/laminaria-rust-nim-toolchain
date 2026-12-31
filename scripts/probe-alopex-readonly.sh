#!/usr/bin/env bash
# Reproduce the frontend-only workload on Linux x86_64.
set -euo pipefail

if [[ $# -lt 3 ]]; then
  echo "Usage: $0 <alopex-checkout> <registry-source-directory> <libc-0.2.186.crate> [archive-directory ...]" >&2
  exit 2
fi

repo=$(cd "$(dirname "$0")/.." && pwd -P)
alopex=$(realpath "$1")
registry=$(realpath "$2")
libc_archive=$(realpath "$3")
revision=ff4148c2a906bfa221a1123a209549f22ee32088
image=${LAMINARIA_BOOTSTRAP_IMAGE:-laminaria-bootstrap:latest}
if [[ $(git -C "$alopex" rev-parse HEAD) != "$revision" ]] ||
   [[ -n $(GIT_OPTIONAL_LOCKS=0 git -C "$alopex" status --porcelain --untracked-files=no) ]]; then
  echo "Expected clean tracked alopexDB sources at $revision" >&2
  exit 2
fi
printf 'PROBE\tlaminaria=%s\talopex=%s\ttarget=x86_64-unknown-linux-gnu\n' \
  "$(git -C "$repo" rev-parse HEAD)" "$revision"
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
archives=()
archive_index=0
for directory in "${@:4}"; do
  archives+=(-v "$(realpath "$directory"):/archives-$((archive_index+=1)):ro")
done
docker run "${mounts[@]}" "${archives[@]}" -i -v "$scratch:/probe" -v "$libc_archive:/libc.crate:ro" \
  -v "$repo/scripts/research/alopex-probe-external-candidates.txt:/candidates:ro" \
  --entrypoint python3 "$image" - < "$repo/scripts/research/prepare-alopex-probe.py"

docker run "${mounts[@]}" -v "$scratch:/probe:ro" \
  --tmpfs /generated:rw,nosuid,nodev,exec,mode=1777 --entrypoint /probe/probe "$image"
