// Browser tests for the desk's checks before Save (issue 182): the server's
// save checks (topo's validate, compiled into the checked-in lines.wasm) run on
// each edit, so what Save would report shows while drawing. The server is faked
// with Playwright routes, so this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_precheck.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const APP = path.join(WEB, 'app');
const W = 40, H = 30;
// A 1x1 grey PNG, drawn at the sidecar's size.
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const WALL = '2a82b15c-6cae-57d6-a74f-d83fd841eac0';
const LEFT = 'd2b37cb1-3d2c-5dbd-81b6-cb950ecf1fa2';
const RIGHT = '8d002171-91e2-571a-b168-d055a6ebeebc';
const GONE = '00000000-0000-4000-8000-0000000000ff';
const CLIMBS = [
  { uuid: LEFT, name: 'Left Crack', grade: '5.6', left_right_index: 1 },
  { uuid: RIGHT, name: 'Right Arete', grade: '5.9', left_right_index: 2 },
  // Tagged in Edit Mode, but the climb data no longer has it.
  { uuid: GONE, name: 'Gone Route', grade: null, left_right_index: null },
];
// What /desk/api/climbs/all sends: the climb data, without the gone climb.
const LISTING = {
  climbs: CLIMBS.slice(0, 2).map((c) => ({ ...c, area_uuid: WALL })),
  areas: [{ uuid: WALL, name: 'Pine Wall', parent_uuid: null, lat: 43.4, lng: -89.7 }],
};
const sidecar = (id, lines) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference', area_uuid: WALL }, lines, updated_at: '2026-12-05T10:00:00Z' });

/**
 * A fake desk server. `opts.listing` is what climbs/all answers (default
 * LISTING); `opts.noModule` answers the route-line module with a 404.
 */
async function fakeServer(page, opts = {}) {
  const s = { puts: [], saved: {} };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (dir, f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(dir, f)) });
    if (p === '/') return file(WEB, 'index.html', 'text/html');
    if (deskScript(p)) return file(WEB, deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file(WEB, 'desk.css', 'text/css');
    const mod = { '/lines.js': ['lines.js', 'text/javascript'], '/lines-glue.js': ['lines-glue.js', 'text/javascript'], '/lines.wasm': ['lines.wasm', 'application/wasm'] }[p];
    if (mod) {
      if (opts.noModule) return route.fulfill({ status: 404, body: 'gone' });
      return file(APP, mod[0], mod[1]);
    }
    if (p === '/api/climbs/all') return json(opts.listing || LISTING);
    if (p === '/api/photos') return json([{ id: 'p1', rel: 'p1.jpg', area: null, name: 'Pine Wall', status: 'none', lines: 0, starts: 0 }]);
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const mm = /^\/api\/photos\/(p\d)\/(\w+)$/.exec(p);
    if (!mm) return route.fulfill({ status: 404, body: 'not faked: ' + p });
    const [, id, what] = mm;
    if (what === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (what === 'climbs') return json({ tagged: CLIMBS, areas: [], area_name: 'Pine Wall' });
    if (what === 'origins') return json([]);
    if (what === 'history') return json({ versions: [], more: false });
    if (what === 'pieces') return json({ error: 'none' }, 404);
    if (what === 'annotation' && m === 'GET') return json({ sidecar: sidecar(id, s.saved[id] || []), saved: !!s.saved[id], issues: [], version: null });
    if (what === 'annotation' && m === 'PUT') {
      const body = JSON.parse(req.postData());
      s.puts.push(body);
      s.saved[id] = body.lines;
      return json({ saved: true, issues: [{ level: 'warning', at: 'lines[0].climb_uuid', message: 'from the server' }], sidecar: sidecar(id, body.lines), version: 'v1' });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser, opts = {}) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('img').naturalWidth > 0);
  return { ctx, page, server, errors };
}

/** Picks a climb in the list and taps `pts` (fractions of the photo) up the stage. */
async function draw(page, name, pts) {
  await page.click(`#tagged li:has-text("${name}")`);
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of pts) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
  await page.click('#tool-done');
}

