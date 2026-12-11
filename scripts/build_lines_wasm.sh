#!/usr/bin/env bash
# Builds the browser module of the route-line geometry (crates/lines-wasm,
# issue 166) into crates/server/web/app/, where it is checked in:
#
#   lines.wasm         the module (about 370 KB)
#   lines-glue.js      wasm-bindgen's glue, a classic script defining climbidLinesWasm
#
# web/app/lines.js loads both. The module is checked in so the server build and
# the browser tests need no wasm toolchain; CI runs this script and fails if
# the files differ from what is committed (scripts/build_lines_wasm.sh --check).
#
# Needs the wasm32-unknown-unknown target (rustup target add wasm32-unknown-unknown)
# and wasm-bindgen-cli at the version in Cargo.lock:
#   cargo install wasm-bindgen-cli --locked --version <that version>
set -euo pipefail
cd "$(dirname "$0")/.."

want=$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/[^0-9.]/, ""); print; exit }' Cargo.lock)
have=$(wasm-bindgen --version 2>/dev/null | awk '{ print $2 }' || true)
if [ "$have" != "$want" ]; then
  echo "wasm-bindgen-cli $want is needed (found '${have:-none}'):" >&2
  echo "  cargo install wasm-bindgen-cli --locked --version $want" >&2
  exit 1
fi

# Panic messages hold source paths. Dependencies' paths start with the cargo
# home, which differs between machines (/root/.cargo here, /home/runner/.cargo
# in CI), so map it to one name: the module must build byte for byte the same
# everywhere for --check. (Adds to .cargo/config.toml's rustflags.)
registry="${CARGO_HOME:-$HOME/.cargo}/registry/src"
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p climbid-engine-lines-wasm \
  --config "target.wasm32-unknown-unknown.rustflags=[\"--remap-path-prefix=$registry=/registry\"]"
wasm=target/wasm32-unknown-unknown/wasm/climbid_engine_lines_wasm.wasm
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# A classic script, not an ES module: the desk and the app's pages load plain scripts.
wasm-bindgen --target no-modules --no-modules-global climbidLinesWasm --no-typescript \
  --remove-name-section --remove-producers-section --out-dir "$tmp" "$wasm"

app=crates/server/web/app
if [ "${1:-}" = "--check" ]; then
  ok=1
  cmp -s "$tmp/climbid_engine_lines_wasm_bg.wasm" "$app/lines.wasm" || { echo "$app/lines.wasm is out of date" >&2; ok=0; }
  cmp -s "$tmp/climbid_engine_lines_wasm.js" "$app/lines-glue.js" || { echo "$app/lines-glue.js is out of date" >&2; ok=0; }
  if [ "$ok" = 0 ]; then
    echo "Run scripts/build_lines_wasm.sh and commit the result." >&2
    exit 1
  fi
  echo "lines module up to date"
  exit 0
fi
cp "$tmp/climbid_engine_lines_wasm_bg.wasm" "$app/lines.wasm"
cp "$tmp/climbid_engine_lines_wasm.js" "$app/lines-glue.js"
echo "lines.wasm: $(wc -c < "$app/lines.wasm") bytes, lines-glue.js: $(wc -c < "$app/lines-glue.js") bytes"
