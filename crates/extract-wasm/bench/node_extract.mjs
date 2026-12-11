// Runs the browser build of XFeat extraction under Node, for the parity check.
// usage: node node_extract.mjs <wasm-bindgen --target nodejs dir> <photo.jpg>...
// Writes <photo.jpg>.wasm.xfd beside each photo and prints timings.
import { createRequire } from "node:module";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const [pkg, ...photos] = process.argv.slice(2);
if (!pkg || photos.length === 0) {
  console.error("usage: node node_extract.mjs <pkg dir> <photo.jpg>...");
  process.exit(2);
}
const x = createRequire(import.meta.url)(resolve(pkg, "climbid_engine_extract_wasm.js"));
for (const p of photos) {
  const bytes = readFileSync(p);
  let t = performance.now();
  const first = x.extract_photo(bytes);
  const cold = performance.now() - t;
  t = performance.now();
  const out = x.extract_photo(bytes);
  const warm = performance.now() - t;
  if (Buffer.compare(Buffer.from(first), Buffer.from(out)) !== 0) {
    console.error(`${p}: two runs differ`);
    process.exit(1);
  }
  writeFileSync(`${p}.wasm.xfd`, out);
  const n = new DataView(out.buffer, out.byteOffset).getUint32(12, true);
  console.log(`${p}: ${n} features, ${out.length} bytes; first ${cold.toFixed(0)} ms (compiles the network), then ${warm.toFixed(0)} ms`);
}
