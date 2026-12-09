#!/usr/bin/env bash
# Runs on the home build box. deploy/runner/setup-runner.sh copies it there over
# SSH and runs it; you don't run it by hand.
#
#   remote-setup.sh check                    report whether this box can build (no changes)
#   remote-setup.sh install [options]        as root: set up or update the runner
#   remote-setup.sh uninstall --token-file F as root: unregister and remove it
#
# install options (setup-runner.sh fills them in from the repo):
#   --token-file F   runner registration token; read, then deleted. Only needed
#                    the first time (or with --reregister).
#   --repo URL       default https://github.com/perryqh/climbid
#   --rust V         toolchain from rust-toolchain.toml, installed ahead of time
#   --cargo-deny V   cargo-deny version ci.yml pins
#   --playwright V   Playwright version ci.yml pins (for Chromium's system libraries)
#   --no-swap        don't add a swap file when the box has under 2 GB of swap
#   --reregister     register again even if this box already has a runner
#
# What install does, all idempotent:
# - apt packages CI needs: compilers, cmake, git, age, caddy (service disabled:
#   CI only validates Caddyfiles), rsync, python3 (with venv, for the nightly rock pieces job), jq, gh, podman.
# - Node.js 22 from nodejs.org (checksum verified) into /opt/node.
# - A locked user, climbid-ci (no password, no sudo, no SSH login), that owns
#   rustup, cargo, the runner and its work folder. Jobs run as that user.
# - Chromium's system libraries for the pinned Playwright, so browser tests don't
#   need sudo.
# - Rootless podman for climbid-ci, and the rust:<pinned>-bookworm image: the
#   shipped server binary is built in Debian 12 (deploy/runner/build-in-container.sh)
#   so it runs on the Droplet even when this box's glibc is newer.
# - The GitHub Actions runner (latest release, checksum verified), registered to
#   the one repo with the label climbid-home and installed as a systemd service.
#   One runner, so jobs run one at a time: 8 GB is enough for one Rust link or
#   one browser run, not both.
# - CARGO_TARGET_DIR kept between jobs (no remote cache to download), and a
#   weekly timer that empties it once it passes 40 GB.
set -euo pipefail

REPO_URL=https://github.com/perryqh/climbid
RUNNER_USER=${RUNNER_USER:-climbid-ci}
RUNNER_LABEL=climbid-home
RUNNER_HOME=${RUNNER_HOME:-/home/$RUNNER_USER}
RUNNER_DIR=$RUNNER_HOME/actions-runner
MIN_MEM_KB=$((7 * 1024 * 1024)) # an 8 GB box reports about 7.6 GB
MIN_DISK_GB=40
NODE_MAJOR=22
MEMINFO=${MEMINFO:-/proc/meminfo}
# Tests set DRY_RUN=1: commands that change the box are printed, not run.
DRY_RUN=${DRY_RUN:-0}

TOKEN_FILE=""
RUST=""
CARGO_DENY=""
PLAYWRIGHT=""
SWAP=1
REREGISTER=0

say() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
run() {
  if [ "$DRY_RUN" = 1 ]; then printf 'RUN %s\n' "$*"; else "$@"; fi
}
# Runs a command as the runner user, from its home (or $CWD): the folder this
# script runs from belongs to the SSH user and the runner user can't enter it.
as_runner() {
  local uid
  uid=$(id -u "$RUNNER_USER" 2>/dev/null || echo 0)
  run sudo -u "$RUNNER_USER" -H env -C "${CWD:-$RUNNER_HOME}" "PATH=$RUNNER_HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin" \
    "XDG_RUNTIME_DIR=/run/user/$uid" "$@"
}


