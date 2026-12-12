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
#
# Healthy means more than answering. Before staging serves the new build, the
# build runs once on a private port (8092) over staging's data, and
# `climbid-engine identify-check` sends it a few of staging's own reference
# photos (real rock, copied from production): each must match its own wall.
# The photos never leave the box. That run has a throwaway API key of its own;
# the real service never gets one. Only a build that passes is started on
# 8091, so the production gate (wait-for-staging.sh) never sees a build that
# is about to be put back.
set -euo pipefail
umask 022
RELEASE=${STAGING_RELEASE:-https://github.com/perryqh/climbid/releases/download/server-latest}
ASSET=climbid-engine-x86_64-linux
BIN=${STAGING_BIN:-/usr/local/bin/climbid-staging}
SRV=${STAGING_SRV:-/srv/climbid-staging}
STATE=${STAGING_STATE:-/var/lib/climbid-staging-update}
TRIES=${STAGING_HEALTH_TRIES:-60}
CHECK_PORT=${STAGING_CHECK_PORT:-8092}
RUN_AS=${STAGING_USER:-climbid-staging}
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
  local port=${1:-8091}
  for _ in $(seq "$TRIES"); do
    curl -fsS -o /dev/null --max-time 5 "http://127.0.0.1:$port/v1/health" && return 0
    sleep 2
  done
  return 1
}

# Runs the installed build on $CHECK_PORT, as the service's user, over the
# service's data (the service is stopped), and asks it to identify staging's
# own photos. Same flags as climbid-staging.service, minus sign-in.
identifies() {
  local key="$NEW/key" pid ok=0
  (umask 077 && head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$key")
  runuser -u "$RUN_AS" -- env CLIMBID_ENGINE_API_KEYS="$(cat "$key")" "$BIN" serve \
    --staging --photos "$SRV/photos" --db "$SRV/climbid.db" --cache "$SRV/cache" \
    --keep-dir "$SRV/kept" --captures "$SRV/captures" --pack "$SRV/pack.db" \
    --no-pack-updates --no-digest --max-inflight 1 \
    --host 127.0.0.1 --port "$CHECK_PORT" &
  pid=$!
  if healthy "$CHECK_PORT"; then
    "$BIN" identify-check --url "http://127.0.0.1:$CHECK_PORT" --db "$SRV/climbid.db" \
      --photos "$SRV/photos" --captures "$SRV/captures" --api-key-file "$key" || ok=1
  else
    echo "the check run didn't come up on port $CHECK_PORT" >&2
    ok=1
  fi
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  return "$ok"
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
if identifies && systemctl start climbid-staging && healthy; then
  rm -f "$STATE/skip"
  echo "Staging runs ${WANT:0:12}; healthy, and identifies its own photos."
  exit 0
fi

echo "The new build isn't healthy or didn't identify its own photos; putting the previous one back." >&2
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
