#!/usr/bin/env bash
# Puts the photos from an Android Edit Mode export (field_export.zip) on the
# Droplet, so they show up on the desk and, once they have lines, in identify.
#   deploy/import-field-export.sh <droplet-ip> <field_export.zip> [--dry-run]
#
# Each export lands whole in its own folder, /srv/climbid-engine/imports/<name>,
# which the server reads after its photos and web captures (`serve --imports`).
# Photos the Droplet already has (same file name, e.g. the 2026-12-02 photos
# seeded by hand) are left as they are, so importing an export that overlaps
# earlier ones is safe. Nothing on the Droplet is changed or deleted; undo an
# import by removing its folder and restarting.
#
# Getting the zip off the phone (USB debugging on): in the app tap Edit Mode >
# Review > Export, back out of the share sheet, then
#   adb exec-out run-as com.perryhertler.climbid cat cache/exports/field_export.zip > field_export.zip
set -euo pipefail
HOST=${1:?droplet ip}
ZIP=${2:?field_export.zip}
DRY=${3:-}
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"
SRV=${CLIMBID_ENGINE_SRV:-/srv/climbid-engine}  # overridden by tests

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
unzip -q "$ZIP" -d "$WORK/x"
INV="$WORK/x/inventory.json"
if [ ! -f "$INV" ]; then
  echo "$ZIP has no inventory.json, so it's from an app build older than 2026-12-03. Export again from the current app." >&2
  exit 1
fi

# The photos the Droplet has already, by file name, wherever they are.
$SSH "find $SRV/photos $SRV/captures $SRV/imports -type f -name '*.jpg' -printf '%f\n' 2>/dev/null || true" \
  | sort -u > "$WORK/remote"

# Name the import after when Export was tapped, and count what's new.
read -r NAME TOTAL NEW < <(python3 - "$INV" "$WORK/x" "$WORK/remote" <<'PY'
import json, os, sys
inv, root, remote = sys.argv[1], sys.argv[2], sys.argv[3]
j = json.load(open(inv))
if j.get("format") not in ("climbid/field-export", "crag-map/field-export") or j.get("formatVersion") != 1:
    sys.exit(f"not a field export this server reads: format {j.get('format')!r}, formatVersion {j.get('formatVersion')!r}")
have = set(open(remote).read().split())
listed = [p for p in j["photos"] if os.path.isfile(os.path.join(root, p["localPath"]))]
new = [p for p in listed if p["fileName"] not in have]
stamp = j["exportedAt"].replace("-", "").replace(":", "").replace("T", "-").rstrip("Z")
print(f"android-{stamp}", len(listed), len(new))
PY
)
[ -n "${NEW:-}" ] || exit 1
echo "$ZIP: $TOTAL photos, $NEW not on the Droplet yet."
if [ "$NEW" = 0 ]; then
  echo "Nothing to import."
  exit 0
fi
if $SSH "test -e $SRV/imports/$NAME"; then
  echo "$SRV/imports/$NAME is already there: this export was imported before." >&2
  exit 1
fi
if [ "$DRY" = "--dry-run" ]; then
  echo "Dry run: would copy it to $SRV/imports/$NAME and restart."
  exit 0
fi

# Copy into <name>.tmp (which the server skips), then rename, so a dropped
# connection never leaves half an import for the server to read.
$SSH "mkdir -p $SRV/imports"
rsync -a --include='inventory.json' --include='photos/' --include='photos/*.jpg' --exclude='*' \
  "$WORK/x/" "root@$HOST:$SRV/imports/$NAME.tmp/"
$SSH "mv $SRV/imports/$NAME.tmp $SRV/imports/$NAME && chown -R climbid-engine:climbid-engine $SRV/imports && systemctl restart climbid-engine"

echo "Copied to $SRV/imports/$NAME. The server is restarting; new photos take about 5 s each to index."
for _ in $(seq 1 120); do
  if $SSH "curl -sf http://127.0.0.1:8080/v1/health >/dev/null"; then
    $SSH "journalctl -u climbid-engine --since '-15 min' --no-pager | grep 'imports:' | tail -n 20" || true
    echo "Healthy. The new photos are on the desk."
    exit 0
  fi
  sleep 5
done
echo "Not healthy after 10 minutes. Check: ssh root@$HOST journalctl -u climbid-engine" >&2
exit 1
