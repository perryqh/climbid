// Browser test for the phone's tilt at capture (issue 91): the capture page
// sends pitch_deg and roll_deg (DeviceOrientation beta and gamma) next to
// heading_deg, taken from the reading when the camera app covered the page,
// not the one after it came back (phone lowered). With no reading it sends
// none, and a stale hidden reading isn't used. The server and Google's sign-in
// script are faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/capture_tilt.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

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

const PHOTO = { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.alloc(2000, 0xff) };

/** The fake server: keeps each POST /web/captures form's text fields. */
async function fakeServer(page) {
  const s = { forms: [] };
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
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    if (p === '/web/captures' && req.method() === 'POST') {
      s.forms.push(fields(req.postDataBuffer().toString('latin1')));
      return json({ id: `cap_${s.forms.length}`, created: true }, 201);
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

async function open(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const server = await fakeServer(page);
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  // Android's path: the compass listens for absolute orientation.
  await page.evaluate(() => sensors.askCompass());
  return { context, page, server };
}

/**
 * One orientation reading, as Chrome on Android sends it. A plain Event with
 * the fields set: the test page isn't a secure context, so the browser hides
 * DeviceOrientationEvent itself.
 */
const tilt = (page, alpha, beta, gamma) => page.evaluate(([a, b, g]) => {
  const e = new Event('deviceorientationabsolute');
  Object.assign(e, { alpha: a, beta: b, gamma: g, absolute: true });
  window.dispatchEvent(e);
}, [alpha, beta, gamma]);

/** The camera app covering the page, then handing it back. */
const setVisible = (page, state) => page.evaluate((v) => {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => v });
  document.dispatchEvent(new Event('visibilitychange'));
}, state);

async function shoot(page, server) {
  const before = server.forms.length;
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(server.forms.length, before + 1);
  return server.forms[server.forms.length - 1];
}

async function sendsTiltFromWhenTheCameraOpened(browser) {
  const { context, page, server } = await open(browser);
  await tilt(page, 100, 118.5, -4.25);   // pointing up at the wall
  await setVisible(page, 'hidden');      // the camera app opens
  await setVisible(page, 'visible');
  await tilt(page, 30, 40, 10);          // back on the page, phone lowered
  const f = await shoot(page, server);
  assert.equal(f.pitch_deg, '118.5');
  assert.equal(f.roll_deg, '-4.25');
  assert.equal(f.heading_deg, '260', 'heading from the same moment');
  await context.close();
}

async function noReadingSendsNoTilt(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const server = await fakeServer(page);
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  const f = await shoot(page, server);
  assert.equal(f.pitch_deg, undefined);
  assert.equal(f.roll_deg, undefined);
  assert.equal(f.heading_deg, undefined);
  assert.ok(f.client_id, 'the photo still goes');
  await context.close();
}

async function aStaleHiddenReadingIsNotUsed(browser) {
  const { context, page, server } = await open(browser);
  await tilt(page, 100, 118.5, -4.25);
  await setVisible(page, 'hidden');
  await setVisible(page, 'visible');
  // Ten minutes later, with the page open the whole time.
  await page.evaluate(() => { sensors.hidden.at -= 10 * 60 * 1000; });
  await tilt(page, 50, 95, 1.5);
  const f = await shoot(page, server);
  assert.equal(f.pitch_deg, '95');
  assert.equal(f.roll_deg, '1.5');
  await context.close();
}

async function noPageHideUsesTheLatestReading(browser) {
  // A file picked from the gallery: the page may never be hidden.
  const { context, page, server } = await open(browser);
  await tilt(page, 10, 88, 0);
  const f = await shoot(page, server);
  assert.equal(f.pitch_deg, '88');
  assert.equal(f.roll_deg, '0');
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    await sendsTiltFromWhenTheCameraOpened(browser);
    await noReadingSendsNoTilt(browser);
    await aStaleHiddenReadingIsNotUsed(browser);
    await noPageHideUsesTheLatestReading(browser);
    console.log('capture_tilt: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
