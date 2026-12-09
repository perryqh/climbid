#!/usr/bin/env bash
# Tests the home-runner scripts without a box to install on:
# - remote-setup.sh's checks against fake uname/getconf/df/meminfo,
# - its install steps in dry-run mode (commands printed, not run),
# - stash.sh for real in a temp folder,
# - setup-runner.sh with ssh, sudo and gh stubbed, checking the token never
#   appears on a command line and is deleted on the box once read.
# shellcheck disable=SC2030,SC2031,SC2016,SC2012 # subshells on purpose; eval strings
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
has() { grep -qF -- "$2" "$1" || { echo "--- $1:" >&2; cat "$1" >&2; fail "expected '$2' in $1"; }; }
hasnt() { if grep -qF -- "$2" "$1"; then echo "--- $1:" >&2; cat "$1" >&2; fail "did not expect '$2' in $1"; fi; }

# ---------------------------------------------------------------- stubs
mkdir -p "$T/bin" "$T/home"
# Each fake command answers from a variable the test sets.
cat > "$T/bin/uname" <<'EOF'
#!/bin/sh
case "$1" in -s) echo "${FAKE_OS:-Linux}" ;; -m) echo "${FAKE_ARCH:-x86_64}" ;; *) echo Linux ;; esac
EOF
cat > "$T/bin/getconf" <<'EOF'
#!/bin/sh
[ -n "${FAKE_GLIBC:-}" ] || exit 1
echo "glibc $FAKE_GLIBC"
EOF
cat > "$T/bin/df" <<'EOF'
#!/bin/sh
echo "Filesystem 1024-blocks Used Available Capacity Mounted"
echo "/dev/x 250000000 1000 $((${FAKE_DISK_GB:-200} * 1024 * 1024)) 1% /"
EOF
cat > "$T/bin/curl" <<'EOF'
#!/bin/bash
# api.github.com/zen: reachability. releases/latest: a fake runner release.
# Any -o download: fixed bytes whose sha256 the release lists.
out=""; url=""
while [ $# -gt 0 ]; do
  case "$1" in -o) out=$2; shift 2 ;; -*) shift ;; *) url=$1; shift ;; esac
done
[ "${FAKE_OFFLINE:-0}" = 1 ] && exit 6
case "$url" in
  */zen) exit 0 ;;
  */releases/latest) cat "$FAKE_RELEASE" ;;
  *) [ -n "$out" ] && printf 'runner-bytes' > "$out" ;;
