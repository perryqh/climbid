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
    -e "s#^LOCK=.*#LOCK=$T/lock#" -e "s#^DATA=.*#DATA=$T/data#" \
    -e "s#^SVC_USER=.*#SVC_USER=$(id -un)#" -e "s#/etc/caddy#$T/caddy#g" \
    -e "s#/etc/systemd/system#$T/unit#g" -e "s#/usr/local/sbin#$T/sbin#g" \
    "$HERE/remote-update.sh" > "$T/ru.sh"
mkdir -p "$T/sbin" "$T/data"
for c in journalctl sleep; do printf '#!/bin/sh\nexit 0\n' > "$T/stub/$c"; done
# systemctl logs its calls and tracks whether the server runs. A started server
# "migrates" accounts.db (and leaves a WAL) when it's the version named in $T/migrate, like a new
# version whose migration the old one can't read, and deletes annotations.db
# too while $T/lose exists. While $T/create exists it also creates climbid.db,
# like a version that merges the old databases into a new one.
cat > "$T/stub/systemctl" <<EOF
#!/bin/sh
echo "\$*" >> "$T/systemctl.log"
case "\$1 \$2" in
  "start climbid-engine"|"restart climbid-engine")
    touch "$T/running"
    if [ "\$(sed -n 2p "$T/bin/climbid-engine")" = "# \$(cat "$T/migrate" 2>/dev/null)" ]; then echo migrated >> "$T/data/accounts.db"; echo wal > "$T/data/accounts.db-wal"
      if [ -f "$T/create" ]; then echo merged > "$T/data/climbid.db"; echo wal > "$T/data/climbid.db-wal"; fi
      if [ -f "$T/lose" ]; then rm -f "$T/data/annotations.db"; fi
    fi ;;
  "stop climbid-engine") rm -f "$T/running" ;;
