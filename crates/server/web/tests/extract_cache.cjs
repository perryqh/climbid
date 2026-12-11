// Browser test for the service worker keeping the extraction module (issue 151):
// the module's files under /web/extract/<version>/ are fetched from the server
// once and then served from the worker's own cache, even with no signal; asking
// for a new version fetches it and drops the old version's cache; and a new
// shell (the worker's other cache) leaves the module's cache alone. The server
// is faked with Playwright routes on an https origin (service workers need a
// secure origin), so this needs only crates/server/web.
//
//   node crates/server/web/tests/extract_cache.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';

const FILES = {
  '/capture': ['capture.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
};

/** The fake server; counts module requests, and goes offline on `s.offline`. */
async function fakeServer(context, sw) {
  const s = { offline: false, module: [] };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    if (p === '/sw.js') return route.fulfill({ contentType: 'text/javascript', body: sw() });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p.startsWith('/web/extract/')) {
      s.module.push({ path: p, fromWorker: !!req.serviceWorker() });
      if (s.offline) return route.abort('internetdisconnected');
      return route.fulfill({
        contentType: p.endsWith('.wasm') ? 'application/wasm' : 'text/javascript',
        headers: { 'cache-control': 'public, max-age=31536000, immutable' },
        body: `module ${p}`,
      });
    }
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** Fetches `p` from the page, bypassing the HTTP cache so only the worker can answer. */
function get(page, p) {
  return page.evaluate(async (p) => {
    try {
      const r = await fetch(p, { cache: 'no-store' });
      return { status: r.status, text: await r.text() };
    } catch (e) {
      return { status: 0, text: String(e) };
    }
  }, p);
}

const keys = (page) => page.evaluate(() => caches.keys());

(async () => {
  const browser = await chromium.launch({ channel: 'chromium' });
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  let swText = fs.readFileSync(path.join(APP, 'sw.js'), 'utf8');
  const s = await fakeServer(context, () => swText);
  const page = await context.newPage();
  await page.goto(`${ORIGIN}/capture`);
  await page.evaluate(() => navigator.serviceWorker.ready);
  await page.reload(); // now controlled by the worker
  await page.waitForFunction(() => !!navigator.serviceWorker.controller);

  const v1js = '/web/extract/aaaaaaaaaaaaaaaa/climbid_engine_extract_wasm.js';
  const v1wasm = '/web/extract/aaaaaaaaaaaaaaaa/climbid_engine_extract_wasm_bg.wasm';

  // First time: from the server, through the worker.
  assert.deepEqual(await get(page, v1wasm), { status: 200, text: `module ${v1wasm}` });
  assert.deepEqual(await get(page, v1js), { status: 200, text: `module ${v1js}` });
  assert.equal(s.module.length, 2);
  assert.ok(s.module.every((r) => r.fromWorker), 'the worker fetched them');
  assert.ok((await keys(page)).includes('climbid-extract-aaaaaaaaaaaaaaaa'), String(await keys(page)));

  // Again, and with no signal: from the worker's cache, the server isn't asked.
  s.offline = true;
  assert.deepEqual(await get(page, v1wasm), { status: 200, text: `module ${v1wasm}` });
  assert.deepEqual(await get(page, v1js), { status: 200, text: `module ${v1js}` });
  assert.equal(s.module.length, 2, 'served from the cache');

  // A new shell (a new worker) keeps the module's cache.
  s.offline = false;
  swText = swText.replace(/const CACHE = "climbid-shell-v(\d+)";/, (_, n) => `const CACHE = "climbid-shell-v${Number(n) + 100}";`);
  assert.notEqual(swText, fs.readFileSync(path.join(APP, 'sw.js'), 'utf8'), 'the shell version changed');
  await page.evaluate(async () => {
    // A new script URL, as a browser would see a changed worker.
    const changed = new Promise((ok) => navigator.serviceWorker.addEventListener('controllerchange', ok, { once: true }));
    await navigator.serviceWorker.register('/sw.js?shell=2');
    await changed;
  });
  // The new worker has activated once the old shell's cache is gone.
  let after = [];
  for (let i = 0; i < 100; i++) {
    after = await keys(page);
    if (after.some((n) => /^climbid-shell-v1\d\d$/.test(n)) && !after.some((n) => /^climbid-shell-v\d$/.test(n))) break;
    await page.waitForTimeout(50);
  }
  assert.ok(!after.some((n) => /^climbid-shell-v\d$/.test(n)), `the new worker activated: ${after}`);
  assert.ok(after.includes('climbid-extract-aaaaaaaaaaaaaaaa'), `kept across a new shell: ${after}`);
  s.offline = true;
  assert.equal((await get(page, v1wasm)).status, 200, 'still served with no signal');

  // A new version is fetched, and the old one's cache goes.
  s.offline = false;
  const v2wasm = '/web/extract/bbbbbbbbbbbbbbbb/climbid_engine_extract_wasm_bg.wasm';
  assert.deepEqual(await get(page, v2wasm), { status: 200, text: `module ${v2wasm}` });
  const now = await keys(page);
  assert.ok(now.includes('climbid-extract-bbbbbbbbbbbbbbbb'), String(now));
  assert.ok(!now.includes('climbid-extract-aaaaaaaaaaaaaaaa'), `old version dropped: ${now}`);

  // A failed fetch isn't kept.
  s.offline = true;
  const v3 = '/web/extract/cccccccccccccccc/climbid_engine_extract_wasm_bg.wasm';
  assert.equal((await get(page, v3)).status, 0);
  s.offline = false;
  const n = s.module.length;
  assert.equal((await get(page, v3)).status, 200);
  assert.equal(s.module.length, n + 1, 'asked the server again');
  assert.ok((await keys(page)).includes('climbid-extract-bbbbbbbbbbbbbbbb') === false, 'v3 replaced v2');

  await browser.close();
  console.log('extract cache: ok');
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
