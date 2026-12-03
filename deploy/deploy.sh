#!/usr/bin/env bash
# Installs or updates the identify server on the Droplet.
#   deploy/deploy.sh <droplet-ip> <domain> <photos-folder> <annotations-folder>
# e.g. deploy/deploy.sh 203.0.113.7 api.climbid.app \
#        ~/Software/climbid-project/field/2026-12-02 ~/Software/climbid-project/annotations
#
# Needs ssh access as root (create-droplet.sh sets it up) and `gh` signed in to
# GitHub, to fetch the server binary the `server` workflow built from main.
# On first install it makes an API key and prints it once; keep it for the app.
#
# Google sign-in (optional): set GOOGLE_CLIENT_ID to the web OAuth client ID and
# ALLOWED_EMAILS to a comma-separated list of invited emails; both are written to
# the Droplet. Leave them unset on a redeploy to keep what is there.
set -euo pipefail
HOST=${1:?droplet ip}
DOMAIN=${2:?domain, e.g. api.climbid.app}
PHOTOS=${3:?reference photo folder}
ANNOTATIONS=${4:?annotations folder}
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

echo "Copying binary, service and Caddy config..."
scp -q "$TMP/climbid-engine-x86_64-linux" "root@$HOST:/usr/local/bin/climbid-engine.new"
scp -q "$HERE/climbid-engine.service" "root@$HOST:/etc/systemd/system/climbid-engine.service"
sed "s/^DOMAIN /$DOMAIN /" "$HERE/Caddyfile" | $SSH "cat > /etc/caddy/Caddyfile"
$SSH "install -m 755 /usr/local/bin/climbid-engine.new /usr/local/bin/climbid-engine && rm /usr/local/bin/climbid-engine.new"

echo "Copying reference photos and annotations..."
rsync -a --delete \
  --include='inventory.json' --include='files/' --include='files/photos/' \
  --include='files/photos/*.jpg' --include='*.jpg' --exclude='*' \
  "$PHOTOS"/ "root@$HOST:/srv/climbid-engine/photos/"
rsync -a --delete --include='*.json' --exclude='*' \
  "$ANNOTATIONS"/ "root@$HOST:/srv/climbid-engine/annotations/"

if [ -n "${GOOGLE_CLIENT_ID:-}" ]; then
  : "${ALLOWED_EMAILS:?set ALLOWED_EMAILS with GOOGLE_CLIENT_ID}"
  echo "Turning on Google sign-in for: $ALLOWED_EMAILS"
  echo "$ALLOWED_EMAILS" | tr ',' '\n' | $SSH "cat > /etc/climbid-engine/allowed-emails && chown root:climbid-engine /etc/climbid-engine/allowed-emails && chmod 640 /etc/climbid-engine/allowed-emails"
  echo "SIGN_IN_ARGS=\"--google-client-id $GOOGLE_CLIENT_ID --allowed-emails /etc/climbid-engine/allowed-emails\"" \
    | $SSH "cat > /etc/climbid-engine/sign-in.env && chown root:climbid-engine /etc/climbid-engine/sign-in.env && chmod 640 /etc/climbid-engine/sign-in.env"
fi

$SSH bash -s <<'REMOTE'
set -euo pipefail
chown -R climbid-engine:climbid-engine /srv/climbid-engine/photos /srv/climbid-engine/annotations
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
systemctl daemon-reload
systemctl enable --now climbid-engine >/dev/null 2>&1
systemctl restart climbid-engine
systemctl reload caddy || systemctl restart caddy
for _ in $(seq 60); do curl -sf http://127.0.0.1:8080/v1/health >/dev/null && break; sleep 2; done
systemctl --no-pager --lines=3 status climbid-engine | sed -n '1,3p;/serve:/p'
REMOTE

echo "Checking https://$DOMAIN/v1/health ..."
for _ in $(seq 30); do
  if curl -sf "https://$DOMAIN/v1/health"; then echo; echo "Deployed."; exit 0; fi
  sleep 5
done
echo "HTTPS isn't answering yet. Check the DNS A record for $DOMAIN points at $HOST (DNS only, grey cloud) and run this again." >&2
exit 1
