#!/usr/bin/env bash
# Installed on the Droplet as /usr/local/sbin/climbid-engine-offsite and run by
# climbid-engine-backup.service right after backup.sh. Sends backups off the
# Droplet, encrypted, to S3-compatible storage (Backblaze B2 or DO Spaces):
#   - every night, the newest data-YYYYMMDD.tar.gz that backup.sh just made
#     (databases, inventories), as data/data-YYYYMMDD.tar.gz.age;
#   - on Sundays (or when OFFSITE_PHOTOS_NOW=1), every reference photo and web
#     capture, as photos/photos-YYYYMMDD.tar.age.
# Files are encrypted with age to the public keys in $OFFSITE_RECIPIENTS before
# they leave, so the storage never sees the data and the Droplet can't read its
# own backups: the private key stays on Perry's Mac (deploy/setup-offsite.sh).
# Nothing here deletes: the bucket's lifecycle rule ages old files out, so the
# Droplet's key can be write-only.
#
# Settings come from /etc/climbid-engine/offsite.env (written by
# setup-offsite.sh) via the unit's EnvironmentFile:
#   OFFSITE_ENDPOINT  e.g. https://s3.us-west-004.backblazeb2.com
#   OFFSITE_REGION    e.g. us-west-004 (optional)
#   OFFSITE_BUCKET    bucket name
#   OFFSITE_KEY_ID / OFFSITE_SECRET  the access key
# With no OFFSITE_BUCKET it says so and exits 0: off-site is opt-in.
# CLIMBID_ENGINE_SRV and OFFSITE_RECIPIENTS override paths (tests).
set -euo pipefail
d=${CLIMBID_ENGINE_SRV:-/srv/climbid-engine}
recipients=${OFFSITE_RECIPIENTS:-/etc/climbid-engine/offsite-recipients}

if [ -z "${OFFSITE_BUCKET:-}" ]; then
  echo "off-site backup not set up (deploy/setup-offsite.sh); skipping"
  exit 0
fi
: "${OFFSITE_ENDPOINT:?set OFFSITE_ENDPOINT in offsite.env}"
: "${OFFSITE_KEY_ID:?set OFFSITE_KEY_ID in offsite.env}"
: "${OFFSITE_SECRET:?set OFFSITE_SECRET in offsite.env}"
[ -s "$recipients" ] || { echo "$recipients is missing: no key to encrypt to" >&2; exit 1; }

# rclone reads the remote from the environment, so the secret is never on a
# command line (where `ps` would show it).
export RCLONE_CONFIG_OFFSITE_TYPE=s3
export RCLONE_CONFIG_OFFSITE_PROVIDER=Other
export RCLONE_CONFIG_OFFSITE_ENDPOINT="$OFFSITE_ENDPOINT"
export RCLONE_CONFIG_OFFSITE_REGION="${OFFSITE_REGION:-}"
export RCLONE_CONFIG_OFFSITE_ACCESS_KEY_ID="$OFFSITE_KEY_ID"
export RCLONE_CONFIG_OFFSITE_SECRET_ACCESS_KEY="$OFFSITE_SECRET"
# A write-only key can't list or create buckets.
export RCLONE_CONFIG_OFFSITE_NO_CHECK_BUCKET=true

# Streams stdin, encrypted, to <bucket>/<path>. With pipefail, a failed tar, age
# or upload fails the whole run (and the unit, which alerts.sh reports).
put() {
  age -R "$recipients" | rclone rcat "offsite:$OFFSITE_BUCKET/$1"
  echo "sent $1"
}

latest=$(ls -1t "$d"/backups/data-*.tar.gz 2>/dev/null | head -n 1)
[ -n "$latest" ] || { echo "no data-*.tar.gz in $d/backups to send" >&2; exit 1; }
put "data/$(basename "$latest").age" < "$latest"

if [ "$(date -u +%u)" = 7 ] || [ "${OFFSITE_PHOTOS_NOW:-}" = 1 ]; then
  dirs=
  for x in photos captures; do
    if [ -d "$d/$x" ]; then dirs="$dirs $x"; fi
  done
  if [ -n "$dirs" ]; then
    # Half-written uploads end in .tmp; the rest is the reference set as it is.
    # shellcheck disable=SC2086 # $dirs is a list of plain names
    tar -c --exclude='*.tmp' -C "$d" $dirs | put "photos/photos-$(date -u +%Y%m%d).tar.age"
  fi
fi
