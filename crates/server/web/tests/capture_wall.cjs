// Browser test for filing a Field Mode photo under the wall tapped in "Walls
// near you". At the foot of a crag the guidebook's pins sit metres apart (a
// boulder's pin can be nearer the phone than the wall it was shot at), so the
// wall the climber tapped open goes with the photo as an `area` target, and the
// server files it there rather than guessing from GPS. Closing the wall again,
// or never opening one, sends no wall. The server and Google's script are faked
// with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/capture_wall.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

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

// A roped wall and a boulder of the same name 20 m apart, as at East Rampart.
const WALL = { uuid: 'a-pedestal', name: '05: Pedestal Buttress', parent_uuid: 'a-rampart', lat: 43.41359, lng: -89.71252 };
const BOULDER = { uuid: 'a-boulder', name: "D'Arcy's Buttress", parent_uuid: 'a-bouldering', lat: 43.41356, lng: -89.71228 };
const AREAS = [
  { uuid: 'a-rampart', name: 'East Bluff 04 - East Rampart', parent_uuid: null, lat: null, lng: null },
  { uuid: 'a-bouldering', name: "Devil's Lake Bouldering", parent_uuid: null, lat: null, lng: null },
  WALL,
  BOULDER,
];
const CLIMBS = [
  { uuid: 'c-route', name: 'Pedestal Route', grade: '5.8', area_uuid: WALL.uuid, left_right_index: 1 },
  { uuid: 'c-problem', name: 'Saddle Sores', grade: 'V2', area_uuid: BOULDER.uuid, left_right_index: 1 },
];
// Standing on the boulder's pin: it is the nearest.
const AT = { latitude: BOULDER.lat, longitude: BOULDER.lng, accuracy: 15 };

async function open(browser) {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 },
    permissions: ['geolocation'], geolocation: AT,
  });
  const s = { targets: [] };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'crag@example.com', role: 'crag_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: CLIMBS, areas: AREAS });
    if (p === '/web/captures' && req.method() === 'POST') {
      const body = req.postDataBuffer().toString('latin1');
      const targets = /name="targets"\r\n\r\n([^\r]*)\r\n/.exec(body)[1];
      s.targets.push(JSON.parse(targets));
      return json({ id: `cap_${s.targets.length}`, created: true }, 201);
    }
    const m = /^\/desk\/api\/photos\/([^/]+)\/(note|voice)$/.exec(p);
    if (m) return json({ id: decodeURIComponent(m[1]), note: null, voice: null });
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  await page.waitForFunction(() => catalog !== null && !!sensors.fix, null, { timeout: 10000 });
  await page.waitForSelector('#near .chip');
  return { context, page, s, errors };
}

/** A speckled JPEG, so Field Mode doesn't warn about a flat photo. */
async function photo(page) {
  const b64 = await page.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 300; c.height = 400;
    const g = c.getContext('2d');
    g.fillStyle = '#887766'; g.fillRect(0, 0, 300, 400);
    for (let i = 0; i < 6000; i++) {
      const v = Math.floor(Math.random() * 256);
      g.fillStyle = `rgb(${v},${v},${v})`;
      g.fillRect(Math.random() * 300, Math.random() * 400, 2, 2);
    }
    return c.toDataURL('image/jpeg', 0.8).split(',')[1];
  });
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

/** Takes a photo and waits for the server to get it; its targets. */
async function shoot(t) {
  const before = t.s.targets.length;
  await t.page.setInputFiles('#camera', await photo(t.page));
  for (let i = 0; i < 100 && t.s.targets.length === before; i++) await t.page.waitForTimeout(100);
  assert.equal(t.s.targets.length, before + 1, 'the photo uploaded');
  return t.s.targets[before];
}

const chip = (page, name) => page.locator('#near .chip', { hasText: name });

const tests = {
  async theBoulderIsNearestButTheTappedWallGoesWithThePhoto(browser) {
    const t = await open(browser);
    const names = await t.page.$$eval('#near .chip', (cs) => cs.map((c) => c.textContent));
    assert.match(names[0], /^D'Arcy's Buttress · 0 m$/, 'the boulder is listed first');
    await chip(t.page, WALL.name).click();
    assert.deepEqual(await shoot(t), [{ uuid: WALL.uuid, type: 'area', name: WALL.name }]);
    // It stays open for the next photo, with a climb tagged as well.
    await t.page.locator('#near .matches li', { hasText: 'Pedestal Route' }).click();
    assert.deepEqual(await shoot(t), [
      { uuid: 'c-route', type: 'climb', name: 'Pedestal Route' },
      { uuid: WALL.uuid, type: 'area', name: WALL.name },
    ]);
    assert.deepEqual(t.errors, []);
    await t.context.close();
  },

  async noWallOpenSendsNoWall(browser) {
    const t = await open(browser);
    assert.deepEqual(await shoot(t), []);
    // Opened, then closed again.
    await chip(t.page, WALL.name).click();
    await chip(t.page, WALL.name).click();
    assert.equal(await t.page.locator('#near .chip.open').count(), 0);
    assert.deepEqual(await shoot(t), []);
    assert.deepEqual(t.errors, []);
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