esac
EOF
for c in apt-get systemctl; do printf '#!/bin/sh\nexit 0\n' > "$T/bin/$c"; done
chmod +x "$T"/bin/*

meminfo() { # total_gb avail_gb swap_mb
  printf 'MemTotal: %d kB\nMemAvailable: %d kB\nSwapTotal: %d kB\n' \
    $(($1 * 1024 * 1024)) $(($2 * 1024 * 1024)) $(($3 * 1024)) > "$T/meminfo"
}
RUNNER_BYTES_SHA=$(printf 'runner-bytes' | sha256sum | cut -d' ' -f1)

# Runs a remote-setup.sh function in a subshell with the stubs first on PATH.
rs() {
  (
    export PATH="$T/bin:$PATH" MEMINFO="$T/meminfo" DRY_RUN=1 \
      RUNNER_USER=ci-test RUNNER_HOME="$T/home/ci-test" FAKE_RELEASE="$T/release.json"
    # shellcheck source=deploy/runner/remote-setup.sh
    source "$HERE/remote-setup.sh"
    "$@"
  )
}

# ---------------------------------------------------------------- checks
echo "-- a box on Ubuntu 24.04 passes"
meminfo 8 6 2048
FAKE_GLIBC=2.39 rs preflight > "$T/out" || { cat "$T/out"; fail "should pass"; }
hasnt "$T/out" FAIL
has "$T/out" "glibc 2.39"

echo "-- a newer glibc than the Droplet's passes: release builds use a container"
FAKE_GLIBC=2.43 rs preflight > "$T/out" || { cat "$T/out"; fail "glibc 2.43 should pass"; }
has "$T/out" "built in a Debian 12 container"

echo "-- each problem is reported, all at once"
meminfo 4 1 0
if FAKE_ARCH=aarch64 FAKE_GLIBC=2.43 FAKE_DISK_GB=10 FAKE_OFFLINE=1 rs preflight > "$T/out"; then fail "should fail"; fi
has "$T/out" "CPU is aarch64"
has "$T/out" "needs about 8 GB"
has "$T/out" "memory free now"
has "$T/out" "10 GB free"
has "$T/out" "can't reach"

echo "-- musl (no glibc) fails"
meminfo 8 6 0
if FAKE_GLIBC="" rs preflight > "$T/out"; then fail "should fail without glibc"; fi
has "$T/out" "no glibc"

echo "-- TeslaMate-style neighbours leaving under 4 GB free fail with a hint"
meminfo 8 3 0
if FAKE_GLIBC=2.39 rs preflight > "$T/out"; then fail "should fail with 3 GB free"; fi
has "$T/out" "docker stats"

echo "-- check mode prints the checks and the exit status"
meminfo 8 6 0
(cd "$T" && PATH="$T/bin:$PATH" MEMINFO="$T/meminfo" FAKE_GLIBC=2.39 bash "$HERE/remote-setup.sh" check > "$T/out") || fail "check should pass"
has "$T/out" "Checking"

# ---------------------------------------------------------------- install steps (dry run)
echo "-- arguments"
rs eval 'parse_install_args --rust 1.2.3 --cargo-deny 0.1 --playwright 1.0 --no-swap --reregister; echo "$RUST $CARGO_DENY $PLAYWRIGHT $SWAP $REREGISTER"' > "$T/out"
has "$T/out" "1.2.3 0.1 1.0 0 1"
if rs parse_install_args --bogus 2> "$T/out"; then fail "unknown option accepted"; fi
has "$T/out" "unknown option --bogus"

echo "-- the token file is read and deleted"
printf ' tok-123\n' > "$T/token"
TF="$T/token" rs eval 'TOKEN_FILE=$TF; take_token; echo "[$TOKEN]"' > "$T/out"
has "$T/out" "[tok-123]"
[ ! -e "$T/token" ] || fail "token file still there"
if rs eval 'TOKEN_FILE=/nope; take_token' 2> "$T/out"; then fail "missing token file accepted"; fi

echo "-- packages include everything CI calls, and caddy's service is disabled"
rs install_packages > "$T/out"
for p in build-essential cmake git age caddy rsync python3 python3-venv jq gh openssh-client podman uidmap; do has "$T/out" " $p"; done
has "$T/out" "RUN systemctl disable --now caddy"

echo "-- rootless podman: linger, cgroupfs, the pinned rust bookworm image"
rs eval 'RUST=1.100.1; setup_podman' > "$T/out"
has "$T/out" "RUN loginctl enable-linger ci-test"
has "$T/out" "containers.conf"
has "$T/out" "podman pull -q docker.io/library/rust:1.100.1-bookworm"

echo "-- the runner user is locked"
rs make_user > "$T/out"
has "$T/out" "RUN useradd --create-home --home-dir $T/home/ci-test"
has "$T/out" "RUN passwd -l ci-test"

echo "-- swap: added when there's little, left alone when there's enough, skipped with --no-swap"
meminfo 8 6 0
rs add_swap > "$T/out"; has "$T/out" "RUN swapon /swap.climbid"
meminfo 8 6 4096
rs add_swap > "$T/out"; hasnt "$T/out" "swapon"
meminfo 8 6 0
rs eval 'SWAP=0; add_swap' > "$T/out"; hasnt "$T/out" "swapon"

echo "-- rust: rustup for the runner user, then the pinned toolchain and cargo-deny"
rs eval 'RUST=1.100.1; CARGO_DENY=0.22.3; install_rust' > "$T/out"
has "$T/out" "sudo -u ci-test -H"
has "$T/out" "rustup toolchain install 1.100.1 --profile minimal --component clippy,rustfmt"
has "$T/out" "cargo install cargo-deny --locked --version 0.22.3"

echo "-- Chromium's libraries are installed as root, the browser as the runner user"
rs eval 'PLAYWRIGHT=1.63.0; install_browser_deps' > "$T/out"
has "$T/out" "npx --yes playwright@1.63.0 install-deps chromium"
has "$T/out" "sudo -u ci-test -H env -C $T/home/ci-test PATH=$T/home/ci-test/.cargo/bin:/usr/local/bin:/usr/bin:/bin XDG_RUNTIME_DIR=/run/user/0 npx --yes playwright@1.63.0 install chromium"

echo "-- runner release: asset digest preferred, notes checksum as a fallback"
printf '{"tag_name":"v2.399.0","body":"","assets":[{"name":"actions-runner-linux-x64-2.399.0.tar.gz","browser_download_url":"https://example/r.tgz","digest":"sha256:%s"}]}' "$RUNNER_BYTES_SHA" > "$T/release.json"
rs latest_runner > "$T/out"
has "$T/out" "2.399.0 https://example/r.tgz $RUNNER_BYTES_SHA"
printf '{"tag_name":"v2.398.0","body":"x <!-- BEGIN SHA linux-x64 -->%s<!-- END SHA linux-x64 --> y","assets":[{"name":"actions-runner-linux-x64-2.398.0.tar.gz","browser_download_url":"https://example/o.tgz"}]}' "$RUNNER_BYTES_SHA" > "$T/release.json"
rs latest_runner > "$T/out"
has "$T/out" "2.398.0 https://example/o.tgz $RUNNER_BYTES_SHA"
printf '{"tag_name":"v1","body":"","assets":[]}' > "$T/release.json"
if rs latest_runner 2> "$T/out"; then fail "release without the asset accepted"; fi

echo "-- registering: label, repo, token, and a systemd service"
mkdir -p "$T/home/ci-test/actions-runner" # dry run doesn't create it
printf '{"tag_name":"v2.399.0","body":"","assets":[{"name":"actions-runner-linux-x64-2.399.0.tar.gz","browser_download_url":"https://example/r.tgz","digest":"sha256:%s"}]}' "$RUNNER_BYTES_SHA" > "$T/release.json"
rs eval 'TOKEN=tok-9; install_runner' > "$T/out"
has "$T/out" "env -C $T/home/ci-test/actions-runner PATH=$T/home/ci-test/.cargo/bin:/usr/local/bin:/usr/bin:/bin XDG_RUNTIME_DIR=/run/user/0 ./config.sh --unattended --replace --url https://github.com/perryqh/climbid --token tok-9"
has "$T/out" "--labels climbid-home"
has "$T/out" "./svc.sh install ci-test"
has "$T/out" "RUN systemctl enable --now climbid-ci-prune.timer"

echo "-- a bad runner download is refused"
printf '{"tag_name":"v2.399.0","body":"","assets":[{"name":"actions-runner-linux-x64-2.399.0.tar.gz","browser_download_url":"https://example/r.tgz","digest":"sha256:%064d"}]}' 0 > "$T/release.json"
if rs eval 'TOKEN=tok-9; install_runner' > "$T/out" 2>&1; then fail "checksum mismatch accepted"; fi
has "$T/out" "checksum mismatch"

echo "-- already registered: no token needed, no new registration"
mkdir -p "$T/home/ci-test/actions-runner"; touch "$T/home/ci-test/actions-runner/.runner"
rs eval 'TOKEN=""; install_runner' > "$T/out" || fail "re-run without a token should work"
hasnt "$T/out" "config.sh"
has "$T/out" "already registered"
rs eval 'TOKEN=""; REREGISTER=1; install_runner' > "$T/out" 2>&1 && fail "--reregister without a token should fail"
has "$T/out" "no registration token"
rm -rf "$T/home/ci-test"

echo "-- the runner's job environment keeps the cargo target dir"
mkdir -p "$T/home/ci-test/actions-runner"
( export PATH="$T/bin:$PATH" RUNNER_USER=ci-test RUNNER_HOME="$T/home/ci-test"
  # shellcheck source=deploy/runner/remote-setup.sh
  source "$HERE/remote-setup.sh"
  run() { :; }; chown() { :; }; id() { echo 4242; }
  write_runner_env > /dev/null )
has "$T/home/ci-test/actions-runner/.env" "XDG_RUNTIME_DIR=/run/user/4242"
has "$T/home/ci-test/actions-runner/.env" "CARGO_TARGET_DIR=$T/home/ci-test/cargo-target"
has "$T/home/ci-test/actions-runner/.path" "$T/home/ci-test/.cargo/bin:"
rm -rf "$T/home/ci-test"

# ---------------------------------------------------------------- stash.sh
echo "-- stash: put, get, keep the newest five"
S="$T/stash"; mkdir -p "$T/w" "$T/got"
echo bin > "$T/w/climbid-engine-x86_64-linux"; echo sum > "$T/w/climbid-engine-x86_64-linux.sha256"
"$HERE/stash.sh" put "$S" 100 "$T/w/climbid-engine-x86_64-linux" "$T/w/climbid-engine-x86_64-linux.sha256"
"$HERE/stash.sh" get "$S" 100 "$T/got"
[ "$(cat "$T/got/climbid-engine-x86_64-linux")" = bin ] || fail "stash get"
[ -f "$T/got/climbid-engine-x86_64-linux.sha256" ] || fail "stash get checksum"
echo new > "$T/w/climbid-engine-x86_64-linux"
"$HERE/stash.sh" put "$S" 100 "$T/w/climbid-engine-x86_64-linux"
"$HERE/stash.sh" get "$S" 100 "$T/got"
[ "$(cat "$T/got/climbid-engine-x86_64-linux")" = new ] || fail "re-put replaces"
[ ! -f "$S/100/climbid-engine-x86_64-linux.sha256" ] || fail "re-put should replace the whole folder"
for k in 101 102 103 104 105 106; do sleep 0.01; "$HERE/stash.sh" put "$S" "$k" "$T/w/climbid-engine-x86_64-linux"; done
[ "$(ls "$S" | wc -l)" -eq 5 ] || fail "keeps 5, has $(ls "$S" | tr '\n' ' ')"
[ ! -d "$S/100" ] && [ ! -d "$S/101" ] && [ -d "$S/106" ] || fail "kept the wrong ones: $(ls "$S" | tr '\n' ' ')"
if "$HERE/stash.sh" get "$S" 999 "$T/got" 2> "$T/out"; then fail "missing key accepted"; fi
has "$T/out" "no build stashed as 999"
if "$HERE/stash.sh" put "$S" ../x "$T/w/climbid-engine-x86_64-linux" 2> /dev/null; then fail "key with a slash accepted"; fi
if "$HERE/stash.sh" put "$S" .. "$T/w/climbid-engine-x86_64-linux" 2> /dev/null; then fail "dot key accepted"; fi

# ---------------------------------------------------------------- check-glibc.sh, build-in-container.sh
# objdump answers with the glibc versions in $FAKE_SYMS.
mkdir -p "$T/gl"
cat > "$T/gl/objdump" <<'EOF'
#!/bin/sh
for v in $FAKE_SYMS; do echo "0000000000000000      DF *UND*  0000000000000000 (GLIBC_$v) sym"; done
EOF
chmod +x "$T/gl/objdump"; touch "$T/bin.fake"
echo "-- check-glibc: newest symbol version against the Droplet's 2.39"
PATH="$T/gl:$PATH" FAKE_SYMS="2.2.5 2.34 2.35" "$HERE/check-glibc.sh" "$T/bin.fake" > "$T/out" || fail "2.35 should pass"
has "$T/out" "needs glibc 2.35"
PATH="$T/gl:$PATH" FAKE_SYMS="2.39" "$HERE/check-glibc.sh" "$T/bin.fake" > /dev/null || fail "2.39 should pass"
if PATH="$T/gl:$PATH" FAKE_SYMS="2.2.5 2.43 2.39" "$HERE/check-glibc.sh" "$T/bin.fake" 2> "$T/out"; then fail "2.43 should fail"; fi
has "$T/out" "needs glibc 2.43, newer than the Droplet's 2.39"
if PATH="$T/gl:$PATH" FAKE_SYMS="2.10" "$HERE/check-glibc.sh" "$T/bin.fake" 2.9 2> /dev/null; then fail "2.10 > 2.9 (not a string compare)"; fi
PATH="$T/gl:$PATH" FAKE_SYMS="" "$HERE/check-glibc.sh" "$T/bin.fake" > "$T/out" || fail "static binary should pass"

echo "-- build-in-container: pinned bookworm image, read-only source, cached target, glibc checked"
cat > "$T/gl/podman" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" > "$LOG_ENGINE"
# Find the host side of the /target mount and "build" there.
for a; do case "$a" in *:/target) t=${a%:/target} ;; esac; done
mkdir -p "$t/release"; echo built > "$t/release/climbid-engine"
EOF
cp "$T/gl/podman" "$T/gl/docker"; chmod +x "$T/gl/podman" "$T/gl/docker"
RUST=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml")
LOG_ENGINE="$T/engine" PATH="$T/gl:$PATH" FAKE_SYMS="2.35" CONTAINER_ENGINE="$T/gl/podman" BUILD_CACHE="$T/bc" \
  "$HERE/build-in-container.sh" "$T/built" > "$T/out" || { cat "$T/out"; fail "container build"; }
[ "$(cat "$T/built")" = built ] || fail "binary not copied out"
has "$T/engine" "docker.io/library/rust:$RUST-bookworm"
has "$T/engine" "$ROOT:/src:ro"
has "$T/engine" "$T/bc/target:/target"
has "$T/engine" "RUSTUP_TOOLCHAIN=$RUST"
has "$T/engine" "-e CLIMBID_COMMIT -e CLIMBID_BUILD_UNIX"
has "$T/engine" "cargo build --release -p climbid-engine --locked"
hasnt "$T/engine" "--user"
echo "-- build-in-container: docker runs as the calling user; a too-new binary fails"
if LOG_ENGINE="$T/engine" PATH="$T/gl:$PATH" FAKE_SYMS="2.43" CONTAINER_ENGINE="$T/gl/docker" BUILD_CACHE="$T/bc" \
  "$HERE/build-in-container.sh" "$T/built" > "$T/out" 2>&1; then fail "glibc 2.43 build should fail"; fi
has "$T/engine" "--user $(id -u):$(id -g)"
has "$T/out" "won't start there"

# ---------------------------------------------------------------- setup-runner.sh
# ssh runs its last argument here, as a fake box; sudo records what it was
# asked to run and copies the token file it was given; gh hands out a token.
mkdir -p "$T/drv"
cat > "$T/drv/ssh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$LOG/argv"
for last; do :; done
bash -c "$last"
EOF
cat > "$T/drv/sudo" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$LOG/argv"
printf '%s\n' "$*" > "$LOG/sudo"
args=("$@")
for i in "${!args[@]}"; do
  if [ "${args[$i]}" = --token-file ]; then
    f=${args[$((i + 1))]}
    cp "$f" "$LOG/seen-token"; stat -c %a "$f" > "$LOG/token-mode"
  fi
done
[ "$2" = "${2%remote-setup.sh}remote-setup.sh" ] || exit 9
EOF
cat > "$T/drv/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$LOG/argv"
printf '%s\n' "$*" >> "$LOG/gh"
case "$*" in
  *registration-token*) echo "${FAKE_TOKEN-SECRET-REG}" ;;
  *remove-token*) echo SECRET-RM ;;
  *actions/runners\ --jq*) echo "  climbid-home-wilson  online  self-hosted,climbid-home" ;;
esac
EOF
chmod +x "$T/drv"/*
drv() {
  rm -rf "$T/log"; mkdir -p "$T/log"
  LOG="$T/log" PATH="$T/drv:$PATH" bash "$HERE/setup-runner.sh" "$@" < /dev/null > "$T/log/out" 2>&1
}

echo "-- check: copies the script, runs the checks, asks for no token"
meminfo 8 6 0
export FAKE_GLIBC=2.39 MEMINFO="$T/meminfo"
PATH="$T/bin:$PATH" drv --check perry@wilson || { cat "$T/log/out"; fail "check failed"; }
has "$T/log/out" "glibc 2.39"
[ ! -e "$T/log/gh" ] || fail "check asked gh for a token"
[ ! -e "$T/log/sudo" ] || fail "check used sudo"

echo "-- install: token over stdin only, pins from the repo, temp folder removed"
drv perry@wilson || { cat "$T/log/out"; fail "install failed"; }
has "$T/log/gh" "-X POST repos/perryqh/climbid/actions/runners/registration-token"
hasnt "$T/log/argv" "SECRET-REG"
has "$T/log/seen-token" "SECRET-REG"
has "$T/log/token-mode" "600"
RUST=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml")
has "$T/log/sudo" "install --token-file"
has "$T/log/sudo" "--rust $RUST"
has "$T/log/sudo" "--cargo-deny 0.22.3"
has "$T/log/sudo" "--playwright 1.63.0"
has "$T/log/sudo" "--repo https://github.com/perryqh/climbid"
has "$T/log/out" "climbid-home-wilson  online"
has "$T/log/argv" "-t perry@wilson"
dir=$(sed -n 's/.*--token-file \(\/[^ ]*\)\/token.*/\1/p' "$T/log/sudo")
[ -n "$dir" ] && [ ! -e "$dir" ] || fail "temp folder $dir left behind"

