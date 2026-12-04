#!/usr/bin/env bash
# First install of the identify server on a Droplet, or a manual update.
#   deploy/deploy.sh <droplet-ip> <domain>
# e.g. deploy/deploy.sh 104.236.16.201 api.climbid.app
#
# Ships code and config only. It never copies photos or annotations: the Droplet
# holds their master copy (the web desk and capture edit it there). On a new
# Droplet, run deploy/seed.sh once afterwards; deploy/pull.sh copies data back.
#
# Day to day you don't need this: merging to main deploys automatically (the
# `server` workflow, once deploy/setup-deploy-key.sh has been run).
#
# Needs ssh access as root (create-droplet.sh sets it up) and `gh` signed in to
# GitHub, to fetch the server binary the `server` workflow built from main.
# On first install it makes an API key and prints it once; keep it for the app.
#
# Google sign-in (optional): set GOOGLE_CLIENT_ID to the web OAuth client ID and
# ALLOWED_EMAILS to a comma-separated list of invited emails; both are written to
# the Droplet. Leave them unset on a redeploy to keep what is there. The emails
# only seed the server's people list: after that, super admins manage people at
# https://<web domain>/admin, and removing an email here removes nobody.
#
# Web app (optional, needs sign-in): set WEB_DOMAINS to the web app's hostname,
# then any hostnames that should redirect to it (comma-separated, e.g.
# "climbid.app,getclimbid.com"), and EDITORS to the invited emails to add as crag
# admins (they edit the reference set from the web; while nobody is a super admin
# yet, they become super admins). Leave them unset on a redeploy to keep them.
set -euo pipefail
HOST=${1:?droplet ip}
DOMAIN=${2:?domain, e.g. api.climbid.app}
HERE=$(cd "$(dirname "$0")" && pwd)
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"

echo "Waiting for first boot to finish..."
# Exit code 2 means "done, with warnings" (degraded); only 1 is a failure.
$SSH cloud-init status --wait >/dev/null || [ $? -eq 2 ]

echo "Moving an old crag-sight install over to climbid-engine (first run after the rename only)..."
$SSH bash -s <<'MIGRATE'
set -euo pipefail
if id crag-sight >/dev/null 2>&1 && ! id climbid-engine >/dev/null 2>&1; then
  systemctl disable --now crag-sight >/dev/null 2>&1 || true
  rm -f /etc/systemd/system/crag-sight.service /usr/local/bin/crag-sight
  usermod -l climbid-engine crag-sight
  groupmod -n climbid-engine crag-sight
  [ -d /srv/crag-sight ] && mv /srv/crag-sight /srv/climbid-engine
  usermod -d /srv/climbid-engine climbid-engine
  [ -d /etc/crag-sight ] && mv /etc/crag-sight /etc/climbid-engine
  [ -f /etc/climbid-engine/sign-in.env ] && sed -i 's#/etc/crag-sight/#/etc/climbid-engine/#g' /etc/climbid-engine/sign-in.env
  systemctl daemon-reload
  echo "  moved user, /srv and /etc to climbid-engine"
fi
MIGRATE

echo "Fetching the server binary..."
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
gh release download server-latest -R perryqh/climbid-engine -D "$TMP" \
  -p climbid-engine-x86_64-linux -p climbid-engine-x86_64-linux.sha256
(cd "$TMP" && { sha256sum -c climbid-engine-x86_64-linux.sha256 2>/dev/null || shasum -a 256 -c climbid-engine-x86_64-linux.sha256; })

if [ -n "${GOOGLE_CLIENT_ID:-}" ]; then
  : "${ALLOWED_EMAILS:?set ALLOWED_EMAILS with GOOGLE_CLIENT_ID}"
  echo "Turning on Google sign-in for: $ALLOWED_EMAILS"
  echo "$ALLOWED_EMAILS" | tr ',' '\n' | $SSH "cat > /etc/climbid-engine/allowed-emails && chown root:climbid-engine /etc/climbid-engine/allowed-emails && chmod 640 /etc/climbid-engine/allowed-emails"
  echo "SIGN_IN_ARGS=\"--google-client-id $GOOGLE_CLIENT_ID --allowed-emails /etc/climbid-engine/allowed-emails\"" \
    | $SSH "cat > /etc/climbid-engine/sign-in.env && chown root:climbid-engine /etc/climbid-engine/sign-in.env && chmod 640 /etc/climbid-engine/sign-in.env"
fi

if [ -n "${WEB_DOMAINS:-}" ]; then
  WEB_HOST=${WEB_DOMAINS%%,*}
  echo "Turning on the web app at https://$WEB_HOST"
  echo "$WEB_DOMAINS" | tr ',' '\n' | $SSH "cat > /etc/climbid-engine/web-domains"
  echo "${EDITORS:-}" | tr ',' '\n' | $SSH "cat > /etc/climbid-engine/editors && chown root:climbid-engine /etc/climbid-engine/editors && chmod 640 /etc/climbid-engine/editors"
  echo "WEB_ARGS=\"--web-origin https://$WEB_HOST --editors /etc/climbid-engine/editors\"" \
    | $SSH "cat > /etc/climbid-engine/web.env && chown root:climbid-engine /etc/climbid-engine/web.env && chmod 640 /etc/climbid-engine/web.env"
fi

echo "Preparing the Droplet..."
echo "$DOMAIN" | $SSH "cat > /etc/climbid-engine/domain"
scp -q "$HERE/remote-update.sh" "root@$HOST:/usr/local/sbin/climbid-engine-update"
$SSH bash -s <<'REMOTE'
set -euo pipefail
chmod 755 /usr/local/sbin/climbid-engine-update
install -d -o climbid-engine -g climbid-engine -m 750 /srv/climbid-engine/photos /srv/climbid-engine/annotations /srv/climbid-engine/cache /srv/climbid-engine/kept
if [ ! -s /etc/climbid-engine/api-keys ]; then
  KEY=$(openssl rand -hex 24)
  printf '# app builds\n%s\n' "$KEY" > /etc/climbid-engine/api-keys
  chown root:climbid-engine /etc/climbid-engine/api-keys
  chmod 640 /etc/climbid-engine/api-keys
  echo
  echo "New API key (shown once; put it in the app build):"
  echo "  $KEY"
  echo
fi
REMOTE

echo "Installing binary and config..."
"$HERE/bundle.sh" "$TMP/climbid-engine-x86_64-linux" | $SSH /usr/local/sbin/climbid-engine-update

echo "Checking https://$DOMAIN/v1/health ..."
for _ in $(seq 30); do
  if curl -sf "https://$DOMAIN/v1/health"; then echo; echo "Deployed."; exit 0; fi
  sleep 5
done
echo "HTTPS isn't answering yet. Check the DNS A record for $DOMAIN points at $HOST (DNS only, grey cloud) and run this again." >&2
exit 1
