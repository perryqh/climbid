#!/usr/bin/env bash
# Runs on the Droplet as /usr/local/sbin/climbid-engine-update. It is the only
# command the GitHub deploy key may run (see setup-deploy-key.sh).
#
# Reads a tar on stdin holding the new server binary and its config:
#   climbid-engine  climbid-engine.sha256  climbid-engine.service  Caddyfile  Caddyfile.web
#   climbid-engine-backup.service  climbid-engine-backup.timer  backup.sh  remote-update.sh
# Installs them, restarts, and checks health. If the server doesn't come up
# healthy it puts the previous binary and config back and exits non-zero.
#
# Never touches /srv/climbid-engine: the Droplet holds the master copy of
# reference photos and annotations, and a deploy ships code only.
set -euo pipefail
umask 022

ETC=/etc/climbid-engine
BIN=/usr/local/bin/climbid-engine
UNIT=/etc/systemd/system/climbid-engine.service
PREV=/var/lib/climbid-engine-deploy/prev
LOCK=/run/climbid-engine-update.lock

exec 9>"$LOCK"
flock -n 9 || { echo "another deploy is running" >&2; exit 1; }

DOMAIN=$(cat "$ETC/domain" 2>/dev/null || true)
[ -n "$DOMAIN" ] || { echo "$ETC/domain is missing; run deploy/deploy.sh once first" >&2; exit 1; }

NEW=$(mktemp -d)
trap 'rm -rf "$NEW"' EXIT
# Cap what we'll accept: the binary is ~60 MB.
head -c 200000000 | tar -x -C "$NEW" --no-same-owner --no-same-permissions
for f in climbid-engine climbid-engine.sha256 climbid-engine.service Caddyfile; do
  [ -f "$NEW/$f" ] || { echo "bundle is missing $f" >&2; exit 1; }
done
(cd "$NEW" && sha256sum -c --quiet climbid-engine.sha256)

healthy() {
  for _ in $(seq 60); do
    curl -sf http://127.0.0.1:8080/v1/health >/dev/null && return 0
    sleep 2
  done
  return 1
}

echo "Saving the running version for rollback..."
rm -rf "$PREV" && mkdir -p "$PREV"
FIRST=
if [ -f "$BIN" ] && [ -f "$UNIT" ]; then
  cp -p "$BIN" "$PREV/climbid-engine"
  cp -p "$UNIT" "$PREV/climbid-engine.service"
  cp -p /etc/caddy/Caddyfile "$PREV/Caddyfile"
else
  FIRST=1  # first install: nothing to roll back to
fi

echo "Installing..."
install -m 755 "$NEW/climbid-engine" "$BIN.new" && mv "$BIN.new" "$BIN"
install -m 644 "$NEW/climbid-engine.service" "$UNIT"
sed "s/^DOMAIN /$DOMAIN /" "$NEW/Caddyfile" > /etc/caddy/Caddyfile.new
# The web app's hostname and the ones that redirect to it, when set up.
if [ -f "$NEW/Caddyfile.web" ] && [ -s "$ETC/web-domains" ]; then
  WEB_DOMAIN=$(sed -n 1p "$ETC/web-domains")
  { echo; sed "s/^WEB_DOMAIN /$WEB_DOMAIN /" "$NEW/Caddyfile.web"; } >> /etc/caddy/Caddyfile.new
  sed -n '2,$p' "$ETC/web-domains" | while read -r r; do
    [ -n "$r" ] && printf '\n%s {\n\tredir https://%s{uri} permanent\n}\n' "$r" "$WEB_DOMAIN"
  done >> /etc/caddy/Caddyfile.new
fi
if ! caddy validate --config /etc/caddy/Caddyfile.new --adapter caddyfile >/dev/null 2>&1; then
  echo "new Caddyfile is invalid; nothing changed" >&2
  rm -f /etc/caddy/Caddyfile.new
  if [ -z "$FIRST" ]; then cp -p "$PREV/climbid-engine" "$BIN"; cp -p "$PREV/climbid-engine.service" "$UNIT"; fi
  exit 1
fi
mv /etc/caddy/Caddyfile.new /etc/caddy/Caddyfile
for u in climbid-engine-backup.service climbid-engine-backup.timer; do
  if [ -f "$NEW/$u" ]; then install -m 644 "$NEW/$u" "/etc/systemd/system/$u"; fi
done
if [ -f "$NEW/backup.sh" ]; then install -m 755 "$NEW/backup.sh" /usr/local/sbin/climbid-engine-backup; fi

systemctl daemon-reload
systemctl enable climbid-engine >/dev/null 2>&1
systemctl restart climbid-engine
systemctl reload caddy || systemctl restart caddy

if healthy; then
  if [ -f "$NEW/climbid-engine-backup.timer" ]; then systemctl enable --now climbid-engine-backup.timer >/dev/null 2>&1; fi
  # Update this script last, so a broken copy can't stop the deploy that ships it.
  if [ -f "$NEW/remote-update.sh" ]; then install -m 755 "$NEW/remote-update.sh" /usr/local/sbin/climbid-engine-update; fi
  echo "Deployed $(sha256sum "$BIN" | cut -c1-12); healthy."
  exit 0
fi

echo "New version is not healthy." >&2
journalctl -u climbid-engine --no-pager -n 20 >&2 || true
[ -z "$FIRST" ] || exit 1
echo "Rolling back." >&2
cp -p "$PREV/climbid-engine" "$BIN"
cp -p "$PREV/climbid-engine.service" "$UNIT"
cp -p "$PREV/Caddyfile" /etc/caddy/Caddyfile
systemctl daemon-reload
systemctl restart climbid-engine
systemctl reload caddy || systemctl restart caddy
if healthy; then echo "Rolled back; the previous version is running." >&2; else echo "Rollback is not healthy either; check the Droplet." >&2; fi
exit 1
