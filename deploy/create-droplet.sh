#!/usr/bin/env bash
# Creates the identify server Droplet. Run once, on a machine with doctl signed in.
#   deploy/create-droplet.sh [name]
# Prints the Droplet's IPv4 address; point the API's DNS A record at it.
set -euo pipefail
cd "$(dirname "$0")"

NAME=${1:-climbid-api}
REGION=${REGION:-nyc3}
SIZE=${SIZE:-s-1vcpu-1gb}
IMAGE=ubuntu-24-04-x64

if doctl compute droplet list --format Name --no-header | grep -qx "$NAME"; then
  echo "A Droplet named $NAME already exists:" >&2
  doctl compute droplet list --format Name,PublicIPv4,Status | grep -E "^Name|^$NAME " >&2
  exit 1
fi

# Every SSH key on the account may log in. This machine's key is added to the
# account first if it isn't there, so deploy.sh can log in from here.
PUB=$(ls ~/.ssh/id_ed25519.pub ~/.ssh/id_rsa.pub 2>/dev/null | head -1)
[ -n "$PUB" ] || { echo "No SSH key in ~/.ssh; run ssh-keygen -t ed25519 first." >&2; exit 1; }
FP=$(ssh-keygen -E md5 -lf "$PUB" | awk '{print $2}' | sed 's/^MD5://')
if ! doctl compute ssh-key list --format FingerPrint --no-header | grep -qx "$FP"; then
  doctl compute ssh-key import "$(hostname -s)" --public-key-file "$PUB" >/dev/null
fi
KEYS=$(doctl compute ssh-key list --format ID --no-header | paste -sd, -)

# Keep it in a "climbid" project, made here unless one exists.
PROJECT=$(doctl projects list --format ID,Name --no-header | awk '$2 == "climbid" {print $1; exit}')
if [ -z "$PROJECT" ]; then
  PROJECT=$(doctl projects create --name climbid --purpose "Service or API" \
    --description "Climb ID identify API" --environment Production --format ID --no-header)
fi

doctl compute droplet create "$NAME" \
  --project-id "$PROJECT" \
  --region "$REGION" --size "$SIZE" --image "$IMAGE" \
  --ssh-keys "$KEYS" --user-data-file cloud-init.yaml \
  --enable-monitoring --tag-name climbid --wait \
  --format Name,PublicIPv4,Region,SizeSlug,Status
