#!/usr/bin/env bash
# Writes the deploy bundle (a tar) to stdout: the server binary and its config,
# as remote-update.sh expects them. Used by deploy.sh and the server workflow.
#   deploy/bundle.sh <path-to-linux-server-binary> > bundle.tar
set -euo pipefail
BIN=${1:?path to the climbid-engine Linux binary}
HERE=$(cd "$(dirname "$0")" && pwd)
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
cp "$BIN" "$STAGE/climbid-engine"
(cd "$STAGE" && sha256sum climbid-engine > climbid-engine.sha256)
cp "$HERE"/{climbid-engine.service,Caddyfile,Caddyfile.web,climbid-engine-backup.service,climbid-engine-backup.timer,backup.sh,offsite.sh,climbid-engine-alerts.service,climbid-engine-alerts.timer,alerts.sh,remote-update.sh} "$STAGE/"
tar -c -C "$STAGE" .
