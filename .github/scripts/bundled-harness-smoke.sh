#!/usr/bin/env bash
#
# Load RTL from a designlist through an installed app, with the harness it brings along
# (#277). Run from the repo root, on a machine or container that has no harness.
#
#   usage: bundled-harness-smoke.sh <app command>
set -euo pipefail

app=${1:?usage: bundled-harness-smoke.sh <app command>}
unset SVXPROBE_ELABORATE
if command -v svxprobe-elaborate; then
  echo "::error::a harness is on PATH, so this would not test the bundled one"
  exit 1
fi

# In the temp folder: the repo can be a read-only mount.
out=$(mktemp -d)
"$app" --bench --bases real -f fixtures/picorv32_soc/picorv32_soc.f -top picorv32_soc \
  --out "$out/bench.md" 2>&1 | tee "$out/log"
# The golden has 5,931 nodes.
grep '^| elaborated from .* 5,931 nodes' "$out/bench.md"
