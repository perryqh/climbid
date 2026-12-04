#!/usr/bin/env bash
# Tests deploy/pull.sh against a fake Droplet in a temp folder: ssh runs its
# command here, rsync copies locally, and `climbid-engine backup-db` is a stub.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

REAL_RSYNC=$(command -v rsync) || fail "rsync is not installed"
export REAL_RSYNC
S="$T/srv"
mkdir -p "$S/photos/files/photos" "$S/captures/photos" "$T/stub" "$T/tmp"
echo '{}' > "$S/photos/inventory.json"; echo jpeg > "$S/photos/files/photos/a.jpg"
echo jpeg > "$S/captures/photos/web_1.jpg"
echo "server v2" > "$S/annotations.db"

cat > "$T/stub/ssh" <<'EOF'
#!/usr/bin/env bash
for last; do :; done
bash -c "$last"
EOF
cat > "$T/stub/rsync" <<'EOF'
#!/usr/bin/env bash
args=()
for a; do args+=("${a#root@*:}"); done
exec "$REAL_RSYNC" "${args[@]}"
EOF
printf '#!/bin/sh\n[ "$1" = backup-db ] || exit 2\n[ ! -e "$3" ] || exit 1\ncp "$2" "$3"\n' > "$T/stub/engine"
chmod +x "$T"/stub/*
sed -e "s#^SRV=.*#SRV=$S#" -e "s#/usr/local/bin/climbid-engine#$T/stub/engine#" \
    -e "s#mktemp -u /tmp/#mktemp -u $T/tmp/#" "$HERE/pull.sh" > "$T/pull.sh"
run() { PATH="$T/stub:$PATH" bash "$T/pull.sh" 1.2.3.4 "$T/mac/field/server" "$@"; }

echo "-- pulls photos, captures and a snapshot of the database"
mkdir -p "$T/mac"
echo "local v1" > "$T/mac/annotations.db"; echo "local wal" > "$T/mac/annotations.db-wal"
run "$T/mac/annotations.db" >/dev/null
[ -f "$T/mac/field/server/files/photos/a.jpg" ] || fail "photos not pulled"
[ -f "$T/mac/field/captures/photos/web_1.jpg" ] || fail "captures not pulled"
[ "$(cat "$T/mac/annotations.db")" = "server v2" ] || fail "database not pulled"
[ "$(cat "$T/mac/annotations.db.prev")" = "local v1" ] || fail "the old copy wasn't kept"
[ "$(cat "$T/mac/annotations.db.prev-wal")" = "local wal" ] || fail "the old copy lost its log"
[ -e "$T/mac/annotations.db-wal" ] && fail "a stale log sits beside the new copy"
[ -z "$(ls -A "$T/tmp")" ] || fail "the snapshot was left on the Droplet"
[ -e "$T/mac/annotations.db.tmp" ] && fail "temp file left behind"

echo "-- a second pull replaces the copy again"
echo "server v3" > "$S/annotations.db"
run "$T/mac/annotations.db" >/dev/null
[ "$(cat "$T/mac/annotations.db")" = "server v3" ] || fail "second pull"
[ "$(cat "$T/mac/annotations.db.prev")" = "server v2" ] || fail "second pull's .prev"
[ -e "$T/mac/annotations.db.prev-wal" ] && fail "an old log was kept with the wrong copy"

echo "-- refuses a folder or a path that isn't a .db"
mkdir -p "$T/mac/old.db"
if run "$T/mac/old.db" 2>/dev/null; then fail "pulled over a folder"; fi
if run "$T/mac/annotations" 2>/dev/null; then fail "took a path that isn't a .db"; fi

echo "-- a failed snapshot changes nothing here"
rm "$S/annotations.db"
if run "$T/mac/annotations.db" 2>/dev/null; then fail "pull passed without a database"; fi
[ "$(cat "$T/mac/annotations.db")" = "server v3" ] || fail "local copy changed after a failure"

echo "all pull tests passed"
