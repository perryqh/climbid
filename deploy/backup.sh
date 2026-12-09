#!/bin/sh
# Installed on the Droplet as /usr/local/sbin/climbid-engine-backup and run nightly
# by climbid-engine-backup.timer. Copies the small data into
# /srv/climbid-engine/backups and keeps 14 nights:
#   - a consistent copy of each SQLite database in /srv/climbid-engine (climbid.db,
#     and the older separate files it was merged from while they're still there;
#     not pack.db, which climbid-data rebuilds),
#     taken with `climbid-engine backup-db` so a write in progress can't tear it;
#   - the inventory.json files of the reference photos and web captures, and the
#     old annotations folder while it's still there.
# Photos are covered by the Droplet's daily DigitalOcean backup, and weekly by
# the off-site copy. Last, it runs climbid-engine-offsite (offsite.sh), which
# sends the new tarball off the Droplet when off-site storage is set up; its
# failure fails the backup, so alerts.sh reports it.
# CLIMBID_ENGINE_SRV, CLIMBID_ENGINE_BIN and CLIMBID_ENGINE_OFFSITE override the
# folder, binary and off-site script (tests).
set -eu
d=${CLIMBID_ENGINE_SRV:-/srv/climbid-engine}
bin=${CLIMBID_ENGINE_BIN:-/usr/local/bin/climbid-engine}
offsite=${CLIMBID_ENGINE_OFFSITE:-/usr/local/sbin/climbid-engine-offsite}
mkdir -p "$d/backups"
snap="$d/backups/.snapshot"
rm -rf "$snap"
mkdir -p "$snap/databases"
trap 'rm -rf "$snap"' EXIT
for db in "$d"/*.db; do
  [ -f "$db" ] || continue
  name=$(basename "$db")
  [ "$name" = pack.db ] && continue
  "$bin" backup-db "$db" "$snap/databases/$name" >/dev/null
done
dirs=
for x in photos annotations captures; do
  if [ -e "$d/$x" ]; then dirs="$dirs $x"; fi
done
# shellcheck disable=SC2086 # $dirs is a list of plain names
tar -czf "$d/backups/data-$(date -u +%Y%m%d).tar.gz" \
  --exclude='*.jpg' --exclude='*.jpeg' --exclude='*.JPG' --exclude='*.tmp' \
  -C "$snap" databases -C "$d" $dirs
ls -1t "$d"/backups/data-*.tar.gz | tail -n +15 | xargs -r rm -f
# Installed by the deploy after the one that ships it; skip until then.
if [ -x "$offsite" ]; then "$offsite"; fi
