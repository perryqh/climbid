// Browser test for Field Mode's "Check coverage here" (issue 168): a photo
// taken just for the check says whether the wall is well covered, only just
// covered, not covered or has nothing yet, from Identify's own answer. A
// downloaded crag answers on the phone, uploading nothing; otherwise the server
// does. With no signal and no crag it says so. The check's photo is never
// added to the reference photos.
//
// The extraction module is a stand-in with the real one's exports (its
// offline_identify answers whatever the test sets), and the server and
// Google's script are faked with Playwright routes, so this needs only
// crates/server/web. offline_real.cjs runs the real module.
//
//   node crates/server/web/tests/capture_coverage.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';
const JS = '/web/extract/0123456789abcdef/climbid_engine_extract_wasm.js';
const WASM = '/web/extract/0123456789abcdef/climbid_engine_extract_wasm_bg.wasm';
const NEAR = { latitude: 43.41, longitude: -89.71, accuracy: 10 };
const FAR = { latitude: 45.0, longitude: -88.0, accuracy: 10 };

const FILES = {
  '/capture': ['capture.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/offline.js': ['offline.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
  '/web/extract-worker.js': ['extract-worker.js', 'text/javascript'],
};

/** The stand-in glue: crags "cover" fixes south of 44°, and identify answers `answer`. */
function glue(answer) {
  return `
export default async function init(opts) {
  const r = await fetch(opts.module_or_path);
  if (!r.ok) throw new Error('no module');
}
export function warm_up_for() {}
export function extract_rgba(w, h) {
  const b = new Uint8Array(16);
  const v = new DataView(b.buffer);
  b.set([88, 70, 68, 49]);
  v.setUint16(4, w, true); v.setUint16(6, h, true); v.setUint16(8, w, true); v.setUint16(10, h, true);
  return b;
}
export function offline_add(bytes) { return JSON.stringify([{ crag_uuid: 'east', references: 2 }]); }
export function offline_remove() { return true; }
export function offline_covers(lat, lng) { return lat < 44; }
export function offline_identify(features, lat, lng, acc) {
  if (!(features instanceof Uint8Array) || features.length !== 16) throw new Error('features not passed through');
  return JSON.stringify(${JSON.stringify(answer)});
}`;
}

const PHONE = (extra) => ({
  request_id: 'phone', image: { width: 1600, height: 1200 }, area_uuid: 'a1', area_name: 'Balanced Rock',
  climbs: [{ climb_uuid: 'c1', name: 'Easy Street', tier: 'solid', line: { points: [[0.2, 0.9], [0.3, 0.1]], dashed: [false] } }],
  suggestions: [], photo_kept: false, on_phone: true, crags: [{ crag_uuid: 'east', crag_name: 'East', version: 'v', built_at: new Date().toISOString() }],
  ...extra,
});

async function open(browser, o) {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 },
    permissions: ['geolocation'], geolocation: o.at || NEAR,
  });
  const s = { identify: [], captures: 0, server: o.server, noSignal: false };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === JS) return route.fulfill({ contentType: 'text/javascript', body: glue(o.phone || PHONE({ status: 'match' })) });
    if (p === WASM) return route.fulfill({ contentType: 'application/wasm', body: Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]) });
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (s.noSignal) return route.abort('internetdisconnected');
    if (p === '/web/me') {
      const me = { email: 'crag@example.com', role: 'crag_admin', editor: true, extract_js: JS, extract_wasm: WASM };
      if (o.offline !== false) me.offline_identify = true;
      return json(me);
    }
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identify.push(req.postDataBuffer());
      return json(s.server || { request_id: 'srv', status: 'no_match', photo_kept: false, climbs: [], suggestions: [] });
    }
    if (p === '/web/captures') { s.captures++; return json({ id: 'x', created: true }, 201); }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  await page.waitForFunction(() => !phone.wanted() || phone.ready || phone.off);
  await page.waitForFunction(() => !!sensors.fix, null, { timeout: 10000 });
  if (o.crag !== false && o.offline !== false) {
    // A downloaded crag, as Coverage would keep it.
    await page.evaluate(async () => {
      await offline.open();
      await offline.tx('readwrite', (st) => st.put({ crag_uuid: 'east', name: 'East', version: 'v', references: 2, bytes_len: 4, at: Date.now(), bytes: new ArrayBuffer(4) }));
      offline.loaded = null;
      return offline.load();
    });
  }
  return { context, page, errors, s };
}

