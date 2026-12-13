// Browser test for what's left to do on the walls near you in Field Mode: each
// nearby wall's chip says how many climbs still need a line (or a rough pin
// checked), and the open wall lists each climb's state (needs a photo, on a
// photo so draw it at the desk, rough pin to check, done) with a Mountain
// Project link. The state comes from /web/coverage (faked here), so this needs
// only crates/server/web.
//
//   node crates/server/web/tests/capture_todo.cjs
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

const WALL = { uuid: 'a-pedestal', name: '05: Pedestal Buttress', parent_uuid: 'a-rampart', lat: 43.41359, lng: -89.71252 };
const BOULDER = { uuid: 'a-egg', name: 'The Egg', parent_uuid: 'a-rampart', lat: 43.41356, lng: -89.71228 };
// Not this crag admin's to edit: coverage lists it with no `missing`.
const OTHER = { uuid: 'a-other', name: 'Not Mine', parent_uuid: 'a-rampart', lat: 43.41362, lng: -89.71240 };
const AREAS = [
  { uuid: 'a-rampart', name: 'East Bluff 04 - East Rampart', parent_uuid: null, lat: null, lng: null },
  WALL, BOULDER, OTHER,
];
const CLIMBS = [
  { uuid: 'c-photo', name: 'Needs Photo', grade: '5.6', area_uuid: WALL.uuid, left_right_index: 1 },
  { uuid: 'c-draw', name: 'Draw Me', grade: '5.8', area_uuid: WALL.uuid, left_right_index: 2 },
  { uuid: 'c-wallphoto', name: 'Somewhere', grade: '5.9', area_uuid: WALL.uuid, left_right_index: 3 },
  { uuid: 'c-done', name: 'Done Route', grade: '5.7', area_uuid: WALL.uuid, left_right_index: 4 },
  { uuid: 'c-rough', name: 'Rough Pin', grade: 'V1', area_uuid: BOULDER.uuid, left_right_index: 1 },
  { uuid: 'c-pinned', name: 'Pinned', grade: 'V3', area_uuid: BOULDER.uuid, left_right_index: 2 },
  { uuid: 'c-other', name: 'Other Route', grade: '5.4', area_uuid: OTHER.uuid, left_right_index: 1 },
];
const COVERAGE = {
  has_pack: true,
  totals: { lines: 2, photos: 0, none: 1 },
  more: 0,
  walls: [
    {
      uuid: WALL.uuid, name: WALL.name, status: 'lines', editable: true,
      missing: [
        { uuid: 'c-photo', name: 'Needs Photo', grade: '5.6' },
        { uuid: 'c-draw', name: 'Draw Me', grade: '5.8', photo: 'p1', why: 'tagged' },
        { uuid: 'c-wallphoto', name: 'Somewhere', grade: '5.9', photo: 'p1', why: 'wall' },
      ],
      climb_urls: { 'c-done': 'https://www.mountainproject.com/route/105732012' },
    },
    { uuid: BOULDER.uuid, name: BOULDER.name, status: 'lines', editable: true, missing: [], rough: ['c-rough'] },
    { uuid: OTHER.uuid, name: OTHER.name, status: 'none', editable: false },
  ],
  help_draw: [],
};
const AT = { latitude: WALL.lat, longitude: WALL.lng, accuracy: 15 };

