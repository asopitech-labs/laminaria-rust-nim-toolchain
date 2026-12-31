#!/usr/bin/env bash
# Run the shared item model and its negative cases in temporary copies.
set -euo pipefail

if [[ $# != 1 ]]; then
  echo "Usage: $0 <tla2tools.jar>" >&2
  exit 2
fi
repo=$(cd "$(dirname "$0")/.." && pwd -P)
jar=$(realpath "$1")
java=${JAVA:-java}
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

python3 - "$repo" "$scratch" <<'PY'
from pathlib import Path
import shutil
import sys

repo, scratch = map(Path, sys.argv[1:])
name = 'SharedItemGraph'
model = (repo / f'formal/tla/compiler/{name}.tla').read_text()
config = repo / f'formal/scenarios/{name}.cfg'
reads = '      [] item \\in Callers -> <<"interface">>\n      [] OTHER -> <<"static-value">>'
mutations = {
    'per-caller-owner': ('owner |-> item', 'owner |-> requester'),
    'omit-generated': (
        '<<"interface", "body", "expansion", "generated">>',
        '<<"interface", "body", "expansion">>',
    ),
    'include-unused-generated': (reads, reads.replace('<<"interface">>', '<<"interface", "generated">>')),
    'omit-interface': (reads, reads.replace('<<"interface">>', '<<>>')),
    'include-private-body': (reads, reads.replace('<<"interface">>', '<<"interface", "body">>')),
    'include-static-value': (reads, reads.replace('<<"interface">>', '<<"interface", "static-value">>')),
    'completion-order': (
        'registered[ItemOrder[i]]',
        'registered[arrival[i]]',
    ),
}

for case in ('clean', *mutations):
    destination = scratch / case
    destination.mkdir()
    text = model
    if case in mutations:
        before, after = mutations[case]
        if model.count(before) != 1:
            raise SystemExit(f'{case}: expected one mutation site')
        text = model.replace(before, after, 1)
    (destination / f'{name}.tla').write_text(text)
    shutil.copyfile(config, destination / f'{name}.cfg')
PY

check() {
  local case=$1
  local expected=${2:-}
  local status=0
  (
    cd "$scratch/$case"
    "$java" -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers 1 \
      -config SharedItemGraph.cfg SharedItemGraph.tla
  ) > "$scratch/$case/tlc.log" 2>&1 || status=$?
  local log="$scratch/$case/tlc.log"
  echo "==> $case (exit $status)"
  if [[ -z $expected ]]; then
    if [[ $status != 0 ]] || ! grep -Fq 'Model checking completed. No error has been found.' "$log"; then
      cat "$log" >&2
      return 1
    fi
    grep -E 'No error has been found|states generated.*distinct states|complete state graph' "$log"
  else
    if [[ $status != 12 ]] || ! grep -Fq "Invariant $expected is violated." "$log"; then
      cat "$log" >&2
      return 1
    fi
    sed -n "/Invariant $expected is violated\./,/[0-9] states generated, /p" "$log"
  fi
}

check clean
check per-caller-owner UniqueWork
check omit-interface CurrentRegistration
check omit-generated CurrentRegistration
check include-unused-generated ReuseUnchangedItems
check include-private-body ReuseUnchangedItems
check include-static-value ReuseUnchangedItems
check completion-order DeterministicLink
