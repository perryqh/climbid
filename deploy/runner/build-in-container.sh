#!/usr/bin/env bash
# Builds the release server binary inside Debian 12 (glibc 2.36), so it runs
# on the Droplet (Ubuntu 24.04, glibc 2.39) whatever the build box runs. The
# home runner uses this because its own glibc is newer than the Droplet's.
#   deploy/runner/build-in-container.sh <output-file>
#
# Uses the official rust:<pinned version>-bookworm image, with rootless podman
# (or docker). The cargo registry and target folder persist in
# ~/.cache/climbid-release, so later builds are incremental. The source is
# mounted read-only.
set -euo pipefail
OUT=${1:?output file}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
RUST=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml")
[ -n "$RUST" ] || { echo "no channel in rust-toolchain.toml" >&2; exit 1; }
IMAGE=${BUILD_IMAGE:-docker.io/library/rust:$RUST-bookworm}
ENGINE=${CONTAINER_ENGINE:-$(command -v podman || command -v docker || true)}
[ -n "$ENGINE" ] || { echo "neither podman nor docker is installed; run deploy/runner/setup-runner.sh again" >&2; exit 1; }
CACHE=${BUILD_CACHE:-$HOME/.cache/climbid-release}
mkdir -p "$CACHE/target" "$CACHE/registry" "$CACHE/git"

USER_ARGS=()
# Rootful docker would leave root-owned files in the cache; rootless podman
# maps the container's root to the calling user already.
case "$(basename "$ENGINE")" in docker) USER_ARGS=(--user "$(id -u):$(id -g)" -e CARGO_HOME=/usr/local/cargo) ;; esac

# RUSTUP_TOOLCHAIN skips rust-toolchain.toml's clippy and rustfmt, which the
# image doesn't have and a release build doesn't need.
"$ENGINE" run --rm --pull=missing "${USER_ARGS[@]}" \
  -v "$ROOT:/src:ro" \
  -v "$CACHE/target:/target" \
  -v "$CACHE/registry:/usr/local/cargo/registry" \
  -v "$CACHE/git:/usr/local/cargo/git" \
  -e CARGO_TARGET_DIR=/target -e RUSTUP_TOOLCHAIN="$RUST" -e CARGO_TERM_COLOR \
  -e CLIMBID_COMMIT -e CLIMBID_BUILD_UNIX \
  -w /src "$IMAGE" \
  cargo build --release -p climbid-engine --locked
cp "$CACHE/target/release/climbid-engine" "$OUT"
"$HERE/check-glibc.sh" "$OUT"
