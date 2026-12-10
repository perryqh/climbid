#!/usr/bin/env bash
# Copies the Droplet's reference photos, web captures and database (the master
# copy) here.
#   deploy/pull.sh <droplet-ip> <photos-folder> <local-db> [captures-folder]
# e.g. deploy/pull.sh 104.236.16.201 ~/Software/climbid-project/field/server \
#        ~/Software/climbid-project/climbid.db
# Captures default to a "captures" folder next to the photos folder. They're laid
# out like a field export, so the desk can open that folder on its own.
#
# Adds and updates photo files; never deletes local ones. The database is a
# consistent copy taken while the server runs, and it replaces the local one
# (kept as <local-db>.prev). Point check (or climbid-matcher eval-lines or identify) at it with
# --annotations, or a local server with --db.
#
# The server keeps everything in one database, so the copy also holds people's
# email addresses, roles and sign-in sessions (as hashes), suggestions and
# reports. Keep it as private as the Droplet's, and don't share it.
set -euo pipefail
HOST=${1:?droplet ip}
PHOTOS=${2:?local photos folder}
DB=${3:?local database file, e.g. climbid.db}
CAPTURES=${4:-$(dirname "$PHOTOS")/captures}
SRV=/srv/climbid-engine
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"
case "$DB" in
  *.db) ;;
  *) echo "$DB: give the local database file (ending in .db)" >&2; exit 1 ;;
esac
[ -d "$DB" ] && { echo "$DB is a folder; give a .db file path" >&2; exit 1; }
mkdir -p "$PHOTOS" "$CAPTURES" "$(dirname "$DB")"
rsync -a "root@$HOST:$SRV/photos/" "$PHOTOS"/
rsync -a --exclude='*.tmp' "root@$HOST:$SRV/captures/" "$CAPTURES"/ || echo "(no captures on the Droplet yet)"

# A snapshot, not the live file: copying a database mid-write can tear it.
SNAP=$($SSH "mktemp -u /tmp/climbid-pull-XXXXXX.db")
trap '$SSH "rm -f $SNAP" || true' EXIT
$SSH "/usr/local/bin/climbid-engine backup-db $SRV/climbid.db $SNAP >/dev/null"
rsync -a "root@$HOST:$SNAP" "$DB.tmp"
# The old copy keeps its write-ahead log, so nothing written to it is lost.
for x in "" -wal -shm; do
  if [ -f "$DB$x" ]; then mv -f "$DB$x" "$DB.prev$x"; else rm -f "$DB.prev$x"; fi
done
mv -f "$DB.tmp" "$DB"
echo "Pulled photos to $PHOTOS, captures to $CAPTURES and the database to $DB."