esac
exit 0
EOF
# Healthy while $T/healthy exists; Caddyfile valid unless it contains INVALID.
printf '#!/bin/sh\n[ -f %s/healthy ]\n' "$T" > "$T/stub/curl"
printf '#!/bin/sh\nfor a; do case $p in --config) ! grep -q INVALID "$a"; exit;; esac; p=$a; done\n' > "$T/stub/caddy"
chmod +x "$T"/stub/*
# A stand-in server binary named by its second line. Its backup-db copies a
# database, refuses to while the server runs (the snapshot must be taken with it
# stopped), and fails on a file holding BROKEN.
make_bin() {
  printf '#!/bin/sh\n# %s\n' "$1"
  printf '[ "$1" = backup-db ] || exit 0\n[ -f %s/running ] && exit 3\n' "$T"
  printf 'grep -q BROKEN "$2" && exit 1\n[ ! -e "$3" ] || exit 1\ncp "$2" "$3"\n'
}
ver() { sed -n 2p "$T/bin/climbid-engine" | cut -c3-; }
run() { make_bin "$1" > "$T/newbin"; "$HERE/bundle.sh" "$T/newbin" | PATH="$T/stub:$PATH" bash "$T/ru.sh"; }

make_bin old > "$T/bin/climbid-engine"; chmod +x "$T/bin/climbid-engine"
echo old > "$T/unit/climbid-engine.service"; echo old > "$T/caddy/Caddyfile"

echo "-- refuses without a domain file"
touch "$T/healthy"
if run v1 2>/dev/null; then fail "ran without $T/etc/domain"; fi
[ "$(ver)" = old ] || fail "changed the binary without a domain"
echo api.climbid.app > "$T/etc/domain"

echo "-- healthy deploy installs everything"
run v1 >/dev/null
[ "$(ver)" = v1 ] || fail "binary not installed"
grep -q '^api.climbid.app {' "$T/caddy/Caddyfile" || fail "API domain not rendered"
grep -q 'climbid.app {' <(grep -v '^api' "$T/caddy/Caddyfile") && fail "web site added without web-domains"
[ -x "$T/sbin/climbid-engine-update" ] || fail "update script not installed"
[ -x "$T/sbin/climbid-engine-backup" ] || fail "backup script not installed"
[ -f "$T/unit/climbid-engine-backup.timer" ] || fail "backup timer not installed"
[ -x "$T/sbin/climbid-engine-offsite" ] || fail "off-site script not installed"
[ -x "$T/sbin/climbid-engine-alerts" ] || fail "alerts script not installed"
[ -f "$T/unit/climbid-engine-alerts.service" ] || fail "alerts unit not installed"
grep -q 'enable --now climbid-engine-alerts.timer' "$T/systemctl.log" || fail "alerts timer not enabled"
grep -q 'enable --now climbid-engine-backup.timer' "$T/systemctl.log" || fail "backup timer not enabled"
grep -A3 '^api.climbid.app {' "$T/caddy/Caddyfile" | grep -q 'Strict-Transport-Security "max-age=31536000"' \
  || fail "API site sends no HSTS header"

echo "-- web domains: the first serves the app, the rest redirect"
printf 'climbid.app\ngetclimbid.com\n' > "$T/etc/web-domains"
run v2 >/dev/null
grep -q '^climbid.app {' "$T/caddy/Caddyfile" || fail "web site missing"
grep -A2 '^getclimbid.com {' "$T/caddy/Caddyfile" | grep -q 'redir https://climbid.app{uri} permanent' \
  || fail "getclimbid.com doesn't redirect to climbid.app"
[ "$(grep -c reverse_proxy "$T/caddy/Caddyfile")" = 2 ] || fail "expected the API and web sites to proxy"
[ "$(grep -c 'Strict-Transport-Security "max-age=31536000"' "$T/caddy/Caddyfile")" = 3 ] \
  || fail "expected HSTS on the API, web and redirect sites"
# CI installs Ubuntu's caddy, the version the Droplet runs, and checks the real
# thing accepts what remote-update.sh rendered.
if [ -n "${CADDY_VALIDATE:-}" ]; then
  caddy validate --adapter caddyfile --config "$T/caddy/Caddyfile" >/dev/null 2>&1 \
    || fail "caddy rejects the rendered Caddyfile: $(caddy validate --adapter caddyfile --config "$T/caddy/Caddyfile" 2>&1 | tail -3)"
fi

echo "-- unhealthy deploy rolls back binary, unit and Caddyfile"
cp "$T/caddy/Caddyfile" "$T/caddy.before"
rm "$T/healthy"
if run v3 >/dev/null 2>&1; then fail "unhealthy deploy reported success"; fi
[ "$(ver)" = v2 ] || fail "binary not rolled back"
cmp -s "$T/caddy/Caddyfile" "$T/caddy.before" || fail "Caddyfile not rolled back"
touch "$T/healthy"

echo "-- invalid Caddyfile changes nothing"
echo INVALID > "$T/etc/web-domains"
if run v4 >/dev/null 2>&1; then fail "invalid Caddyfile accepted"; fi
[ "$(ver)" = v2 ] || fail "binary changed despite invalid Caddyfile"
printf 'climbid.app\n' > "$T/etc/web-domains"

echo "-- a corrupted binary is refused"
printf 'x' > "$T/newbin"
STAGE=$(mktemp -d); "$HERE/bundle.sh" "$T/newbin" | tar -x -C "$STAGE"
echo tampered > "$STAGE/climbid-engine"
if tar -c -C "$STAGE" . | PATH="$T/stub:$PATH" bash "$T/ru.sh" >/dev/null 2>&1; then fail "checksum not checked"; fi
rm -rf "$STAGE"
[ "$(ver)" = v2 ] || fail "binary changed despite bad checksum"

echo "-- touches only the databases in /srv, never photos or annotations"
CODE=$(grep -v '^ *#' "$HERE/remote-update.sh")
[ "$(grep -c '/srv' <<<"$CODE")" = 1 ] || fail "remote-update.sh uses /srv beyond DATA="
grep -qx 'DATA=/srv/climbid-engine' <<<"$CODE" || fail "DATA isn't the server's folder"
grep -o '"\$DATA[^"]*"[^ ;]*' <<<"$CODE" | grep -vxF -e '"$DATA"/*.db' -e '"$DATA/$(basename "$snap")"' \
  && fail "remote-update.sh uses \$DATA for more than its databases"

echo "-- a deploy snapshots the databases with the server stopped and leaves them be"
for db in annotations accounts pack; do echo "$db before" > "$T/data/$db.db"; done
chmod 640 "$T"/data/*.db
mkdir -p "$T/data/photos"; echo jpeg > "$T/data/photos/a.jpg"
: > "$T/systemctl.log"
run v5 >/dev/null
[ "$(ver)" = v5 ] || fail "v5 not installed"
[ "$(cat "$T/lib/prev/databases/accounts.db")" = "accounts before" ] || fail "accounts.db not snapshotted"
[ -f "$T/lib/prev/databases/annotations.db" ] || fail "annotations.db not snapshotted"
[ -e "$T/lib/prev/databases/pack.db" ] && fail "pack.db snapshotted (the server only reads it)"
[ "$(cat "$T/data/accounts.db")" = "accounts before" ] || fail "a healthy deploy changed accounts.db"
[ "$(cat "$T/data/photos/a.jpg")" = jpeg ] || fail "a deploy touched the photos"
[ "$(grep -E '^(stop|start|restart) climbid-engine$' "$T/systemctl.log" | paste -sd,)" = "stop climbid-engine,start climbid-engine" ] \
  || fail "expected the server stopped, then started: $(paste -sd, "$T/systemctl.log")"

echo "-- an unhealthy deploy puts back the databases it migrated"
echo v6 > "$T/migrate"; rm "$T/healthy"
echo "photos left alone" > "$T/data/photos/b.jpg"
if run v6 >/dev/null 2>&1; then fail "unhealthy deploy reported success"; fi
rm "$T/migrate"; touch "$T/healthy"
[ "$(ver)" = v5 ] || fail "binary not rolled back to v5"
[ "$(cat "$T/data/accounts.db")" = "accounts before" ] || fail "migrated accounts.db not put back"
[ -e "$T/data/accounts.db-wal" ] && fail "the failed version's WAL was left beside the restored database"
[ "$(cat "$T/data/annotations.db")" = "annotations before" ] || fail "annotations.db changed"
[ "$(cat "$T/data/photos/b.jpg")" = "photos left alone" ] || fail "rollback touched the photos"
[ "$(stat -c %a "$T/data/accounts.db")" = 640 ] || fail "restore changed the file mode"
[ -f "$T/running" ] || fail "old version not started after rollback"

echo "-- a database lost during a failed deploy comes back"
echo v7 > "$T/migrate"; touch "$T/lose"; rm "$T/healthy"
if run v7 >/dev/null 2>&1; then fail "unhealthy deploy reported success"; fi
rm "$T/migrate" "$T/lose"; touch "$T/healthy"
[ "$(cat "$T/data/annotations.db" 2>/dev/null)" = "annotations before" ] || fail "lost annotations.db not restored"
[ "$(stat -c %a "$T/data/annotations.db")" = 640 ] || fail "restored annotations.db isn't 640"

echo "-- a database the failed version created is removed, so the next try builds it afresh"
echo v7 > "$T/migrate"; touch "$T/create"; rm "$T/healthy"
echo "pack before" > "$T/data/pack.db"
if run v7 >/dev/null 2>&1; then fail "unhealthy deploy reported success"; fi
rm "$T/migrate" "$T/create"; touch "$T/healthy"
[ -e "$T/data/climbid.db" ] && fail "the failed version's new database was left for the next deploy to trust"
[ -e "$T/data/climbid.db-wal" ] && fail "the failed version's new database left its WAL"
[ "$(cat "$T/data/accounts.db")" = "accounts before" ] || fail "accounts.db not put back"
[ "$(cat "$T/data/annotations.db")" = "annotations before" ] || fail "annotations.db changed"
[ "$(cat "$T/data/pack.db")" = "pack before" ] || fail "rollback touched pack.db"

echo "-- a database that can't be snapshotted stops the deploy, and the old version runs"
echo BROKEN > "$T/data/reports.db"
: > "$T/systemctl.log"
if run v8 >/dev/null 2>&1; then fail "deployed without a database snapshot"; fi
[ "$(ver)" = v5 ] || fail "binary not put back after a failed snapshot"
grep -qx 'start climbid-engine' "$T/systemctl.log" || fail "the old version wasn't started again"
[ -f "$T/running" ] || fail "server left stopped"
rm "$T/data/reports.db"

echo "-- the first install has no old version to snapshot with"
mv "$T/unit/climbid-engine.service" "$T/unit.saved"
rm -rf "$T/lib/prev"
run v9 >/dev/null || fail "first install failed"
[ "$(ver)" = v9 ] || fail "first install didn't install"
[ -e "$T/lib/prev/databases" ] && fail "first install snapshotted with no old binary"
rm -f "$T/unit.saved"
run v5 >/dev/null

echo "-- the server reads web captures next to the photos"
grep -q -- '--captures /srv/climbid-engine/captures' "$HERE/climbid-engine.service" \
  || fail "the unit doesn't pass --captures"

echo "-- nightly backup keeps the databases and text data, captures included, and no photos"
S="$T/srv"
# Stands in for `climbid-engine backup-db SRC DEST`; fails like it would on a bad file.
printf '#!/bin/sh\n[ "$1" = backup-db ] || exit 2\ngrep -q BROKEN "$2" && exit 1\n[ ! -e "$3" ] || exit 1\ncp "$2" "$3"\n' > "$T/stub/engine"
chmod +x "$T/stub/engine"
export CLIMBID_ENGINE_BIN="$T/stub/engine"
export CLIMBID_ENGINE_OFFSITE="$T/no-offsite"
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
echo "-- backup runs the off-site step last, and fails with it"
printf '#!/bin/sh\nls "%s"/backups/ > "%s/offsite-saw"\n' "$S" "$T" > "$T/offsite-ok"
printf '#!/bin/sh\nexit 4\n' > "$T/offsite-bad"
chmod +x "$T/offsite-ok" "$T/offsite-bad"
CLIMBID_ENGINE_OFFSITE="$T/offsite-ok" CLIMBID_ENGINE_SRV="$S" sh "$HERE/backup.sh" || fail "backup failed with a working off-site step"
grep -qx "data-$(date -u +%Y%m%d).tar.gz" "$T/offsite-saw" || fail "off-site step ran before tonight's tarball existed"
grep -q snapshot "$T/offsite-saw" && fail "off-site step ran before the snapshot folder was cleaned up"
if CLIMBID_ENGINE_OFFSITE="$T/offsite-bad" CLIMBID_ENGINE_SRV="$S" sh "$HERE/backup.sh" 2>/dev/null; then
  fail "a failed off-site step didn't fail the backup"
fi

echo "-- backup works before the first capture, and keeps 14 nights"
rm -rf "$S/captures" "$S/backups"
mkdir -p "$S/backups"
for n in $(seq 10 29); do touch -d "2026-11-$n" "$S/backups/data-202611$n.tar.gz"; done
CLIMBID_ENGINE_SRV="$S" sh "$HERE/backup.sh" || fail "backup failed without a captures folder"
[ "$(ls "$S"/backups/data-*.tar.gz | wc -l)" = 14 ] || fail "expected 14 backups kept"
tar -tzf "$S/backups/data-$(date -u +%Y%m%d).tar.gz" | grep -q '^captures/' && fail "captures appeared from nowhere"
[ -e "$S/backups/data-20261110.tar.gz" ] && fail "the oldest backup wasn't removed"

echo "all remote-update tests passed"
