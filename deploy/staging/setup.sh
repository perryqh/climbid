#!/usr/bin/env bash
# Sets up the staging copy of ClimbID on a home box (wilson), reachable at
# https://<domain> through a Cloudflare Tunnel. Run from the Mac:
#   GOOGLE_CLIENT_ID=... deploy/staging/setup.sh <user@box> <domain>
# e.g. deploy/staging/setup.sh <user@box> staging.climbid.app
#
# Safe to run again: it keeps the data and the tunnel and updates the rest.
# Then fill it with a copy of the real data: deploy/staging/refresh.sh.
#
# What it does on the box (asks for your sudo password there):
# - a locked user climbid-staging, data in /srv/climbid-staging, settings in
#   /etc/climbid-staging, the unit climbid-staging.service on 127.0.0.1:8091;
# - cloudflared, as a service holding the tunnel's token. Make the tunnel first
#   in the Cloudflare dashboard (Zero Trust > Networks > Tunnels > Create, type
#   Cloudflared), with a public hostname <domain> pointing at
#   http://localhost:8091, and paste its token when asked (it isn't echoed).
#   Skipped when cloudflared already runs as a service.
# - climbid-staging-update.timer, which installs main's newest server build
#   within about 5 minutes of it being published (box-autoupdate.sh), once
#   it has identified staging's own reference photos;
# - climbid-staging-eval.timer, which reports nightly how many gold-set photos
#   that build identifies (box-eval.sh).
#
# Needs `gh` signed in here, for the server binary main's build made
# (deploy/staging/update.sh fetches and installs it).
#
# Add https://<domain> to the Google OAuth web client's JavaScript origins, or
# sign-in there fails with "origin not allowed".
set -euo pipefail
BOX=${1:?user@box, e.g. <user@box>}
DOMAIN=${2:?domain, e.g. staging.climbid.app}
: "${GOOGLE_CLIENT_ID:?set GOOGLE_CLIENT_ID to the web OAuth client ID}"
HERE=$(cd "$(dirname "$0")" && pwd)
case "$DOMAIN" in
  *[!a-z0-9.-]* | "" ) echo "$DOMAIN: not a hostname" >&2; exit 1 ;;
esac
case "$GOOGLE_CLIENT_ID" in
  *[!A-Za-z0-9.-]* ) echo "GOOGLE_CLIENT_ID has unexpected characters" >&2; exit 1 ;;
esac

TOKEN=
if ! ssh "$BOX" systemctl is-active --quiet cloudflared; then
  read -rsp "Cloudflare Tunnel token for $DOMAIN: " TOKEN; echo
  [ -n "$TOKEN" ] || { echo "no token" >&2; exit 1; }
fi

REMOTE=$(ssh "$BOX" mktemp -d)
scp -q "$HERE/climbid-staging.service" "$HERE/box-setup.sh" "$HERE/box-autoupdate.sh" \
  "$HERE/climbid-staging-update.service" "$HERE/climbid-staging-update.timer" \
  "$HERE/box-eval.sh" "$HERE/climbid-staging-eval.service" "$HERE/climbid-staging-eval.timer" "$BOX:$REMOTE/"
# The token goes over ssh's stdin into a file only you can read, never on a
# command line (ps would show it); the folder goes once setup is done.
printf '%s' "$TOKEN" | ssh "$BOX" "umask 077 && cat > $REMOTE/token"
ssh -t "$BOX" \
  "sudo bash $REMOTE/box-setup.sh $REMOTE '$DOMAIN' '$GOOGLE_CLIENT_ID'; rc=\$?; rm -rf $REMOTE; exit \$rc"

"$HERE/update.sh" "$BOX"
echo
echo "Staging runs on $BOX. Next:"
echo "  - add https://$DOMAIN to the Google OAuth client's JavaScript origins"
echo "  - fill it with the real data: deploy/staging/refresh.sh <droplet-ip> $BOX"
