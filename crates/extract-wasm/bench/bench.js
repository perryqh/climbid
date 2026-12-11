// Timing page for XFeat extraction in the browser (issue 144). Built and served
// by scripts/build_extract_wasm.sh; see docs/xfeat-on-the-phone.md.
import init, { extract_photo, extract_rgba, warm_up_for } from "./pkg/climbid_engine_extract_wasm.js";

// The identify page's upload today (identify.js): long side 1600, JPEG quality 0.8.
const MAX_EDGE = 1600;
const QUALITY = 0.8;
const RUNS = 5;

const $ = (id) => document.getElementById(id);
const lines = [];
function log(s) {
  lines.push(s);
  $("out").textContent = lines.join("\n");
}
const ms = (t) => `${Math.round(t)} ms`;
const kb = (n) => `${Math.round(n / 1024)} KB`;
const median = (xs) => [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)];
const tick = () => new Promise((ok) => setTimeout(ok, 0));

async function load() {
  log(`Browser: ${navigator.userAgent}`);
  log(`CPU cores: ${navigator.hardwareConcurrency ?? "?"}, device memory: ${navigator.deviceMemory ?? "?"} GB`);
  const t = performance.now();
  const url = new URL("./pkg/climbid_engine_extract_wasm_bg.wasm", import.meta.url);
  const res = await fetch(url);
  const bytes = await res.arrayBuffer();
  const fetched = performance.now();
  await init({ module_or_path: bytes });
  const ready = performance.now();
  log(`Module: ${kb(bytes.byteLength)} (encoding ${res.headers.get("content-encoding") ?? "none"}); fetched in ${ms(fetched - t)}, compiled in ${ms(ready - fetched)}`);
  $("run").textContent = "Time extraction";
  $("run").disabled = false;
}

/** The photo upright at most MAX_EDGE on its long side, as identify.js draws it. */
async function draw(file) {
  const bmp = await createImageBitmap(file);
  const scale = Math.min(1, MAX_EDGE / Math.max(bmp.width, bmp.height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.round(bmp.width * scale);
  canvas.height = Math.round(bmp.height * scale);
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bmp, 0, 0, canvas.width, canvas.height);
  bmp.close();
  return canvas;
}

// For a phone driven over USB (docs/xfeat-on-the-phone.md): ?photo=<url> times
// that photo instead of a picked one, and &auto runs as soon as the module loads.
// When done the page title becomes "done" and the results are in #out.
const params = new URLSearchParams(location.search);

async function chosenPhoto() {
  if (params.has("photo")) {
    const res = await fetch(params.get("photo"));
    if (!res.ok) throw new Error(`fetching ${params.get("photo")}: ${res.status}`);
    return await res.blob();
  }
  return $("photo").files[0];
}

async function run() {
  const file = await chosenPhoto().catch((e) => {
    log(`Failed: ${e}`);
    return null;
  });
  if (!file) {
    log("Pick a photo first.");
    document.title = "done";
    return;
  }
  $("run").disabled = true;
  try {
    log(`\nPhoto: ${kb(file.size)}`);
    let t = performance.now();
    const canvas = await draw(file);
    const { width, height } = canvas;
    const pixels = canvas.getContext("2d").getImageData(0, 0, width, height).data;
    log(`Decode and shrink to ${width} x ${height} (browser): ${ms(performance.now() - t)}`);
    const jpeg = await new Promise((ok) => canvas.toBlob(ok, "image/jpeg", QUALITY));
    const jpegBytes = new Uint8Array(await jpeg.arrayBuffer());
    log(`Today's upload (JPEG ${QUALITY}): ${kb(jpegBytes.length)}`);

    t = performance.now();
    warm_up_for(width, height);
    log(`Compile the network for this size (once per visit): ${ms(performance.now() - t)}`);

    const fromPixels = [];
    let features;
    for (let i = 0; i < RUNS; i++) {
      await tick(); // let the page repaint between runs
      t = performance.now();
      features = extract_rgba(width, height, new Uint8Array(pixels));
      fromPixels.push(performance.now() - t);
    }
    const n = new DataView(features.buffer, features.byteOffset).getUint32(12, true);
    log(`Extract from canvas pixels, ${RUNS} runs: p50 ${ms(median(fromPixels))} (${fromPixels.map(Math.round).join(", ")})`);
    log(`Features: ${n}, ${kb(features.length)} to upload (${Math.round((100 * features.length) / jpegBytes.length)}% of the JPEG)`);

    const fromJpeg = [];
    for (let i = 0; i < 3; i++) {
      await tick();
      t = performance.now();
      extract_photo(jpegBytes);
      fromJpeg.push(performance.now() - t);
    }
    log(`Extract from the JPEG (Rust decodes it, as the server does), 3 runs: p50 ${ms(median(fromJpeg))}`);
    $("copy").disabled = false;
  } catch (e) {
    log(`Failed: ${e}`);
  } finally {
    $("run").disabled = false;
    document.title = "done";
  }
}

$("run").addEventListener("click", run);
$("copy").addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(lines.join("\n"));
    $("copy").textContent = "Copied";
  } catch (_) {
    // No clipboard over plain http on a LAN address: select the text to copy by hand.
    getSelection().selectAllChildren($("out"));
  }
});
load()
  .then(() => (params.has("auto") ? run() : null))
  .catch((e) => {
    log(`Could not load the module: ${e}`);
    document.title = "done";
  });
