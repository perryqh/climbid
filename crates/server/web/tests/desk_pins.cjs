// Browser tests for boulder problems on the desk: a boulder problem gets a pin
// (its start, and optionally an arrow up to its top-out) instead of a line, a
// rough pin is drawn hollow, "Mark as" switches between pin and line either way,
// and a save sends the pin as the sidecar's `shape: "pin"`. The server is faked
// with Playwright routes, so this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_pins.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const W = 40, H = 30;
// A 1x1 grey PNG, drawn at the sidecar's size.
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const startOnly = (uuid, name, at) => ({ climb_uuid: uuid, climb_name: name, points: [at], start: 'ground', end: 'top' });
const line = (uuid, name, x) => ({ climb_uuid: uuid, climb_name: name, points: [[x, 0.9], [x + 0.05, 0.3]], start: 'ground', end: 'top' });
const sidecar = (id, lines) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference' }, lines, updated_at: '2026-12-05T10:00:00Z' });
// Two boulder problems (the pack's climb_type: bouldering) and one route.
const CLIMBS = [
  { uuid: 'c-sit', name: 'Egg Sit', grade: 'V3', boulder: true },
  { uuid: 'c-stand', name: 'Egg Stand', grade: 'V1', boulder: true },
  { uuid: 'c-route', name: 'Left Crack', grade: '5.6' },
];

/**
 * A fake desk server. `saved` maps photo id -> its saved lines (missing: none
 * yet). `onPut(id, body)` may answer a save itself (return { status, json }),
 * or return 'hang' to never answer; otherwise the save succeeds.
 */
async function fakeServer(page, { saved = {}, onPut = null } = {}) {
  const s = { saved: { ...saved }, version: {}, puts: [] };
  for (const id of Object.keys(s.saved)) s.version[id] = 1;
  const ids = ['p1', 'p2'];
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') {
      return json(ids.map((id) => ({
        id, rel: `${id}.jpg`, area: null, name: id === 'p1' ? 'Pine Wall' : 'Oak Wall',
        status: s.saved[id] ? 'ok' : 'none',
        lines: (s.saved[id] || []).filter((l) => l.points.length >= 2).length,
        starts: (s.saved[id] || []).filter((l) => l.points.length === 1).length,
      })));
    }
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const mm = /^\/api\/photos\/(p\d)\/(\w+)$/.exec(p);
    if (!mm) return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
    const [, id, what] = mm;
    const v = () => (s.saved[id] ? `v${s.version[id]}` : null);
    if (what === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (what === 'climbs') return json({ tagged: CLIMBS, areas: [], area_name: 'Pine Wall' });
    if (what === 'origins') return json([]);
    if (what === 'history') return json({ versions: [], more: false });
    if (what === 'annotation' && m === 'GET') {
      return json({ sidecar: sidecar(id, s.saved[id] || []), saved: !!s.saved[id], issues: [], version: v() });
    }
    if (what === 'annotation' && m === 'PUT') {
      const h = req.headers();
      const body = JSON.parse(req.postData());
      s.puts.push({ id, ifMatch: h['if-match'] || null, ifNoneMatch: h['if-none-match'] || null, lines: body.lines });
      const own = onPut && onPut(id, body);
      if (own === 'hang') return; // never answers
      if (own) return json(own.json, own.status);
      const stale = h['if-match'] ? h['if-match'] !== `"${v()}"` : h['if-none-match'] === '*' && !!s.saved[id];
      if (stale) return json({ saved: false, stale: true, issues: [{ level: 'error', at: '(save)', message: 'stale' }] }, 409);
      s.saved[id] = body.lines;
      s.version[id] = (s.version[id] || 0) + 1;
      return json({ saved: true, issues: [], sidecar: sidecar(id, body.lines), version: v() });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser, opts = {}, viewport = { width: 1440, height: 900 }) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const dialogs = [];
  page.on('dialog', (d) => { dialogs.push(d.message()); d.dismiss(); });
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/' + (opts.query || ''));
  await ready(page);
  return { ctx, page, server, errors, dialogs };
}

async function ready(page) {
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('img').naturalWidth > 0);
}

/** Picks a climb in the list and taps `pts` (fractions of the photo) up the stage. */
async function draw(page, name, pts) {
  await page.click(`#tagged li:has-text("${name}")`);
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of pts) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
  await page.click('#tool-done');
}


/** Taps `pts` (fractions of the photo) on the stage. */
async function tap(page, pts) {
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of pts) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
}

const near = (a, b) => Math.abs(a[0] - b[0]) < 0.03 && Math.abs(a[1] - b[1]) < 0.03;
const shown = (page) => page.evaluate(() => cur.sidecar.lines.map((l) => ({ ...l })));

