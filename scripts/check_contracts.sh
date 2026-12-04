#!/usr/bin/env bash
# Checks the pinned copy of climbid-data's pack schema against its source on
# climbid-data's main branch. With --update, overwrites the copy instead.
#
# The identify API and field export contracts in contracts/ are sources now,
# not copies: the retired app repo used to own them.
#
#   scripts/check_contracts.sh            # exit 1 if any copy differs
#   scripts/check_contracts.sh --update   # refresh the copies, then run cargo test
set -euo pipefail
cd "$(dirname "$0")/.."

RAW=https://raw.githubusercontent.com/perryqh
# pinned copy -> source on GitHub
PAIRS=(
  "contracts/pack-v2.sql                              climbid-data/main/schema/pack-v2.sql"
  "contracts/pack-v3.sql                              climbid-data/main/schema/pack-v3.sql"
)

update=false
[[ "${1:-}" == "--update" ]] && update=true
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
status=0
for pair in "${PAIRS[@]}"; do
  read -r local remote <<<"$pair"
  if ! curl -fsSL "$RAW/$remote" -o "$tmp"; then
    echo "MISSING  $local  (no $remote upstream yet)"
    status=1
    continue
  fi
  if cmp -s "$tmp" "$local"; then
    echo "ok       $local"
  elif $update; then
    cp "$tmp" "$local"
    echo "updated  $local"
  else
    echo "DIFFERS  $local  (source: $remote)"
    status=1
  fi
done
exit $status