echo "-- install options pass through"
drv --no-swap --reregister perry@wilson || fail "install with options failed"
has "$T/log/sudo" "--no-swap --reregister"

echo "-- no token from gh and no terminal: runs without one (an update)"
FAKE_TOKEN="" drv perry@wilson || { cat "$T/log/out"; fail "update without a token failed"; }
hasnt "$T/log/sudo" "--token-file"

echo "-- uninstall uses a removal token"
drv --uninstall perry@wilson || fail "uninstall failed"
has "$T/log/gh" "remove-token"
has "$T/log/sudo" "uninstall --token-file"
has "$T/log/seen-token" "SECRET-RM"
hasnt "$T/log/argv" "SECRET-RM"

echo "-- usage errors"
if drv; then fail "no host accepted"; fi
if drv --bogus perry@wilson; then fail "bad option accepted"; fi

# ---------------------------------------------------------------- workflows
echo "-- every job can be switched between the home runner and GitHub"
for wf in ci.yml server.yml; do
  f="$ROOT/.github/workflows/$wf"
  n_jobs=$(grep -cE '^    runs-on:' "$f")
  n_switch=$(grep -cF "runs-on: \${{ vars.CI_RUNNER == 'github' && 'ubuntu-24.04' || 'climbid-home' }}" "$f")
  [ "$n_jobs" -eq "$n_switch" ] || fail "$wf: $n_switch of $n_jobs jobs use the CI_RUNNER switch"
done
grep -B2 'sudo apt-get' "$ROOT/.github/workflows/ci.yml" | grep -qF "runner.environment == 'github-hosted'" \
  || fail "apt-get must only run on GitHub-hosted runners (no sudo at home)"
# shellcheck disable=SC2088 # a literal ~ in the workflow text
hasnt "$ROOT/.github/workflows/server.yml" "> ~/.ssh"

echo "OK: home runner scripts"
