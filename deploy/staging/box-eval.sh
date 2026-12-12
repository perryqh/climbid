#!/usr/bin/env bash
# Runs on the staging box as root, nightly, from climbid-staging-eval.timer
# (installed by setup.sh): how many gold-set photos staging's build identifies.
#
# Gold photos are the ones with role Test: drawn like references but held out
# of matching, so each is a real "would this photo be recognised?" question.
# The running build is started a second time on a private port (8093) over a
# snapshot of staging's database and a copy of its feature cache, with a
# throwaway API key, and `climbid-engine identify-check` sends it every gold
# photo. Nothing leaves the box and the live service isn't touched.
#
# The report goes to /var/lib/climbid-staging-eval/<date>.txt (the last 60 are
# kept), with the build's commit first. It exits 1 (so the unit shows failed
# in `systemctl --failed`) when the check couldn't run or a smaller share of
# the gold set matched than last time.
set -euo pipefail
umask 022
BIN=${STAGING_BIN:-/usr/local/bin/climbid-staging}
SRV=${STAGING_SRV:-/srv/climbid-staging}
OUT=${STAGING_EVAL_DIR:-/var/lib/climbid-staging-eval}
PORT=${STAGING_EVAL_PORT:-8093}
RUN_AS=${STAGING_USER:-climbid-staging}
TRIES=${STAGING_HEALTH_TRIES:-60}
mkdir -p "$OUT"
exec 9>"$OUT/lock"
flock -n 9 || { echo "another eval is running"; exit 0; }

W=$(mktemp -d)
pid=
cleanup() {
  [ -n "$pid" ] && { kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; }
  rm -rf "$W"
}
trap cleanup EXIT
"$BIN" backup-db "$SRV/climbid.db" "$W/climbid.db" >/dev/null
mkdir -p "$W/kept"
cp -a "$SRV/cache" "$W/cache" 2>/dev/null || mkdir -p "$W/cache"
chown -R "$RUN_AS" "$W"
(umask 077 && head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$W/key")
chown root "$W/key" 2>/dev/null || true

runuser -u "$RUN_AS" -- env CLIMBID_ENGINE_API_KEYS="$(cat "$W/key")" "$BIN" serve \
  --staging --photos "$SRV/photos" --db "$W/climbid.db" --cache "$W/cache" \
  --keep-dir "$W/kept" --captures "$SRV/captures" --pack "$SRV/pack.db" \
  --no-pack-updates --no-digest --max-inflight 1 \
  --host 127.0.0.1 --port "$PORT" &
pid=$!
health=
for _ in $(seq "$TRIES"); do
  health=$(curl -fsS --max-time 5 "http://127.0.0.1:$PORT/v1/health") && break
  health=
  sleep 2
done
[ -n "$health" ] || { echo "the eval run didn't come up on port $PORT" >&2; exit 1; }

TODAY="$OUT/$(date +%F).txt"
LAST=$(ls "$OUT"/*.txt 2>/dev/null | grep -v "^$TODAY$" | sort | tail -n1 || true)
commit=$(printf '%s' "$health" | grep -o '"commit":"[^"]*"' | cut -d'"' -f4 || true)
{
  echo "build ${commit:-unknown}"
  "$BIN" identify-check --url "http://127.0.0.1:$PORT" --db "$W/climbid.db" \
    --photos "$SRV/photos" --captures "$SRV/captures" --api-key-file "$W/key" \
    --references 0 --gold 100000
} > "$TODAY.new" || { cat "$TODAY.new" >&2; rm -f "$TODAY.new"; echo "identify-check failed" >&2; exit 1; }
mv "$TODAY.new" "$TODAY"
ls "$OUT"/*.txt | sort | head -n -60 | xargs -r rm -f

# "gold set: X of Y matched" -> "X Y"
score() { grep -o 'gold set: [0-9]* of [0-9]*' "$1" | awk '{print $3, $5}'; }
read -r got of < <(score "$TODAY") || { echo "No gold photos yet."; exit 0; }
grep -E '^(MISS|ok) ' "$TODAY" || true
if [ -z "$LAST" ] || ! read -r was wof < <(score "$LAST"); then
  echo "Gold set: $got of $of matched."
  exit 0
fi
echo "Gold set: $got of $of matched (last time $was of $wof, $(basename "$LAST" .txt))."
# A smaller share than last time: got/of < was/wof.
if [ "$of" -gt 0 ] && [ "$wof" -gt 0 ] && [ $((got * wof)) -lt $((was * of)) ]; then
  echo "Fewer gold photos matched than last time." >&2
  exit 1
fi
