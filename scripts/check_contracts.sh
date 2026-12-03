#!/usr/bin/env bash
# Checks the pinned contract copies in contracts/ against their sources on the
# public repos' main branches. With --update, overwrites the copies instead.
#
#   scripts/check_contracts.sh            # exit 1 if any copy differs
#   scripts/check_contracts.sh --update   # refresh the copies, then run cargo test
set -euo pipefail
cd "$(dirname "$0")/.."

RAW=https://raw.githubusercontent.com/perryqh
# pinned copy -> source on GitHub
PAIRS=(
  "contracts/identify-v1.yaml                         crag-map/main/docs/api/identify-v1.yaml"
  "contracts/field-export-inventory-v1.schema.json    crag-map/main/docs/schemas/field-export-inventory-v1.schema.json"
  "contracts/examples/field-export-inventory.json     crag-map/main/docs/examples/field-export/inventory.json"
  "contracts/pack-v1.sql                              crag-pack/main/schema/pack-v1.sql"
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