# Prints one line per check and returns non-zero if any failed.
preflight() {
  local bad=0 v mem disk
  ok() { printf '  ok    %s\n' "$*"; }
  no() { printf '  FAIL  %s\n' "$*"; bad=1; }

  if [ "$(uname -s)" = Linux ]; then ok "Linux"; else no "not Linux ($(uname -s)); install Ubuntu Server 24.04"; fi
  v=$(uname -m)
  if [ "$v" = x86_64 ]; then ok "x86_64"; else no "CPU is $v; the Droplet needs x86_64 binaries"; fi

  # Any glibc will do for tests: the shipped binary is built in a Debian 12
  # container, and check-glibc.sh refuses one the Droplet can't start.
  v=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}') || v=""
  if [ -n "$v" ]; then
    ok "glibc $v (server binary is built in a Debian 12 container)"
  else
    no "no glibc found (musl?); use Ubuntu or Debian"
  fi

  if command -v apt-get >/dev/null 2>&1; then ok "apt-get"; else no "no apt-get; this script supports Ubuntu and Debian"; fi
  if command -v systemctl >/dev/null 2>&1; then ok "systemd"; else no "no systemd"; fi

  mem=$(awk '/^MemTotal:/ {print $2}' "$MEMINFO" 2>/dev/null) || mem=0
  if [ "${mem:-0}" -ge "$MIN_MEM_KB" ]; then
    ok "memory $((mem / 1024 / 1024)) GB"
  else
    no "memory $((${mem:-0} / 1024)) MB; needs about 8 GB"
  fi
  # Other things on the box (TeslaMate, say) share it. Below ~4 GB free, Rust
  # links and browser tests start swapping hard.
  v=$(awk '/^MemAvailable:/ {print $2}' "$MEMINFO" 2>/dev/null) || v=0
  if [ "${v:-0}" -ge $((4 * 1024 * 1024)) ]; then
    ok "memory free now $((v / 1024)) MB"
  else
    no "only $((${v:-0} / 1024)) MB memory free now; builds need about 4 GB. Check what else runs here (free -m; docker stats)"
  fi

  disk=$(df -Pk "$(dirname "$RUNNER_HOME")" 2>/dev/null | awk 'NR==2 {print int($4 / 1024 / 1024)}') || disk=0
  if [ "${disk:-0}" -ge "$MIN_DISK_GB" ]; then
    ok "disk ${disk} GB free"
  else
    no "disk ${disk:-0} GB free under $(dirname "$RUNNER_HOME"); needs ${MIN_DISK_GB} GB"
  fi

  if curl -fsS -o /dev/null --max-time 15 https://api.github.com/zen; then
    ok "reaches GitHub"
  else
    no "can't reach https://api.github.com"
  fi
  return "$bad"
}

parse_install_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --token-file) TOKEN_FILE=${2:?}; shift 2 ;;
      --repo) REPO_URL=${2:?}; shift 2 ;;
      --rust) RUST=${2:?}; shift 2 ;;
      --cargo-deny) CARGO_DENY=${2:?}; shift 2 ;;
      --playwright) PLAYWRIGHT=${2:?}; shift 2 ;;
      --no-swap) SWAP=0; shift ;;
      --reregister) REREGISTER=1; shift ;;
      *) die "unknown option $1" ;;
    esac
  done
}

# Reads the token file into TOKEN and deletes the file straight away.
take_token() {
  TOKEN=""
  if [ -n "$TOKEN_FILE" ]; then
    [ -f "$TOKEN_FILE" ] || die "token file $TOKEN_FILE is missing"
    TOKEN=$(tr -d '[:space:]' < "$TOKEN_FILE")
    rm -f "$TOKEN_FILE"
  fi
}

install_packages() {
  say "apt packages"
  run env DEBIAN_FRONTEND=noninteractive apt-get update -q
  run env DEBIAN_FRONTEND=noninteractive apt-get install -y -q \
    build-essential cmake pkg-config git curl ca-certificates jq xz-utils \
    age caddy rsync python3 python3-venv tar openssh-client gh podman uidmap
  # CI only runs `caddy validate`; nothing should listen on 80/443 here.
  run systemctl disable --now caddy
}

install_node() {
  local have=""
  have=$(/opt/node/bin/node --version 2>/dev/null || true)
  if [ "${have%%.*}" = "v$NODE_MAJOR" ]; then say "Node.js $have already installed"; return; fi
  say "Node.js $NODE_MAJOR"
  local base=https://nodejs.org/dist/latest-v$NODE_MAJOR.x tmp file sum
  tmp=$(mktemp -d)
  curl -fsSL "$base/SHASUMS256.txt" -o "$tmp/SHASUMS256.txt"
  file=$(awk '/node-v[0-9.]+-linux-x64\.tar\.xz$/ {print $2}' "$tmp/SHASUMS256.txt")
  [ -n "$file" ] || die "no linux-x64 build listed at $base"
  curl -fsSL "$base/$file" -o "$tmp/$file"
  sum=$(awk -v f="$file" '$2 == f {print $1}' "$tmp/SHASUMS256.txt")
  echo "$sum  $tmp/$file" | sha256sum -c --quiet || die "Node.js checksum mismatch"
  run rm -rf /opt/node
  run mkdir -p /opt/node
  run tar -xJf "$tmp/$file" -C /opt/node --strip-components=1 --no-same-owner
  for b in node npm npx; do run ln -sf "/opt/node/bin/$b" "/usr/local/bin/$b"; done
  rm -rf "$tmp"
}

