#!/usr/bin/env bash
# Runs on the Droplet as /usr/local/sbin/climbid-engine-update. It is the only
# command the GitHub deploy key may run (see setup-deploy-key.sh).
#
# Reads a tar on stdin holding the new server binary and its config:
#   climbid-engine  climbid-engine.sha256  climbid-engine.service  Caddyfile  Caddyfile.web
#   climbid-engine-backup.service  climbid-engine-backup.timer  backup.sh  offsite.sh
#   climbid-engine-alerts.service  climbid-engine-alerts.timer  alerts.sh  remote-update.sh
# Installs them, restarts, and checks health. If the server doesn't come up
# healthy it puts the previous binary and config back and exits non-zero.
#
# A deploy ships code only: the Droplet holds the master copy of reference
# photos and annotations. The one thing it does with the data is guard the
# databases: with the server stopped, it snapshots every *.db in $DATA (not
# pack.db, which the server only reads) before the new version starts, because
# the new version may migrate them and the old one refuses a schema it doesn't
# know. On rollback the snapshots go back in place, so the old version starts
# on the data it understands. Writes made by the failed version are lost; it
# was up only for the health check.
set -euo pipefail
umask 022

ETC=/etc/climbid-engine
BIN=/usr/local/bin/climbid-engine
UNIT=/etc/systemd/system/climbid-engine.service
PREV=/var/lib/climbid-engine-deploy/prev
LOCK=/run/climbid-engine-update.lock
DATA=/srv/climbid-engine
SVC_USER=climbid-engine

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

# Consistent copies of the databases, taken with the old binary while the
# server is stopped (nothing writes them). Fails if any one can't be copied.
snapshot_dbs() {
  rm -rf "$PREV/databases" && mkdir -p "$PREV/databases"
  for db in "$DATA"/*.db; do
    [ -f "$db" ] || continue
    name=$(basename "$db")
    [ "$name" = pack.db ] && continue
    "$PREV/climbid-engine" backup-db "$db" "$PREV/databases/$name" >/dev/null || return 1
  done
}

# Puts the snapshots back, with the server stopped. Writing into the existing
# file keeps its owner and mode; the old WAL belongs to the new contents, so it
# goes. A database the new version created (one with no snapshot) is removed:
# the old version ignores it, but the next deploy of the new one would take it
# for current and skip building it from the data the old version kept writing.
restore_dbs() {
  for db in "$DATA"/*.db; do
    [ -f "$db" ] || continue
    name=$(basename "$db")
    [ "$name" = pack.db ] && continue
    [ -f "$PREV/databases/$name" ] || rm -f "$db" "$db-wal" "$db-shm"
  done
  for snap in "$PREV"/databases/*.db; do
    [ -f "$snap" ] || continue
    db="$DATA/$(basename "$snap")"
    rm -f "$db-wal" "$db-shm"
    if [ -f "$db" ]; then
      cat "$snap" > "$db"
    else
      install -m 640 "$snap" "$db" && chown "$SVC_USER:" "$db"
    fi
  done
}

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
    [ -n "$r" ] && printf '\n%s {\n\theader Strict-Transport-Security "max-age=31536000"\n\tredir https://%s{uri} permanent\n}\n' "$r" "$WEB_DOMAIN"
  done >> /etc/caddy/Caddyfile.new
fi
if ! caddy validate --config /etc/caddy/Caddyfile.new --adapter caddyfile >/dev/null 2>&1; then
  echo "new Caddyfile is invalid; nothing changed" >&2
  rm -f /etc/caddy/Caddyfile.new
  if [ -z "$FIRST" ]; then cp -p "$PREV/climbid-engine" "$BIN"; cp -p "$PREV/climbid-engine.service" "$UNIT"; fi
  exit 1
fi
mv /etc/caddy/Caddyfile.new /etc/caddy/Caddyfile
for u in climbid-engine-backup.service climbid-engine-backup.timer climbid-engine-alerts.service climbid-engine-alerts.timer; do
  if [ -f "$NEW/$u" ]; then install -m 644 "$NEW/$u" "/etc/systemd/system/$u"; fi
done
for s in backup offsite alerts; do
  if [ -f "$NEW/$s.sh" ]; then install -m 755 "$NEW/$s.sh" "/usr/local/sbin/climbid-engine-$s"; fi
done

systemctl daemon-reload
systemctl enable climbid-engine >/dev/null 2>&1
systemctl stop climbid-engine
if [ -z "$FIRST" ]; then
  echo "Snapshotting the databases..."
  if ! snapshot_dbs; then
    echo "a database couldn't be copied; putting the previous version back" >&2
    cp -p "$PREV/climbid-engine" "$BIN"
    cp -p "$PREV/climbid-engine.service" "$UNIT"
    cp -p "$PREV/Caddyfile" /etc/caddy/Caddyfile
    systemctl daemon-reload
    systemctl start climbid-engine
    exit 1
  fi
fi
systemctl start climbid-engine
systemctl reload caddy || systemctl restart caddy

if healthy; then
  for t in climbid-engine-backup.timer climbid-engine-alerts.timer; do
    if [ -f "$NEW/$t" ]; then systemctl enable --now "$t" >/dev/null 2>&1; fi
  done
  # Update this script last, so a broken copy can't stop the deploy that ships it.
  if [ -f "$NEW/remote-update.sh" ]; then install -m 755 "$NEW/remote-update.sh" /usr/local/sbin/climbid-engine-update; fi
  echo "Deployed $(sha256sum "$BIN" | cut -c1-12); healthy."
  exit 0
fi

echo "New version is not healthy." >&2
journalctl -u climbid-engine --no-pager -n 20 >&2 || true
[ -z "$FIRST" ] || exit 1
echo "Rolling back." >&2
systemctl stop climbid-engine
cp -p "$PREV/climbid-engine" "$BIN"
cp -p "$PREV/climbid-engine.service" "$UNIT"
cp -p "$PREV/Caddyfile" /etc/caddy/Caddyfile
restore_dbs
echo "Put back the databases as they were before the deploy." >&2
systemctl daemon-reload
systemctl start climbid-engine
systemctl reload caddy || systemctl restart caddy
if healthy; then echo "Rolled back; the previous version is running." >&2; else echo "Rollback is not healthy either; check the Droplet." >&2; fi
exit 1
