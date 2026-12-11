// Runs offline identify in the browser build under Node, for the parity check
// (issue 167; crates/matcher/examples/offline_parity.rs writes the inputs).
// usage: node node_offline.mjs <wasm-bindgen --target nodejs dir> <dir>
// Loads <dir>/crag-*.bin, then answers every question in <dir>/queries.json
// into <dir>/q-<query>.<place>.wasm.json, and prints timings.
import { createRequire } from "node:module";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const [pkg, dir] = process.argv.slice(2);
if (!pkg || !dir) {
  console.error("usage: node node_offline.mjs <pkg dir> <dir>");
  process.exit(2);
}
const x = createRequire(import.meta.url)(resolve(pkg, "climbid_engine_extract_wasm.js"));
for (const f of readdirSync(dir).filter((f) => /^crag-.*\.bin$/.test(f)).sort()) {
  const t = performance.now();
  const held = JSON.parse(x.offline_add(readFileSync(join(dir, f))));
  console.log(`${f}: loaded in ${(performance.now() - t).toFixed(0)} ms; holding ${held.map((c) => c.crag_uuid).join(", ")}`);
}
for (const q of JSON.parse(readFileSync(join(dir, "queries.json"), "utf8"))) {
  const features = readFileSync(join(dir, `q-${q.query}.xfd`));
  const t = performance.now();
  const answer = x.offline_identify(features, q.at.lat, q.at.lng, q.at.accuracy_m);
  const ms = performance.now() - t;
  writeFileSync(join(dir, `q-${q.query}.${q.place}.wasm.json`), answer);
  console.log(`q-${q.query}.${q.place}: ${JSON.parse(answer).status} in ${ms.toFixed(0)} ms`);
}