const issues = (page) => page.$$eval('#issues li', (ls) => ls.map((l) => [l.className, l.textContent]));
const checked = (page) => page.$eval('#issues', (u) => u.dataset.checked === '1');
const waitChecker = (page) => page.waitForFunction(() => typeof checker !== 'undefined' && checker !== null);

const tests = {
  async 'lines drawn in the wrong order are flagged before Save, with no request'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await waitChecker(page);
    assert.equal(await page.evaluate(() => checker.hasPack), true);
    // Left Crack drawn right of Right Arete: OpenBeta lists them the other way.
    await draw(page, 'Left Crack', [[0.7, 0.9], [0.72, 0.3]]);
    await draw(page, 'Right Arete', [[0.3, 0.9], [0.32, 0.3]]);
    assert.equal(await checked(page), true);
    const got = await issues(page);
    assert.deepEqual(got[0], ['note', 'Not saved yet. Save would report:']);
    assert.ok(got.some(([level, text]) => level === 'warning' && /look swapped/.test(text)), JSON.stringify(got));
    assert.equal(server.puts.length, 0, 'checked here, not by the server');

    // Moved into OpenBeta's order: nothing to report.
    await page.evaluate(() => edit(() => {
      const [a, b] = cur.sidecar.lines;
      [a.points, b.points] = [b.points, a.points];
    }));
    // The desk's own size check of the photo (this test's image is 1x1) stays listed.
    assert.deepEqual(await issues(page), [['note', 'Not saved yet. Save would report:'], ['error', 'photo: browser shows 1x1, sidecar says 40x30']]);

    // After Save, the list is the server's again.
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('issues').textContent.includes('from the server'));
    assert.equal(await checked(page), false);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a climb the climb data no longer has is an error before Save'(browser) {
    const { ctx, page, errors } = await open(browser);
    await waitChecker(page);
    await draw(page, 'Gone Route', [[0.5, 0.9], [0.5, 0.3]]);
    const got = await issues(page);
    assert.ok(got.some(([level, text]) => level === 'error' && /lines\[0\]\.climb_uuid: .*is not in the pack/.test(text)), JSON.stringify(got));
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a picked climb with no points yet is held back from the check, as from Save'(browser) {
    const { ctx, page, errors } = await open(browser);
    await waitChecker(page);
    await page.click('#tagged li:has-text("Left Crack")');
    assert.deepEqual((await issues(page)).filter(([, t]) => !t.startsWith('photo:')).slice(1), []);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'with no climb data on the server, climbs are not checked'(browser) {
    const { ctx, page, errors } = await open(browser, { listing: { climbs: LISTING.climbs, areas: [] } });
    await waitChecker(page);
    assert.equal(await page.evaluate(() => checker.hasPack), false);
    await draw(page, 'Gone Route', [[0.5, 0.9], [0.5, 0.3]]);
    assert.ok((await issues(page)).every(([, t]) => !/not in the pack/.test(t)));
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'without the route-line module the desk lists issues as before'(browser) {
    const { ctx, page, server, errors } = await open(browser, { noModule: true });
    await page.waitForTimeout(300);
    assert.equal(await page.evaluate(() => checker), null);
    await draw(page, 'Left Crack', [[0.7, 0.9], [0.72, 0.3]]);
    await draw(page, 'Right Arete', [[0.3, 0.9], [0.32, 0.3]]);
    // Nothing checked here: the list is still what the server said on opening
    // (with this test's 1x1 image, the size warning the desk adds itself).
    assert.equal(await checked(page), false);
    assert.ok((await issues(page)).every(([level, text]) => level !== 'note' && !/swapped/.test(text)));
    assert.equal(server.puts.length, 0);
    assert.deepEqual(errors, []);
    await ctx.close();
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
      console.log(`FAIL ${name}\n     ${e.stack.split('\n').slice(0, 14).join('\n     ')}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
