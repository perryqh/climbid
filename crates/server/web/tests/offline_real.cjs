// Browser test of offline identify with the real module (issue 167): Coverage
// downloads a crag into IndexedDB, then Identify answers on the phone when the
// crag covers where the photo was taken (nothing uploaded), asks the server
// when it doesn't, answers from the phone again with no signal (queueing
// anything short of a match for the server), and signing out forgets the
// downloads. The server and Google's script are faked with Playwright routes
// on an https origin; the bundles and photos come from the native parity
// example, so the crag really holds the photographed rock.
//
//   scripts/build_extract_wasm.sh
//   cargo run --release -p climbid-engine-matcher --features testing --example offline_parity -- write <dir>
//   node crates/server/web/tests/offline_real.cjs <dir> [target/extract-wasm/web/pkg]
'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const ROOT = path.join(__dirname, '..', '..', '..', '..');
const APP = path.join(__dirname, '..', 'app');
const DIR = path.resolve(process.argv[2] || '');
const PKG = path.resolve(process.argv[3] || path.join(ROOT, 'target', 'extract-wasm', 'web', 'pkg'));
const ORIGIN = 'https://climbid.test';
const VERSION = fs.readFileSync(path.join(PKG, 'version'), 'utf8').trim();
const JS = `/web/extract/${VERSION}/climbid_engine_extract_wasm.js`;
const WASM = `/web/extract/${VERSION}/climbid_engine_extract_wasm_bg.wasm`;
const WEB_RS = fs.readFileSync(path.join(ROOT, 'crates', 'server', 'src', 'web.rs'), 'utf8');
const CSP = /const CSP: &str = "([^"]+)";/.exec(WEB_RS)[1].replace(/\\\n\s*/g, '');
// Where the parity example puts its references (offline_parity.rs).
const AT = { latitude: 43.4136, longitude: -89.7123, accuracy: 8 };
const FAR = { latitude: 44.5, longitude: -88.0, accuracy: 30 };

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/coverage': ['coverage.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/offline.js': ['offline.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
  '/web/coverage.js': ['coverage.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
  '/web/extract-worker.js': ['extract-worker.js', 'text/javascript'],
};

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const SERVER_ANSWER = { request_id: 'srv', status: 'no_match', photo_kept: false, climbs: [], suggestions: [] };

