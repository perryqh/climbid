#!/usr/bin/env bash
# Restore drill: proves a backup brings the server back. With the real server
# binary it starts a server on fresh data the way the unit does (web app,
# accounts, captures, keep folder), adds annotations and a person, runs the
# nightly backup.sh and offsite.sh (encrypted, with a folder standing in for the
# bucket), restores the encrypted files with restore.sh into an empty folder,
# starts a server on that, and checks it answers with the same annotations and
# people. Run by CI after the build; needs `age`, no network.
#   deploy/test_restore.sh <path-to-climbid-engine-binary>
set -euo pipefail
BIN=$(cd "$(dirname "${1:?path to the climbid-engine binary}")" && pwd)/$(basename "$1")
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
PID=
cleanup() { [ -z "$PID" ] || kill "$PID" 2>/dev/null || true; rm -rf "$T"; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; [ ! -f "$T/server.log" ] || tail -20 "$T/server.log" >&2; exit 1; }

PORT=$((20000 + RANDOM % 20000))
printf 'drill-owner@example.com\ndrill-regular@example.com\n' > "$T/allowed"
echo drill-owner@example.com > "$T/editors"
echo drill-api-key > "$T/api-keys"

# Starts the server on data folder $1, as the unit does, and waits for health.
start() {
  local d=$1
  mkdir -p "$d/photos" "$d/cache" "$d/kept"
  "$BIN" serve --photos "$d/photos" --annotations "$d/annotations.db" \
    --cache "$d/cache" --api-keys-file "$T/api-keys" --keep-dir "$d/kept" \
    --captures "$d/captures" --max-inflight 1 --accounts-db "$d/accounts.db" \
    --pack "$d/pack.db" --google-client-id drill.apps.googleusercontent.com \
    --allowed-emails "$T/allowed" --editors "$T/editors" \
    --web-origin "http://127.0.0.1:$PORT" --host 127.0.0.1 --port "$PORT" > "$T/server.log" 2>&1 &
  PID=$!
  for _ in $(seq 120); do
    curl -sf "http://127.0.0.1:$PORT/v1/health" >/dev/null && return 0
    kill -0 "$PID" 2>/dev/null || fail "server on $d exited"
    sleep 0.5
  done
  fail "server on $d never became healthy"
}
stop() { kill "$PID"; wait "$PID" 2>/dev/null || true; PID=; }

echo "-- a server with annotations and people"
S="$T/live"
mkdir -p "$S" "$T/sidecars"
cp "$HERE/../crates/server/src/testdata/pedestal-buttress-topo.json" \
   "$T/sidecars/2f580ae9-c181-511c-bfb2-790b442071c6_1796228769728.json"
"$BIN" annotations import "$T/sidecars" "$S/annotations.db" >/dev/null
start "$S"
for db in annotations accounts reports suggestions; do
  [ -f "$S/$db.db" ] || fail "the server didn't create $db.db"
done
"$BIN" users --accounts-db "$S/accounts.db" set drill-admin@example.com crag_admin >/dev/null
"$BIN" users --accounts-db "$S/accounts.db" list > "$T/users-before"
grep -q drill-admin@example.com "$T/users-before" || fail "couldn't add a person"

echo "-- nightly backup and off-site copy, taken while the server runs"
age-keygen -o "$T/key.txt" 2>/dev/null
age-keygen -y "$T/key.txt" > "$T/recipients"
mkdir -p "$T/stub"
printf '#!/bin/sh\n[ "$1" = rcat ] || exit 2\np=${2#offsite:}\nmkdir -p "%s/bucket/$(dirname "$p")"\ncat > "%s/bucket/$p"\n' "$T" "$T" > "$T/stub/rclone"
chmod +x "$T/stub/rclone"
cp "$HERE/offsite.sh" "$T/offsite"
PATH="$T/stub:$PATH" CLIMBID_ENGINE_SRV="$S" CLIMBID_ENGINE_BIN="$BIN" CLIMBID_ENGINE_OFFSITE="$T/offsite" \
  OFFSITE_RECIPIENTS="$T/recipients" OFFSITE_BUCKET=drill OFFSITE_ENDPOINT=https://s3.example.com \
  OFFSITE_KEY_ID=id OFFSITE_SECRET=secret OFFSITE_PHOTOS_NOW=1 sh "$HERE/backup.sh" >/dev/null
"$BIN" annotations export "$S/annotations.db" "$T/export-before" >/dev/null
stop
DATA=$(ls "$T"/bucket/drill/data/data-*.tar.gz.age)
PHOTOS=$(ls "$T"/bucket/drill/photos/photos-*.tar.age)

echo "-- restore refuses a folder that already holds databases"
if "$HERE/restore.sh" -i "$T/key.txt" "$S" "$DATA" >/dev/null 2>&1; then fail "restored over live databases"; fi
echo "-- restore refuses encrypted backups without a key"
if CLIMBID_ENGINE_BIN="$BIN" "$HERE/restore.sh" "$T/nokey" "$DATA" >/dev/null 2>&1; then fail "restored without a key"; fi
echo "-- restore refuses the wrong key"
age-keygen -o "$T/other.txt" 2>/dev/null
if CLIMBID_ENGINE_BIN="$BIN" "$HERE/restore.sh" -i "$T/other.txt" "$T/wrongkey" "$DATA" >/dev/null 2>&1; then
  fail "restored with the wrong key"
fi

echo "-- restore the encrypted off-site copy into an empty folder"
R="$T/restored"
CLIMBID_ENGINE_BIN="$BIN" "$HERE/restore.sh" -i "$T/key.txt" "$R" "$DATA" "$PHOTOS" >/dev/null
for db in annotations accounts reports suggestions; do
  [ -f "$R/$db.db" ] || fail "restore is missing $db.db"
done
[ -e "$R/databases" ] && fail "databases/ folder left behind"
[ -e "$R/pack.db" ] && fail "pack.db came back (it isn't backed up)"

echo "-- the server starts on the restored data, with the same annotations and people"
start "$R"
"$BIN" users --accounts-db "$R/accounts.db" list > "$T/users-after"
diff "$T/users-before" "$T/users-after" >/dev/null || fail "people differ after restore: $(diff "$T/users-before" "$T/users-after")"
"$BIN" annotations export "$R/annotations.db" "$T/export-after" >/dev/null
diff -r "$T/export-before" "$T/export-after" >/dev/null || fail "annotations differ after restore"
grep -q 'Birch Tree Crack' "$T"/export-after/*.json || fail "restored annotations lost their lines"
"$BIN" check "$R/annotations.db" >/dev/null || fail "restored annotations don't pass check"
stop

echo "-- a damaged database is caught by restore"
B="$T/broken"; mkdir -p "$B/databases"
echo "not sqlite" > "$B/databases/accounts.db"
tar -czf "$T/broken.tar.gz" -C "$B" databases
if CLIMBID_ENGINE_BIN="$BIN" "$HERE/restore.sh" "$T/restored-broken" "$T/broken.tar.gz" >/dev/null 2>&1; then
  fail "restored a database that isn't one"
fi

echo "restore drill passed"
