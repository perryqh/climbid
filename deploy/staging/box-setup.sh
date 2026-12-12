#!/usr/bin/env bash
# Runs on the box as root, from deploy/staging/setup.sh:
#   box-setup.sh <folder> <domain> <google client id>
# <folder> holds the unit and `token`, the Cloudflare Tunnel token (empty when
# the tunnel is already set up).
set -euo pipefail
DIR=${1:?folder}
DOMAIN=${2:?domain}
CLIENT=${3:?google client id}
TOKEN=$(cat "$DIR/token" 2>/dev/null || true)

id climbid-staging >/dev/null 2>&1 ||
  useradd --system --home-dir /srv/climbid-staging --shell /usr/sbin/nologin climbid-staging
install -d -o climbid-staging -g climbid-staging -m 750 \
  /srv/climbid-staging /srv/climbid-staging/photos /srv/climbid-staging/captures \
  /srv/climbid-staging/kept /srv/climbid-staging/cache
install -d -o root -g climbid-staging -m 750 /etc/climbid-staging
# Google sign-in needs an invite list. Staging's people come from production's
# database (refresh.sh), so the list stays empty; it only seeds a new database.
[ -e /etc/climbid-staging/allowed-emails ] || install -o root -g climbid-staging -m 640 /dev/null /etc/climbid-staging/allowed-emails
echo "WEB_ARGS=\"--google-client-id $CLIENT --allowed-emails /etc/climbid-staging/allowed-emails --web-origin https://$DOMAIN\"" > /etc/climbid-staging/web.env
chown root:climbid-staging /etc/climbid-staging/web.env
chmod 640 /etc/climbid-staging/web.env
install -m 644 "$DIR/climbid-staging.service" /etc/systemd/system/climbid-staging.service
# Follows main: every 5 minutes, installs main's newest build if it's new.
install -m 755 "$DIR/box-autoupdate.sh" /usr/local/sbin/climbid-staging-update
install -m 644 "$DIR/climbid-staging-update.service" "$DIR/climbid-staging-update.timer" /etc/systemd/system/
# Every night: how many gold-set photos the build identifies (box-eval.sh).
install -m 755 "$DIR/box-eval.sh" /usr/local/sbin/climbid-staging-eval
install -m 644 "$DIR/climbid-staging-eval.service" "$DIR/climbid-staging-eval.timer" /etc/systemd/system/
systemctl daemon-reload
systemctl enable climbid-staging.service >/dev/null
systemctl enable --now climbid-staging-update.timer climbid-staging-eval.timer >/dev/null

if [ -n "$TOKEN" ]; then
  if ! command -v cloudflared >/dev/null; then
    echo "Installing cloudflared..."
    install -d -m 755 /usr/share/keyrings
    curl -fsSL https://pkg.cloudflare.com/cloudflare-main.gpg -o /usr/share/keyrings/cloudflare-main.gpg
    echo "deb [signed-by=/usr/share/keyrings/cloudflare-main.gpg] https://pkg.cloudflare.com/cloudflared any main" \
      > /etc/apt/sources.list.d/cloudflared.list
    apt-get update -q && apt-get install -y -q cloudflared
  fi
  cloudflared service install "$TOKEN"
  echo "Tunnel running: point its public hostname $DOMAIN at http://localhost:8091."
fi
echo "Box ready."
