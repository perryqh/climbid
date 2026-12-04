#!/bin/sh
# Installed on the Droplet as /usr/local/sbin/climbid-engine-backup and run nightly
# by climbid-engine-backup.timer. Copies the small text data (inventory.json files,
# including the web captures' and imported field exports', and annotation
# sidecars) into
# /srv/climbid-engine/backups and keeps 14 nights. Photos are covered by the
# Droplet's daily DigitalOcean backup. CLIMBID_ENGINE_SRV overrides the folder (tests).
set -eu
d=${CLIMBID_ENGINE_SRV:-/srv/climbid-engine}
mkdir -p "$d/backups"
dirs=
for x in photos annotations captures imports; do
  if [ -e "$d/$x" ]; then dirs="$dirs $x"; fi
done
# shellcheck disable=SC2086 # $dirs is a list of plain names
tar -czf "$d/backups/data-$(date -u +%Y%m%d).tar.gz" -C "$d" \
  --exclude='*.jpg' --exclude='*.jpeg' --exclude='*.JPG' --exclude='*.tmp' $dirs
ls -1t "$d"/backups/data-*.tar.gz | tail -n +15 | xargs -r rm -f
