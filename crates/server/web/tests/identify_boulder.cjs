// Browser tests for a boulder in an identify answer (contract 2.5): each
// problem marked with a pin shows as its numbered badge where it starts, with
// an arrow up to its top-out when marked; a rough pin is hollow and says so;
// a sit start is named; problems the answer doesn't mark are listed under
// "Also on this boulder". The answer is drawn with store.js's drawAnswer, the
// code the Identify and History pages share, on the Identify page with its
// server faked by Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/identify_boulder.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';

const FILES = {
  '/identify': ['identify.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
};
for (const f of fs.readdirSync(APP).filter((f) => f.endsWith('.js'))) FILES[`/web/${f}`] ??= [f, 'text/javascript'];

const MP_URL = 'https://www.mountainproject.com/route/120000001';
const ANSWER = {
  status: 'match',
  request_id: 'r1',
  image: { width: 3000, height: 4000 },
  area_uuid: 'egg',
  area_name: 'The Egg',
  climbs: [
    { climb_uuid: 'c-sit', name: 'Egg Sit', grade: 'V3', tier: 'solid', sit_start: true,
      line: { shape: 'pin', points: [[0.3, 0.8], [0.35, 0.3]], dashed: [] } },
    { climb_uuid: 'c-arete', name: 'Egg Arete', grade: 'V1', tier: 'solid',
      line: { shape: 'pin', approximate: true, points: [[0.7, 0.75]], dashed: [] } },
  ],
  also_on_boulder: [
    { climb_uuid: 'c-trav', name: 'Egg Traverse', grade: 'V2', mountain_project_url: MP_URL },
    { climb_uuid: 'c-top', name: 'Egg Top' },
  ],
  suggestions: [],
  photo_kept: false,
};

async function open(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route(`${ORIGIN}/**`, (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/web/me') return json({ email: 'friend@example.com', role: 'regular', editor: false });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.goto(`${ORIGIN}/identify`);
  await page.waitForFunction(() => typeof drawAnswer === 'function');
  await page.evaluate((resp) => {
    const shot = document.getElementById('shot');
    shot.src = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="300" height="400"><rect width="300" height="400" fill="#888"/></svg>');
    shot.closest('[hidden]')?.removeAttribute('hidden');
    for (let el = shot; el; el = el.parentElement) el.hidden = false;
    drawAnswer(resp, document.getElementById('lines'), document.getElementById('climbs'));
  }, ANSWER);
  return { context, page, errors };
}

const tests = {
  async 'pins show as numbered badges where problems start, with an arrow to a marked top-out'(browser) {
    const { context, page, errors } = await open(browser);
    const badges = await page.$$eval('.line-badge', (bs) => bs.map((b) => ({
      n: b.textContent, left: b.style.left, top: b.style.top, approx: b.classList.contains('approx'),
    })));
    assert.deepEqual(badges, [
      { n: '1', left: '30%', top: '80%', approx: false },
      { n: '2', left: '70%', top: '75%', approx: true },
    ]);
    // Only the problem with a top-out has an arrow: shaft and head, over a halo.
    const lines = await page.$$eval('#lines polyline', (ps) => ps.map((p) => [p.getAttribute('class'), p.getAttribute('points')]));
    assert.equal(lines.length, 2, JSON.stringify(lines));
    assert.equal(lines[0][0], 'halo');
    const pts = lines[1][1].split(' ').map((p) => p.split(',').map(Number));
    assert.deepEqual(pts.slice(0, 2), [[0.3, 0.8], [0.35, 0.3]], 'from the start up to the top-out');
    assert.equal(pts.length, 5, 'then the arrow head');
    assert.deepEqual(errors, []);
    await context.close();
  },

  async 'the list names a sit start and a rough pin, and lists the problems not marked'(browser) {
    const { context, page, errors } = await open(browser);
    const rows = await page.$$eval('#climbs > li', (ls) => ls.map((l) => [l.querySelector('.climb').textContent, l.querySelector('.tag').textContent]));
    assert.deepEqual(rows, [
      ['Egg Sit V3', 'sit start'],
      ['Egg Arete V1', 'about here, start not confirmed'],
    ]);
    assert.equal(await page.locator('#climbs > li .swatch.approx').count(), 1);
    assert.equal(await page.textContent('.also-on-boulder h3'), 'Also on this boulder');
    const also = await page.$$eval('.also-on-boulder li', (ls) => ls.map((l) => [l.querySelector('.climb').textContent, l.querySelector('a.mp-badge').href, l.querySelector('a.mp-badge').textContent]));
    assert.equal(also[0][0], 'Egg Traverse V2');
    assert.equal(also[0][1], MP_URL);
    assert.equal(also[0][2], 'MP');
    assert.equal(also[1][0], 'Egg Top');
    assert.match(also[1][1], /mountainproject\.com\/search\?q=Egg%20Top%20The%20Egg/);
    assert.equal(await page.evaluate((r) => answerTitle(r), ANSWER), 'The Egg · 4 climbs');
    // Drawn again (another answer), the list doesn't pile up.
    await page.evaluate((r) => drawAnswer(r, document.getElementById('lines'), document.getElementById('climbs')), ANSWER);
    assert.equal(await page.locator('.also-on-boulder').count(), 1);
    assert.deepEqual(errors, []);
    await context.close();
  },

  async 'tapping a pin picks its problem'(browser) {
    const { context, page, errors } = await open(browser);
    await page.click('.line-badge >> nth=1');
    assert.equal(await page.getAttribute('#climbs > li >> nth=1', 'class'), 'selected');
    await page.click('#climbs > li >> nth=0');
    assert.equal(await page.locator('#lines polyline.selected').count(), 2, 'its arrow is picked too');
    assert.deepEqual(errors, []);
    await context.close();
  },

  async 'pins carry into editable lines as pins, a start off the photo drops'(browser) {
    const { context, page, errors } = await open(browser);
    const resp = JSON.parse(JSON.stringify(ANSWER));
    resp.climbs.push({ climb_uuid: 'c-off', name: 'Off', tier: 'solid', line: { shape: 'pin', points: [[1.2, 0.5]], dashed: [] } });
    resp.climbs.push({ climb_uuid: 'c-high', name: 'High', tier: 'solid', line: { shape: 'pin', points: [[0.5, 0.5], [0.5, -0.2]], dashed: [] } });
    const out = await page.evaluate((r) => climbidLines.answerLines(r), resp);
    assert.deepEqual(out, [
      { climb_uuid: 'c-sit', climb_name: 'Egg Sit', shape: 'pin', points: [[0.3, 0.8], [0.35, 0.3]], start: 'sit', end: 'top' },
      { climb_uuid: 'c-arete', climb_name: 'Egg Arete', shape: 'pin', points: [[0.7, 0.75]], start: 'ground', end: 'top', approximate: true },
      { climb_uuid: 'c-high', climb_name: 'High', shape: 'pin', points: [[0.5, 0.5]], start: 'ground', end: 'top' },
    ]);
    assert.equal(await page.evaluate((r) => climbidLines.hasDrawnLines(r), { climbs: [ANSWER.climbs[1]] }), true);
    assert.deepEqual(errors, []);
    await context.close();
  },
};

(async () => {
  const browser = await chromium.launch();
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try {
      await fn(browser);
      console.log(`ok   ${name}`);
    } catch (e) {
      failed++;
      console.log(`FAIL ${name}\n     ${e.stack.split('\n').slice(0, 3).join('\n     ')}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
