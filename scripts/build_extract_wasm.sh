#!/usr/bin/env bash
# Builds the browser module of XFeat extraction (crates/extract-wasm) and its
# timing page into target/extract-wasm/ (issue 144; docs/xfeat-on-the-phone.md).
#
#   scripts/build_extract_wasm.sh            build web/ (page + module) and node/;
#                                            web/pkg/ is what the server builds in
#   scripts/build_extract_wasm.sh --serve    then serve web/ on port 8144 to the LAN,
#                                            so a phone on the same Wi-Fi can open it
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

cargo build --locked --profile wasm --target wasm32-unknown-unknown -p climbid-engine-extract-wasm
wasm=target/wasm32-unknown-unknown/wasm/climbid_engine_extract_wasm.wasm
out=target/extract-wasm
rm -rf "$out"
mkdir -p "$out/web"
# No name or producers sections: they only help debugging and add about 3 MB.
wasm-bindgen --target web --remove-name-section --remove-producers-section --out-dir "$out/web/pkg" "$wasm"
wasm-bindgen --target nodejs --remove-name-section --remove-producers-section --out-dir "$out/node" "$wasm"
cp crates/extract-wasm/bench/index.html crates/extract-wasm/bench/bench.js "$out/web/"

module="$out/web/pkg/climbid_engine_extract_wasm_bg.wasm"
# What the server builds in (CLIMBID_EXTRACT_WASM=target/extract-wasm/web/pkg):
# the module gzipped once here (-n: no name or time, so the same module gives
# the same bytes), and a version that changes whenever the module or its glue
# does, for the URL it's served at.
gzip -9 -n -c "$module" > "$module.gz"
if command -v sha256sum > /dev/null; then sha=(sha256sum); else sha=(shasum -a 256); fi
cat "$module" "$out/web/pkg/climbid_engine_extract_wasm.js" | "${sha[@]}" | cut -c1-16 > "$out/web/pkg/version"
raw=$(wc -c < "$module")
gz=$(wc -c < "$module.gz")
echo "module: $((raw / 1024)) KB, $((gz / 1024)) KB gzipped (model included), version $(cat "$out/web/pkg/version")"

if [ "${1:-}" = "--serve" ]; then
  port=8144
  echo "Open on a phone on the same Wi-Fi: http://<this computer's LAN address>:$port/"
  if command -v ipconfig > /dev/null; then
    echo "  this Mac: http://$(ipconfig getifaddr en0 2>/dev/null || echo '?'):$port/"
  fi
  cd "$out/web"
  exec python3 -m http.server "$port" --bind 0.0.0.0
fi