make_user() {
  if id "$RUNNER_USER" >/dev/null 2>&1; then
    say "user $RUNNER_USER exists"
  else
    say "user $RUNNER_USER"
    run useradd --create-home --home-dir "$RUNNER_HOME" --shell /bin/bash "$RUNNER_USER"
  fi
  # No password, so no password login; not in sudo or any admin group.
  run passwd -l "$RUNNER_USER"
  if id -nG "$RUNNER_USER" 2>/dev/null | tr ' ' '\n' | grep -qxE 'sudo|wheel|admin|adm|docker'; then
    die "$RUNNER_USER is in an admin or docker group; remove it before continuing"
  fi
}

# Rootless podman needs subordinate ids (useradd assigns them on Ubuntu and
# Debian) and a runtime folder that outlives logins (linger).
setup_podman() {
  say "rootless podman for $RUNNER_USER"
  if [ "$DRY_RUN" != 1 ] && ! grep -q "^$RUNNER_USER:" /etc/subuid; then
    run usermod --add-subuids 1100000-1165535 --add-subgids 1100000-1165535 "$RUNNER_USER"
  fi
  run loginctl enable-linger "$RUNNER_USER"
  run install -d -o "$RUNNER_USER" -g "$RUNNER_USER" "$RUNNER_HOME/.config" "$RUNNER_HOME/.config/containers"
  if [ "$DRY_RUN" = 1 ]; then printf 'RUN write %s\n' "$RUNNER_HOME/.config/containers/containers.conf"; else
    # A service user has no systemd login session to manage cgroups or a journal.
    cat > "$RUNNER_HOME/.config/containers/containers.conf" <<'CONF'
[engine]
cgroup_manager = "cgroupfs"
events_logger = "file"
CONF
    chown "$RUNNER_USER:$RUNNER_USER" "$RUNNER_HOME/.config/containers/containers.conf"
  fi
  if [ -n "$RUST" ]; then
    say "rust:$RUST-bookworm image for release builds"
    as_runner podman pull -q "docker.io/library/rust:$RUST-bookworm"
  fi
}

install_rust() {
  if [ -x "$RUNNER_HOME/.cargo/bin/rustup" ]; then
    say "rustup already installed"
    as_runner rustup self update || true
  else
    say "rustup"
    local tmp
    tmp=$(mktemp)
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$tmp"
    chmod 755 "$tmp"
    as_runner sh "$tmp" -y --profile minimal --default-toolchain none --no-modify-path
    rm -f "$tmp"
  fi
  if [ -n "$RUST" ]; then
    as_runner rustup toolchain install "$RUST" --profile minimal --component clippy,rustfmt
    as_runner rustup default "$RUST"
  fi
  if [ -n "$CARGO_DENY" ]; then
    if [ "$DRY_RUN" != 1 ] && sudo -u "$RUNNER_USER" -H "$RUNNER_HOME/.cargo/bin/cargo-deny" --version 2>/dev/null | grep -qF " $CARGO_DENY"; then
      say "cargo-deny $CARGO_DENY already installed"
    else
      say "cargo-deny $CARGO_DENY (a few minutes)"
      as_runner cargo install cargo-deny --locked --version "$CARGO_DENY" --force
    fi
  fi
}

install_browser_deps() {
  [ -n "$PLAYWRIGHT" ] || return 0
  say "Chromium system libraries for Playwright $PLAYWRIGHT"
  run env PATH="/usr/local/bin:$PATH" npx --yes "playwright@$PLAYWRIGHT" install-deps chromium
  # The browser itself goes in the runner user's cache, as the job would put it.
  as_runner npx --yes "playwright@$PLAYWRIGHT" install chromium
}

