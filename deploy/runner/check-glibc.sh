#!/usr/bin/env bash
# Fails if a binary needs a newer glibc than the Droplet has, so a build that
# can't start there never ships.
#   check-glibc.sh <binary> [max-version]   (default 2.39, Ubuntu 24.04)
set -euo pipefail
BIN=${1:?binary}
MAX=${2:-2.39}
command -v objdump >/dev/null || { echo "objdump not found (binutils)" >&2; exit 1; }
need=$(objdump -T "$BIN" | { grep -o 'GLIBC_[0-9][0-9.]*' || true; } | sed 's/GLIBC_//' | sort -uV | tail -1)
[ -n "$need" ] || { echo "$BIN doesn't link glibc"; exit 0; }
if [ "$(printf '%s\n%s\n' "$need" "$MAX" | sort -V | tail -1)" = "$MAX" ]; then
  echo "$BIN needs glibc $need; the Droplet has $MAX"
else
  echo "error: $BIN needs glibc $need, newer than the Droplet's $MAX; it won't start there" >&2
  exit 1
fi
