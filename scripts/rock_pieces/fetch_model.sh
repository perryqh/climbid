#!/usr/bin/env bash
# Downloads MobileSAM (code and weights, Apache-2.0) into DIR and checks every
# file against model-files.sha256, so a changed upstream file is refused
# rather than run. Files already there with the right hash are kept.
#
#   scripts/rock_pieces/fetch_model.sh DIR
set -euo pipefail
dir=${1:?usage: fetch_model.sh DIR}
here=$(cd "$(dirname "$0")" && pwd)
base=https://raw.githubusercontent.com/ChaoningZhang/MobileSAM/master
mkdir -p "$dir"
while read -r sum rel; do
  [ -n "$rel" ] || continue
  out="$dir/$rel"
  if [ -f "$out" ] && echo "$sum  $out" | sha256sum -c --status; then continue; fi
  mkdir -p "$(dirname "$out")"
  curl -fsSL --retry 3 -o "$out.part" "$base/$rel"
  if ! echo "$sum  $out.part" | sha256sum -c --status; then
    rm -f "$out.part"
    echo "fetch_model: $rel does not match its pinned sha256; upstream changed. Not using it." >&2
    exit 1
  fi
  mv "$out.part" "$out"
done < "$here/model-files.sha256"
echo "MobileSAM ready in $dir"
