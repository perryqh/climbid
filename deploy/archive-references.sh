#!/usr/bin/env bash
# Starts the reference photos again from nothing: moves every reference photo
# and its records (lines, faces, notes, rock pieces, suggestions, reports...)
# into an archive on the server, or puts an archive back. People, roles,
# invites, the climb data pack and photos kept from Identify stay. Run from
# brewers or the Mac:
#   deploy/archive-references.sh <droplet> [name]             production
#   deploy/archive-references.sh --staging <user@box> [name]  staging
#   deploy/archive-references.sh --restore [--staging] <host> <name>
# The name defaults to today's date. It stops the server for a few seconds
# (identify answers nothing meanwhile), and asks you to type the name first.
# A production archive is then copied here, to ~/climbid-archives/<name>
# (ARCHIVE_COPY sets another folder), because the nightly off-site backup
# doesn't include it and its copies expire after 90 days. The copy holds the
# whole database, emails included: keep it private.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ACTION=archive TARGET=production
while [ $# -gt 0 ]; do
  case "$1" in
    --restore) ACTION=restore; shift ;;
    --staging) TARGET=staging; shift ;;
    --yes) YES=1; shift ;;
    -*) echo "unknown option $1" >&2; exit 2 ;;
    *) break ;;
  esac
done
HOST=${1:?host: the Droplet (root) or user@box for --staging}
NAME=${2:-}
if [ -z "$NAME" ]; then
  [ "$ACTION" = archive ] || { echo "--restore needs the archive's name" >&2; exit 2; }
  NAME=$(date +%Y-%m-%d)
fi
if [ "$TARGET" = production ]; then SSH_HOST=root@${HOST#root@}; SUDO=; else SSH_HOST=$HOST; SUDO=sudo; fi

if [ -z "${YES:-}" ]; then
  if [ "$ACTION" = archive ]; then
    echo "This moves EVERY reference photo and line on $TARGET ($HOST) into archive \"$NAME\"."
  else
    echo "This puts archive \"$NAME\" back on $TARGET ($HOST)."
  fi
  read -r -p "Type the name ($NAME) to go ahead: " typed
  [ "$typed" = "$NAME" ] || { echo "Stopped; nothing changed."; exit 1; }
fi

REMOTE=$(ssh "$SSH_HOST" mktemp)
scp -q "$HERE/references-remote.sh" "$SSH_HOST:$REMOTE"
# -t: sudo on the staging box asks for a password.
ssh -t "$SSH_HOST" "$SUDO bash $REMOTE $TARGET $ACTION $NAME; s=\$?; rm -f $REMOTE; exit \$s"

if [ "$ACTION" = archive ] && [ "$TARGET" = production ]; then
  COPY=${ARCHIVE_COPY:-$HOME/climbid-archives}/$NAME
  mkdir -p "$COPY"
  chmod 700 "$(dirname "$COPY")"
  rsync -a "$SSH_HOST:/srv/climbid-engine/archive/$NAME/" "$COPY/"
  echo "Copied the archive to $COPY."
fi
