// Browser test for reading a photo's features on the phone (issue 151): for an
// account /web/me turns it on, Identify reads the features in a worker with the
// extraction module and uploads those instead of the photo, with the photo's
// SHA-256 so a later "keep this photo" still works. Every way it can go wrong
// sends the photo instead: the flag off, the module failing to load, reading
// throwing, a phone slower than the budget, or the server refusing features.
// Features read with no signal wait for it like photos do.
//
// The module is a stand-in with the real one's exports, and the server and
// Google's script are faked with Playwright routes on an https origin (the page
// hashes the photo with crypto.subtle, which needs a secure origin), so this
// needs only crates/server/web. extract_real.cjs runs the real module.
//
//   node crates/server/web/tests/identify_phone.cjs
'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';
const JS = '/web/extract/0123456789abcdef/climbid_engine_extract_wasm.js';
const WASM = '/web/extract/0123456789abcdef/climbid_engine_extract_wasm_bg.wasm';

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

/**
 * The stand-in module's glue, as `mode` says it behaves: 'ok' answers an XFD1
 * header for the size it was given (and no features), 'throws' fails every
 * read, 'slow' takes 5 s a read (over the page's 3 s budget).
 */
function glue(mode) {
  return `
let ready = false;
export default async function init(opts) {
  const r = await fetch(opts.module_or_path);
  if (!r.ok) throw new Error('no module');
  ready = true;
}
export function warm_up_for(w, h) { if (!ready) throw new Error('not ready'); }
export function extract_rgba(w, h, px) {
  if (px.length !== w * h * 4) throw new Error('wrong pixel count');
  if (${JSON.stringify(mode)} === 'throws') throw new Error('cannot read this one');
  if (${JSON.stringify(mode)} === 'slow') { const end = Date.now() + 5000; while (Date.now() < end) {} }
  const b = new Uint8Array(16);
  const v = new DataView(b.buffer);
  b.set([88, 70, 68, 49]);
  v.setUint16(4, w, true); v.setUint16(6, h, true); v.setUint16(8, w, true); v.setUint16(10, h, true);
  return b;
}`;
}

