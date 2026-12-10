// Browser test for choosing a photo in Field Mode: a library photo goes with
// its own EXIF location and the file's time, never this phone's fix, compass
// or tilt (they say where the phone is now), and never a pretend wall. With no
// EXIF location it goes with none. The server and Google's sign-in script are
// faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/capture_library.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FILES = {
  '/identify': ['identify.html', 'text/html'],
  '/capture': ['capture.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
};

const PEDESTAL = { uuid: 'a-ped', name: 'Pedestal Buttress', parent_uuid: 'a-east', lat: 43.4185, lng: -89.7231 };
const CLIMBS = {
  climbs: [
    { uuid: 'c1', name: 'Pedestal Crack', grade: '5.7', area_uuid: 'a-ped' },
    { uuid: 'c2', name: 'Lost Climb', grade: '5.8', area_uuid: 'a-nopos' },
  ],
  areas: [
    { uuid: 'a-east', name: 'East Bluff', parent_uuid: null, lat: 43.42, lng: -89.72 },
    PEDESTAL,
    { uuid: 'a-nopos', name: 'Pedestal Annex', parent_uuid: 'a-east', lat: null, lng: null },
  ],
};

const ROLES = {
  super_admin: { email: 'perry@example.com', role: 'super_admin', editor: true },
  crag_admin: { email: 'crag@example.com', role: 'crag_admin', editor: true },
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
};

const PHOTO = { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.alloc(2000, 0xff) };

/** The fake server; keeps each identify and capture form's text fields. */
async function fakeServer(page, { role, staging }) {
  const s = { identify: [], captures: [] };
  await page.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json(ROLES[role]);
    if (p === '/web/config') return json({ google_client_id: 'test-client', email_sign_in: false, staging });
    if (p === '/desk/api/climbs/all') { await new Promise((ok) => setTimeout(ok, 300)); return json(CLIMBS); }
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identify.push(fields(req.postDataBuffer().toString('latin1')));
      return json({ status: 'no_match', climbs: [] });
    }
    if (p === '/web/captures' && req.method() === 'POST') {
      s.captures.push(fields(req.postDataBuffer().toString('latin1')));
      return json({ id: `cap_${s.captures.length}`, created: true }, 201);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** The text fields of a multipart body, by name. */
function fields(body) {
  const out = {};
  for (const m of body.matchAll(/name="([^"]+)"\r\n\r\n([^\r]*)\r\n/g)) out[m[1]] = m[2];
  return out;
}

async function open(browser, { role = 'super_admin', staging = false, at = '/identify', saved = null } = {}) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  if (saved) {
    await context.addInitScript((w) => localStorage.setItem('climbid-pretend', JSON.stringify(w)), saved);
  }
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, { role, staging });
  await page.goto(`${ORIGIN}${at}`);
  await page.waitForFunction(() => document.getElementById('who').textContent.includes('@'));
  await page.waitForFunction(() => !document.getElementById('fix').textContent.includes('asking') || !!document.getElementById('pretend'));
  // config() and setup() settle within a tick or two of the sign-in.
  await page.waitForTimeout(200);
  return { context, page, errors, s };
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

/** A small JPEG with EXIF GPS if given. */
function photo(gps, lastModified) {
  // SOI, then (optionally) the EXIF segment, then a tiny JPEG's remaining bytes.
  const tiny = Buffer.from('/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AKp//2Q==', 'base64');
  const buf = gps ? Buffer.concat([tiny.subarray(0, 2), exifApp1(gps, true), tiny.subarray(2)]) : tiny;
  return { name: 'old.jpg', mimeType: 'image/jpeg', buffer: buf, lastModified };
}

const TAKEN = Date.UTC(2026, 11, 2, 19, 36, 42);

async function choose(page, s, file) {
  const before = s.captures.length;
  // setInputFiles has no lastModified: hand the page a File made with one.
  await page.evaluate(async ({ b64, name, lastModified }) => {
    const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    const dt = new DataTransfer();
    dt.items.add(new File([bytes], name, { type: 'image/jpeg', lastModified }));
    const input = document.getElementById('library');
    input.files = dt.files;
    input.dispatchEvent(new Event('change'));
  }, { b64: file.buffer.toString('base64'), name: file.name, lastModified: file.lastModified });
  await page.waitForFunction((n) => document.getElementById('queue').innerText.split('Saved').length - 1 > n, before);
  return s.captures[s.captures.length - 1];
}

/** A compass and tilt reading, as Chrome on Android sends it. */
const tilt = (page) => page.evaluate(() => {
  sensors.askCompass();
  const e = new Event('deviceorientationabsolute');
  Object.assign(e, { alpha: 100, beta: 118, gamma: -4, absolute: true });
  window.dispatchEvent(e);
});

const near = (a, b) => Math.abs(Number(a) - b) < 1e-4;

async function aLibraryPhotoGoesWithItsOwnLocationAndTime(browser) {
  // On staging, pretending at a wall, with compass and tilt readings: none of them are used.
  const { context, page, errors, s } = await open(browser, { staging: true, at: '/capture', saved: PEDESTAL });
  await page.waitForSelector('#pretend.on');
  await tilt(page);
  const f = await choose(page, s, photo([-33.123456, -116.654321], TAKEN));
  assert.ok(near(f.lat, -33.123456) && near(f.lng, -116.654321), `own location: ${f.lat},${f.lng}`);
  assert.equal(f.captured_at_millis, String(TAKEN), 'the file\'s time');
  for (const k of ['accuracy_m', 'fix_age_ms', 'heading_deg', 'pitch_deg', 'roll_deg', 'pretend']) {
    assert.equal(f[k], undefined, `${k} is the phone's, not the photo's`);
  }
  // A photo taken with the camera still uses the pretend wall.
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.split('Saved').length - 1 >= 2);
  assert.equal(s.captures[1].pretend, '1');
  assert.equal(Number(s.captures[1].lat), PEDESTAL.lat);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aLibraryPhotoWithoutLocationSendsNone(browser) {
  const { context, page, errors, s } = await open(browser, { at: '/capture' });
  const f = await choose(page, s, photo(null, Date.now() + 3_600_000)); // a clock ahead: now instead
  assert.equal(f.lat, undefined);
  assert.equal(f.lng, undefined);
  assert.ok(Math.abs(Number(f.captured_at_millis) - Date.now()) < 60_000, 'an implausible time becomes now');
  assert.match(f.client_id, /^[a-z0-9]{8,32}$/);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    await aLibraryPhotoGoesWithItsOwnLocationAndTime(browser);
    await aLibraryPhotoWithoutLocationSendsNone(browser);
    console.log('capture_library: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
