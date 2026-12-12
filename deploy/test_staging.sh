#!/usr/bin/env bash
# Tests deploy/staging/refresh.sh (and box-refresh.sh, which it runs on the
# box) against a fake Droplet, Mac and box in a temp folder: ssh runs its
# command here, rsync copies locally, and sudo, systemctl, chown, curl and
# `climbid-engine backup-db` are stubs.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

REAL_RSYNC=$(command -v rsync) || fail "rsync is not installed"
export REAL_RSYNC T
S="$T/prod"          # the Droplet's /srv/climbid-engine
B="$T/box"           # the box's home folder
STAGING_SRV="$T/staging"
export STAGING_SRV
mkdir -p "$S/photos/files/photos" "$S/captures/photos" "$S/kept/suggestions" "$T/stub" "$T/tmp" "$B" \
  "$STAGING_SRV/photos" "$STAGING_SRV/captures" "$STAGING_SRV/kept" "$STAGING_SRV/cache"
echo '{}' > "$S/photos/inventory.json"; echo jpeg > "$S/photos/files/photos/a.jpg"
echo jpeg > "$S/captures/photos/web_1.jpg"
echo kept > "$S/kept/suggestions/s1.jpg"
echo "prod db v1" > "$S/climbid.db"
echo "pack v1" > "$S/pack.db"
# Staging's own state before the refresh: test photos and a log for the old db.
echo test > "$STAGING_SRV/captures/web_test.jpg"
echo "staging db" > "$STAGING_SRV/climbid.db"; echo wal > "$STAGING_SRV/climbid.db-wal"
echo features > "$STAGING_SRV/cache/a.bin"

# ssh [opts] host command: runs the command here, in the box's home folder.
# With -t the command gets a terminal, so sudo may ask for a password; not
# when it reads a script on stdin ("bash -s"), as then stdin isn't the terminal.
cat > "$T/stub/ssh" <<'STUB'
#!/usr/bin/env bash
tty=
for a; do [ "$a" = -t ] && tty=1; done
for last; do :; done
case "$last" in *"bash -s"*) tty= ;; esac
if [ -n "$tty" ]; then export NO_TTY_OK=1; else unset NO_TTY_OK; fi
cd "$T/box" && HOME="$T/box" bash -c "$last"
STUB
# rsync: drop "host:" prefixes; the box's paths are relative to its home.
cat > "$T/stub/rsync" <<'STUB'
#!/usr/bin/env bash
args=()
for a; do
  case "$a" in
    root@*:*) args+=("${a#root@*:}") ;;
    *@box:*) args+=("$T/box/${a#*@box:}") ;;
    *) args+=("$a") ;;
  esac
done
exec "$REAL_RSYNC" "${args[@]}"
STUB
# scp: copies locally; the box's paths are relative to its home.
cat > "$T/stub/scp" <<'STUB'
#!/usr/bin/env bash
args=()
for a; do
  case "$a" in
    -q) ;;
    *@box:*) args+=("$T/box/${a#*@box:}") ;;
    *) args+=("$a") ;;
  esac
