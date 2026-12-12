#!/usr/bin/env bash
# Tests deploy/references-remote.sh with the real server binary on a scratch
# data folder, systemctl and curl stubbed: an archive leaves no reference
# photos, moves the old pre-database files aside, restarts the server, and a
# restore puts it all back. Run by CI after the build; no root or network.
#   deploy/test_archive_references.sh <path-to-climbid-engine-binary>
set -euo pipefail
BIN=$(cd "$(dirname "${1:?path to the climbid-engine binary}")" && pwd)/$(basename "$1")
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

S="$T/srv"
mkdir -p "$T/stub" "$T/old" "$S"/{photos,captures/photos,kept/suggestions,kept/reports,annotations}
printf '#!/bin/sh\necho "$@" >> "%s/systemctl.log"\n' "$T" > "$T/stub/systemctl"
printf '#!/bin/sh\nexit 0\n' > "$T/stub/curl"
chmod +x "$T"/stub/*
echo '{}' > "$T/old/wall.json"
"$BIN" annotations import "$T/old" "$S/climbid.db" >/dev/null
echo jpeg > "$S/photos/wall.jpg"
echo jpeg > "$S/captures/photos/web_1_a.jpg"
echo jpeg > "$S/kept/identify_1.jpg"
echo jpeg > "$S/kept/suggestions/s1.jpg"
echo old > "$S/accounts.db"
echo '{}' > "$S/annotations/wall.json"

run() {
  PATH="$T/stub:$PATH" SYSTEMCTL=systemctl TEST_SRV="$S" TEST_BIN="$BIN" \
    bash "$HERE/references-remote.sh" "$@"
}

echo "-- archive"
out=$(run production archive poc 2>&1) || fail "archive failed: $out"
A="$S/archive/poc"
[ -f "$A/photos/wall.jpg" ] && [ -f "$A/captures/photos/web_1_a.jpg" ] || fail "photos not archived"
[ -f "$A/kept-suggestions/s1.jpg" ] || fail "suggestion photo not archived"
[ -f "$S/kept/identify_1.jpg" ] || fail "Identify's kept photo moved"
[ -z "$(ls -A "$S/photos")" ] || fail "photos folder not empty"
[ -f "$A/legacy/accounts.db" ] && [ -d "$A/legacy/annotations" ] || fail "old files not moved: $(ls "$A")"
[ ! -e "$S/accounts.db" ] && [ ! -e "$S/annotations" ] || fail "old files left behind"
[ "$(head -1 "$T/systemctl.log")" = "stop climbid-engine" ] || fail "server not stopped first"
[ "$(tail -1 "$T/systemctl.log")" = "start climbid-engine" ] || fail "server not started again"
echo "$out" | grep -q "sidecars: 1" || fail "no summary: $out"
"$BIN" annotations export "$S/climbid.db" "$T/after" >/dev/null
[ -z "$(find "$T/after" -name '*.json' -not -path '*/.desk/*')" ] || fail "lines left in the database"

echo "-- the same name again is refused before the server stops"
: > "$T/systemctl.log"
if run production archive poc >/dev/null 2>&1; then fail "archived twice into one name"; fi
[ ! -s "$T/systemctl.log" ] || fail "stopped the server for a refused archive"

echo "-- restore"
: > "$T/systemctl.log"
out=$(run production restore poc 2>&1) || fail "restore failed: $out"
[ -f "$S/photos/wall.jpg" ] && [ -f "$S/captures/photos/web_1_a.jpg" ] || fail "photos not back"
[ -f "$S/kept/suggestions/s1.jpg" ] || fail "suggestion photo not back"
"$BIN" annotations export "$S/climbid.db" "$T/back" >/dev/null
[ -f "$T/back/wall.json" ] || fail "lines not back"
[ "$(tail -1 "$T/systemctl.log")" = "start climbid-engine" ] || fail "server not started after restore"

echo "-- a failed command still starts the server"
: > "$T/systemctl.log"
if run production restore poc >/dev/null 2>&1; then fail "restored twice"; fi
[ "$(tail -1 "$T/systemctl.log")" = "start climbid-engine" ] || fail "server left stopped"

echo "-- bad names are refused"
if run production archive '../x' >/dev/null 2>&1; then fail "took ../x"; fi
echo "OK"
