#!/usr/bin/env bash
# Runs on the box as root, from deploy/staging/refresh.sh:
#   box-refresh.sh <incoming folder>
# Stops staging, puts the incoming copy in place of its data, starts it again.
# The feature cache stays: it's keyed by photo, so it's still right.
set -euo pipefail
IN=${1:?incoming folder}
SRV=${STAGING_SRV:-/srv/climbid-staging}
for f in climbid.db pack.db; do
  [ -s "$IN/$f" ] || { echo "$IN/$f is missing: nothing changed" >&2; exit 1; }
done
systemctl stop climbid-staging
for d in photos captures kept; do
  rsync -a --delete "$IN/$d/" "$SRV/$d/"
done
# The database's -wal and -shm belong to the old file: they go with it.
rm -f "$SRV/climbid.db-wal" "$SRV/climbid.db-shm"
install -m 640 "$IN/climbid.db" "$SRV/climbid.db"
install -m 644 "$IN/pack.db" "$SRV/pack.db"
chown -R climbid-staging:climbid-staging "$SRV"
systemctl start climbid-staging
for _ in $(seq 1 90); do
  curl -fsS -o /dev/null http://127.0.0.1:8091/v1/health && { echo "Staging is back up."; exit 0; }
  sleep 2
done
echo "staging did not come up: journalctl -u climbid-staging -n 50" >&2
exit 1
