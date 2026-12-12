#!/usr/bin/env bash
# The soft staging gate, run by the server workflow after it publishes a build
# and before it deploys that build to the Droplet:
#   deploy/wait-for-staging.sh <commit> [staging url]
# The staging box installs each published build within about 5 minutes
# (staging/box-autoupdate.sh) on a full copy of the real data. This waits for
# staging's /v1/health to report <commit>:
# - it does: the build started on real data and identified staging's own real
#   photos (box-autoupdate.sh checks that before serving it); exit 0, deploy.
# - staging answers but never reports it: the box put the build back as
#   unhealthy; exit 1, so production keeps the version it has.
# - staging never answers (home box or its internet down): warn and exit 0, so
#   a home outage can't hold up production, which still checks its own health
#   and rolls back by itself.
set -euo pipefail
COMMIT=${1:?commit}
URL=${2:-https://staging.climbid.app}
WAIT=${STAGING_WAIT_S:-720}
EVERY=${STAGING_POLL_S:-15}
want="\"commit\":\"${COMMIT:0:12}\""
seen=
end=$((SECONDS + WAIT))
while :; do
  got=$(curl -sf --max-time 10 "$URL/v1/health" || true)
  case "$got" in
    *"$want"*) echo "Staging runs ${COMMIT:0:12} and is healthy."; exit 0 ;;
    *'"commit"'*) seen=1 ;;
  esac
  [ "$SECONDS" -lt "$end" ] || break
  sleep "$EVERY"
done
if [ -n "$seen" ]; then
  echo "::error::Staging is up but didn't take ${COMMIT:0:12}: the build wasn't healthy there, so production keeps its version. On the staging box: sudo journalctl -u climbid-staging-update -n 50 (last answer: $got)"
  exit 1
fi
echo "::warning::Staging didn't answer at $URL/v1/health; deploying without the staging check."
exit 0
