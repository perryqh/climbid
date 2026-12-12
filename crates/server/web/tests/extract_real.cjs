// Browser test with the real extraction module (issue 151): the identify page
// loads the module built by scripts/build_extract_wasm.sh in its worker, under
// the server's own Content-Security-Policy,
// reads a photo's features and uploads them. Checks the bytes are well formed
// XFD1 for the 1600 px copy, and prints how long reading took. Also runs
// Field Mode's face check on those features. The server and
// Google's script are faked with Playwright routes on an https origin.
//
//   scripts/build_extract_wasm.sh
//   node crates/server/web/tests/extract_real.cjs [target/extract-wasm/web/pkg]
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const ROOT = path.join(__dirname, '..', '..', '..', '..');
const APP = path.join(__dirname, '..', 'app');
const PKG = path.resolve(process.argv[2] || path.join(ROOT, 'target', 'extract-wasm', 'web', 'pkg'));
const ORIGIN = 'https://climbid.test';
const VERSION = fs.readFileSync(path.join(PKG, 'version'), 'utf8').trim();
const JS = `/web/extract/${VERSION}/climbid_engine_extract_wasm.js`;
const WASM = `/web/extract/${VERSION}/climbid_engine_extract_wasm_bg.wasm`;

// The pages' Content-Security-Policy, read from the server's source.
const WEB_RS = fs.readFileSync(path.join(ROOT, 'crates', 'server', 'src', 'web.rs'), 'utf8');
const CSP = /const CSP: &str = "([^"]+)";/.exec(WEB_RS)[1].replace(/\\\n\s*/g, '');

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
  '/web/extract-worker.js': ['extract-worker.js', 'text/javascript'],
};

/** The parts of a multipart body: {name: Buffer}. */
function parseMultipart(body, type) {
  const boundary = Buffer.from('--' + /boundary=(.+)$/.exec(type)[1]);
  const parts = {};
  let at = body.indexOf(boundary);
  while (at >= 0) {
    const next = body.indexOf(boundary, at + boundary.length);
    if (next < 0) break;
    const part = body.subarray(at + boundary.length + 2, next - 2);
    const split = part.indexOf('\r\n\r\n');
    const head = part.subarray(0, split).toString();
    parts[/name="([^"]+)"/.exec(head)[1]] = part.subarray(split + 4);
    at = next;
  }
  return parts;
}

(async () => {
  assert.ok(CSP.includes("'wasm-unsafe-eval'"), CSP);
  const browser = await browserEngine.launch();
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const uploads = [];
  // Sent as is: Playwright hands a fulfilled body to the page without decoding
  // it, so the gzip the server sends (tested in crates/server/tests) can't be shown here.
  const wasm = fs.readFileSync(path.join(PKG, 'climbid_engine_extract_wasm_bg.wasm'));
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      const headers = type === 'text/html' ? { 'content-security-policy': CSP } : {};
      return route.fulfill({ contentType: type, headers, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === JS) return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(PKG, 'climbid_engine_extract_wasm.js')) });
    if (p === WASM) return route.fulfill({ contentType: 'application/wasm', body: wasm });
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true, phone_features: true, extract_js: JS, extract_wasm: WASM });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/identify' && req.method() === 'POST') {
      uploads.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      await new Promise((ok) => setTimeout(ok, 500)); // time to read the status line
      return json({ request_id: 'r1', status: 'no_match', photo_kept: false, climbs: [], suggestions: [] });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await browserEngine.recordForms(context);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  // The extraction's own errors; the pages' others are other tests' business.
  page.on('console', (m) => { if (m.type() === 'error' && /wasm|WebAssembly|extract/i.test(m.text())) errors.push(m.text()); });
  await page.goto(`${ORIGIN}/app`);
  await page.waitForSelector('#signed-in:not([hidden])');
  await page.waitForFunction(() => phone.ready || phone.off, null, { timeout: 120000 });
  assert.equal(await page.evaluate(() => phone.off), null, `the module loaded under the CSP: ${await page.evaluate(() => phone.error)}`);

  // A textured photo: smooth noise at a few scales, which has corners to find.
  const b64 = await page.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 2000; c.height = 1500;
    const x = c.getContext('2d');
    for (let i = 0; i < 4000; i++) {
      x.fillStyle = `hsl(${(Math.random() * 40) | 0}, 30%, ${(20 + Math.random() * 60) | 0}%)`;
      const r = 4 + Math.random() * 60;
      x.fillRect(Math.random() * 2000, Math.random() * 1500, r, r * (0.3 + Math.random()));
    }
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  });
  // Waits for the warm-up to finish too, so the timing is a photo's alone.
  await page.evaluate(() => phone.call('warm', { width: 1600, height: 1200 }));
  await page.setInputFiles('#camera', { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') });
  await page.waitForFunction(() => /read on your phone in/.test(document.getElementById('status').textContent), null, { timeout: 30000 });
  const status = await page.textContent('#status');
  for (let i = 0; i < 1200 && uploads.length === 0; i++) await page.waitForTimeout(25);
  assert.equal(uploads.length, 1);
  assert.ok(uploads[0].features, `features sent (off: ${await page.evaluate(() => phone.off)})`);
  assert.equal(uploads[0].photo, undefined);
  // The bytes as the page sent them (browser.cjs, recordForms).
  const [sent] = await browserEngine.sentForms(page, '/web/identify');
  const f = sent.features;
  assert.equal(f.subarray(0, 4).toString('latin1'), 'XFD1');
  assert.deepEqual([f.readUInt16LE(4), f.readUInt16LE(6)], [1600, 1200]);
  const n = f.readUInt32LE(12);
  assert.ok(n > 100 && n <= 4096, `${n} features`);
  assert.equal(f.length, 16 + 76 * n);
  // Field Mode's face check (docs/faces.md) in the real module: the photo
  // against itself is the key's own view, and a start tap lands where it was.
  const check = await page.evaluate(async (bytes) => {
    const b = new Uint8Array(bytes);
    return phone.faceCheck(b, b, [[0.5, 0.5]]);
  }, [...f]);
  assert.ok(check, 'face_check answered');
  assert.equal(check.verdict, 'same_as_key', JSON.stringify(check));
  assert.equal(check.outline.length, 4);
  assert.ok(Math.abs(check.starts[0][0] - 0.5) < 0.01 && Math.abs(check.starts[0][1] - 0.5) < 0.01, JSON.stringify(check.starts));
  console.log(`real module face check: ${check.verdict}, ${check.inliers} inliers`);
  console.log(`real module: ${n} features, ${(f.length / 1024).toFixed(0)} KB; ${/read on your phone in [\d.]+ s/.exec(status) || status}`);
  assert.deepEqual(errors, []);
  await browser.close();
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