done
exec cp "${args[@]}"
STUB
# sudo: needs a terminal to ask for the password, as the real one does.
printf '#!/bin/sh\n[ -t 0 ] || [ -n "$NO_TTY_OK" ] || { echo "sudo: A terminal is required to authenticate" >&2; exit 1; }\nexec "$@"\n' > "$T/stub/sudo"
printf '#!/bin/sh\necho "$@" >> "$T/systemctl.log"\n' > "$T/stub/systemctl"
printf '#!/bin/sh\nexit 0\n' > "$T/stub/chown"
printf '#!/bin/sh\n[ -e "$T/down" ] && exit 7\nexit 0\n' > "$T/stub/curl"
printf '#!/bin/sh\n[ "$1" = backup-db ] || exit 2\ncp "$2" "$3"\n' > "$T/stub/engine"
chmod +x "$T"/stub/*
mkdir -p "$T/deploy/staging"
sed -e "s#^SRV=.*#SRV=$S#" -e "s#/usr/local/bin/climbid-engine#$T/stub/engine#" \
    -e "s#mktemp -u /tmp/#mktemp -u $T/tmp/#" "$HERE/pull.sh" > "$T/deploy/pull.sh"
sed -e "s#^SRV=.*#SRV=$S#" "$HERE/staging/refresh.sh" > "$T/deploy/staging/refresh.sh"
# box-refresh.sh goes over ssh's stdin with STAGING_SRV from the environment.
cp "$HERE/staging/box-refresh.sh" "$T/deploy/staging/"
chmod +x "$T/deploy/pull.sh" "$T/deploy/staging/refresh.sh"
run() { PATH="$T/stub:$PATH" CLIMBID_STAGING_CACHE="$T/mac-cache" bash "$T/deploy/staging/refresh.sh" 1.2.3.4 perry@box; }

echo "-- copies production's data into staging and restarts it"
run >/dev/null
[ "$(cat "$STAGING_SRV/climbid.db")" = "prod db v1" ] || fail "database not swapped in"
[ -e "$STAGING_SRV/climbid.db-wal" ] && fail "the old database's log stayed"
[ "$(cat "$STAGING_SRV/pack.db")" = "pack v1" ] || fail "pack not copied"
[ -f "$STAGING_SRV/photos/files/photos/a.jpg" ] || fail "photos not copied"
[ -f "$STAGING_SRV/captures/photos/web_1.jpg" ] || fail "captures not copied"
[ -f "$STAGING_SRV/kept/suggestions/s1.jpg" ] || fail "kept photos not copied"
[ -e "$STAGING_SRV/captures/web_test.jpg" ] && fail "a staging test photo survived the refresh"
[ -f "$STAGING_SRV/cache/a.bin" ] || fail "the feature cache was dropped"
[ "$(cat "$T/systemctl.log")" = "$(printf 'stop climbid-staging\nstart climbid-staging')" ] || fail "not stopped then started: $(cat "$T/systemctl.log")"
[ "$(stat -c %a "$T/mac-cache")" = 700 ] || fail "the Mac's copy is readable by others"

echo "-- a second refresh brings in what changed"
sleep 1 # rsync compares size and time: a real refresh is minutes later
echo "prod db v2" > "$S/climbid.db"; echo jpeg > "$S/captures/photos/web_2.jpg"
: > "$T/systemctl.log"
run >/dev/null
[ "$(cat "$STAGING_SRV/climbid.db")" = "prod db v2" ] || fail "second refresh's database"
[ -f "$STAGING_SRV/captures/photos/web_2.jpg" ] || fail "second refresh's capture"
[ -e "$B/climbid-staging-incoming/climbid.db.prev" ] && fail "the Mac's old copy went to the box"
[ -e "$B/climbid-staging-incoming.sh" ] && fail "the swap script was left on the box"

echo "-- a missing database on the box changes nothing there"
: > "$T/systemctl.log"
rm "$B/climbid-staging-incoming/pack.db"
if PATH="$T/stub:$PATH" bash "$T/deploy/staging/box-refresh.sh" "$B/climbid-staging-incoming" 2>/dev/null; then
  fail "swapped in without a pack"
fi
[ -s "$T/systemctl.log" ] && fail "staging was stopped for nothing"
[ "$(cat "$STAGING_SRV/climbid.db")" = "prod db v2" ] || fail "data changed after a refusal"

echo "-- says so when staging doesn't come back"
cp "$S/pack.db" "$B/climbid-staging-incoming/pack.db"
touch "$T/down"
sed -i 's/seq 1 90/seq 1 2/; s/sleep 2/sleep 0/' "$T/deploy/staging/box-refresh.sh"
if PATH="$T/stub:$PATH" bash "$T/deploy/staging/box-refresh.sh" "$B/climbid-staging-incoming" 2>/dev/null; then
  fail "passed with staging down"
fi

echo "-- box-autoupdate.sh follows main's builds"
A="$T/auto"; R="$A/release"
mkdir -p "$A/stub" "$R" "$A/srv" "$A/state"
export A
# curl: release URLs read $A/release; health is fine unless the installed
# binary is a broken build or $A/down exists.
cat > "$A/stub/curl" <<'STUB'
#!/usr/bin/env bash
out=; url=
while [ $# -gt 0 ]; do
  case "$1" in -o) out=$2; shift ;; --max-time) shift ;; -*) ;; *) url=$1 ;; esac
  shift
done
case "$url" in
  */v1/health) [ -e "$A/down" ] && exit 7; grep -q "^# broken" "$A/bin" && exit 7; exit 0 ;;
  https://release.test/*) f="$A/release/${url#https://release.test/}"; [ -f "$f" ] || exit 22
    if [ -n "$out" ]; then cp "$f" "$out"; else cat "$f"; fi ;;
  *) exit 6 ;;
