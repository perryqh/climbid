#!/usr/bin/env bash
# Once: lets the home box's nightly rock pieces job (.github/workflows/rock-pieces.yml)
# fetch reference photos from the Droplet and send their pieces back.
#   deploy/setup-batch-key.sh <droplet-ip>
# e.g. deploy/setup-batch-key.sh 104.236.16.201
#
# Makes a new random batch key, writes it to /etc/climbid-engine/batch-keys on the
# Droplet (read by `serve --batch-keys-file`), restarts the server, and stores the
# same key as the GitHub Actions secret ROCK_PIECES_KEY on perryqh/climbid. The
# key goes over SSH and gh stdin only: it is never printed or left on disk here.
# A batch key opens only /v1/batch/... (list photos, read a photo, store pieces);
# it can't identify, sign in or change lines.
#
# To revoke: delete /etc/climbid-engine/batch-keys on the Droplet and restart
# climbid-engine. Running this again replaces the key.
set -euo pipefail
HOST=${1:?droplet ip}
REPO=perryqh/climbid
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"
command -v gh >/dev/null || { echo "Needs gh, signed in." >&2; exit 1; }
KEY=$(openssl rand -hex 24)
printf '# home box batch jobs (rock pieces)\n%s\n' "$KEY" | $SSH '
  set -e
  f=/etc/climbid-engine/batch-keys
  cat > "$f.new"
  chown root:climbid-engine "$f.new"
  chmod 640 "$f.new"
  mv "$f.new" "$f"
  systemctl restart climbid-engine'
printf '%s' "$KEY" | gh secret set ROCK_PIECES_KEY -R "$REPO"
echo "Done. The rock pieces job runs nightly on the home box; start it now with:"
echo "  gh workflow run rock-pieces.yml -R $REPO"
