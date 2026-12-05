#!/usr/bin/env bash
# Hands the server binary from the build job to the publish job on the home
# runner (both run on the same box), instead of an Actions artifact.
#
#   stash.sh put <store> <key> <file>...   copy files into <store>/<key>, keep the newest 5 keys
#   stash.sh get <store> <key> <dest>      copy <store>/<key>/* into <dest>
#
# <key> is the run id: re-running only the failed publish job finds the build
# from the first attempt; re-running the whole run replaces it.
set -euo pipefail
KEEP=${STASH_KEEP:-5}
cmd=${1:-}; store=${2:-}; key=${3:-}
[ -n "$cmd" ] && [ -n "$store" ] && [ -n "$key" ] || { sed -n '5,6p' "$0" >&2; exit 2; }
case "$key" in */* | .* | "") echo "bad key: $key" >&2; exit 2 ;; esac
shift 3

case "$cmd" in
  put)
    [ $# -gt 0 ] || { echo "nothing to put" >&2; exit 2; }
    mkdir -p "$store"
    tmp=$(mktemp -d "$store/.incoming.XXXXXX")
    cp -- "$@" "$tmp/"
    rm -rf "${store:?}/$key"
    mv "$tmp" "$store/$key"
    # Newest first by modification time; anything past KEEP goes.
    # shellcheck disable=SC2012 # keys are run ids: digits and a dash
    ls -1t "$store" | tail -n +"$((KEEP + 1))" | while read -r old; do rm -rf "${store:?}/$old"; done
    ;;
  get)
    dest=${1:?destination folder}
    [ -d "$store/$key" ] || { echo "no build stashed as $key in $store (did the build job run on this box?)" >&2; exit 1; }
    cp -- "$store/$key"/* "$dest/"
    ;;
  *) echo "unknown command $cmd" >&2; exit 2 ;;
esac