const tests = {
  async 'a boulder problem gets a pin: its start, then an arrow to its top-out, and a third tap moves the top-out'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('#tagged li:has-text("Egg Sit")');
    assert.match(await page.textContent('#hint'), /Tap where Egg Sit starts/);
    assert.equal(await page.inputValue('#mark-as'), 'pin');
    assert.equal(await page.isVisible('#approximate-row'), true);
    assert.equal(await page.isVisible('#end-row'), false, 'a pin has no end kind to pick');
    await tap(page, [[0.4, 0.8]]);
    let [l] = await shown(page);
    assert.equal(l.shape, 'pin');
    assert.equal(l.points.length, 1);
    assert.equal(await page.locator('#overlay circle.pin').count(), 1);
    assert.match(await page.textContent('#hint'), /tops out for an arrow/);
    await tap(page, [[0.45, 0.3], [0.5, 0.2]]);
    [l] = await shown(page);
    assert.equal(l.points.length, 2, 'a pin has two points at most');
    assert.ok(near(l.points[0], [0.4, 0.8]) && near(l.points[1], [0.5, 0.2]), JSON.stringify(l.points));
    assert.equal(await page.locator('#overlay polyline').count(), 2, 'the arrow, over its halo');
    await page.click('#tool-done');
    assert.equal(await page.textContent('#lines > li .count'), 'pin + top-out');
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    const saved = server.puts[0].lines[0];
    assert.equal(saved.shape, 'pin');
    assert.equal(saved.points.length, 2);
    assert.equal(saved.hidden, undefined);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a pin alone is done and saves; "Roughly here" makes it hollow and approximate'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('#tagged li:has-text("Egg Stand")');
    await tap(page, [[0.6, 0.85]]);
    assert.equal(await page.getAttribute('#overlay circle.pin', 'stroke-dasharray'), null, 'a known start is solid');
    await page.check('#approximate');
    const ring = page.locator('#overlay circle.pin');
    assert.notEqual(await ring.getAttribute('stroke-dasharray'), null, 'a rough pin is dashed');
    assert.match(await ring.getAttribute('fill'), /rgba\(255, ?255, ?255/);
    await page.selectOption('#start', 'sit');
    await page.click('#tool-done');
    assert.equal(await page.textContent('#lines > li .count'), 'rough pin');
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    const saved = server.puts[0].lines[0];
    assert.deepEqual([saved.shape, saved.approximate, saved.start, saved.points.length], ['pin', true, 'sit', 1]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a route still gets a line, and "Mark as" switches either way'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('#tagged li:has-text("Left Crack")');
    assert.equal(await page.inputValue('#mark-as'), 'line');
    assert.equal(await page.isVisible('#approximate-row'), false);
    await tap(page, [[0.3, 0.9], [0.32, 0.6], [0.35, 0.3]]);
    let [l] = await shown(page);
    assert.equal(l.shape, undefined);
    assert.equal(l.points.length, 3);
    // A long traverse drawn as a line, say: a route marked as a pin keeps its
    // start and its last point as the top-out.
    await page.selectOption('#mark-as', 'pin');
    [l] = await shown(page);
    assert.equal(l.shape, 'pin');
    assert.deepEqual(l.points.length, 2);
    assert.ok(near(l.points[0], [0.3, 0.9]) && near(l.points[1], [0.35, 0.3]));
    await page.check('#approximate');
    await page.selectOption('#start', 'sit');
    // And back: a line again, with nothing a pin alone may have.
    await page.selectOption('#mark-as', 'line');
    [l] = await shown(page);
    assert.equal(l.shape, undefined);
    assert.equal(l.approximate, undefined);
    assert.equal(l.start, 'ground');
    // One undo puts the pin back.
    await page.evaluate(() => undo());
    [l] = await shown(page);
    assert.deepEqual([l.shape, l.approximate], ['pin', true]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a boulder problem can be drawn as a line instead'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('#tagged li:has-text("Egg Sit")');
    await page.selectOption('#mark-as', 'line');
    await tap(page, [[0.2, 0.9], [0.5, 0.85], [0.8, 0.8]]);
    await page.click('#tool-done');
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    const saved = server.puts[0].lines[0];
    assert.equal(saved.shape, undefined);
    assert.equal(saved.points.length, 3);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a saved pin opens as a pin'(browser) {
    const pin = { climb_uuid: 'c-sit', climb_name: 'Egg Sit', shape: 'pin', approximate: true, points: [[0.4, 0.8]], start: 'sit', end: 'top' };
    const { ctx, page, errors } = await open(browser, { saved: { p1: [pin] } });
    assert.equal(await page.locator('#overlay circle.pin').count(), 1);
    assert.equal(await page.textContent('#lines > li .count'), 'rough pin');
    await page.click('#tagged li:has-text("Egg Sit")');
    assert.equal(await page.inputValue('#mark-as'), 'pin');
    assert.equal(await page.isChecked('#approximate'), true);
    assert.match(await page.textContent('#hint'), /tops out for an arrow/);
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
      console.log(`FAIL ${name}\n     ${e.stack.split('\n').slice(0, 3).join('\n     ')}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