const MATCH = {
  request_id: 'r1', status: 'match', area_name: 'Balanced Rock', photo_kept: false,
  climbs: [{ climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', line: { points: [[0.2, 0.9], [0.3, 0.1]] } }],
  suggestions: [],
};
const MISS = { request_id: 'r2', status: 'no_match', photo_kept: false, climbs: [], suggestions: [], retake: 'different_angle', keep_later_days: 90 };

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

/**
 * The fake server. `o.flag`: /web/me turns phone features on. `o.module`:
 * the glue's mode, or 'missing' (404). `o.identify`: what each POST
 * /web/identify does, in turn: 'match', 'miss', 'refuse' (403) or 'offline'.
 */
async function fakeServer(context, o) {
  const s = { uploads: [], keeps: [], moduleRequests: [] };
  await context.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === JS || p === WASM) {
      s.moduleRequests.push(p);
      if (o.module === 'missing') return route.fulfill({ status: 404, body: '' });
      if (p === JS) return route.fulfill({ contentType: 'text/javascript', body: glue(o.module) });
      return route.fulfill({ contentType: 'application/wasm', body: Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') {
      const me = { email: 'perry@example.com', role: 'super_admin', editor: true };
      if (o.flag) Object.assign(me, { phone_features: true, extract_js: JS, extract_wasm: WASM });
      return json(me);
    }
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/identify' && req.method() === 'POST') {
      const what = o.identify[Math.min(s.uploads.length, o.identify.length - 1)];
      // Holds the answer back, so a test can see the status shown while waiting.
      if (o.answerAfterMs) await new Promise((ok) => setTimeout(ok, o.answerAfterMs));
      s.uploads.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      if (what === 'offline') return route.abort('internetdisconnected');
      if (what === 'refuse') return json({ error: { code: 'forbidden', message: "sending features instead of the photo isn't turned on for this account" } }, 403);
      return json(what === 'miss' ? MISS : MATCH);
    }
    if (p === '/web/identify/keep' && req.method() === 'POST') {
      s.keeps.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      return json({ kept: true, keep_days: 90 });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** A `w` x `h` photo of noise (2000 x 1500 unless given), drawn in the page. */
async function photo(page, w = 2000, h = 1500) {
  const b64 = await page.evaluate(([w, h]) => {
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const x = c.getContext('2d');
    const img = x.createImageData(w, h);
    for (let i = 0; i < img.data.length; i++) img.data[i] = (i & 3) === 3 ? 255 : (Math.random() * 255) | 0;
    x.putImageData(img, 0, 0);
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  }, [w, h]);
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

async function open(browser, o) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const s = await fakeServer(context, { flag: true, module: 'ok', identify: ['match'], ...o });
  await browserEngine.recordForms(context);
  if (o.init) await context.addInitScript(o.init);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${ORIGIN}/app`);
  await page.waitForSelector('#signed-in:not([hidden])');
  return { context, page, errors, s };
}

/** Waits for the module to be loaded, or for the page to give up on it. */
async function settled(page) {
  await page.waitForFunction(() => phone.ready || phone.off || !climbid.who.phone_features);
}

/** Takes a photo and waits for `n` uploads in all, and the answer or status. */
async function shoot(page, s, n) {
  await page.setInputFiles('#camera', await photo(page));
  for (let i = 0; i < 400 && s.uploads.length < n; i++) await page.waitForTimeout(25);
  assert.equal(s.uploads.length, n, 'uploads');
}

const sha256 = (buf) => crypto.createHash('sha256').update(buf).digest('hex');

async function featuresGoInsteadOfThePhoto(browser) {
  const { context, page, errors, s } = await open(browser, { identify: ['miss'] });
  await settled(page);
  assert.equal(await page.evaluate(() => phone.ready), true);
  assert.deepEqual(s.moduleRequests, [JS, WASM], 'the worker loaded the glue and the module');
  await shoot(page, s, 1);
  const [up] = await browserEngine.sentForms(page, '/web/identify');
  assert.equal(up.photo, undefined, 'no photo');
  assert.equal(up.features.subarray(0, 4).toString('latin1'), 'XFD1');
  // Read from the 1600 px copy the page draws (2000 x 1500 shrinks to 1600 x 1200).
  assert.deepEqual([up.features.readUInt16LE(4), up.features.readUInt16LE(6)], [1600, 1200]);
  assert.match(up.photo_sha256.toString(), /^[0-9a-f]{64}$/);
  await page.waitForSelector('.keep-offer');
  assert.match(await page.textContent('#status'), /No match/);
  // Keeping it sends the photo whose hash went with the features.
  await page.check('.keep-tick');
  await page.click('.keep-send');
  await page.waitForFunction(() => /Thanks/.test(document.querySelector('.keep-status').textContent));
  assert.equal(s.keeps.length, 1);
  const [keep] = await browserEngine.sentForms(page, '/web/identify/keep');
  assert.equal(sha256(keep.photo), up.photo_sha256.toString(), 'the same photo');
  assert.equal(keep.request_id.toString(), 'r2');
  assert.deepEqual(errors, []);
  await context.close();
}

async function theStatusSaysFeaturesWereRead(browser) {
  // The status while waiting is replaced by the answer: hold the answer back
  // long enough to see it, whatever the engine's speed.
  const { context, page, errors, s } = await open(browser, { identify: ['match'], answerAfterMs: 3000 });
  await settled(page);
  await page.setInputFiles('#camera', await photo(page));
  await page.waitForFunction(() => /features, read on your phone in \d+\.\d s/.test(document.getElementById('status').textContent));
  while (s.uploads.length === 0) await page.waitForTimeout(20);
  await page.waitForSelector('#result:not([hidden])');
  assert.match(await page.textContent('#status'), /Balanced Rock\s*1 climb/);
  // The answer is drawn on the photo, which never left the phone.
  assert.ok(await page.getAttribute('#shot', 'src'));
  assert.deepEqual(errors, []);
  await context.close();
}

async function photosGoWhenTheFlagIsOff(browser) {
  const { context, page, errors, s } = await open(browser, { flag: false });
  await settled(page);
  await shoot(page, s, 1);
  assert.ok(s.uploads[0].photo, 'the photo');
  assert.equal(s.uploads[0].features, undefined);
  assert.deepEqual(s.moduleRequests, [], 'the module is never fetched');
  assert.equal(await page.evaluate(() => phone.worker), null, 'no worker');
  assert.deepEqual(errors, []);
  await context.close();
}

async function photosGoWhenTheModuleDoesNotLoad(browser) {
  const { context, page, errors, s } = await open(browser, { module: 'missing' });
  await settled(page);
  assert.equal(await page.evaluate(() => phone.off), 'load_failed');
  await shoot(page, s, 1);
  assert.ok(s.uploads[0].photo);
  assert.equal(s.uploads[0].features, undefined);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aPhotoItCannotReadGoesAsIsAndTheNextOneTriesAgain(browser) {
  const { context, page, errors, s } = await open(browser, { module: 'throws' });
  await settled(page);
  await shoot(page, s, 1);
  assert.ok(s.uploads[0].photo);
  await page.waitForSelector('#result:not([hidden])');
  assert.equal(await page.evaluate(() => phone.off), null, 'still on');
  assert.equal(await page.evaluate(() => phone.ready), true);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aSlowPhoneSendsThePhotoAndStopsTrying(browser) {
  const slow = await open(browser, { module: 'slow' });
  await settled(slow.page);
  const started = Date.now();
  await shoot(slow.page, slow.s, 1);
  const took = Date.now() - started;
  assert.ok(slow.s.uploads[0].photo, 'the photo went');
  assert.ok(took >= 2900 && took < 4900, `gave up at the budget: ${took} ms`);
  assert.equal(await slow.page.evaluate(() => phone.off), 'slow');
  assert.equal(await slow.page.evaluate(() => phone.worker), null, 'the worker was ended');
  // The next photo doesn't wait at all.
  await slow.page.waitForSelector('#result:not([hidden])');
  const again = Date.now();
  await shoot(slow.page, slow.s, 2);
  assert.ok(slow.s.uploads[1].photo);
  assert.ok(Date.now() - again < 2500, 'no second wait');
  assert.deepEqual(slow.errors, []);
  await slow.context.close();
}

async function featuresTheServerRefusesAreSentAgainAsThePhoto(browser) {
  const { context, page, errors, s } = await open(browser, { identify: ['refuse', 'match'] });
  await settled(page);
  await shoot(page, s, 2);
  assert.ok(s.uploads[0].features && !s.uploads[0].photo, 'features first');
  assert.ok(s.uploads[1].photo && !s.uploads[1].features, 'then the photo');
  assert.equal(s.uploads[1].photo_sha256, undefined);
  await page.waitForSelector('#result:not([hidden])');
  assert.match(await page.textContent('#status'), /Balanced Rock/);
  assert.deepEqual(errors, []);
  await context.close();
}

async function featuresReadWithNoSignalWaitForIt(browser) {
  const { context, page, errors, s } = await open(browser, { identify: ['offline', 'match'] });
  await settled(page);
  await shoot(page, s, 1);
  assert.ok(s.uploads[0].features);
  await page.waitForFunction(() => /saved and will be identified/.test(document.getElementById('status').textContent));
  // Signal is back: the waiting request goes, still as features.
  await page.evaluate(() => waitingQueue.flush());
  for (let i = 0; i < 200 && s.uploads.length < 2; i++) await page.waitForTimeout(25);
  assert.equal(s.uploads.length, 2);
  assert.ok(s.uploads[1].features && !s.uploads[1].photo, 'still features');
  const sent = await browserEngine.sentForms(page, '/web/identify');
  assert.equal(sent.length, 2);
  assert.ok(sent[0].features.length > 0, 'features, not an empty part');
  assert.deepEqual(sent[1].features, sent[0].features);
  assert.equal(sent[1].photo_sha256.toString(), sent[0].photo_sha256.toString());
  // History keeps the photo, not the features.
  const kept = await page.evaluate(async () => (await store.all('history')).map((e) => Object.keys(e)));
  assert.equal(kept.length, 1);
  assert.ok(kept[0].includes('blob') && !kept[0].includes('features'), String(kept[0]));
  assert.deepEqual(errors, []);
  await context.close();
}

/** After a miss, a big photo gets a closer look: four crops, read on the phone. */
async function aMissOnABigPhotoLooksCloser(browser) {
  const { context, page, errors, s } = await open(browser, {
    identify: ['miss', 'match'],
    init: () => {
      const parts = [];
      Object.defineProperty(window, '__formParts', { value: parts });
      const original = window.fetch;
      window.fetch = function fetch(input, init) {
        const body = init && init.body;
        if (body instanceof FormData) parts.push({ crop: body.getAll('crop').length, crop_rect: body.getAll('crop_rect') });
        return original.apply(this, arguments);
      };
    },
  });
  await settled(page);
  await page.setInputFiles('#camera', await photo(page, 4000, 3000));
  for (let i = 0; i < 400 && s.uploads.length < 2; i++) await page.waitForTimeout(25);
  assert.equal(s.uploads.length, 2, 'the photo, then its crops');
  // As the page built the form (WebKit leaves blobs out of the request body
  // Playwright sees, and a part name repeats here).
  const [first, second] = await page.evaluate(() => window.__formParts);
  assert.equal(first.crop, 0, 'the photo as taken: no crops');
  assert.equal(second.crop, 4, 'four crops');
  assert.deepEqual(second.crop_rect, ['0,0,0.55,0.55', '0.45,0,0.55,0.55', '0,0.45,0.55,0.55', '0.45,0.45,0.55,0.55']);
  const [took, sent] = await browserEngine.sentForms(page, '/web/identify');
  const crop = sent.crop;
  assert.equal(crop.subarray(0, 4).toString('latin1'), 'XFD1');
  // 0.55 of 4000 x 3000 is 2200 x 1650, read at 1600 x 1200.
  assert.deepEqual([crop.readUInt16LE(4), crop.readUInt16LE(6)], [1600, 1200]);
  assert.equal(sent.photo, undefined, 'no photo');
  assert.equal(sent.features, undefined, 'no features of the whole photo');
  assert.equal(sent.photo_sha256.toString(), took.photo_sha256.toString());
  await page.waitForFunction(() => /Balanced Rock/.test(document.getElementById('status').textContent));
  assert.equal(await page.locator('.keep-offer').count(), 0, 'a match offers no keep');
  assert.deepEqual(errors, []);
  await context.close();
}

/** A closer look that also misses leaves the first answer, keep offer and all. */
async function aCloserLookThatMissesKeepsTheFirstAnswer(browser) {
  const { context, page, errors, s } = await open(browser, { identify: ['miss', 'miss'] });
  await settled(page);
  await page.setInputFiles('#camera', await photo(page, 4000, 3000));
  for (let i = 0; i < 400 && s.uploads.length < 2; i++) await page.waitForTimeout(25);
  assert.equal(s.uploads.length, 2);
  await page.waitForSelector('.keep-offer');
  assert.match(await page.textContent('#status'), /No match/);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await browserEngine.launch();
  try {
    for (const t of [
      featuresGoInsteadOfThePhoto,
      theStatusSaysFeaturesWereRead,
      photosGoWhenTheFlagIsOff,
      photosGoWhenTheModuleDoesNotLoad,
      aPhotoItCannotReadGoesAsIsAndTheNextOneTriesAgain,
      aSlowPhoneSendsThePhotoAndStopsTrying,
      featuresTheServerRefusesAreSentAgainAsThePhoto,
      featuresReadWithNoSignalWaitForIt,
      aMissOnABigPhotoLooksCloser,
      aCloserLookThatMissesKeepsTheFirstAnswer,
    ]) {
      await t(browser);
      console.log(`ok - ${t.name}`);
    }
  } finally {
    await browser.close();
  }
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
