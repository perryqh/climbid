#!/usr/bin/env bash
# Puts main's latest server build on the staging box and restarts it. Run from
# the Mac (needs `gh` signed in):
#   deploy/staging/update.sh <user@box>
# Fetches the same binary deploy.sh ships to the Droplet, so staging runs what
# production will once it deploys. Asks for your sudo password on the box.
# The box does this by itself within 5 minutes of a build (box-autoupdate.sh);
# this is for right now, or for a build the box skipped as unhealthy.
set -euo pipefail
BOX=${1:?user@box, e.g. <user@box>}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
echo "Fetching main's server build..."
gh release download server-latest -R perryqh/climbid -D "$TMP" \
  -p climbid-engine-x86_64-linux -p climbid-engine-x86_64-linux.sha256
(cd "$TMP" && { sha256sum -c climbid-engine-x86_64-linux.sha256 2>/dev/null || shasum -a 256 -c climbid-engine-x86_64-linux.sha256; })
REMOTE=$(ssh "$BOX" mktemp -d)
scp -q "$TMP/climbid-engine-x86_64-linux" "$BOX:$REMOTE/climbid-staging"
ssh -t "$BOX" "sudo install -m 755 $REMOTE/climbid-staging /usr/local/bin/climbid-staging \
  && rm -rf $REMOTE && sudo systemctl restart climbid-staging \
  && for i in \$(seq 1 60); do curl -fsS -o /dev/null http://127.0.0.1:8091/v1/health && exit 0; sleep 2; done; \
  echo 'staging did not come up: sudo journalctl -u climbid-staging -n 50' >&2; exit 1"
echo "Staging updated and healthy."
