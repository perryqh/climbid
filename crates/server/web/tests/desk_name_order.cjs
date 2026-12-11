// Browser tests for naming lines by order on the desk (issue 82): draw several
// lines without picking climbs, then Name by order pairs them, left to right by
// where they start, with the climbs left to right by OpenBeta's
// left_right_index; Shift moves the pairing by one. Unnamed lines are desk-only:
// kept in drafts, never sent to the server. The server is faked with Playwright
// routes, so this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_name_order.cjs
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
      s.puts.push({ id, lines: body.lines, methods: JSON.parse(req.headers()['x-line-methods'] || 'null') });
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
const hintText = (page) => page.textContent('#hint');
const drawnNames = (page) => page.evaluate(() => cur.sidecar.lines.map((l) => [l.climb_name, l.points.length]));


async function newUnnamed(page, pts) {
  await page.click('#unnamed-new');
  await tapPhoto(page, pts);
  await page.click('#tool-done');
}

const pairs = (page) => page.$$eval('#order-pairs li', (ls) => ls.map((l) => l.textContent.replace(/\s+/g, ' ').trim()));
const previews = (page) => page.$$eval('#overlay text.order-preview', (ts) => ts.map((t) => t.textContent));
const status = (page) => page.textContent('#save-status');
const states = (page) => page.$$eval('#lines > li', (ls) => ls.map((l) => [l.children[1].textContent.trim(), l.querySelector('.state')?.textContent]));

