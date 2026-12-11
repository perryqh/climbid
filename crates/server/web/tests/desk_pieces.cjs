// Browser tests for rock pieces on the desk: the photo's pieces from the nightly
// model, tapped to flip rock / not rock, then made into the rock mask in the
// browser by the route-line module (the checked-in lines.wasm, issue 183). The
// server is faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_pieces.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const zlib = require('node:zlib');
const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const APP = path.join(WEB, 'app');
const W = 1200, H = 800;

/** A plain grey PNG of w x h, so the browser has a real image to lay out. */
function png(w, h) {
  const crcTable = Array.from({ length: 256 }, (_, n) => {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    return c >>> 0;
  });
  const crc = (buf) => {
    let c = 0xffffffff;
    for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type, data) => {
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type), data]);
    const c = Buffer.alloc(4); c.writeUInt32BE(crc(td));
    return Buffer.concat([len, td, c]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; ihdr[9] = 0;
  const row = Buffer.concat([Buffer.from([0]), Buffer.alloc(w, 0x80)]);
  const raw = Buffer.concat(Array.from({ length: h }, () => row));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

const IMAGE = png(W, H);
const CLIMB = { uuid: 'c1', name: 'Pine Crack', grade: '5.7' };
const rect = (x0, y0, x1, y1) => [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
// Sky across the top (not rock), the wall below (rock), and a small tree
// inside the wall (not rock), drawn as its own piece on top.
const PIECES = [
  { rings: [rect(0, 0, 1, 0.3)], rock: false },
  { rings: [rect(0, 0.3, 1, 1), rect(0.6, 0.5, 0.8, 0.8)], rock: true },
  { rings: [rect(0.6, 0.5, 0.8, 0.8)], rock: false },
];

/** Whether `p` is inside polygon `poly` (even-odd). */
function inside(poly, [u, v]) {
  let c = false;
  for (let k = 0, j = poly.length - 1; k < poly.length; j = k++) {
    const a = poly[k], b = poly[j];
    if ((a[1] > v) !== (b[1] > v) && u < a[0] + (v - a[1]) / (b[1] - a[1]) * (b[0] - a[0])) c = !c;
  }
  return c;
}

/**
 * Serves the desk and the route-line module, and fakes the desk's API.
 * `opts.pieces` (per photo id, or null for none); `opts.noModule` answers the
 * module with a 404. Returns what was sent.
 */
async function fakeServer(page, opts = {}) {
  const sent = { masks: [], puts: [] };
  const pieces = opts.pieces || { p1: PIECES, p2: null };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (p === '/' || p === '/index.html') return route.fulfill({ contentType: 'text/html', body: fs.readFileSync(path.join(WEB, 'index.html')) });
    if (deskScript(p)) return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(WEB, deskScript(p))) });
    if (p.endsWith('/desk.css')) return route.fulfill({ contentType: 'text/css', body: fs.readFileSync(path.join(WEB, 'desk.css')) });
    const mod = { '/lines.js': ['lines.js', 'text/javascript'], '/lines-glue.js': ['lines-glue.js', 'text/javascript'], '/lines.wasm': ['lines.wasm', 'application/wasm'] }[p];
    if (mod) {
      if (opts.noModule && p !== '/lines.js') return route.fulfill({ status: 404, body: 'gone' });
      return route.fulfill({ contentType: mod[1], body: fs.readFileSync(path.join(APP, mod[0])) });
    }
    if (p === '/api/trash') return json([]);
    if (p === '/api/photos') {
      return json(['p1', 'p2'].map((id, i) => ({ id, rel: `${id}.jpg`, area: { name: 'Pine Wall' }, status: 'none', lines: 0, captured_at: `2026-12-0${2 + i}T16:19:23Z` })));
    }
    const m = p.match(/^\/api\/photos\/(p\d)\/(.*)$/);
    if (!m) return route.fulfill({ status: 404, body: 'not faked: ' + p });
    const [, id, rest] = m;
    if (rest === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (rest === 'climbs') return json({ tagged: [CLIMB], areas: [], area_name: 'Pine Wall' });
    if (rest === 'origins') return json([]);
    if (rest === 'annotation' && req.method() === 'GET') {
      return json({ sidecar: { photo: { id, width: W, height: H, role: 'reference' }, lines: [] }, saved: false, issues: [] });
    }
    if (rest === 'annotation' && req.method() === 'PUT') {
      const sidecar = JSON.parse(req.postData());
      sent.puts.push(sidecar);
      return json({ saved: true, sidecar, issues: [], version: 'v' + sent.puts.length });
    }
    if (rest === 'pieces') {
      return pieces[id] ? json({ model: 'm1', made_at: '2026-12-09T08:20:00Z', width: 1024, height: 683, pieces: pieces[id] })
        : json({ error: 'none' }, 404);
    }
    if (rest === 'pieces/mask') sent.masks.push(req.postData());
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return sent;
}

