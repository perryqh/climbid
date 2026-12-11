// Reads photos' features exactly as the identify page does on a phone (issue
// 151), for `climbid-matcher eval-identify --phone-features`: in headless
// Chromium, each photo is shrunk with identify.js's own shrink() (the browser
// decodes it upright and draws it at most 1600 px on its long side), and the
// canvas pixels go to the browser build's extract_rgba. Writes
// <out>/<sha256 of the photo file>.xfd for each one.
//
//   scripts/build_extract_wasm.sh
//   node crates/extract-wasm/bench/browser_extract.cjs target/extract-wasm/web/pkg <out> <photo.jpg>...
//
// Needs Playwright (require('playwright')). Nothing leaves this machine: the
// page is served from Playwright routes.
'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const [pkg, out, ...photos] = process.argv.slice(2);
if (!pkg || !out || photos.length === 0) {
  console.error('usage: node browser_extract.cjs <pkg dir> <out dir> <photo.jpg>...');
  process.exit(2);
}
const APP = path.join(__dirname, '..', '..', 'server', 'web', 'app');
const ORIGIN = 'https://extract.test';

const PAGE = `<!doctype html><meta charset="utf-8"><body>
<script src="/identify.js"></script>
<script type="module">
  import init, { extract_rgba } from "/pkg/climbid_engine_extract_wasm.js";
  await init({ module_or_path: "/pkg/climbid_engine_extract_wasm_bg.wasm" });
  window.read = async (b64) => {
    const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    const { image } = await shrink(new Blob([bytes], { type: "image/jpeg" }), true);
    const t = performance.now();
    const f = extract_rgba(image.width, image.height, new Uint8Array(image.data.buffer));
    const ms = performance.now() - t;
    let s = "";
    for (let i = 0; i < f.length; i += 0x8000) s += String.fromCharCode(...f.subarray(i, i + 0x8000));
    return { b64: btoa(s), width: image.width, height: image.height, ms };
  };
  window.ready = true;
</script>`;

(async () => {
  fs.mkdirSync(out, { recursive: true });
  const browser = await chromium.launch();
  const page = await browser.newPage();
  await page.route(`${ORIGIN}/**`, (route) => {
    const p = new URL(route.request().url()).pathname;
    if (p === '/') return route.fulfill({ contentType: 'text/html', body: PAGE });
    if (p === '/identify.js') return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(APP, 'identify.js')) });
    if (p.startsWith('/pkg/')) {
      const file = path.join(pkg, path.basename(p));
      const type = p.endsWith('.wasm') ? 'application/wasm' : 'text/javascript';
      return route.fulfill({ contentType: type, body: fs.readFileSync(file) });
    }
    return route.fulfill({ status: 404, body: '' });
  });
  page.on('pageerror', (e) => { console.error(e); process.exit(1); });
  await page.goto(`${ORIGIN}/`);
  await page.waitForFunction(() => window.ready === true, null, { timeout: 120000 });
  for (const photo of photos) {
    const bytes = fs.readFileSync(photo);
    const sha = crypto.createHash('sha256').update(bytes).digest('hex');
    const r = await page.evaluate((b64) => window.read(b64), bytes.toString('base64'));
    const f = Buffer.from(r.b64, 'base64');
    fs.writeFileSync(path.join(out, `${sha}.xfd`), f);
    console.log(`${path.basename(photo)}: ${f.readUInt32LE(12)} features at ${r.width} x ${r.height}, ${r.ms.toFixed(0)} ms -> ${sha}.xfd`);
  }
  await browser.close();
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
