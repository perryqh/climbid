#!/usr/bin/env bash
# Runs on the staging box as root, every few minutes, from
# climbid-staging-update.timer (installed by setup.sh). Installs main's latest
# server build when it differs from the one running, so staging follows main
# without anyone running update.sh.
#
# The build comes from the repo's public server-latest release, the one the
# Droplet's deploy ships; the box needs no GitHub sign-in. The .sha256 file is
# checked first, so a run with nothing new downloads ~100 bytes.
#
# Like the Droplet's deploy, it stops the server and snapshots climbid.db with
# the old binary before the new one starts (it may migrate it). If the new
# build doesn't come up healthy, the old binary and the snapshot go back, and
# that build is skipped until main makes another.
set -euo pipefail
umask 022
RELEASE=${STAGING_RELEASE:-https://github.com/perryqh/climbid/releases/download/server-latest}
ASSET=climbid-engine-x86_64-linux
BIN=${STAGING_BIN:-/usr/local/bin/climbid-staging}
SRV=${STAGING_SRV:-/srv/climbid-staging}
STATE=${STAGING_STATE:-/var/lib/climbid-staging-update}
TRIES=${STAGING_HEALTH_TRIES:-60}
mkdir -p "$STATE"
exec 9>"$STATE/lock"
flock -n 9 || { echo "another update is running"; exit 0; }

SUM=$(curl -fsSL --max-time 60 "$RELEASE/$ASSET.sha256") || { echo "couldn't reach the release; trying again later" >&2; exit 0; }
WANT=${SUM%% *}
case "$WANT" in
  *[!0-9a-f]* | "") echo "release checksum looks wrong: $SUM" >&2; exit 1 ;;
esac
[ ${#WANT} = 64 ] || { echo "release checksum looks wrong: $SUM" >&2; exit 1; }
HAVE=$( [ -f "$BIN" ] && sha256sum "$BIN" | cut -c1-64 || true)
[ "$WANT" = "$HAVE" ] && exit 0
[ "$(cat "$STATE/skip" 2>/dev/null || true)" = "$WANT" ] && exit 0

NEW=$(mktemp -d)
trap 'rm -rf "$NEW"' EXIT
curl -fsSL --max-time 600 -o "$NEW/$ASSET" "$RELEASE/$ASSET"
GOT=$(sha256sum "$NEW/$ASSET" | cut -c1-64)
# main may have published again between the two downloads: try next time.
[ "$GOT" = "$WANT" ] || { echo "download doesn't match its checksum; trying again later" >&2; exit 0; }

healthy() {
  for _ in $(seq "$TRIES"); do
    curl -fsS -o /dev/null --max-time 5 http://127.0.0.1:8091/v1/health && return 0
    sleep 2
  done
  return 1
}

echo "Updating staging to ${WANT:0:12}..."
systemctl stop climbid-staging
rm -f "$STATE/prev" "$STATE/climbid.db"
if [ -f "$BIN" ]; then
  cp -p "$BIN" "$STATE/prev"
  if [ -f "$SRV/climbid.db" ] && ! "$STATE/prev" backup-db "$SRV/climbid.db" "$STATE/climbid.db" >/dev/null; then
    echo "couldn't snapshot climbid.db; staying on the running build" >&2
    systemctl start climbid-staging
    exit 1
  fi
fi
install -m 755 "$NEW/$ASSET" "$BIN.new" && mv "$BIN.new" "$BIN"
systemctl start climbid-staging
if healthy; then
  rm -f "$STATE/skip"
  echo "Staging runs ${WANT:0:12}; healthy."
  exit 0
fi

echo "The new build isn't healthy; putting the previous one back." >&2
journalctl -u climbid-staging --no-pager -n 20 >&2 || true
echo "$WANT" > "$STATE/skip"
[ -f "$STATE/prev" ] || exit 1
systemctl stop climbid-staging
cp -p "$STATE/prev" "$BIN"
if [ -f "$STATE/climbid.db" ]; then
  rm -f "$SRV/climbid.db-wal" "$SRV/climbid.db-shm"
  cat "$STATE/climbid.db" > "$SRV/climbid.db"
fi
systemctl start climbid-staging
if healthy; then echo "Rolled back; the previous build is running." >&2; else echo "Rollback isn't healthy either: journalctl -u climbid-staging" >&2; fi
exit 1