/** A photo for the check, drawn in the page. */
async function photo(page) {
  const b64 = await page.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 800; c.height = 600;
    const x = c.getContext('2d');
    for (let i = 0; i < 300; i++) { x.fillStyle = `hsl(20, 30%, ${(i * 37) % 80 + 10}%)`; x.fillRect((i * 53) % 800, (i * 29) % 600, 40, 30); }
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  });
  return Buffer.from(b64, 'base64');
}

async function check(t) {
  await t.page.setInputFiles('#coverage-camera', { name: 'check.jpg', mimeType: 'image/jpeg', buffer: await photo(t.page) });
  await t.page.waitForFunction(() => {
    const b = document.getElementById('coverage-result');
    return !b.hidden && b.dataset.verdict;
  }, null, { timeout: 15000 });
  return {
    verdict: await t.page.$eval('#coverage-result', (b) => b.dataset.verdict),
    text: await t.page.textContent('#coverage-result'),
  };
}

const tests = {
  async aDownloadedCragSaysWellCoveredOnThePhone(browser) {
    const t = await open(browser, {});
    const r = await check(t);
    assert.equal(r.verdict, 'well', r.text);
    assert.match(r.text, /^Well covered from here\..*\(Balanced Rock\).*Lines already here: Easy Street\..*Checked on your phone\.$/);
    assert.equal(t.s.identify.length, 0, 'nothing uploaded');
    assert.equal(t.s.captures, 0, 'the check photo is not a reference photo');
    assert.equal(await t.page.evaluate(async () => (await queue.all()).length), 0, 'nor queued as one');
    assert.deepEqual(t.errors, []);
    await t.context.close();
  },

  async aBarelyVerifiedMatchIsOnlyJustCovered(browser) {
    const t = await open(browser, { phone: PHONE({ status: 'match', new_view: true }) });
    const r = await check(t);
    assert.equal(r.verdict, 'just', r.text);
    assert.match(r.text, /would help/);
    assert.equal(t.s.identify.length, 0);
    await t.context.close();
  },

  async aMissOnThePhoneAsksTheServer(browser) {
    const t = await open(browser, {
      phone: PHONE({ status: 'no_match', area_uuid: null, area_name: undefined, climbs: [] }),
      server: { request_id: 'srv', status: 'no_match', photo_kept: false, climbs: [], suggestions: [] },
    });
    const r = await check(t);
    assert.equal(r.verdict, 'not', r.text);
    assert.match(r.text, /^Not covered from here\./);
    assert.doesNotMatch(r.text, /on your phone/, 'the server answered');
    assert.equal(t.s.identify.length, 1);
    assert.ok(t.s.identify[0].includes(Buffer.from('name="photo"')), 'a photo: this account uploads no features');
    assert.ok(t.s.identify[0].includes(Buffer.from('name="lat"')), 'with where it was taken');
    await t.context.close();
  },

  async farFromAnyDownloadTheServerSaysNothingIsHere(browser) {
    const t = await open(browser, { at: FAR, server: { request_id: 'srv', status: 'no_coverage', photo_kept: false, climbs: [], suggestions: [] } });
    const r = await check(t);
    assert.equal(r.verdict, 'none', r.text);
    assert.match(r.text, /^Nothing here yet/);
    assert.equal(t.s.identify.length, 1);
    await t.context.close();
  },

  async noSignalAnswersFromTheDownloadedCrag(browser) {
    const t = await open(browser, { at: FAR, phone: PHONE({ status: 'match' }) });
    t.s.noSignal = true;
    const r = await check(t);
    assert.equal(r.verdict, 'well', r.text);
    assert.match(r.text, /Checked on your phone/);
    await t.context.close();
  },

  async noSignalAndNoDownloadSaysSo(browser) {
    const t = await open(browser, { offline: false });
    t.s.noSignal = true;
    const r = await check(t);
    assert.equal(r.verdict, 'no_signal', r.text);
    assert.match(r.text, /Download the crag on Coverage/);
    await t.context.close();
  },
};

(async () => {
  const browser = await browserEngine.launch();
  for (const [name, t] of Object.entries(tests)) {
    await t(browser);
    console.log(`ok - ${name}`);
  }
  await browser.close();
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
