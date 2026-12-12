// Browser test for what Identify uploads and what it shows while it waits:
// photos are shrunk to the matcher's working size before they go, a library
// photo keeps its own EXIF location (sent beside the smaller copy, which has no
// EXIF), and a scanning animation runs over the photo until the answer comes.
// The server and Google's sign-in script are faked with Playwright routes, so
// this needs only crates/server/web.
//
//   node crates/server/web/tests/identify_upload.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/identify': ['identify.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
  // The route-line module, which reads EXIF with the server's reader (issue 185).
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
};

const ANSWER = {
  status: 'match',
  area_name: 'Balanced Rock',
  climbs: [{ climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', line: { points: [[0.2, 0.9], [0.3, 0.1]] } }],
};

/** Sizes the matcher works at; identify.js must agree (web.rs checks that too). */
const MAX_EDGE = 1600;

/**
 * The fake server. `answer`: what POST /web/identify does: 'match', 'error'
 * (a 500) or 'offline' (the connection fails). Each request waits until
 * `release()` is called, so the test can look at the page mid-wait.
 */
async function fakeServer(page, { answer = 'match', noModule = false } = {}) {
  const s = { uploads: [] };
  let release;
  s.gate = new Promise((ok) => { release = ok; });
  s.release = () => release();
  await page.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (noModule && (p === '/web/lines-glue.js' || p === '/web/lines.wasm')) return route.fulfill({ status: 404, body: 'gone' });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'friend@example.com', role: 'regular', editor: false });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/identify' && req.method() === 'POST') {
      s.uploads.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      await s.gate;
      if (answer === 'offline') return route.abort('internetdisconnected');
      if (answer === 'error') return json({ error: { code: 'internal', message: 'boom' } }, 500);
      return json(ANSWER);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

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

/** Width and height from a JPEG's SOF marker. */
function jpegSize(buf) {
  let at = 2;
  while (at < buf.length) {
    const marker = buf.readUInt16BE(at);
    const len = buf.readUInt16BE(at + 2);
    if (marker >= 0xffc0 && marker <= 0xffc3) return { width: buf.readUInt16BE(at + 7), height: buf.readUInt16BE(at + 5) };
    at += 2 + len;
  }
  throw new Error('no SOF');
}

/** An EXIF APP1 segment holding only a GPS position, in either byte order. */
function exifApp1([lat, lng], littleEndian) {
  const t = Buffer.alloc(128);
  const u16 = (o, v) => (littleEndian ? t.writeUInt16LE(v, o) : t.writeUInt16BE(v, o));
  const u32 = (o, v) => (littleEndian ? t.writeUInt32LE(v, o) : t.writeUInt32BE(v, o));
  t.write(littleEndian ? 'II' : 'MM', 0, 'latin1');
  u16(2, 42); u32(4, 8);
  // IFD0: one entry, the GPS IFD pointer.
  u16(8, 1); u16(10, 0x8825); u16(12, 4); u32(14, 1); u32(18, 26); u32(22, 0);
  // GPS IFD: refs inline, coordinates as three rationals each.
  u16(26, 4);
  const entry = (i, tag, type, count) => { const o = 28 + 12 * i; u16(o, tag); u16(o + 2, type); u32(o + 4, count); return o + 8; };
  t.write(lat < 0 ? 'S' : 'N', entry(0, 1, 2, 2), 'latin1');
  u32(entry(1, 2, 5, 3), 80);
  t.write(lng < 0 ? 'W' : 'E', entry(2, 3, 2, 2), 'latin1');
  u32(entry(3, 4, 5, 3), 104);
  u32(76, 0);
  const dms = (o, v) => {
    v = Math.abs(v);
    const d = Math.floor(v); const m = Math.floor((v - d) * 60); const sec = Math.round(((v - d) * 60 - m) * 60 * 10000);
    u32(o, d); u32(o + 4, 1); u32(o + 8, m); u32(o + 12, 1); u32(o + 16, sec); u32(o + 20, 10000);
  };
  dms(80, lat); dms(104, lng);
  const body = Buffer.concat([Buffer.from('Exif\0\0', 'latin1'), t]);
  const head = Buffer.alloc(4);
  head.writeUInt16BE(0xffe1, 0); head.writeUInt16BE(body.length + 2, 2);
  return Buffer.concat([head, body]);
}

/** A camera-sized JPEG (4000 x 3000 of noise, a few MB), drawn in the page, with EXIF GPS if given. */
async function bigPhoto(page, { gps = null, littleEndian = true, width = 4000, height = 3000 } = {}) {
  const b64 = await page.evaluate(([w, h]) => {
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const x = c.getContext('2d');
    const img = x.createImageData(w, h);
    for (let i = 0; i < img.data.length; i++) img.data[i] = (i & 3) === 3 ? 255 : (Math.random() * 255) | 0;
    x.putImageData(img, 0, 0);
    return c.toDataURL('image/jpeg', 0.95).split(',')[1];
  }, [width, height]);
  let buf = Buffer.from(b64, 'base64');
  if (gps) buf = Buffer.concat([buf.subarray(0, 2), exifApp1(gps, littleEndian), buf.subarray(2)]);
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: buf };
}

