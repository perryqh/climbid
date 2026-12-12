#!/usr/bin/env bash
# Runs on the server, as root, for archive-references.sh: stops the server,
# runs `references archive` (or `restore`) on its data, and starts it again.
#   references-remote.sh production|staging archive|restore <name>
# The archive goes to <data>/archive/<name>. On production, an archive also
# moves the files from before the one database (the old annotations folder and
# the five separate .db files) into <name>/legacy, so nothing can bring the old
# lines back. The server is started again however this ends.
set -euo pipefail
TARGET=${1:?production or staging}
ACTION=${2:?archive or restore}
NAME=${3:?archive name}
SYSTEMCTL=${SYSTEMCTL:-systemctl}
case "$TARGET" in
  production) SRV=/srv/climbid-engine; UNIT=climbid-engine; BIN=/usr/local/bin/climbid-engine; PORT=8080 ;;
  staging) SRV=/srv/climbid-staging; UNIT=climbid-staging; BIN=/usr/local/bin/climbid-staging; PORT=8091 ;;
  *) echo "unknown target $TARGET" >&2; exit 2 ;;
esac
SRV=${TEST_SRV:-$SRV}
BIN=${TEST_BIN:-$BIN}
case "$NAME" in
  *[!A-Za-z0-9._-]*|.*|"") echo "archive name: letters, digits, . _ - only" >&2; exit 2 ;;
esac
ARCH="$SRV/archive/$NAME"
"$BIN" references --help >/dev/null 2>&1 \
  || { echo "$BIN has no references command yet: deploy main first" >&2; exit 1; }
case "$ACTION" in
  archive) [ ! -e "$ARCH" ] || { echo "$ARCH already exists" >&2; exit 1; } ;;
  restore) [ -d "$ARCH" ] || { echo "no archive at $ARCH" >&2; exit 1; } ;;
  *) echo "unknown action $ACTION" >&2; exit 2 ;;
esac

OWNER=$(stat -c %U:%G "$SRV/climbid.db")
started=
start() {
  [ -z "$started" ] || return 0
  started=1
  # The command ran as root: give the database's log files back to the server.
  for f in "$SRV/climbid.db-wal" "$SRV/climbid.db-shm"; do
    [ ! -e "$f" ] || chown "$OWNER" "$f"
  done
  "$SYSTEMCTL" start "$UNIT"
  for _ in $(seq 60); do
    curl -fsS -o /dev/null "http://127.0.0.1:$PORT/v1/health" && { echo "$UNIT is back up."; return 0; }
    sleep 2
  done
  echo "$UNIT did not come back: journalctl -u $UNIT -n 50" >&2
  return 1
}
trap start EXIT

echo "Stopping $UNIT..."
"$SYSTEMCTL" stop "$UNIT"
mkdir -p "$SRV/archive"
chmod 700 "$SRV/archive"
if [ "$ACTION" = archive ]; then
  "$BIN" references archive --db "$SRV/climbid.db" --photos "$SRV/photos" \
    --captures "$SRV/captures" --keep-dir "$SRV/kept" --to "$ARCH"
  if [ "$TARGET" = production ]; then
    old=()
    for f in "$SRV/annotations" "$SRV"/{accounts,annotations,suggestions,reports,metrics}.db{,-wal,-shm}; do
      [ ! -e "$f" ] || old+=("$f")
    done
    if [ ${#old[@]} -gt 0 ]; then
      mkdir -p "$ARCH/legacy"
      mv "${old[@]}" "$ARCH/legacy/"
      echo "Moved ${#old[@]} files from before the one database into $ARCH/legacy."
    fi
  fi
  du -sh "$ARCH" | sed 's/^/Archive size: /'
else
  "$BIN" references restore --db "$SRV/climbid.db" --from "$ARCH"
fi
start
