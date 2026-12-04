#!/usr/bin/env bash
# Copies the Droplet's reference photos, web captures, imported field exports
# and annotations (the master
# copy) here.
#   deploy/pull.sh <droplet-ip> <photos-folder> <annotations-folder> [captures-folder]
# e.g. deploy/pull.sh 104.236.16.201 ~/Software/climbid-project/field/server ./annotations
# Captures default to a "captures" folder next to the photos folder. They're laid
# out like a field export, so the desk can open that folder on its own.
#
# Adds and updates local files; never deletes local ones, except in
# annotations/.desk/, which mirrors the server. Commit annotations/
# afterwards to keep the repo's copy current.
set -euo pipefail
HOST=${1:?droplet ip}
PHOTOS=${2:?local photos folder}
ANNOTATIONS=${3:?local annotations folder}
CAPTURES=${4:-$(dirname "$PHOTOS")/captures}
SRV=/srv/climbid-engine
mkdir -p "$PHOTOS" "$ANNOTATIONS" "$CAPTURES"
rsync -a "root@$HOST:$SRV/photos/" "$PHOTOS"/
rsync -a --exclude='*.tmp' "root@$HOST:$SRV/captures/" "$CAPTURES"/ || echo "(no captures on the Droplet yet)"
# Imported Android exports, one folder each, next to the photos folder.
mkdir -p "$(dirname "$PHOTOS")/imports"
rsync -a --exclude='*.tmp' "root@$HOST:$SRV/imports/" "$(dirname "$PHOTOS")/imports"/ || echo "(no imports on the Droplet)"
rsync -a --include='*.json' --exclude='*' "root@$HOST:$SRV/annotations/" "$ANNOTATIONS"/
# The desk's photo names and deleted photos (with their sidecars), mirrored
# exactly: a photo restored on the server must not stay deleted here.
mkdir -p "$ANNOTATIONS/.desk"
rsync -a --delete "root@$HOST:$SRV/annotations/.desk/" "$ANNOTATIONS/.desk/" || echo "(no desk names or deletes on the Droplet yet)"
echo "Pulled photos to $PHOTOS, captures to $CAPTURES and annotations to $ANNOTATIONS."
