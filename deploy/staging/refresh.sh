#!/usr/bin/env bash
# Replaces the staging copy's data with a fresh copy of production's: reference
# photos, captures, kept photos, the database and the climb data pack. Run from
# the Mac, which can reach both:
#   deploy/staging/refresh.sh <droplet-ip> <user@box>
#
# Everything made on staging since the last refresh is replaced: test photos,
# lines, notes, suggestions and reports. Production is only read, with
# deploy/pull.sh (a consistent database copy taken while it runs).
#
# The copy holds what production's database does, people's emails and roles
# included, so everyone signs in to staging as they do to production. It stays
# on the Mac (in ~/.cache/climbid-staging, kept so the next refresh copies only
# what changed) and the box. Asks for your sudo password on the box.
set -euo pipefail
HOST=${1:?droplet ip}
BOX=${2:?user@box, e.g. <user@box>}
HERE=$(cd "$(dirname "$0")" && pwd)
SRV=/srv/climbid-engine
CACHE=${CLIMBID_STAGING_CACHE:-$HOME/.cache/climbid-staging}
mkdir -p "$CACHE/kept"
chmod 700 "$CACHE"

echo "Copying production's data here..."
"$HERE/../pull.sh" "$HOST" "$CACHE/photos" "$CACHE/climbid.db" "$CACHE/captures"
rsync -a --delete -e "ssh -o StrictHostKeyChecking=accept-new" "root@$HOST:$SRV/kept/" "$CACHE/kept/"
rsync -a -e "ssh -o StrictHostKeyChecking=accept-new" "root@$HOST:$SRV/pack.db" "$CACHE/pack.db"

echo "Sending it to $BOX..."
INCOMING=climbid-staging-incoming
ssh "$BOX" "mkdir -p ~/$INCOMING && chmod 700 ~/$INCOMING"
rsync -a --delete --exclude "climbid.db.prev*" "$CACHE/" "$BOX:$INCOMING/"

echo "Swapping it in (sudo on $BOX)..."
# Copied over first: sudo needs the terminal to ask for the password, so the
# script can't come in on stdin.
scp -q "$HERE/box-refresh.sh" "$BOX:$INCOMING.sh"
ssh -t "$BOX" "sudo bash \$HOME/$INCOMING.sh \$HOME/$INCOMING; rc=\$?; rm -f \$HOME/$INCOMING.sh; exit \$rc"
echo "Staging now holds a copy of production's data."
