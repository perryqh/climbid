#!/usr/bin/env bash
# Copies reference photos and annotations from this machine up to the Droplet.
#   deploy/seed.sh <droplet-ip> <photos-folder> <annotations-folder> [--force]
#
# The annotations go up as a folder of sidecars (the older layout), which the
# server imports into its annotations.db on the next start, only while that
# database is still empty. To seed from a local annotations.db, export it first:
#   cargo run -- annotations export annotations.db /tmp/seed-annotations
#
# For a new Droplet. Once the web desk and capture are in use, the Droplet holds
# the master copy, so this refuses if the Droplet already has photos unless you
# pass --force. Even then it only adds and updates files; it never deletes
# anything on the Droplet. Use pull.sh to copy the Droplet's data back here.
set -euo pipefail
HOST=${1:?droplet ip}
PHOTOS=${2:?reference photo folder}
ANNOTATIONS=${3:?annotations folder}
FORCE=${4:-}
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"
SRV=/srv/climbid-engine

N=$($SSH "find $SRV/photos -type f \( -name '*.jpg' -o -name '*.jpeg' \) 2>/dev/null | wc -l")
if [ "$N" -gt 0 ] && [ "$FORCE" != "--force" ]; then
  echo "The Droplet already has $N reference photos, and it is the master copy." >&2
  echo "Run deploy/pull.sh first to see what's there, or pass --force to add and update (never delete)." >&2
  exit 1
fi

rsync -a \
  --include='inventory.json' --include='files/' --include='files/photos/' \
  --include='files/photos/*.jpg' --include='*.jpg' --exclude='*' \
  "$PHOTOS"/ "root@$HOST:$SRV/photos/"
rsync -a --include='*.json' --exclude='*' "$ANNOTATIONS"/ "root@$HOST:$SRV/annotations/"
$SSH "chown -R climbid-engine:climbid-engine $SRV/photos $SRV/annotations && systemctl restart climbid-engine"
echo "Seeded; the server is reloading its index. If its annotations.db already had"
echo "annotations, the folder was not imported: see journalctl -u climbid-engine."
