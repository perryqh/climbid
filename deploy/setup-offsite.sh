#!/usr/bin/env bash
# Once: sends the nightly backups off the Droplet, encrypted (offsite.sh).
#   deploy/setup-offsite.sh <droplet-ip>
# e.g. deploy/setup-offsite.sh 203.0.113.10
#
# Before running it, make a bucket and a key for it (docs/operations.md, "Backups and
# alerts"). Then this:
#   1. makes the encryption key on this Mac, at ~/.config/climbid/offsite-backup-key.txt,
#      unless it's there already. Only its public half goes to the Droplet, so
#      the backups can be read here and nowhere else. SAVE A COPY of that file
#      in your password manager: without it the backups can't be read.
#   2. asks for the bucket's endpoint, region, name and key (the secret isn't
#      echoed) and stores them on the Droplet, readable by root and the service;
#   3. installs age and rclone there, and the backup scripts and unit;
#   4. runs tonight's backup now, photos included, and shows what was sent.
# Running it again replaces the settings and keeps the key.
# Needs `age` here (brew install age).
set -euo pipefail
HOST=${1:?droplet ip}
HERE=$(cd "$(dirname "$0")" && pwd)
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"
KEY=${OFFSITE_KEY_FILE:-$HOME/.config/climbid/offsite-backup-key.txt}

command -v age-keygen >/dev/null || { echo "Install age first: brew install age" >&2; exit 1; }
if [ ! -f "$KEY" ]; then
  mkdir -p "$(dirname "$KEY")"
  (umask 077; age-keygen -o "$KEY" 2>/dev/null)
  echo "Made the backup encryption key: $KEY"
  echo ">>> Save a copy of it in your password manager now. Without it the backups can't be read. <<<"
fi
PUB=$(age-keygen -y "$KEY")

read -r -p "S3 endpoint (B2: https://s3.<region>.backblazeb2.com, Spaces: https://<region>.digitaloceanspaces.com): " ENDPOINT
case "$ENDPOINT" in https://*) ;; *) echo "The endpoint starts with https://" >&2; exit 1 ;; esac
read -r -p "Region (e.g. us-west-004 or nyc3; blank to skip): " REGION
read -r -p "Bucket name: " BUCKET
read -r -p "Key ID: " KEY_ID
read -r -s -p "Secret key: " SECRET
echo
for v in BUCKET KEY_ID SECRET; do [ -n "${!v}" ] || { echo "$v is empty" >&2; exit 1; }; done
# The env file is read by systemd: keep values to characters that need no quoting.
for v in ENDPOINT REGION BUCKET KEY_ID SECRET; do
  [[ ${!v} =~ ^[A-Za-z0-9._:/+=-]*$ ]] || { echo "$v holds characters this script can't store safely" >&2; exit 1; }
done

echo "Installing age and rclone on the Droplet..."
$SSH "DEBIAN_FRONTEND=noninteractive apt-get install -y -q age rclone >/dev/null"
printf '%s\n' "$PUB" | $SSH "cat > /etc/climbid-engine/offsite-recipients && chmod 644 /etc/climbid-engine/offsite-recipients"
printf 'OFFSITE_ENDPOINT=%s\nOFFSITE_REGION=%s\nOFFSITE_BUCKET=%s\nOFFSITE_KEY_ID=%s\nOFFSITE_SECRET=%s\n' \
  "$ENDPOINT" "$REGION" "$BUCKET" "$KEY_ID" "$SECRET" \
  | $SSH "umask 027; cat > /etc/climbid-engine/offsite.env && chown root:climbid-engine /etc/climbid-engine/offsite.env && chmod 640 /etc/climbid-engine/offsite.env"
scp -q "$HERE/offsite.sh" "root@$HOST:/usr/local/sbin/climbid-engine-offsite"
scp -q "$HERE/backup.sh" "root@$HOST:/usr/local/sbin/climbid-engine-backup"
scp -q "$HERE/climbid-engine-backup.service" "root@$HOST:/etc/systemd/system/"

echo "Running a backup now, photos included (the first one can take a few minutes)..."
$SSH "chmod 755 /usr/local/sbin/climbid-engine-offsite /usr/local/sbin/climbid-engine-backup && systemctl daemon-reload \
  && systemctl set-environment OFFSITE_PHOTOS_NOW=1 && { systemctl start climbid-engine-backup.service; r=\$?; systemctl unset-environment OFFSITE_PHOTOS_NOW; \
  journalctl -u climbid-engine-backup -n 15 --no-pager -o cat; exit \$r; }" \
  || { echo "The backup failed; see the log above." >&2; exit 1; }
echo "Done. Backups go to $BUCKET nightly (photos on Sundays), encrypted to $KEY."
echo "Restore drill: download a data-*.tar.gz.age and run"
echo "  deploy/restore.sh -i $KEY ~/climbid-restore data-YYYYMMDD.tar.gz.age"
