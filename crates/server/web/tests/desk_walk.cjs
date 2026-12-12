// Browser tests for walking a photo's climbs on the desk (issue 81): after Done
// on a line, the next climb with no line is offered, left to right by
// OpenBeta's left_right_index, and the next tap starts its line. Skip, Stop,
// the N key and the side-panel button. The server is faked with Playwright
// routes, so this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_walk.cjs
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
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const sidecar = (id, lines) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference' }, lines, updated_at: '2026-12-05T10:00:00Z' });
const line = (uuid, name, x) => ({ climb_uuid: uuid, climb_name: name, points: [[x, 0.9], [x + 0.05, 0.3]], start: 'ground', end: 'top' });

// Tagged climbs, deliberately not in left-to-right order: the walk sorts them.
const TAGGED = [
  { uuid: 'c-mid', name: 'Middle Way', grade: '5.8', left_right_index: 2 },
  { uuid: 'c-unknown', name: 'Who Knows', grade: '5.7', left_right_index: 999999 },
  { uuid: 'c-left', name: 'Left Crack', grade: '5.6', left_right_index: 1 },
  { uuid: 'c-right', name: 'Right Arete', grade: '5.9', left_right_index: 3 },
];
const AREAS = [
  { uuid: 'a-own', name: 'Pine Wall', reason: 'photo', distance_m: null, climbs: [
    { uuid: 'c-nulled', name: 'No Order', grade: '5.5', left_right_index: null },
    { uuid: 'c-far', name: 'Far Right', grade: '5.10a', left_right_index: 9 },
  ] },
  { uuid: 'a-near', name: 'Oak Wall', reason: 'nearby', distance_m: 40, climbs: [
    { uuid: 'c-oak', name: 'Oak Crack', grade: '5.4', left_right_index: 1 },
  ] },
];

async function fakeServer(page, { saved = {}, tagged = TAGGED, areas = AREAS } = {}) {
  const s = { saved: { ...saved }, version: {}, puts: [] };
  for (const id of Object.keys(s.saved)) s.version[id] = 1;
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') {
      return json(['p1', 'p2'].map((id) => ({
        id, rel: `${id}.jpg`, area: null, name: id === 'p1' ? 'Pine Wall' : 'Oak Wall',
        status: s.saved[id] ? 'ok' : 'none', lines: s.saved[id] ? s.saved[id].length : 0,
      })));
    }
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const mm = /^\/api\/photos\/(p\d)\/(\w+)$/.exec(p);
    if (!mm) return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
    const [, id, what] = mm;
    const v = () => (s.saved[id] ? `v${s.version[id]}` : null);
    if (what === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (what === 'climbs') return json({ tagged, areas, area_name: 'Pine Wall' });
    if (what === 'origins') return json([]);
    if (what === 'history') return json({ versions: [], more: false });
    if (what === 'annotation' && m === 'GET') {
      return json({ sidecar: sidecar(id, s.saved[id] || []), saved: !!s.saved[id], issues: [], version: v() });
    }
    if (what === 'annotation' && m === 'PUT') {
      const body = JSON.parse(req.postData());
      s.puts.push({ id, lines: body.lines });
      s.saved[id] = body.lines;
      s.version[id] = (s.version[id] || 0) + 1;
      return json({ saved: true, issues: [], sidecar: sidecar(id, body.lines), version: v() });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser, opts = {}, ctxOpts = { viewport: { width: 1440, height: 900 } }) {
  const ctx = await browser.newContext({ deviceScaleFactor: 1, ...ctxOpts });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.dismiss());
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('img').naturalWidth > 0);
  return { ctx, page, server, errors };
}

/** Clicks `pts` (fractions of the photo) on the stage. */
async function tapPhoto(page, pts) {
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of pts) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
}

async function draw(page, name, pts) {
  await page.click(`#tagged li:has-text("${name}"), #areas li:has-text("${name}")`);
  await tapPhoto(page, pts);
  await page.click('#tool-done');
}

