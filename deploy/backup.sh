#!/bin/sh
# Installed on the Droplet as /usr/local/sbin/climbid-engine-backup and run nightly
# by climbid-engine-backup.timer. Copies the small data into
# /srv/climbid-engine/backups and keeps 14 nights:
#   - a consistent copy of each SQLite database in /srv/climbid-engine (annotations,
#     accounts, reports, suggestions, metrics; not pack.db, which climbid-data rebuilds),
#     taken with `climbid-engine backup-db` so a write in progress can't tear it;
#   - the inventory.json files of the reference photos and web captures, and the
#     old annotations folder while it's still there.
# Photos are covered by the Droplet's daily DigitalOcean backup.
# CLIMBID_ENGINE_SRV and CLIMBID_ENGINE_BIN override the folder and binary (tests).
set -eu
d=${CLIMBID_ENGINE_SRV:-/srv/climbid-engine}
bin=${CLIMBID_ENGINE_BIN:-/usr/local/bin/climbid-engine}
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