async function open(browser, opts) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, opts);
  await page.goto(`${ORIGIN}/app`);
  await page.waitForSelector('#signed-in:not([hidden])');
  return { context, page, errors, s };
}

const near = (a, b) => Math.abs(a - b) < 1e-5;

async function libraryPhotoShrinksAndKeepsItsLocation(browser) {
  // Read by the server's EXIF reader in the route-line module, and by the hand
  // reader when the module won't load: both byte orders, same answer.
  for (const [littleEndian, noModule] of [[true, false], [false, false], [true, true], [false, true]]) {
    const { context, page, errors, s } = await open(browser, { noModule });
    const gps = [-33.123456, -116.654321]; // south and west: the signs must survive
    const photo = await bigPhoto(page, { gps, littleEndian });
    await page.setInputFiles('#library', photo);
    await page.waitForFunction(() => document.getElementById('status').textContent.startsWith('Identifying'));
    while (s.uploads.length === 0) await page.waitForTimeout(20);
    const up = s.uploads[0];
    const { width, height } = jpegSize(up.photo);
    assert.equal(Math.max(width, height), MAX_EDGE, 'long side at the matcher size');
    assert.equal(width / height, 4 / 3, 'shape kept');
    assert.ok(up.photo.length < photo.buffer.length / 3, `${up.photo.length} vs ${photo.buffer.length}`);
    assert.ok(near(Number(up.lat), gps[0]), `lat ${up.lat}`);
    assert.ok(near(Number(up.lng), gps[1]), `lng ${up.lng}`);
    assert.equal(up.accuracy_m, undefined, 'the phone\'s fix is not the photo\'s');
    assert.equal(up.heading_deg, undefined);
    assert.match(await page.textContent('#status'), /with the photo's own location/);
    assert.equal(await page.evaluate(() => typeof climbidLinesWasm !== 'undefined'), !noModule, 'which reader ran');
    s.release();
    await page.waitForSelector('#result:not([hidden])');
    assert.deepEqual(errors, []);
    await context.close();
  }
}

async function libraryPhotoWithoutLocationSendsNone(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.setInputFiles('#library', await bigPhoto(page, { width: 3000, height: 4000 }));
  while (s.uploads.length === 0) await page.waitForTimeout(20);
  const up = s.uploads[0];
  const { width, height } = jpegSize(up.photo);
  assert.deepEqual([width, height], [1200, 1600], 'portrait stays portrait');
  assert.equal(up.lat, undefined);
  assert.equal(up.lng, undefined);
  assert.doesNotMatch(await page.textContent('#status'), /own location/);
  s.release();
  await page.waitForSelector('#result:not([hidden])');
  assert.deepEqual(errors, []);
  await context.close();
}

async function smallPhotoNeverGrows(browser) {
  const { context, page, errors, s } = await open(browser);
  const photo = await bigPhoto(page, { width: 64, height: 48, gps: [44.5, -73.25] });
  await page.setInputFiles('#camera', photo);
  while (s.uploads.length === 0) await page.waitForTimeout(20);
  const up = s.uploads[0].photo;
  assert.deepEqual(jpegSize(up), { width: 64, height: 48 }, 'never scaled up');
  assert.ok(up.length <= photo.buffer.length, 'the smaller of the original and the copy goes');
  s.release();
  await page.waitForSelector('#result:not([hidden])');
  assert.deepEqual(errors, []);
  await context.close();
}

async function cameraPhotoShrinks(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.setInputFiles('#camera', await bigPhoto(page, { gps: [10, 10] }));
  while (s.uploads.length === 0) await page.waitForTimeout(20);
  const up = s.uploads[0];
  assert.equal(Math.max(...Object.values(jpegSize(up.photo))), MAX_EDGE);
  // A camera photo goes with the phone's own fix (none here), never the EXIF one.
  assert.equal(up.lat, undefined);
  s.release();
  await page.waitForSelector('#result:not([hidden])');
  assert.deepEqual(errors, []);
  await context.close();
}

async function scanRunsWhileWaitingAndStopsAfter(browser) {
  for (const answer of ['match', 'error', 'offline']) {
    const { context, page, errors, s } = await open(browser, { answer });
    await page.setInputFiles('#camera', await bigPhoto(page));
    await page.waitForSelector('#scan:not([hidden])');
    // The photo itself, with points, a route line and the beam over it.
    await page.waitForFunction(() => document.querySelector('#scan img').complete && document.querySelector('#scan img').naturalWidth > 0);
    assert.match(await page.getAttribute('#scan img', 'src'), /^blob:/);
    assert.equal(await page.getAttribute('#scan .scan-marks', 'viewBox'), '0 0 1000 750', 'shaped like the photo');
    assert.equal(await page.locator('#scan .scan-marks circle').count(), 28);
    // Staggered through the style property: the server's CSP refuses style="".
    assert.equal(await page.$eval('#scan .scan-marks circle:nth-child(2)', (c) => c.style.animationDelay), '0.11s');
    assert.equal(await page.locator('#scan .scan-marks path.route').count(), 2);
    assert.equal(await page.locator('#scan .scan-beam').isVisible(), true);
    const anim = await page.evaluate(() => getComputedStyle(document.querySelector('#scan .scan-beam')).animationName);
    assert.equal(anim, 'scan-beam');
    assert.equal(await page.textContent('#scan .scan-step'), 'Sending your photo…');
    // The caption moves on while the server works.
    await page.waitForFunction(() => document.querySelector('#scan .scan-step').textContent === 'Reading the rock…', null, { timeout: 4000 });
    assert.equal(await page.locator('#result').isVisible(), false);
    s.release();
    await page.waitForSelector('#scan', { state: 'hidden' });
    if (answer === 'match') await page.waitForSelector('#result:not([hidden])');
    if (answer === 'error') assert.match(await page.textContent('#status'), /Couldn't identify: boom/);
    if (answer === 'offline') await page.waitForFunction(() => /No signal/.test(document.getElementById('status').textContent));
    // The caption's timers stopped with it: nothing comes back on its own.
    await page.waitForTimeout(2800);
    assert.equal(await page.locator('#scan').isVisible(), false, answer);
    assert.deepEqual(errors, [], answer);
    await context.close();
  }
}

async function scanHoldsStillForReducedMotion(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, reducedMotion: 'reduce' });
  const page = await context.newPage();
  const s = await fakeServer(page);
  await page.goto(`${ORIGIN}/app`);
  await page.waitForSelector('#signed-in:not([hidden])');
  await page.setInputFiles('#camera', await bigPhoto(page));
  await page.waitForSelector('#scan:not([hidden])');
  assert.equal(await page.locator('#scan .scan-beam').isVisible(), false, 'no sweeping beam');
  const anim = await page.evaluate(() => getComputedStyle(document.querySelector('#scan .route')).animationName);
  assert.equal(anim, 'none');
  s.release();
  await page.waitForSelector('#result:not([hidden])');
  await context.close();
}

async function identifyPageScansToo(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const s = await fakeServer(page);
  await page.goto(`${ORIGIN}/identify`);
  await page.waitForFunction(() => document.getElementById('who').textContent === 'friend@example.com');
  await page.setInputFiles('#library', await bigPhoto(page));
  await page.waitForSelector('#scan:not([hidden])');
  s.release();
  await page.waitForSelector('#result:not([hidden])');
  assert.equal(await page.locator('#scan').isVisible(), false);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      libraryPhotoShrinksAndKeepsItsLocation,
      libraryPhotoWithoutLocationSendsNone,
      smallPhotoNeverGrows,
      cameraPhotoShrinks,
      scanRunsWhileWaitingAndStopsAfter,
      scanHoldsStillForReducedMotion,
      identifyPageScansToo,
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