async function open(browser, opts = {}, ctxOpts = {}) {
  const ctx = await browser.newContext({ viewport: { width: 1400, height: 800 }, deviceScaleFactor: 1, ...ctxOpts });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const sent = await fakeServer(page, opts);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.getElementById('img').complete && document.getElementById('img').naturalWidth > 0);
  await page.waitForTimeout(150);
  return { ctx, page, sent, errors };
}

/** Screen point of photo fraction (u, v). */
async function at(page, u, v) {
  const b = await page.locator('#img').boundingBox();
  return [b.x + u * b.width, b.y + v * b.height];
}

/** Clicks the second photo in the list (wide enough that the list is not a drawer). */
async function openSecond(page) {
  await page.locator('nav#photos .photo').nth(1).click();
}

const flags = (page) => page.evaluate(() => pieces && pieces.flags);
const count = (page) => page.textContent('#pieces-count');

async function waitFor(page, fn, what) {
  for (let i = 0; i < 60; i++) {
    if (await fn()) return;
    await page.waitForTimeout(50);
  }
  assert.fail(`timed out waiting for ${what}`);
}

const tests = {
  async 'a photo with pieces offers Pick rock pieces; one without does not'(browser) {
    const { ctx, page, errors } = await open(browser, { pieces: { p1: PIECES, p2: null } });
    // The first photo in the list (p1) opens first.
    await waitFor(page, () => page.isVisible('#pieces-mode'), 'the button on p1');
    await openSecond(page);
    await waitFor(page, async () => !(await page.isVisible('#pieces-mode')), 'no button on p2');
    assert.equal(await page.evaluate(() => pieces), null);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'taps flip pieces, the smallest under the tap wins, and Use sets the mask as one undo step'(browser) {
    const { ctx, page, sent, errors } = await open(browser, { pieces: { p1: PIECES, p2: PIECES } });
    await waitFor(page, () => page.isVisible('#pieces-mode'), 'the button');
    await page.click('#pieces-mode');
    assert.ok(await page.isVisible('#pieces-bar'));
    assert.equal(await count(page), '1 of 3 pieces are rock');
    assert.equal(await page.locator('#overlay path[data-piece]').count(), 3, 'every piece is drawn');
    assert.equal(await page.textContent('#mode'), 'Rock pieces');

    await page.mouse.click(...await at(page, 0.5, 0.15));        // sky -> rock
    assert.deepEqual(await flags(page), [true, true, false]);
    await page.mouse.click(...await at(page, 0.7, 0.65));        // the tree, not the wall around it
    assert.deepEqual(await flags(page), [true, true, true]);
    await page.mouse.click(...await at(page, 0.5, 0.15));        // sky back
    assert.deepEqual(await flags(page), [false, true, true]);
    assert.equal(await count(page), '2 of 3 pieces are rock');
    assert.equal(await page.locator('#overlay path[data-rock="1"]').count(), 2);

    // The outline Use would set follows the taps: the wall with the tree in it.
    const preview = await page.evaluate(() => pieces.preview.rock_mask);
    assert.ok(inside(preview, [0.5, 0.6]) && inside(preview, [0.7, 0.65]) && !inside(preview, [0.5, 0.15]), JSON.stringify(preview));
    assert.equal(await page.locator('#overlay polygon.pieces-preview').count(), 1);

    const depth = await page.evaluate(() => undoStack.length);
    await page.click('#pieces-use');
    await waitFor(page, async () => !(await page.isVisible('#pieces-bar')), 'piece mode to end');
    assert.deepEqual(sent.masks, [], 'the mask is made here, with no round trip');
    const mask = await page.evaluate(() => cur.sidecar.rock_mask);
    assert.deepEqual(mask, preview);
    assert.ok(mask.length >= 4 && mask.length <= 80, JSON.stringify(mask));
    assert.ok(mask.every(([u, v]) => u >= 0 && u <= 1 && v >= 0 && v <= 1));
    assert.equal(await page.evaluate(() => undoStack.length), depth + 1);
    assert.match(await page.textContent('#hint'), /Rock mask set/);
    assert.equal(await page.evaluate(() => cur.sidecar.lines.length), 0, 'taps drew no line');

    await page.click('#save');
    await waitFor(page, async () => sent.puts.length === 1, 'the save');
    assert.deepEqual(sent.puts[0].rock_mask, mask);
    await page.click('#undo');
    assert.equal(await page.evaluate(() => cur.sidecar.rock_mask), undefined, 'undo takes the mask off');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Esc and Cancel leave the mask as it was'(browser) {
    const { ctx, page, sent, errors } = await open(browser);
    await waitFor(page, () => page.isVisible('#pieces-mode'), 'the button');
    for (const leave of ['Escape', '#pieces-cancel']) {
      await page.click('#pieces-mode');
      await page.mouse.click(...await at(page, 0.5, 0.15));
      if (leave === 'Escape') { await page.focus('#stage'); await page.keyboard.press('Escape'); } else await page.click(leave);
      assert.ok(!(await page.isVisible('#pieces-bar')), `${leave} leaves`);
      assert.equal(await page.locator('#overlay path[data-piece]').count(), 0, 'pieces are no longer drawn');
    }
    assert.equal(await page.evaluate(() => cur.sidecar.rock_mask), undefined);
    assert.equal(sent.masks.length, 0);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'no rock picked, or rock in pieces apart, says so'(browser) {
    // Nothing flagged rock; then two rock pieces far apart (62% / 38% of the rock).
    const none = PIECES.map((p) => ({ ...p, rock: false }));
    const apart = [
      { rings: [rect(0.05, 0.1, 0.45, 0.72)], rock: true },
      { rings: [rect(0.7, 0.1, 0.95, 0.71)], rock: true },
    ];
    for (const [list, want, changed] of [
      [none, /Couldn't make the mask: pick at least one rock piece/, false],
      [apart, /biggest group of rock pieces \(6\d% of what you picked\)/, true],
    ]) {
      const { ctx, page, errors } = await open(browser, { pieces: { p1: list, p2: null } });
      await waitFor(page, () => page.isVisible('#pieces-mode'), 'the button');
      await page.click('#pieces-mode');
      await page.click('#pieces-use');
      await waitFor(page, async () => want.test(await page.textContent('#hint')), String(want));
      assert.equal(!!(await page.evaluate(() => cur.sidecar.rock_mask)), changed);
      assert.equal(await page.isVisible('#pieces-bar'), !changed, 'stays in piece mode after a failure');
      assert.deepEqual(errors, []);
      await ctx.close();
    }
  },

  async 'M leaves piece mode for hand tracing, and a selected line gets no points'(browser) {
    const { ctx, page, errors } = await open(browser);
    await waitFor(page, () => page.isVisible('#pieces-mode'), 'the button');
    await page.click('#tagged li');
    await page.click('#pieces-mode');
    assert.equal(await page.evaluate(() => sel.line), -1, 'no line is selected in piece mode');
    await page.mouse.click(...await at(page, 0.3, 0.6));
    assert.equal(await page.evaluate(() => cur.sidecar.lines[0].points.length), 0);
    await page.focus('#stage');
    await page.keyboard.press('m');
    assert.ok(!(await page.isVisible('#pieces-bar')));
    assert.equal(await page.evaluate(() => maskMode), true);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a finger tap flips a piece and a finger drag pans without flipping'(browser) {
    const { ctx, page, errors } = await open(browser, {}, { viewport: { width: 800, height: 1280 }, hasTouch: true, isMobile: true });
    await waitFor(page, () => page.evaluate(() => !!pieces), 'pieces');
    await page.evaluate(() => enterPieces());
    const cdp = await page.context().newCDPSession(page);
    const touch = (type, pts) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: pts.map(([x, y], id) => ({ x, y, id })) });
    const [x, y] = await at(page, 0.5, 0.15);
    await touch('touchStart', [[x, y]]); await touch('touchEnd', []);
    await waitFor(page, async () => (await flags(page))[0] === true, 'the tap to flip');
    await page.waitForTimeout(300);
    await touch('touchStart', [[x, y + 200]]);
    for (let i = 1; i <= 6; i++) await touch('touchMove', [[x + i * 20, y + 200]]);
    await touch('touchEnd', []);
    assert.deepEqual(await flags(page), [true, true, false], 'the drag flipped nothing');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'without the route-line module there is no piece mode, and nothing breaks'(browser) {
    const { ctx, page, sent, errors } = await open(browser, { noModule: true });
    await page.waitForTimeout(500);
    assert.ok(!(await page.isVisible('#pieces-mode')), 'no button');
    assert.equal(await page.evaluate(() => pieces), null);
    assert.equal(sent.masks.length, 0);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'opening another photo drops the pieces and piece mode'(browser) {
    const { ctx, page, errors } = await open(browser, { pieces: { p1: PIECES, p2: PIECES.slice(0, 2) } });
    await waitFor(page, () => page.isVisible('#pieces-mode'), 'the button');
    await page.click('#pieces-mode');
    await openSecond(page);
    await waitFor(page, async () => (await page.evaluate(() => pieces && pieces.list.length)) === 2, "p2's pieces");
    assert.ok(!(await page.isVisible('#pieces-bar')), 'piece mode ended');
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