const tests = {
  async 'lines drawn unnamed are named by where they start, left to right, and saved under those names'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    // Drawn middle, right, left: the order drawn doesn't matter, the start does.
    await newUnnamed(page, [[0.5, 0.9], [0.52, 0.3]]);
    assert.match(await page.textContent('#next-name'), /a new line, named later/, 'Done offers another unnamed line');
    assert.equal(await page.isVisible('#next-skip'), false);
    await tapPhoto(page, [[0.8, 0.9], [0.82, 0.3]]);
    await page.click('#tool-done');
    await tapPhoto(page, [[0.2, 0.9], [0.22, 0.3]]);
    await page.click('#tool-done');
    assert.deepEqual(await drawnNames(page), [['Unnamed 1', 2], ['Unnamed 2', 2], ['Unnamed 3', 2]]);
    assert.equal(await page.textContent('#next-order'), 'Name by order (3)');
    await page.click('#next-order');
    assert.equal(await page.isVisible('#order'), true);
    assert.equal(await page.inputValue('#order-source'), 'tagged');
    assert.deepEqual(await pairs(page), [
      '1st from left (line 3) → Left Crack 5.6',
      '2nd from left (line 1) → Middle Way 5.8',
      '3rd from left (line 2) → Right Arete 5.9',
    ]);
    assert.deepEqual((await previews(page)).sort(), ['Left Crack', 'Middle Way', 'Right Arete']);
    assert.equal(await page.textContent('#order-apply'), 'Name 3 lines');
    await page.click('#order-apply');
    assert.equal(await page.isVisible('#order'), false);
    assert.deepEqual(await previews(page), []);
    assert.deepEqual(await drawnNames(page), [['Middle Way', 2], ['Right Arete', 2], ['Left Crack', 2]]);
    assert.match(await hintText(page), /^Named 3 lines\. Save to keep them\.$/);
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    assert.deepEqual(server.puts[0].lines.map((l) => [l.climb_uuid, l.climb_name]),
      [['c-mid', 'Middle Way'], ['c-right', 'Right Arete'], ['c-left', 'Left Crack']]);
    assert.deepEqual(server.puts[0].methods, { 'c-mid': 'named_by_order', 'c-right': 'named_by_order', 'c-left': 'named_by_order' },
      'the server is told these were named by order');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Shift moves every pairing by one; lines past the end stay unnamed'(browser) {
    const { ctx, page, errors } = await open(browser);
    await newUnnamed(page, [[0.2, 0.9], [0.22, 0.3]]);
    await tapPhoto(page, [[0.6, 0.9], [0.62, 0.3]]);
    await page.click('#tool-done');
    await page.click('#name-order');
    assert.deepEqual(await pairs(page), ['1st from left (line 1) → Left Crack 5.6', '2nd from left (line 2) → Middle Way 5.8']);
    // Shift left: the first line has no climb to its left, so it stays unnamed; no further.
    await page.click('#order-left');
    assert.deepEqual(await pairs(page), ['1st from left (line 1) → stays unnamed', '2nd from left (line 2) → Left Crack 5.6']);
    assert.equal(await page.isEnabled('#order-left'), false);
    await page.click('#order-right');
    await page.click('#order-right');
    assert.deepEqual(await pairs(page), ['1st from left (line 1) → Middle Way 5.8', '2nd from left (line 2) → Right Arete 5.9']);
    await page.click('#order-right');
    await page.click('#order-right');
    // Tagged left to right: Left Crack, Middle Way, Right Arete, Who Knows (999999 last).
    assert.deepEqual(await pairs(page), ['1st from left (line 1) → Who Knows 5.7', '2nd from left (line 2) → stays unnamed']);
    assert.equal(await page.isEnabled('#order-right'), false, 'no shift past the last climb');
    assert.equal(await page.textContent('#order-apply'), 'Name 1 line');
    await page.click('#order-apply');
    assert.deepEqual(await drawnNames(page), [['Who Knows', 2], ['Unnamed 2', 2]]);
    assert.match(await hintText(page), /Named 1 line\. 1 still unnamed\. Save to keep them\./);
    // One line left: no shifting it off the left end.
    await page.click('#name-order');
    assert.deepEqual(await pairs(page), ['1st from left (line 2) → Left Crack 5.6']);
    assert.equal(await page.isEnabled('#order-left'), false);
    await page.click('#order-cancel');
    assert.equal(await page.isVisible('#order'), false);
    assert.deepEqual(await drawnNames(page), [['Who Knows', 2], ['Unnamed 2', 2]], 'Cancel changes nothing');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'names can come from a formation; climbs already drawn are left out'(browser) {
    const { ctx, page, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.05, 0.9], [0.07, 0.3]]);
    await page.click('#next-stop');
    await newUnnamed(page, [[0.4, 0.9], [0.42, 0.3]]);
    await page.click('#name-order');
    assert.deepEqual(await page.$$eval('#order-source option', (os) => os.map((o) => o.textContent)),
      ['Tagged on this photo (3)', 'Pine Wall (2)', 'Oak Wall (1)']);
    assert.deepEqual(await pairs(page), ['1st from left (line 2) → Middle Way 5.8']);
    await page.selectOption('#order-source', 'a-own');
    // Pine Wall left to right: Far Right (9), then No Order (unknown).
    assert.deepEqual(await pairs(page), ['1st from left (line 2) → Far Right 5.10a']);
    await page.selectOption('#order-source', 'a-near');
    await page.click('#order-apply');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2], ['Oak Crack', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the first source with a climb for every line is chosen'(browser) {
    const { ctx, page, errors } = await open(browser, { tagged: TAGGED.slice(0, 1) });
    await newUnnamed(page, [[0.2, 0.9], [0.22, 0.3]]);
    await tapPhoto(page, [[0.6, 0.9], [0.62, 0.3]]);
    await page.click('#tool-done');
    await page.click('#name-order');
    assert.equal(await page.inputValue('#order-source'), 'a-own', 'one tagged climb is too few for two lines');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'unnamed lines are never sent: Save holds them back and says why'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await newUnnamed(page, [[0.2, 0.9], [0.22, 0.3]]);
    await page.click('#save');
    await page.waitForFunction(() => /Not saved yet/.test(document.getElementById('save-status').textContent));
    assert.equal(server.puts.length, 0, 'nothing else to save, so nothing is sent');
    assert.match(await status(page), /Not saved yet: 1 unnamed line \(name them with Name by order\)\./);
    assert.deepEqual(await states(page), [['Unnamed 1', 'not saved: needs a name']]);
    await page.click('#next-stop');
    await draw(page, 'Middle Way', [[0.5, 0.9], [0.52, 0.3]]);
    await newUnnamed(page, [[0.7, 0.9], [0.72, 0.3]]);
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    assert.equal(server.puts.length, 1);
    assert.deepEqual(server.puts[0].lines.map((l) => l.climb_uuid), ['c-mid']);
    assert.ok(server.puts.every((p) => p.lines.every((l) => !l.climb_uuid.startsWith('unnamed:'))));
    assert.match(await status(page), /Not saved yet: 2 unnamed lines/);
    assert.deepEqual(await drawnNames(page), [['Middle Way', 2], ['Unnamed 1', 2], ['Unnamed 2', 2]], 'they stay on screen');
    assert.equal(await page.isVisible('#dirty'), true);
    // The suggest page (same script) sends only named lines as edited too.
    assert.deepEqual(await page.evaluate(() => editedClimbs()), ['c-mid']);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a one-point unnamed start is held back too, though named starts now save'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('#unnamed-new');
    await tapPhoto(page, [[0.3, 0.9]]);
    await page.keyboard.press('Enter');
    await page.click('#tagged li:has-text("Middle Way")');
    await tapPhoto(page, [[0.6, 0.9]]);
    await page.keyboard.press('Enter');
    await page.click('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    assert.deepEqual(server.puts[0].lines.map((l) => [l.climb_uuid, l.points.length]), [['c-mid', 1]]);
    assert.match(await status(page), /Not saved yet: 1 unnamed line/);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'unnamed lines are kept on the device across a reload, and Save all leaves them out'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await newUnnamed(page, [[0.5, 0.9], [0.52, 0.3]]);
    await page.click('nav#photos .photo:has-text("Oak Wall")');
    await page.waitForFunction(() => cur && cur.id === 'p2');
    await page.reload();
    await page.waitForFunction(() => cur && document.getElementById('img').naturalWidth > 0);
    await page.click('nav#photos .photo:has-text("Pine Wall")');
    await page.waitForFunction(() => cur && cur.id === 'p1' && cur.sidecar.lines.length === 2);
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2], ['Unnamed 1', 2]]);
    await page.click('nav#photos .photo:has-text("Oak Wall")');
    await page.waitForFunction(() => cur && cur.id === 'p2');
    await page.click('#save-all');
    await page.waitForFunction(() => /Saved 1\./.test(document.getElementById('save-status').textContent));
    assert.match(await status(page), /Not saved: Pine Wall \(1 unnamed line \(name them with Name by order\)\)/);
    assert.deepEqual(server.puts.map((p) => p.lines.map((l) => l.climb_uuid)), [['c-left']]);
    const draft = await page.evaluate(() => JSON.parse(localStorage.getItem('desk-draft:p1')));
    assert.deepEqual(draft.sidecar.lines.map((l) => l.climb_uuid), ['c-left', 'unnamed:1'], 'the unnamed line stays in the draft');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'with an unnamed line selected, picking a climb names it; a climb with a line already is refused'(browser) {
    const { ctx, page, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.1, 0.9], [0.12, 0.3]]);
    await newUnnamed(page, [[0.5, 0.9], [0.52, 0.3]]);
    await page.click('#next-stop');
    await page.click('#lines > li:has-text("Unnamed 1")');
    await page.click('#tagged li:has-text("Left Crack")');
    assert.equal(await hintText(page), 'Left Crack already has a line on this photo.');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2], ['Unnamed 1', 2]]);
    await page.click('#tagged li:has-text("Right Arete")');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2], ['Right Arete', 2]]);
    assert.equal(await page.evaluate(() => lineMethods.get('p1')?.get('c-right') || null), null, 'picked by hand, not by order');
    assert.equal(await page.isVisible('#name-order'), false, 'no unnamed lines left');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Undo takes back a whole Name by order in one step'(browser) {
    const { ctx, page, errors } = await open(browser);
    await newUnnamed(page, [[0.2, 0.9], [0.22, 0.3]]);
    await tapPhoto(page, [[0.6, 0.9], [0.62, 0.3]]);
    await page.click('#tool-done');
    await page.keyboard.press('o');
    await page.click('#order-apply');
    assert.deepEqual(await drawnNames(page), [['Left Crack', 2], ['Middle Way', 2]]);
    await page.click('#undo');
    assert.deepEqual(await drawnNames(page), [['Unnamed 1', 2], ['Unnamed 2', 2]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'refusals: nothing to name, no climbs listed, and a line with no start'(browser) {
    const { ctx, page, errors } = await open(browser, { tagged: [], areas: [] });
    assert.equal(await page.isVisible('#name-order'), false);
    await page.keyboard.press('o');
    assert.match(await hintText(page), /^Draw some lines first/);
    assert.equal(await page.isVisible('#order'), false);
    // U then Done with no taps: no line at all.
    await page.keyboard.press('u');
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => cur.sidecar.lines.length), 0);
    await newUnnamed(page, [[0.2, 0.9], [0.22, 0.3]]);
    await page.keyboard.press('o');
    assert.equal(await hintText(page), 'No climbs listed for this photo to name the lines from.');
    assert.equal(await page.isVisible('#order'), false);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'ids stay unique after a line is named or deleted'(browser) {
    const { ctx, page, errors } = await open(browser);
    await newUnnamed(page, [[0.2, 0.9], [0.22, 0.3]]);
    await tapPhoto(page, [[0.4, 0.9], [0.42, 0.3]]);
    await page.click('#tool-done');
    await page.click('#next-stop');
    await page.click('#lines > li:has-text("Unnamed 1")');
    await page.click('#delete-line');
    await newUnnamed(page, [[0.6, 0.9], [0.62, 0.3]]);
    assert.deepEqual(await page.evaluate(() => cur.sidecar.lines.map((l) => l.climb_uuid)), ['unnamed:2', 'unnamed:3']);
    assert.equal(await page.evaluate(() => [0, 1, 2, 3, 10, 11, 12, 20, 21, 22, 100, 110].map(ORDINAL).join(' ')),
      '1st 2nd 3rd 4th 11th 12th 13th 21st 22nd 23rd 101st 111th');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'on a phone, by touch: draw unnamed lines, name them by order from the bar over the photo'(browser) {
    const { ctx, page, server, errors } = await open(browser, {}, { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
    await page.tap('#unnamed-new');
    const box = await page.locator('#img').boundingBox();
    const tap = async (u, v) => page.touchscreen.tap(box.x + u * box.width, box.y + v * box.height);
    await tap(0.7, 0.9); await tap(0.72, 0.3);
    await page.tap('#tool-done');
    await tap(0.3, 0.9); await tap(0.32, 0.3);
    await page.tap('#tool-done');
    const btn = await page.locator('#next-order').boundingBox();
    assert.ok(btn.height >= 40, `Name by order is big enough for a finger (${btn.height}px)`);
    await page.tap('#next-order');
    assert.deepEqual(await pairs(page), ['1st from left (line 2) → Left Crack 5.6', '2nd from left (line 1) → Middle Way 5.8']);
    await page.tap('#order-apply');
    await page.tap('#save');
    await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
    assert.deepEqual(server.puts[0].lines.map((l) => l.climb_name), ['Middle Way', 'Left Crack']);
    assert.deepEqual(errors, []);
    await ctx.close();
  },
};

(async () => {
  const browser = await chromium.launch();
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    if (process.env.ONLY && !name.includes(process.env.ONLY)) continue;
    try {
      await fn(browser);
      console.log(`ok   ${name}`);
    } catch (e) {
      failed++;
      console.log(`FAIL ${name}\n     ${e.stack.split('\n').slice(0, process.env.ONLY ? 12 : 3).join('\n     ')}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
