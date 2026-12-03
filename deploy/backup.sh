#!/bin/sh
# Installed on the Droplet as /usr/local/sbin/climbid-engine-backup and run nightly
# by climbid-engine-backup.timer. Copies the small text data (inventory.json files
# and annotation sidecars) into /srv/climbid-engine/backups and keeps 14 nights.
# Photos are covered by the Droplet's daily DigitalOcean backup.
set -eu
d=/srv/climbid-engine
mkdir -p "$d/backups"
tar -czf "$d/backups/data-$(date -u +%Y%m%d).tar.gz" -C "$d" \
  --exclude='*.jpg' --exclude='*.jpeg' --exclude='*.JPG' photos annotations
ls -1t "$d"/backups/data-*.tar.gz | tail -n +15 | xargs -r rm -f