add_swap() {
  [ "$SWAP" = 1 ] || return 0
  local swap
  swap=$(awk '/^SwapTotal:/ {print $2}' "$MEMINFO")
  if [ "${swap:-0}" -ge $((2 * 1024 * 1024)) ]; then say "swap already $((swap / 1024)) MB"; return; fi
  say "4 GB swap file at /swap.climbid (so a big link doesn't get killed)"
  if [ ! -f /swap.climbid ]; then
    run fallocate -l 4G /swap.climbid
    run chmod 600 /swap.climbid
    run mkswap /swap.climbid
  fi
  run swapon /swap.climbid
  grep -q '^/swap.climbid ' /etc/fstab 2>/dev/null || run sh -c 'echo "/swap.climbid none swap sw 0 0" >> /etc/fstab'
}

# Prints "version url sha256" for the latest linux-x64 runner.
latest_runner() {
  local json ver asset url sha
  json=$(curl -fsSL https://api.github.com/repos/actions/runner/releases/latest)
  ver=$(jq -r .tag_name <<<"$json"); ver=${ver#v}
  asset="actions-runner-linux-x64-$ver.tar.gz"
  url=$(jq -r --arg a "$asset" '.assets[] | select(.name == $a) | .browser_download_url' <<<"$json")
  sha=$(jq -r --arg a "$asset" '.assets[] | select(.name == $a) | .digest // empty' <<<"$json")
  sha=${sha#sha256:}
  if [ -z "$sha" ]; then
    # Older releases list checksums only in the notes.
    sha=$(jq -r .body <<<"$json" | sed -n 's/.*<!-- BEGIN SHA linux-x64 -->\([0-9a-f]\{64\}\)<!-- END SHA linux-x64 -->.*/\1/p' | head -1)
  fi
  [ -n "$url" ] && [ -n "$sha" ] || die "couldn't find runner $asset and its checksum"
  echo "$ver $url $sha"
}

install_runner() {
  if [ -f "$RUNNER_DIR/.runner" ] && [ "$REREGISTER" = 0 ]; then
    say "runner already registered (it updates itself); --reregister to replace it"
  else
    [ -n "$TOKEN" ] || die "no registration token; run setup-runner.sh again"
    local ver url sha tmp
    read -r ver url sha < <(latest_runner)
    say "GitHub Actions runner $ver"
    tmp=$(mktemp -d)
    curl -fsSL "$url" -o "$tmp/runner.tgz"
    echo "$sha  $tmp/runner.tgz" | sha256sum -c --quiet || die "runner checksum mismatch"
    chmod 755 "$tmp"; chmod 644 "$tmp/runner.tgz" # the runner user unpacks it
    if [ -f "$RUNNER_DIR/svc.sh" ] && [ -f "$RUNNER_DIR/.service" ]; then
      (cd "$RUNNER_DIR" && run ./svc.sh stop && run ./svc.sh uninstall) || true
    fi
    run install -d -o "$RUNNER_USER" -g "$RUNNER_USER" "$RUNNER_DIR"
    as_runner tar -xzf "$tmp/runner.tgz" -C "$RUNNER_DIR"
    rm -rf "$tmp"
    run chmod 755 "$RUNNER_DIR"
    CWD=$RUNNER_DIR as_runner ./config.sh --unattended --replace \
      --url "$REPO_URL" --token "$TOKEN" \
      --name "climbid-home-$(hostname -s)" --labels "$RUNNER_LABEL" \
      --work "$RUNNER_HOME/work"
    (cd "$RUNNER_DIR" && run ./svc.sh install "$RUNNER_USER")
  fi
  write_runner_env
  service_dropin
  local unit
  unit=$(cat "$RUNNER_DIR/.service" 2>/dev/null || echo "actions.runner.service")
  run systemctl daemon-reload
  run systemctl enable "$unit"
  run systemctl restart "$unit"
}

# The runner reads .path for PATH and .env for every job's environment.
write_runner_env() {
  say "runner environment"
  run install -d -o "$RUNNER_USER" -g "$RUNNER_USER" "$RUNNER_HOME/cargo-target"
  if [ "$DRY_RUN" = 1 ]; then
    printf 'RUN write %s/.path and .env\n' "$RUNNER_DIR"
    return
  fi
  printf '%s\n' "$RUNNER_HOME/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" > "$RUNNER_DIR/.path"
  cat > "$RUNNER_DIR/.env" <<EOF
LANG=C.UTF-8
CARGO_TARGET_DIR=$RUNNER_HOME/cargo-target
CARGO_INCREMENTAL=0
XDG_RUNTIME_DIR=/run/user/$(id -u "$RUNNER_USER")
EOF
  chown "$RUNNER_USER:$RUNNER_USER" "$RUNNER_DIR/.path" "$RUNNER_DIR/.env"
}

service_dropin() {
  local unit
  unit=$(cat "$RUNNER_DIR/.service" 2>/dev/null || echo "actions.runner.service")
  say "service limits for $unit"
  run mkdir -p "/etc/systemd/system/$unit.d"
  if [ "$DRY_RUN" = 1 ]; then printf 'RUN write %s\n' "/etc/systemd/system/$unit.d/climbid.conf"; else
    cat > "/etc/systemd/system/$unit.d/climbid.conf" <<'EOF'
# Written by climbid deploy/runner/remote-setup.sh.
[Service]
# Builds yield to anything interactive on the box.
Nice=10
IOSchedulingClass=idle
# No NoNewPrivileges: rootless podman needs the setuid newuidmap. The user
# still has no password and no sudo rights.
EOF
  fi
  # Weekly: empty the shared cargo target dir once it passes 40 GB.
  if [ "$DRY_RUN" = 1 ]; then printf 'RUN write climbid-ci-prune.service and .timer\n'; else
    cat > /etc/systemd/system/climbid-ci-prune.service <<EOF
[Unit]
Description=Empty the climbid CI cargo target dir when it passes 40 GB
[Service]
Type=oneshot
User=$RUNNER_USER
ExecStart=/bin/sh -c 'd=$RUNNER_HOME/cargo-target; [ "\$(du -sm "\$d" | cut -f1)" -lt 40960 ] || find "\$d" -mindepth 1 -maxdepth 1 -exec rm -rf {} +'
EOF
    cat > /etc/systemd/system/climbid-ci-prune.timer <<'EOF'
[Unit]
Description=Weekly climbid CI disk cleanup
[Timer]
OnCalendar=Sun 04:00
Persistent=true
[Install]
WantedBy=timers.target
EOF
  fi
  run systemctl daemon-reload
  run systemctl enable --now climbid-ci-prune.timer
}

cmd_install() {
  parse_install_args "$@"
  [ "$(id -u)" = 0 ] || [ "$DRY_RUN" = 1 ] || die "install must run as root"
  take_token
  say "checking this box"
  preflight || die "this box can't build ClimbID (see FAIL lines above)"
  install_packages
  add_swap
  install_node
  make_user
  install_rust
  setup_podman
  install_browser_deps
  install_runner
  say "done. The runner shows as Idle at $REPO_URL/settings/actions/runners"
}

cmd_uninstall() {
  parse_install_args "$@"
  [ "$(id -u)" = 0 ] || [ "$DRY_RUN" = 1 ] || die "uninstall must run as root"
  take_token
  if [ -f "$RUNNER_DIR/svc.sh" ]; then
    (cd "$RUNNER_DIR" && run ./svc.sh stop && run ./svc.sh uninstall) || true
  fi
  if [ -f "$RUNNER_DIR/.runner" ]; then
    [ -n "$TOKEN" ] || die "no removal token"
    CWD=$RUNNER_DIR as_runner ./config.sh remove --token "$TOKEN"
  fi
  run loginctl disable-linger "$RUNNER_USER" || true
  run systemctl disable --now climbid-ci-prune.timer || true
  run rm -f /etc/systemd/system/climbid-ci-prune.service /etc/systemd/system/climbid-ci-prune.timer
  run userdel -r "$RUNNER_USER" || true
  say "runner removed (packages, Node.js and the swap file are left in place)"
}

main() {
  case "${1:-}" in
    check) shift; echo "Checking $(hostname -s):"; preflight ;;
    install) shift; cmd_install "$@" ;;
    uninstall) shift; cmd_uninstall "$@" ;;
    *) die "usage: $0 check | install [options] | uninstall --token-file F" ;;
  esac
}

# Tests source this file to call the functions one by one.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
