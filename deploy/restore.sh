#!/usr/bin/env bash
# Rebuilds a server data folder from backups. Run it on the Mac, or on a new
# Droplet, after downloading the files from the off-site bucket (or copying a
# data-*.tar.gz from /srv/climbid-engine/backups).
#   deploy/restore.sh [-i <age-key>] <dest-folder> <backup>...
# e.g. deploy/restore.sh -i ~/.config/climbid/offsite-backup-key.txt ~/restore \
#        data-20261205.tar.gz.age photos-20261129.tar.age
#
# Each backup is a nightly data-*.tar.gz (databases, inventories, the old
# annotations folder) or a weekly photos-*.tar (reference photos and captures),
# either one encrypted (.age, needs -i) or not. The databases land as
# <dest>/<name>.db, the layout `climbid-engine serve` and the unit expect, and
# each is opened and copied once with `climbid-engine backup-db` to prove it's a
# whole SQLite database. A dest that already holds a database is refused, so a
# restore never writes over live data.
#
# To restore the live Droplet: stop climbid-engine, move its *.db aside, run
# this with /srv/climbid-engine as dest, chown -R climbid-engine: the folder,
# and start it. CLIMBID_ENGINE_BIN picks the binary (default: climbid-engine on
# PATH, else target/release or target/debug in this repo).
set -euo pipefail
KEY=
if [ "${1:-}" = -i ]; then KEY=${2:?age identity file after -i}; shift 2; fi
DEST=${1:?dest folder}
shift
[ $# -gt 0 ] || { echo "give at least one backup file" >&2; exit 1; }
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=${CLIMBID_ENGINE_BIN:-}
if [ -z "$BIN" ]; then
  for b in "$(command -v climbid-engine || true)" "$HERE/../target/release/climbid-engine" "$HERE/../target/debug/climbid-engine"; do
    if [ -n "$b" ] && [ -x "$b" ]; then BIN=$b; break; fi
  done
fi
[ -n "$BIN" ] || { echo "no climbid-engine binary: build it or set CLIMBID_ENGINE_BIN" >&2; exit 1; }

mkdir -p "$DEST"
if compgen -G "$DEST/*.db" >/dev/null; then
  echo "$DEST already holds databases; restore into an empty folder" >&2
  exit 1
fi
for f in "$@"; do [ -f "$f" ] || { echo "$f: no such file" >&2; exit 1; }; done
case " $* " in *".age "*) [ -n "$KEY" ] || { echo "encrypted backups need -i <age-key>" >&2; exit 1; } ;; esac

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
for f in "$@"; do
  # Decrypt to a stream; tar reads gzip or plain from it.
  if [[ $f == *.age ]]; then age -d -i "$KEY" "$f"; else cat "$f"; fi > "$STAGE/in"
  if [[ ${f%.age} == *.gz ]]; then
    tar -xzf "$STAGE/in" -C "$DEST" --no-same-owner
  else
    tar -xf "$STAGE/in" -C "$DEST" --no-same-owner
  fi
  rm -f "$STAGE/in"
  echo "restored $(basename "$f")"
done

# The data tarball keeps databases in databases/; the server wants them at the top.
if [ -d "$DEST/databases" ]; then
  for db in "$DEST"/databases/*.db; do
    [ -f "$db" ] || continue
    name=$(basename "$db")
    "$BIN" backup-db "$db" "$STAGE/$name" >/dev/null \
      || { echo "$name is not a readable database" >&2; exit 1; }
    mv "$db" "$DEST/$name"
    echo "  $name ok"
  done
  rmdir "$DEST/databases"
fi
echo "Restored into $DEST."
