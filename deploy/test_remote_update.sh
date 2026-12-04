#!/usr/bin/env bash
# Tests deploy/remote-update.sh in a scratch directory, with systemctl, caddy,
# curl and journalctl stubbed. Run by CI; no root or network needed.
#   deploy/test_remote_update.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$T"/{etc,bin,unit,caddy,stub,lib}
# The script with its system paths pointed into the scratch directory.
sed -e "s#^ETC=.*#ETC=$T/etc#" -e "s#^BIN=.*#BIN=$T/bin/climbid-engine#" \
    -e "s#^UNIT=.*#UNIT=$T/unit/climbid-engine.service#" -e "s#^PREV=.*#PREV=$T/lib/prev#" \
    -e "s#^LOCK=.*#LOCK=$T/lock#" -e "s#/etc/caddy#$T/caddy#g" \
    -e "s#/etc/systemd/system#$T/unit#g" -e "s#/usr/local/sbin#$T/sbin#g" \
    "$HERE/remote-update.sh" > "$T/ru.sh"
mkdir -p "$T/sbin"
for c in systemctl journalctl sleep; do printf '#!/bin/sh\nexit 0\n' > "$T/stub/$c"; done
# Healthy while $T/healthy exists; Caddyfile valid unless it contains INVALID.
printf '#!/bin/sh\n[ -f %s/healthy ]\n' "$T" > "$T/stub/curl"
printf '#!/bin/sh\nfor a; do case $p in --config) ! grep -q INVALID "$a"; exit;; esac; p=$a; done\n' > "$T/stub/caddy"
chmod +x "$T"/stub/*
run() { printf '%s' "$1" > "$T/newbin"; "$HERE/bundle.sh" "$T/newbin" | PATH="$T/stub:$PATH" bash "$T/ru.sh"; }

echo old > "$T/bin/climbid-engine"; echo old > "$T/unit/climbid-engine.service"; echo old > "$T/caddy/Caddyfile"

echo "-- refuses without a domain file"
touch "$T/healthy"
if run v1 2>/dev/null; then fail "ran without $T/etc/domain"; fi
[ "$(cat "$T/bin/climbid-engine")" = old ] || fail "changed the binary without a domain"
echo api.climbid.app > "$T/etc/domain"

echo "-- healthy deploy installs everything"
run v1 >/dev/null
[ "$(cat "$T/bin/climbid-engine")" = v1 ] || fail "binary not installed"
grep -q '^api.climbid.app {' "$T/caddy/Caddyfile" || fail "API domain not rendered"
grep -q 'climbid.app {' <(grep -v '^api' "$T/caddy/Caddyfile") && fail "web site added without web-domains"
[ -x "$T/sbin/climbid-engine-update" ] || fail "update script not installed"
[ -x "$T/sbin/climbid-engine-backup" ] || fail "backup script not installed"
[ -f "$T/unit/climbid-engine-backup.timer" ] || fail "backup timer not installed"

echo "-- web domains: the first serves the app, the rest redirect"
printf 'climbid.app\ngetclimbid.com\n' > "$T/etc/web-domains"
run v2 >/dev/null
grep -q '^climbid.app {' "$T/caddy/Caddyfile" || fail "web site missing"
grep -A2 '^getclimbid.com {' "$T/caddy/Caddyfile" | grep -q 'redir https://climbid.app{uri} permanent' \
  || fail "getclimbid.com doesn't redirect to climbid.app"
[ "$(grep -c reverse_proxy "$T/caddy/Caddyfile")" = 2 ] || fail "expected the API and web sites to proxy"

echo "-- unhealthy deploy rolls back binary, unit and Caddyfile"
cp "$T/caddy/Caddyfile" "$T/caddy.before"
rm "$T/healthy"
if run v3 >/dev/null 2>&1; then fail "unhealthy deploy reported success"; fi
[ "$(cat "$T/bin/climbid-engine")" = v2 ] || fail "binary not rolled back"
cmp -s "$T/caddy/Caddyfile" "$T/caddy.before" || fail "Caddyfile not rolled back"
touch "$T/healthy"

echo "-- invalid Caddyfile changes nothing"
echo INVALID > "$T/etc/web-domains"
if run v4 >/dev/null 2>&1; then fail "invalid Caddyfile accepted"; fi
[ "$(cat "$T/bin/climbid-engine")" = v2 ] || fail "binary changed despite invalid Caddyfile"
printf 'climbid.app\n' > "$T/etc/web-domains"

echo "-- a corrupted binary is refused"
printf 'x' > "$T/newbin"
STAGE=$(mktemp -d); "$HERE/bundle.sh" "$T/newbin" | tar -x -C "$STAGE"
echo tampered > "$STAGE/climbid-engine"
if tar -c -C "$STAGE" . | PATH="$T/stub:$PATH" bash "$T/ru.sh" >/dev/null 2>&1; then fail "checksum not checked"; fi
rm -rf "$STAGE"
[ "$(cat "$T/bin/climbid-engine")" = v2 ] || fail "binary changed despite bad checksum"

echo "-- never touches /srv"
grep -n '/srv' "$HERE/remote-update.sh" | grep -v '^[0-9]*:#' && fail "remote-update.sh mentions /srv outside comments"

echo "-- the server reads web captures next to the photos"
grep -q -- '--captures /srv/climbid-engine/captures' "$HERE/climbid-engine.service" \
  || fail "the unit doesn't pass --captures"

echo "-- nightly backup keeps the databases and text data, captures included, and no photos"
S="$T/srv"
# Stands in for `climbid-engine backup-db SRC DEST`; fails like it would on a bad file.
printf '#!/bin/sh\n[ "$1" = backup-db ] || exit 2\ngrep -q BROKEN "$2" && exit 1\n[ ! -e "$3" ] || exit 1\ncp "$2" "$3"\n' > "$T/stub/engine"
chmod +x "$T/stub/engine"
export CLIMBID_ENGINE_BIN="$T/stub/engine"
mkdir -p "$S/photos/files/photos" "$S/annotations/.history" "$S/captures/photos"
for db in annotations accounts reports suggestions pack; do echo "$db data" > "$S/$db.db"; done
echo wal > "$S/annotations.db-wal"
echo '{}' > "$S/photos/inventory.json"; echo jpeg > "$S/photos/files/photos/a.jpg"
echo '{}' > "$S/annotations/a.json"; echo '{}' > "$S/annotations/.history/a.1.json"
echo '{}' > "$S/captures/inventory.json"; echo jpeg > "$S/captures/photos/web_1_abcdefgh.jpg"
echo half > "$S/captures/photos/web_2_abcdefgh.jpg.tmp"
CLIMBID_ENGINE_SRV="$S" sh "$HERE/backup.sh"
B=$(ls "$S"/backups/data-*.tar.gz)
LIST=$(tar -tzf "$B")
for f in databases/annotations.db databases/accounts.db databases/reports.db databases/suggestions.db \
         photos/inventory.json annotations/a.json annotations/.history/a.1.json captures/inventory.json; do
  grep -qx "$f" <<<"$LIST" || fail "backup is missing $f"
done
[ "$(tar -xzOf "$B" databases/annotations.db)" = "annotations data" ] || fail "database copy differs"
grep -q 'pack\.db' <<<"$LIST" && fail "backup holds pack.db (climbid-data rebuilds it)"
grep -q -- '-wal' <<<"$LIST" && fail "backup holds a raw WAL file"
[ -e "$S/backups/.snapshot" ] && fail "snapshot folder left behind"
grep -q '\.jpg' <<<"$LIST" && fail "backup holds photos"
grep -q '\.tmp' <<<"$LIST" && fail "backup holds half-written files"
echo "-- a database that can't be copied fails the backup"
echo BROKEN > "$S/reports.db"
if CLIMBID_ENGINE_SRV="$S" sh "$HERE/backup.sh" 2>/dev/null; then fail "backup passed over a database it couldn't copy"; fi
[ -e "$S/backups/.snapshot" ] && fail "snapshot folder left behind after a failure"
echo "reports data" > "$S/reports.db"
echo "-- backup works before the first capture, and keeps 14 nights"
rm -rf "$S/captures" "$S/backups"
mkdir -p "$S/backups"
for n in $(seq 10 29); do touch -d "2026-11-$n" "$S/backups/data-202611$n.tar.gz"; done
CLIMBID_ENGINE_SRV="$S" sh "$HERE/backup.sh" || fail "backup failed without a captures folder"
[ "$(ls "$S"/backups/data-*.tar.gz | wc -l)" = 14 ] || fail "expected 14 backups kept"
tar -tzf "$S/backups/data-$(date -u +%Y%m%d).tar.gz" | grep -q '^captures/' && fail "captures appeared from nowhere"
[ -e "$S/backups/data-20261110.tar.gz" ] && fail "the oldest backup wasn't removed"

echo "all remote-update tests passed"
