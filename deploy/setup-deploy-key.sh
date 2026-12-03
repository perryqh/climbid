#!/usr/bin/env bash
# Once: lets the `server` workflow deploy every merge to main by itself.
#   deploy/setup-deploy-key.sh <droplet-ip> [domain]
# e.g. deploy/setup-deploy-key.sh 104.236.16.201 api.climbid.app
#
# Makes a new SSH key just for deploys and adds it to the Droplet's root account
# restricted to one command, /usr/local/sbin/climbid-engine-update (no shell, no
# forwarding). Stores the private key, the Droplet's host key and its address as
# GitHub Actions secrets on perryqh/climbid-engine, then deletes the local copy.
# Run deploy/deploy.sh at least once first. Needs ssh as root and `gh` signed in.
#
# To revoke: delete the line marked climbid-engine-deploy from
# /root/.ssh/authorized_keys on the Droplet. Running this again replaces the key.
set -euo pipefail
HOST=${1:?droplet ip}
DOMAIN=${2:-api.climbid.app}
REPO=perryqh/climbid-engine
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"

$SSH test -x /usr/local/sbin/climbid-engine-update \
  || { echo "Run deploy/deploy.sh $HOST $DOMAIN first." >&2; exit 1; }

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
ssh-keygen -q -t ed25519 -N '' -C climbid-engine-deploy -f "$TMP/key"

LINE="restrict,command=\"/usr/local/sbin/climbid-engine-update\" $(cat "$TMP/key.pub")"
echo "$LINE" | $SSH 'f=/root/.ssh/authorized_keys; touch $f; grep -v "climbid-engine-deploy$" $f > $f.new || true; cat >> $f.new; chmod 600 $f.new; mv $f.new $f'

ssh-keyscan -t ed25519 "$HOST" 2>/dev/null > "$TMP/known_hosts"
[ -s "$TMP/known_hosts" ] || { echo "Couldn't read the Droplet's host key." >&2; exit 1; }

gh secret set DEPLOY_SSH_KEY -R "$REPO" < "$TMP/key"
gh secret set DEPLOY_KNOWN_HOSTS -R "$REPO" < "$TMP/known_hosts"
gh secret set DEPLOY_HOST -R "$REPO" --body "$HOST"
gh secret set DEPLOY_DOMAIN -R "$REPO" --body "$DOMAIN"
echo "Done. The next merge to main deploys to $HOST by itself."
