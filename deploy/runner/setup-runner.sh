#!/usr/bin/env bash
# Sets up a box at home as the GitHub Actions runner for this repo, over SSH.
# Run from your own computer in a clone of this repo:
#
#   deploy/runner/setup-runner.sh --check perry@192.168.30.10   just check the box, change nothing
#   deploy/runner/setup-runner.sh perry@192.168.30.10           install or update (asks for your sudo password there)
#   deploy/runner/setup-runner.sh --uninstall perry@192.168.30.10
#
# Options: --no-swap (don't add a 4 GB swap file if the box has little swap),
# --reregister (register a fresh runner even if one is set up).
#
# The SSH user needs sudo on the box. Jobs run as a separate locked user,
# climbid-ci, with no sudo. See deploy/runner/remote-setup.sh for exactly what
# gets installed, and docs/home-runner.md for how CI picks the runner.
#
# The registration token comes from `gh` (signed in as a repo admin); it goes
# to the box over SSH stdin, never on a command line, and is deleted there once
# read. Without `gh`, you're asked to paste one from the repo's Settings >
# Actions > Runners > New self-hosted runner page; nothing is echoed.
# Running this again updates the toolchains and packages without a new token.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
REPO=${REPO:-perryqh/climbid}

MODE=install
EXTRA=()
while [ $# -gt 1 ]; do
  case "$1" in
    --check) MODE=check ;;
    --uninstall) MODE=uninstall ;;
    --no-swap | --reregister) EXTRA+=("$1") ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
HOST=${1:-}
case "$HOST" in
  "" | -*) sed -n '2,8p' "$0" >&2; exit 2 ;;
esac

# Versions CI pins, so the box has them before the first job.
RUST=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml")
DENY=$(sed -n 's/.*cargo install cargo-deny .*--version \([0-9.]*\).*/\1/p' "$ROOT/.github/workflows/ci.yml" | head -1)
PW=$(sed -n 's/.*playwright@\([0-9.]*\).*/\1/p' "$ROOT/.github/workflows/ci.yml" | head -1)
[ -n "$RUST" ] && [ -n "$DENY" ] && [ -n "$PW" ] \
  || { echo "couldn't read the pinned Rust, cargo-deny or Playwright version" >&2; exit 1; }

SSH=(ssh -o ConnectTimeout=15)
DIR=$("${SSH[@]}" "$HOST" 'mktemp -d /tmp/climbid-runner.XXXXXX')
[ -n "$DIR" ] || { echo "couldn't make a temp folder on $HOST" >&2; exit 1; }
cleanup() { "${SSH[@]}" "$HOST" "rm -rf '$DIR'" >/dev/null 2>&1 || true; }
trap cleanup EXIT
"${SSH[@]}" "$HOST" "cat > '$DIR/remote-setup.sh'" < "$HERE/remote-setup.sh"

if [ "$MODE" = check ]; then
  "${SSH[@]}" "$HOST" "bash '$DIR/remote-setup.sh' check"
  exit
fi

# token_for registration-token|remove-token
token_for() {
  local t=""
  if command -v gh >/dev/null 2>&1; then
    t=$(gh api -X POST "repos/$REPO/actions/runners/$1" --jq .token 2>/dev/null || true)
  fi
  if [ -z "$t" ] && [ -t 0 ]; then
    echo "Couldn't get a token with gh. Open https://github.com/$REPO/settings/actions/runners/new," >&2
    echo "copy the token after --token, and paste it here (not shown; Enter to skip if the runner is already set up):" >&2
    IFS= read -rs t || true
    echo >&2
  fi
  printf '%s' "$t"
}

case "$MODE" in
  install) TOKEN=$(token_for registration-token) ;;
  uninstall) TOKEN=$(token_for remove-token) ;;
esac
ARGS=()
if [ -n "$TOKEN" ]; then
  printf '%s' "$TOKEN" | "${SSH[@]}" "$HOST" "umask 077; cat > '$DIR/token'"
  ARGS+=(--token-file "$DIR/token")
fi
unset TOKEN

if [ "$MODE" = install ]; then
  ARGS+=(--repo "https://github.com/$REPO" --rust "$RUST" --cargo-deny "$DENY" --playwright "$PW")
fi
echo "==> $MODE on $HOST (sudo may ask for your password there)"
"${SSH[@]}" -t "$HOST" "sudo bash '$DIR/remote-setup.sh' $MODE ${ARGS[*]:-} ${EXTRA[*]:-}"

if [ "$MODE" = install ] && command -v gh >/dev/null 2>&1; then
  echo "==> runners registered to $REPO:"
  gh api "repos/$REPO/actions/runners" --jq '.runners[] | "  \(.name)  \(.status)  \([.labels[].name] | join(","))"' || true
fi
