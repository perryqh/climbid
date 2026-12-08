// Browser tests for how each line was made (issue 92): the desk tells the
// server, in the x-line-methods header of a save, which lines had a point
// snapped onto another line; lines drawn plainly go without a claim (the
// server records them as drawn by hand), and only climbs in the save are
// named. The suggest page sends the same as a `methods` form field. The server
// is faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_methods.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');

const WEB = path.join(__dirname, '..');
const W = 40, H = 30;
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const sidecar = (id, lines) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference' }, lines, updated_at: '2026-12-05T10:00:00Z' });
const CLIMBS = [
  { uuid: 'c-left', name: 'Left Crack', grade: '5.6' },
  { uuid: 'c-mid', name: 'Middle Way', grade: '5.8' },
  { uuid: 'c-right', name: 'Right Arete', grade: '5.9' },
];

/** A fake desk server that keeps each save's x-line-methods header. */
async function fakeServer(page) {
  const s = { saved: {}, version: {}, puts: [] };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (p === '/desk.js') return file('desk.js', 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') {
      return json([{ id: 'p1', rel: 'p1.jpg', area: null, name: 'Pine Wall', status: s.saved.p1 ? 'ok' : 'none', lines: 0 }]);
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
      const methods = h['x-line-methods'] ? JSON.parse(h['x-line-methods']) : null;
      s.puts.push({ id, methods, lines: body.lines.map((l) => l.climb_uuid) });
      s.saved[id] = body.lines;
      s.version[id] = (s.version[id] || 0) + 1;
      return json({ saved: true, issues: [], sidecar: sidecar(id, body.lines), version: v() });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.dismiss());
  const server = await fakeServer(page);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('img').naturalWidth > 0);
  return { ctx, page, server, errors };
}

/** Picks a climb and taps `pts` (fractions of the photo); Done unless `open`. */
async function draw(page, name, pts, { done = true } = {}) {
  await page.click(`#tagged li:has-text("${name}")`);
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of pts) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
  if (done) await page.click('#tool-done');
}

async function save(page, server) {
  const before = server.puts.length;
  await page.click('#save');
  await page.waitForFunction(() => /saved/i.test(document.getElementById('save-status').textContent));
  assert.equal(server.puts.length, before + 1);
  return server.puts[server.puts.length - 1];
}

const tests = {
  async 'lines drawn plainly are sent with no claim, so they count as by hand'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.2, 0.9], [0.22, 0.3]]);
    await draw(page, 'Right Arete', [[0.7, 0.9], [0.72, 0.3]]);
    const put = await save(page, server);
    assert.deepEqual(put.lines, ['c-left', 'c-right']);
    assert.equal(put.methods, null, 'no header at all');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a line that starts on another line is sent as snapped, and only it'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.32, 0.3]]);
    // A shared start: Middle Way's first tap lands right next to Left Crack's.
    await draw(page, 'Middle Way', [[0.302, 0.902], [0.5, 0.3]]);
    const put = await save(page, server);
    assert.deepEqual(put.methods, { 'c-mid': 'snapped' });
    // The snapped point really is Left Crack's.
    const mid = await page.evaluate(() => cur.sidecar.lines.find((l) => l.climb_uuid === 'c-mid').points[0]);
    const left = await page.evaluate(() => cur.sidecar.lines.find((l) => l.climb_uuid === 'c-left').points[0]);
    assert.deepEqual(mid, left);
    // A later save still says so (the line is still snapped).
    await draw(page, 'Right Arete', [[0.8, 0.9], [0.82, 0.3]]);
    const again = await save(page, server);
    assert.deepEqual(again.methods, { 'c-mid': 'snapped' });
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'dragging a point onto another line marks that line snapped'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.32, 0.3]]);
    await draw(page, 'Right Arete', [[0.7, 0.9], [0.72, 0.3]]);
    await save(page, server);
    // Select Right Arete, then drag its start onto Left Crack's.
    await page.click('#lines > li:has-text("Right Arete")');
    const box = await page.locator('#img').boundingBox();
    const at = (u, v) => [box.x + u * box.width, box.y + v * box.height];
    await page.mouse.move(...at(0.7, 0.9));
    await page.mouse.down();
    await page.mouse.move(...at(0.5, 0.9), { steps: 4 });
    await page.mouse.move(...at(0.301, 0.901), { steps: 4 });
    await page.mouse.up();
    const put = await save(page, server);
    assert.deepEqual(put.methods, { 'c-right': 'snapped' });
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a snapped start alone is saved as a start line, named snapped; a line with no points is held back'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.32, 0.3]]);
    // One snapped point: since start-only lines (topo@1, #104) that's a line to save, and it's snapped.
    await draw(page, 'Middle Way', [[0.301, 0.899]], { done: false });
    const put = await save(page, server);
    assert.deepEqual(put.lines, ['c-left', 'c-mid']);
    assert.deepEqual(put.methods, { 'c-mid': 'snapped' });
    // A climb picked with no point yet stays on screen and isn't named in the save.
    await draw(page, 'Right Arete', [], { done: false });
    await page.click('#save');
    await page.waitForFunction(() => /Not saved yet/.test(document.getElementById('save-status').textContent));
    const held = server.puts[server.puts.length - 1];
    assert.ok(!held.lines.includes('c-right'), JSON.stringify(held.lines));
    assert.ok(!held.methods || !('c-right' in held.methods), JSON.stringify(held.methods));
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a method claim only ever names one of the four a person can make'(browser) {
    const { ctx, page, errors } = await open(browser);
    const h = await page.evaluate(() => {
      markMethod('p1', 'a', 'carried');            // the server's, ignored
      markMethod('p1', 'b', 'guess');              // the server's, ignored
      markMethod('p1', 'c', 'snapped');
      markMethod('p1', 'c', 'hand');               // doesn't undo snapped
      markMethod('p1', 'd', 'snapped');
      markMethod('p1', 'd', 'named_by_order');     // more specific wins
      const lines = ['a', 'b', 'c', 'd'].map((climb_uuid) => ({ climb_uuid }));
      return methodsHeader('p1', { lines });
    });
    assert.deepEqual(JSON.parse(h['x-line-methods']), { c: 'snapped', d: 'named_by_order' });
    assert.deepEqual(await page.evaluate(() => methodsHeader('nope', { lines: [{ climb_uuid: 'c' }] })), {});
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
  if (failed) process.exit(1);
})();