async function open(browser, coverage = (route) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(COVERAGE) })) {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 },
    permissions: ['geolocation'], geolocation: AT,
  });
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  // The links open in a new tab: answer them so nothing leaves the test.
  await context.route('https://www.mountainproject.com/**', (route) => route.fulfill({ contentType: 'text/html', body: 'mp' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'crag@example.com', role: 'crag_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: CLIMBS, areas: AREAS });
    if (p === '/web/coverage') return coverage(route);
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${ORIGIN}/capture`);
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  await page.waitForFunction(() => catalog !== null && !!sensors.fix, null, { timeout: 10000 });
  await page.waitForSelector('#near .chip');
  return { context, page, errors };
}

const chip = (page, name) => page.locator('#near .chip', { hasText: name });

/** The open wall's climbs: [name, state, MP href]. */
function rows(page) {
  return page.$$eval('#near .matches li', (lis) => lis.map((li) => [
    li.querySelector('.climb-name').textContent,
    li.dataset.todo || null,
    li.querySelector('a.mp-badge').getAttribute('href'),
  ]));
}

const tests = {
  async eachWallSaysHowManyClimbsAreLeft(browser) {
    const t = await open(browser);
    await t.page.waitForFunction(() => todo !== null);
    assert.match(await chip(t.page, WALL.name).textContent(), / m · 3 to do$/);
    // A rough pin to check counts as to do; the solid one doesn't.
    assert.match(await chip(t.page, BOULDER.name).textContent(), / m · 1 to do$/);
    // Not theirs to edit: no count at all.
    assert.match(await chip(t.page, OTHER.name).textContent(), / m$/);
    assert.equal(await chip(t.page, WALL.name).evaluate((c) => c.classList.contains('has-todo')), true);
    assert.deepEqual(t.errors, []);
    await t.context.close();
  },

  async theOpenWallListsEachClimbsStateWithAMountainProjectLink(browser) {
    const t = await open(browser);
    await t.page.waitForFunction(() => todo !== null);
    await chip(t.page, WALL.name).click();
    const search = (q) => `https://www.mountainproject.com/search?q=${encodeURIComponent(q)}`;
    assert.deepEqual(await rows(t.page), [
      ['Needs Photo · 5.6', 'photo', search('Needs Photo Pedestal Buttress')],
      // Tagged on a photo already: a desk job.
      ['Draw Me · 5.8', 'draw', search('Draw Me Pedestal Buttress')],
      // Only a photo of its wall: it may not be in it, so photograph it.
      ['Somewhere · 5.9', 'photo', search('Somewhere Pedestal Buttress')],
      ['Done Route · 5.7', 'done', 'https://www.mountainproject.com/route/105732012'],
    ]);
    assert.equal(await t.page.locator('#near li[data-todo=photo] .todo').first().textContent(), 'needs a photo');
    assert.equal(await t.page.locator('#near li[data-todo=draw] .todo').textContent(), 'on a photo, draw at the desk');

    // Opening Mountain Project doesn't tag the climb on the next photo.
    const [popup] = await Promise.all([
      t.page.waitForEvent('popup'),
      t.page.locator('#near li', { hasText: 'Done Route' }).locator('a.mp-badge').click(),
    ]);
    await popup.close();
    assert.equal(await t.page.locator('#chosen .chip').count(), 0);
    // Tapping the climb itself still does.
    await t.page.locator('#near li .climb-name', { hasText: 'Done Route' }).click();
    assert.deepEqual(await t.page.$$eval('#chosen .chip', (cs) => cs.map((c) => c.textContent)), ['Done Route ×']);

    await chip(t.page, BOULDER.name).click();
    assert.deepEqual((await rows(t.page)).map(([n, s]) => [n, s]), [
      ['Rough Pin · V1', 'check'],
      ['Pinned · V3', 'done'],
    ]);
    assert.equal(await t.page.locator('#near li[data-todo=check] .todo').textContent(), 'rough pin, check the start');
    assert.deepEqual(t.errors, []);
    await t.context.close();
  },

  async noCoverageStillListsTheWallsAndClimbs(browser) {
    const t = await open(browser, (route) => route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":{"message":"down"}}' }));
    // Give the failed call time to settle.
    await t.page.waitForTimeout(300);
    assert.match(await chip(t.page, WALL.name).textContent(), /· \d+ m$/);
    await chip(t.page, WALL.name).click();
    const r = await rows(t.page);
    assert.equal(r.length, 4);
    assert.ok(r.every(([, state, href]) => state === null && href.startsWith('https://www.mountainproject.com/')), JSON.stringify(r));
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
