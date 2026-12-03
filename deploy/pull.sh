#!/usr/bin/env bash
# Copies the Droplet's reference photos and annotations (the master copy) here.
#   deploy/pull.sh <droplet-ip> <photos-folder> <annotations-folder>
# e.g. deploy/pull.sh 104.236.16.201 ~/Software/climbid-project/field/server ./annotations
#
# Adds and updates local files; never deletes local ones. Commit annotations/
# afterwards to keep the repo's copy current.
set -euo pipefail
HOST=${1:?droplet ip}
PHOTOS=${2:?local photos folder}
ANNOTATIONS=${3:?local annotations folder}
SRV=/srv/climbid-engine
mkdir -p "$PHOTOS" "$ANNOTATIONS"
rsync -a "root@$HOST:$SRV/photos/" "$PHOTOS"/
rsync -a --include='*.json' --exclude='*' "root@$HOST:$SRV/annotations/" "$ANNOTATIONS"/
echo "Pulled photos to $PHOTOS and annotations to $ANNOTATIONS."