const offered = async (page) => ((await page.isVisible('#next-bar')) ? page.textContent('#next-name') : null);
/**
 * Waits up to 3 s for the offer to be `want` (null: none), then checks it. The
 * desk redraws the offer just after each tap or key, so reading it at once
 * raced the redraw on a busy machine.
 */
async function expectOffered(page, want, message) {
  const deadline = Date.now() + 3000;
  let got = await offered(page);
  while (got !== want && Date.now() < deadline) {
    await page.waitForTimeout(25);
    got = await offered(page);
  }
  assert.equal(got, want, message);
}
const hintText = (page) => page.textContent('#hint');
const drawnNames = (page) => page.evaluate(() => cur.sidecar.lines.map((l) => [l.climb_name, l.points.length]));

const tests = {
  async 'after Done the next climb with no line is offered, left to right, and the next tap starts it'(browser) {
    const { ctx, page, errors } = await open(browser);
    await expectOffered(page, null, 'nothing is offered before a line is drawn');
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await expectOffered(page, 'Middle Way');
    assert.match(await hintText(page), /Next: Middle Way\. Tap its start, or Skip \(N\)\./);
    await tapPhoto(page, [[0.3, 0.9], [0.32, 0.3]]);
    await expectOffered(page, null, 'the bar goes while the line is drawn');
    assert.equal(await page.isVisible('#tools'), true);
    await page.click('#tool-done');
    await expectOffered(page, 'Right Arete');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2], ['Middle Way', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'unknown order (999999 or none) comes last; the photo formation follows the tags; nearby ones are not walked'(browser) {
    const { ctx, page, errors } = await open(browser);
    const order = await page.evaluate(() => walkOrder().map((c) => c.name));
    assert.deepEqual(order, ['Left Crack', 'Middle Way', 'Right Arete', 'Who Knows', 'Far Right', 'No Order']);
    await draw(page, 'Right Arete', [[0.6, 0.9], [0.62, 0.3]]);
    await expectOffered(page, 'Who Knows');
    await page.keyboard.press('n');
    await expectOffered(page, 'Far Right');
    await page.keyboard.press('n');
    await expectOffered(page, 'No Order');
    await page.keyboard.press('n');
    await expectOffered(page, 'Left Crack', 'it wraps round to the left end');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Skip offers the one after; skipped climbs are not offered again'(browser) {
    const { ctx, page, errors } = await open(browser, {
      tagged: TAGGED.slice(0, 3), areas: [],
    });
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await expectOffered(page, 'Middle Way');
    await page.click('#next-skip');
    await expectOffered(page, 'Who Knows');
    await page.click('#next-skip');
    await expectOffered(page, null);
    assert.match(await hintText(page), /No more climbs without a line here \(2 skipped\)\./);
    // Skipping draws nothing and changes nothing.
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'when every climb has a line the walk says so and stops'(browser) {
    const { ctx, page, errors } = await open(browser, { tagged: TAGGED.slice(0, 2), areas: [] });
    await draw(page, 'Middle Way', [[0.3, 0.9], [0.32, 0.3]]);
    await expectOffered(page, 'Who Knows');
    await tapPhoto(page, [[0.5, 0.9], [0.52, 0.3]]);
    await page.click('#tool-done');
    await expectOffered(page, null);
    assert.equal(await hintText(page), 'Every climb on this photo has a line.');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Stop and Esc end the walk; a tap after that adds nothing'(browser) {
    const { ctx, page, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await page.click('#next-stop');
    await expectOffered(page, null);
    await tapPhoto(page, [[0.5, 0.5]]);
    assert.equal(await hintText(page), 'Pick a climb in the list first.');
    assert.equal(await page.evaluate(() => cur.sidecar.lines.length), 1);
    // Esc: the same.
    await page.keyboard.press('n');
    await expectOffered(page, 'Middle Way');
    await page.keyboard.press('Escape');
    await expectOffered(page, null);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Done on a climb picked but not drawn offers nothing'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('#tagged li:has-text("Left Crack")');
    await page.click('#tool-done');
    await expectOffered(page, null);
    await page.click('#tagged li:has-text("Middle Way")');
    await tapPhoto(page, [[0.3, 0.9]]);
    await page.keyboard.press('Enter');
    await expectOffered(page, null, 'one point is not a drawn line');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'with a climb offered, a tap on another line\'s start begins the new line there instead of selecting the other'(browser) {
    const { ctx, page, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.32, 0.3]]);
    await expectOffered(page, 'Middle Way');
    await tapPhoto(page, [[0.301, 0.901]]);
    const r = await page.evaluate(() => ({ sel: sel.line, lines: cur.sidecar.lines.map((l) => [l.climb_name, l.points]) }));
    assert.equal(r.sel, 1);
    assert.deepEqual(r.lines[1], ['Middle Way', [[0.3, 0.9]]], 'snapped onto the shared start');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a climb already picked with no points is reused, not added twice'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('#tagged li:has-text("Middle Way")');
    await page.click('#tagged li:has-text("Left Crack")');
    await tapPhoto(page, [[0.1, 0.9], [0.12, 0.3]]);
    await page.click('#tool-done');
    await expectOffered(page, 'Middle Way');
    await tapPhoto(page, [[0.3, 0.9]]);
    assert.deepEqual(await drawnNames(page), [['Middle Way', 1], ['Left Crack', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Undo takes back the first tap of an offered climb in one step'(browser) {
    const { ctx, page, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await tapPhoto(page, [[0.3, 0.9]]);
    assert.equal(await page.evaluate(() => cur.sidecar.lines.length), 2);
    await page.click('#undo');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'opening another photo or picking a climb drops the offer'(browser) {
    const { ctx, page, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await expectOffered(page, 'Middle Way');
    await page.click('#tagged li:has-text("Right Arete")');
    await expectOffered(page, null);
    await page.click('#tool-done');
    await page.keyboard.press('n');
    await expectOffered(page, 'Middle Way');
    await page.click('nav#photos .photo:has-text("Oak Wall")');
    await page.waitForFunction(() => cur && cur.id === 'p2');
    await expectOffered(page, null);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the walk skips climbs saved earlier and the drawn lines save under the right names'(browser) {
    const { ctx, page, server, errors } = await open(browser, { saved: { p1: [line('c-left', 'Left Crack', 0.1), line('c-mid', 'Middle Way', 0.3)] } });
    await page.click('#walk');
    await expectOffered(page, 'Right Arete');
    await tapPhoto(page, [[0.6, 0.9], [0.62, 0.3]]);
    await page.keyboard.press('Enter');
    await expectOffered(page, 'Who Knows');
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    assert.deepEqual(server.puts[0].lines.map((l) => l.climb_name), ['Left Crack', 'Middle Way', 'Right Arete']);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'on a phone, by touch: the side button starts the walk, a tap draws, Done offers the next'(browser) {
    const { ctx, page, errors } = await open(browser, {}, { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
    await page.tap('#walk');
    await expectOffered(page, 'Left Crack');
    const bar = await page.locator('#next-bar').boundingBox();
    const stage = await page.locator('#stage').boundingBox();
    assert.ok(bar.y >= stage.y && bar.y + bar.height <= stage.y + stage.height, 'the offer sits over the photo');
    const skip = await page.locator('#next-skip').boundingBox();
    assert.ok(skip.height >= 40, `Skip is big enough for a finger (${skip.height}px)`);
    const box = await page.locator('#img').boundingBox();
    for (const [u, v] of [[0.1, 0.9], [0.12, 0.3]]) await page.touchscreen.tap(box.x + u * box.width, box.y + v * box.height);
    await page.tap('#tool-done');
    await expectOffered(page, 'Middle Way');
    await page.tap('#next-skip');
    await expectOffered(page, 'Right Arete');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a photo with no climbs listed offers nothing and says nothing'(browser) {
    const { ctx, page, errors } = await open(browser, { tagged: [], areas: [] });
    await page.click('#walk');
    await expectOffered(page, null);
    assert.equal(await hintText(page), '');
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