(async () => {
  assert.ok(fs.existsSync(path.join(DIR, 'crag-east.bin')), `run offline_parity write ${DIR} first`);
  const bundles = {};
  for (const crag of ['east', 'west']) {
    const bytes = fs.readFileSync(path.join(DIR, `crag-${crag}.bin`));
    bundles[crag] = { bytes, version: crypto.createHash('sha256').update(bytes).digest('hex').slice(0, 16) };
  }
  const list = () => ({
    crags: Object.entries(bundles).map(([crag, b]) => ({
      crag_uuid: crag, name: `Crag ${crag}`, version: b.version, references: crag === 'east' ? 2 : 1, bytes: b.bytes.length,
    })),
  });
  const wasm = fs.readFileSync(path.join(PKG, 'climbid_engine_extract_wasm_bg.wasm'));
  const browser = await browserEngine.launch();
  const context = await browser.newContext({
    ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 },
    permissions: ['geolocation'], geolocation: AT,
  });
  const posts = [];
  const downloads = [];
  // No signal: requests to the server fail (Playwright's routes would still answer).
  let noSignal = false;
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      const headers = type === 'text/html' ? { 'content-security-policy': CSP } : {};
      return route.fulfill({ contentType: type, headers, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === JS) return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(PKG, 'climbid_engine_extract_wasm.js')) });
    if (p === WASM) return route.fulfill({ contentType: 'application/wasm', body: wasm });
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    // Offline identify only: the server takes photos, not features, from this account.
    if (p === '/web/me') return json({ email: 'friend@example.com', role: 'regular', editor: false, offline_identify: true, extract_js: JS, extract_wasm: WASM });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/coverage') return json({ has_pack: true, walls: [], totals: { lines: 0, photos: 0, none: 0 }, more: 0 });
    if (p === '/web/offline/crags') return json(list());
    const m = /^\/web\/offline\/crags\/(\w+)$/.exec(p);
    if (m && bundles[m[1]]) {
      downloads.push(m[1]);
      const b = bundles[m[1]];
      return route.fulfill({ contentType: 'application/octet-stream', headers: { etag: `"${b.version}"` }, body: b.bytes });
    }
    if (noSignal) return route.abort('internetdisconnected');
    if (p === '/web/identify' && req.method() === 'POST') {
      posts.push(req.postDataBuffer());
      return json(SERVER_ANSWER);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => { if (m.type() === 'error' && /wasm|WebAssembly|extract|offline/i.test(m.text())) errors.push(m.text()); });

  // ---- Coverage: download East ----
  await page.goto(`${ORIGIN}/coverage`);
  await page.waitForSelector('#offline:not([hidden]) li.offline-crag');
  assert.deepEqual(await page.$$eval('li.offline-crag strong', (els) => els.map((e) => e.textContent)), ['Crag east', 'Crag west']);
  await page.click('li[data-crag=east] button.offline-download');
  // The list is redrawn after each change, so the row may be missing for a moment.
  const row = () => page.waitForFunction(() => {
    const li = document.querySelector('li[data-crag=east]');
    return !!li && /downloaded/.test(li.textContent) && !li.querySelector('button.offline-update, button.offline-download');
  });
  await row();
  assert.deepEqual(downloads, ['east']);
  assert.ok(await page.$('li[data-crag=east] button.offline-remove'), 'a downloaded crag can be removed');
  assert.ok(!(await page.$('li[data-crag=east] button.offline-download')), 'and is not offered again');
  // A newer version on the server is offered as an update.
  bundles.east.version = 'ffffffffffffffff';
  await page.reload();
  await page.waitForSelector('li[data-crag=east] button.offline-update');
  assert.match(await page.textContent('li[data-crag=east]'), /update available/);
  await page.click('li[data-crag=east] button.offline-update');
  await row();
  assert.deepEqual(downloads, ['east', 'east']);

  // ---- Identify on the phone ----
  await page.goto(`${ORIGIN}/app`);
  await page.waitForSelector('#signed-in:not([hidden])');
  await page.waitForFunction(() => phone.ready || phone.off, null, { timeout: 120000 });
  assert.equal(await page.evaluate(() => phone.off), null, `module loaded: ${await page.evaluate(() => phone.error)}`);
  assert.equal(await page.evaluate(() => offline.load()), 1, 'the downloaded crag is in the module');
  await page.evaluate(() => phone.call('warm', { width: 1200, height: 900 }));
  await page.evaluate(() => {
    window.__reads = [];
    const read = phone.extract.bind(phone);
    phone.extract = async (image) => {
      const t = performance.now();
      const r = await read(image);
      window.__reads.push(r ? r.ms : `none after ${Math.round(performance.now() - t)}`);
      return r;
    };
  });
  await page.waitForFunction(() => /±/.test(document.getElementById('fix').textContent) || sensors.fix, null, { timeout: 10000 });

  const shoot = async (name) => {
    await page.evaluate(() => { document.getElementById('status').textContent = ''; });
    await page.setInputFiles('#camera', { name: `${name}.jpg`, mimeType: 'image/jpeg', buffer: fs.readFileSync(path.join(DIR, `q-${name}.jpg`)) });
  };
  // Why the phone didn't answer, when it didn't: the module turned off (slow, no
  // SIMD), and how long the last photo's features took.
  const why = () => page.evaluate(async () => {
    const h = await store.all('history');
    return ` [phone off: ${phone.off}, error: ${phone.error}, ready: ${phone.ready}, reads (ms): ${window.__reads}, history: ${h.length}]`;
  });
  const settled = () => page.waitForFunction(() => {
    const t = document.getElementById('status').textContent;
    return /climb|No match|No reference|No signal|Couldn't/.test(t) && !/Identifying|Reading/.test(t);
  }, null, { timeout: 60000 });

  // 1. Near the downloaded crag: answered here, nothing uploaded.
  let started = Date.now();
  await shoot('same');
  await settled();
  let status = await page.textContent('#status');
  assert.match(status, /Answered on your phone/, status);
  assert.match(status, /2 climbs/, status);
  assert.equal(posts.length, 0, 'nothing uploaded');
  const climbs = await page.$$eval('#climbs > li', (els) => els.map((e) => e.textContent));
  assert.ok(climbs.some((t) => /5\.7/.test(t)), `grades from the download: ${climbs}`);
  const kept = await page.evaluate(async () => (await store.all('history')).map((h) => h.resp.on_phone));
  assert.deepEqual(kept, [true], 'kept in History as an on-phone answer');
  console.log(`on the phone: "${status.trim()}" (${Date.now() - started} ms end to end)`);

  // 1b. Near the crag but no match on the phone, with signal: the server is
  // asked too (it also tries walls far from the fix), and its answer shown.
  await shoot('unknown');
  await settled();
  status = await page.textContent('#status');
  assert.doesNotMatch(status, /Answered on your phone/, status);
  assert.equal(posts.length, 1, 'asked the server about a miss');
  posts.length = 0;

  // 2. Far from any downloaded crag, with signal: the server answers, from the photo.
  await context.setGeolocation(FAR);
  await page.waitForFunction(() => sensors.fix && sensors.fix.lat > 44, null, { timeout: 10000 });
  await shoot('same');
  await settled();
  status = await page.textContent('#status');
  assert.doesNotMatch(status, /Answered on your phone/, status);
  assert.equal(posts.length, 1, 'asked the server');
  assert.ok(posts[0].includes(Buffer.from('name="photo"')), 'the photo, since this account uploads no features');
  assert.ok(!posts[0].includes(Buffer.from('name="features"')));

  // 3. No signal, far away: the phone answers from what it holds (the server's far fallback).
  await context.setOffline(true);
  noSignal = true;
  // Playwright's offline WebKit also stops the page decoding a photo it holds
  // (createImageBitmap on a File), which no phone in airplane mode does. There,
  // the faked server refusing every request (noSignal) stands in for no signal.
  const decodes = await page.evaluate(async (b64) => {
    const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    try { (await createImageBitmap(new Blob([bytes], { type: 'image/jpeg' }))).close(); return 'yes'; } catch (e) { return `no (${e.message})`; }
  }, fs.readFileSync(path.join(DIR, 'q-same.jpg')).toString('base64'));
  console.log(`offline, the page decodes a photo: ${decodes}`);
  if (browserEngine.NAME === 'webkit') await context.setOffline(false);
  await shoot('same');
  await settled();
  status = await page.textContent('#status');
  assert.match(status, /Answered on your phone/, status + await why());
  assert.equal(await page.evaluate(async () => (await store.all('waiting')).length), 0, 'a match waits for nothing');

  // 4. No signal, unknown rock: the phone says so, and the photo waits for the server too.
  await context.setGeolocation(AT);
  await page.waitForFunction(() => sensors.fix && sensors.fix.lat < 44, null, { timeout: 10000 });
  await shoot('unknown');
  await page.waitForFunction(() => /server will also look/.test(document.getElementById('status').textContent), null, { timeout: 60000 }).catch(async (e) => { throw new Error(`${e.message}: ${await page.textContent('#status')} / waiting ${await page.textContent('#waiting')}`); });
  status = await page.textContent('#status');
  assert.match(status, /No match\..*Answered on your phone/, status);
  assert.equal(await page.evaluate(async () => (await store.all('waiting')).length), 1);
  await context.setOffline(false);
  noSignal = false;

  // 5. Signing out forgets the downloads.
  await page.evaluate(() => clearLocalData());
  const dbs = await page.evaluate(async () => (await indexedDB.databases()).map((d) => d.name));
  assert.ok(!dbs.includes('climbid-offline'), `downloads forgotten: ${dbs}`);

  assert.deepEqual(errors, []);
  await browser.close();
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