esac
STUB
# systemctl: a broken build migrates the database when it starts.
cat > "$A/stub/systemctl" <<'STUB'
#!/bin/sh
echo "$@" >> "$A/systemctl.log"
[ "$1" = start ] && grep -q "^# broken" "$A/bin" && echo "db migrated" > "$A/srv/climbid.db"
exit 0
STUB
printf '#!/bin/sh\nexit 0\n' > "$A/stub/journalctl"
# runuser -u USER -- CMD...: record the user, run CMD as us.
cat > "$A/stub/runuser" <<'STUB'
#!/bin/sh
echo "$2" >> "$A/runuser.log"
shift 3
exec "$@"
STUB
chmod +x "$A"/stub/*
# A build is a script, plus its name: backup-db copies the database, serve
# (the private check run) waits to be stopped, and identify-check passes
# unless the build "misidentifies". A broken build migrates the database.
build() {
  cat > "$R/climbid-engine-x86_64-linux" <<BUILD
#!/bin/sh
# $1
case "\$1" in
  backup-db) cp "\$2" "\$3" ;;
  serve) echo "\$*" >> "\$A/serve.log"; echo "key=\$CLIMBID_ENGINE_API_KEYS" >> "\$A/serve.log"
    grep -q "^# broken" "\$0" && echo "db migrated" > "\$A/srv/climbid.db"
    exec sleep 30 ;;
  identify-check) echo "\$*" >> "\$A/check.log"; grep -q "^# misidentifies" "\$0" && exit 1 ;;
esac
exit 0
BUILD
  chmod +x "$R/climbid-engine-x86_64-linux"
  (cd "$R" && sha256sum climbid-engine-x86_64-linux > climbid-engine-x86_64-linux.sha256)
}
auto() {
  PATH="$A/stub:$PATH" STAGING_RELEASE=https://release.test STAGING_BIN="$A/bin" \
    STAGING_SRV="$A/srv" STAGING_STATE="$A/state" STAGING_HEALTH_TRIES=2 \
    bash "$HERE/staging/box-autoupdate.sh"
}
build v1; cp "$R/climbid-engine-x86_64-linux" "$A/bin"
echo "db v1" > "$A/srv/climbid.db"

: > "$A/systemctl.log"
auto >/dev/null || fail "update with nothing new failed"
[ -s "$A/systemctl.log" ] && fail "restarted with nothing new"

build v2
auto >/dev/null || fail "a new build wasn't installed"
grep -q v2 "$A/bin" || fail "still on the old build"
grep -q -- "--port 8092" "$A/serve.log" || fail "the check run wasn't on the private port: $(cat "$A/serve.log")"
grep -q -- "--staging" "$A/serve.log" || fail "the check run isn't a staging server"
grep -q '^key=.' "$A/serve.log" || fail "the check run had no API key"
[ "$(cat "$A/runuser.log")" = climbid-staging ] || fail "the check run wasn't the service's user: $(cat "$A/runuser.log")"
grep -q -- "--url http://127.0.0.1:8092" "$A/check.log" || fail "identify-check didn't ask the check run: $(cat "$A/check.log")"
grep -q -- "--photos $A/srv/photos" "$A/check.log" || fail "identify-check didn't use staging's photos"
key=$(grep -o -- '--api-key-file [^ ]*' "$A/check.log" | cut -d' ' -f2)
[ -e "$key" ] && fail "the throwaway key outlived the run"
pgrep -f "sleep 30" >/dev/null && pgrep -af "sleep 30" | grep -q "$A" && fail "the check run was left running"
[ "$(cat "$A/systemctl.log")" = "$(printf 'stop climbid-staging\nstart climbid-staging')" ] || fail "not stopped then started: $(cat "$A/systemctl.log")"
[ "$(cat "$A/state/climbid.db")" = "db v1" ] || fail "database not snapshotted before the new build"

echo "-- an unhealthy build is rolled back and skipped"
build broken-v3
if auto >/dev/null 2>&1; then fail "an unhealthy build passed"; fi
grep -q v2 "$A/bin" || fail "the previous build wasn't put back"
[ "$(cat "$A/srv/climbid.db")" = "db v1" ] || fail "database not put back"
: > "$A/systemctl.log"
auto >/dev/null 2>&1 || fail "a skipped build should be a quiet no-op"
[ -s "$A/systemctl.log" ] && fail "retried a build that failed"
build v4
auto >/dev/null || fail "the build after a broken one wasn't installed"
grep -q v4 "$A/bin" || fail "not on the newest build"

echo "-- a build that misidentifies staging's photos is rolled back before staging serves it"
build misidentifies-v6
: > "$A/systemctl.log"; echo "db v4" > "$A/srv/climbid.db"
if auto >/dev/null 2>&1; then fail "a build that misidentified passed"; fi
grep -q v4 "$A/bin" || fail "the previous build wasn't put back after a miss"
[ "$(cat "$A/srv/climbid.db")" = "db v4" ] || fail "database not put back after a miss"
[ "$(head -n1 "$A/systemctl.log")" = "stop climbid-staging" ] || fail "not stopped first"
[ "$(grep -c '^start' "$A/systemctl.log")" = 1 ] || fail "the missing build was started for everyone: $(cat "$A/systemctl.log")"
: > "$A/systemctl.log"
auto >/dev/null 2>&1 || fail "a build that missed should be skipped quietly"
[ -s "$A/systemctl.log" ] && fail "retried a build that missed"

echo "-- a release that can't be reached or doesn't match changes nothing"
rm "$R/climbid-engine-x86_64-linux.sha256"
: > "$A/systemctl.log"
auto >/dev/null 2>&1 || fail "an unreachable release should wait for the next run"
build v5; echo tampered >> "$R/climbid-engine-x86_64-linux"
auto >/dev/null 2>&1 || true
grep -q v4 "$A/bin" || fail "installed a download that didn't match its checksum"
[ -s "$A/systemctl.log" ] && fail "restarted for a bad download"

echo "-- box-eval.sh measures the gold set every night"
E="$T/eval"; mkdir -p "$E/stub" "$E/srv/cache" "$E/out"
export E
echo "live db" > "$E/srv/climbid.db"; echo feat > "$E/srv/cache/f1"
cat > "$E/stub/curl" <<'STUB'
#!/bin/sh
[ -e "$E/down" ] && exit 7
echo '{"status":"ok","commit":"abc123def456"}'
STUB
cat > "$E/stub/runuser" <<'STUB'
#!/bin/sh
echo "$2" >> "$E/runuser.log"
shift 3
exec "$@"
STUB
# The build: serve waits to be stopped; identify-check prints $E/answer.
cat > "$E/bin" <<'BUILD'
#!/bin/sh
case "$1" in
  backup-db) cp "$2" "$3" ;;
  serve) echo "$*" > "$E/serve.log"; echo "key=$CLIMBID_ENGINE_API_KEYS" >> "$E/serve.log"
    exec sleep 30 ;;
  identify-check) echo "$*" > "$E/check.log"; [ -e "$E/broken" ] && exit 2; cat "$E/answer" ;;
esac
BUILD
chmod +x "$E"/stub/* "$E/bin"
night() {
  PATH="$E/stub:$PATH" STAGING_BIN="$E/bin" STAGING_SRV="$E/srv" STAGING_EVAL_DIR="$E/out" \
    STAGING_USER="$(id -un)" STAGING_HEALTH_TRIES=2 bash "$HERE/staging/box-eval.sh"
}
printf 'ok   gold g1 (5 ms)\nMISS gold g2: no match (5 ms)\n0 of 0 reference photos matched their own wall; gold set: 1 of 2 matched\n' > "$E/answer"
said=$(night 2>&1) || fail "first night failed: $said"
echo "$said" | grep -q "Gold set: 1 of 2 matched." || fail "no score: $said"
report="$E/out/$(date +%F).txt"
[ "$(head -n1 "$report")" = "build abc123def456" ] || fail "report doesn't start with the build: $(head -n1 "$report")"
grep -q "MISS gold g2" "$report" || fail "report lost the misses"
grep -q -- "--references 0 --gold 100000" "$E/check.log" || fail "not a gold-only run: $(cat "$E/check.log")"
grep -q -- "--port 8093" "$E/serve.log" || fail "eval run not on its own port"
grep -q '^key=.' "$E/serve.log" || fail "eval run had no key"
grep -q -- "--db $E/srv/climbid.db" "$E/serve.log" && fail "eval run used the live database"
[ "$(cat "$E/srv/climbid.db")" = "live db" ] || fail "live database changed"
pgrep -af "sleep 30" | grep -q . && pgrep -af "sleep 30" | grep -q "$E" && fail "eval server left running"

echo "-- a night that matches a smaller share than the last fails"
mv "$report" "$E/out/2000-01-01.txt"
printf 'MISS gold g1: no match (5 ms)\nMISS gold g2: no match (5 ms)\ngold set: 0 of 2 matched\n' > "$E/answer"
if night >/dev/null 2>&1; then fail "a drop in the gold set passed"; fi
said=$(night 2>&1 || true)
echo "$said" | grep -q "last time 1 of 2, 2000-01-01" || fail "doesn't compare with last time: $said"
printf 'ok   gold g1 (5 ms)\nok   gold g2 (5 ms)\nok   gold g3 (5 ms)\ngold set: 3 of 3 matched\n' > "$E/answer"
rm "$E/out/$(date +%F).txt"
night >/dev/null 2>&1 || fail "a better night failed"

echo "-- no gold photos yet, a broken check, and a server that won't start"
rm -f "$E"/out/*.txt
echo "No photos with lines yet: nothing to check." > "$E/answer"
night 2>&1 | grep -q "No gold photos yet" || fail "empty gold set not said"
touch "$E/broken"
if night >/dev/null 2>&1; then fail "a check that crashed passed"; fi
rm "$E/broken"; touch "$E/down"
if night >/dev/null 2>&1; then fail "passed with the eval server down"; fi
rm "$E/down"
for d in 01 02 03 04 05 06 07 08 09 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31; do
  echo "gold set: 1 of 1 matched" > "$E/out/2001-01-$d.txt"; echo "gold set: 1 of 1 matched" > "$E/out/2001-02-$d.txt"
done
printf 'ok   gold g1 (5 ms)\ngold set: 1 of 1 matched\n' > "$E/answer"
night >/dev/null 2>&1 || fail "night with history failed"
[ "$(ls "$E"/out/*.txt | wc -l)" = 60 ] || fail "keeps $(ls "$E"/out/*.txt | wc -l) reports, not 60"
[ -e "$E/out/2001-01-01.txt" ] && fail "the oldest report wasn't dropped"

echo "all staging tests passed"
