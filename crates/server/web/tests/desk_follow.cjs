// Browser tests for Follow rock on the desk: each new segment is traced along
// the rock, in the browser by the route-line module in a worker when it loads
// (issue 165), else by the server's trace route, and its bends come in as their
// own undo step. The server is faked with Playwright routes, so this needs only
// crates/server/web.
//
//   node crates/server/web/tests/desk_follow.cjs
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
const W = 1200, H = 800;

/** A grey PNG of w x h (plain unless `shade(x, y)` gives each pixel 0-255). */
function png(w, h, shade) {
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
  const plain = Buffer.concat([Buffer.from([0]), Buffer.alloc(w, 0x80)]);
  const raw = Buffer.concat(Array.from({ length: h }, (_, y) => {
    if (!shade) return plain;
    const row = Buffer.alloc(w + 1);
    for (let x = 0; x < w; x++) row[x + 1] = shade(x, y);
    return row;
  }));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

const IMAGE = png(W, H);
const APP = path.join(WEB, 'app');

// A photo bigger than the working size (so the desk scales it down to trace), of
// grainy rock with a wavy dark crack down the middle: crack centre at x = crackX(y).
const CW = 2000, CH = 1000;
const crackX = (y) => CW / 2 + 50 * Math.sin(y / 120);
const CRACKED = png(CW, CH, (x, y) => (Math.abs(x + 0.5 - crackX(y + 0.5)) <= 3 ? 40 : 128 + ((x * 7 + y * 13) % 9)));
const CLIMB = { uuid: 'c1', name: 'Pine Crack', grade: '5.7' };

/** A bend halfway along the segment, `dx` across, as the server would send. */
function bent(from, to, dx = 0.03) {
  const mid = [(from[0] + to[0]) / 2 + dx, (from[1] + to[1]) / 2];
  const q = [(from[0] * 3 + to[0]) / 4 + dx / 2, (from[1] * 3 + to[1]) / 4];
  return { points: [from, q, mid, to], followed: true };
}

/**
 * Serves the desk from disk and fakes its API. `onTrace(body)` answers trace
 * requests: { status, json, delay } (default: one bend). Returns the requests.
 * With `local`, also serves the trace worker and the route-line module (unless
 * `noModule`), so segments are traced in the browser; `photo` is then the
 * cracked photo.
 */
async function fakeServer(page, { onTrace, local = false, noModule = false, photo = null } = {}) {
  const traces = [];
  traces.served = [];
  const [pw, ph, image, type] = photo ? [CW, CH, photo, 'image/png'] : [W, H, IMAGE, 'image/png'];
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (p === '/' || p === '/index.html') return route.fulfill({ contentType: 'text/html', body: fs.readFileSync(path.join(WEB, 'index.html')) });
    if (p === '/suggest/' ) {
      const html = fs.readFileSync(path.join(WEB, 'index.html'), 'utf8').replace('<body>', '<body data-mode="suggest">');
      return route.fulfill({ contentType: 'text/html', body: html });
    }
    if (deskScript(p)) return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(WEB, deskScript(p))) });
    if (p.endsWith('/desk.css')) return route.fulfill({ contentType: 'text/css', body: fs.readFileSync(path.join(WEB, 'desk.css')) });
    // The desk serves the worker and the module beside its page.
    const asset = { '/trace-worker.js': 'text/javascript', '/lines-glue.js': 'text/javascript', '/lines.wasm': 'application/wasm' }[p];
    if (asset && local) {
      traces.served.push(p);
      if (noModule && p === '/lines.wasm') return route.abort('failed');
      return route.fulfill({ contentType: asset, body: fs.readFileSync(path.join(APP, p.slice(1))) });
    }
    if (p === '/web/me') return json({ email: 'a@b.test', role: 'regular', editor: false });
    if (p === '/api/trash') return json([]);
    if (p === '/api/photos') return json([{ id: 'p1', rel: 'p1.jpg', area: { name: 'Pine Wall' }, status: 'none', lines: 0, captured_at: '2026-12-02T16:19:23Z' }]);
    if (p === '/api/photos/p1/image') return route.fulfill({ contentType: type, body: image });
    if (p === '/api/photos/p1/climbs') return json({ tagged: [CLIMB], areas: [], area_name: 'Pine Wall' });
    if (p === '/api/photos/p1/origins') return json([]);
    if (p === '/api/photos/p1/annotation' && req.method() === 'GET') {
      return json({ sidecar: { photo: { width: pw, height: ph, role: 'reference' }, lines: [] }, saved: false, issues: [] });
    }
    if (p === '/api/photos/p1/annotation' && req.method() === 'PUT') {
      const sidecar = JSON.parse(req.postData());
      traces.saves = (traces.saves || []).concat([{ sidecar, methods: req.headers()['x-line-methods'] }]);
      return json({ saved: true, sidecar, issues: [], version: 'v' + traces.saves.length });
    }
    if (p === '/api/photos/p1/trace' && req.method() === 'POST') {
      const body = JSON.parse(req.postData());
      traces.push(body);
      const a = onTrace ? await onTrace(body, traces.length) : { json: bent(body.from, body.to) };
      if (a.delay) await new Promise((r) => setTimeout(r, a.delay));
      if (a.abort) return route.abort('failed');
      return json(a.json, a.status || 200);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return traces;
}

async function open(browser, opts = {}, { url = 'http://desk.test/', storage } = {}) {
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1 });
  if (storage) await ctx.addInitScript((s) => { for (const [k, v] of Object.entries(s)) localStorage.setItem(k, v); }, storage);
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const traces = await fakeServer(page, opts);
  await page.goto(url);
  await page.waitForFunction(() => document.getElementById('img').complete && document.getElementById('img').naturalWidth > 0);
  await page.waitForTimeout(100);
  return { ctx, page, traces, errors };
}

const points = (page) => page.evaluate(() => cur.sidecar.lines[0]?.points || []);
const undoDepth = (page) => page.evaluate(() => undoStack.length);

/** Picks the climb and clicks two spots on the photo, bottom then top. */
async function drawTwo(page) {
  await page.click('#tagged li');
  const st = await page.locator('#stage').boundingBox();
  const cx = st.x + st.width / 2, cy = st.y + st.height / 2;
  await page.mouse.click(cx, cy + 150);
  await page.mouse.click(cx + 20, cy - 150);
}

async function waitFor(page, fn, what) {
  for (let i = 0; i < 60; i++) {
    if (await fn()) return;
    await page.waitForTimeout(50);
  }
  assert.fail(`timed out waiting for ${what}`);
}

/** Clicks the photo at a spot given in photo fractions. */
async function tapAt(page, [fx, fy]) {
  const r = await page.evaluate(() => { const b = document.getElementById('img').getBoundingClientRect(); return { x: b.x, y: b.y, w: b.width, h: b.height }; });
  await page.mouse.click(r.x + fx * r.w, r.y + fy * r.h);
}

/** Largest distance in photo pixels from the line (sampled along it) to the crack. */
function offCrack(pts) {
  let worst = 0;
  for (let i = 1; i < pts.length; i++) {
    for (let k = 0; k <= 20; k++) {
      const x = (pts[i - 1][0] + (pts[i][0] - pts[i - 1][0]) * k / 20) * CW;
      const y = (pts[i - 1][1] + (pts[i][1] - pts[i - 1][1]) * k / 20) * CH;
      worst = Math.max(worst, Math.abs(x - crackX(y)));
    }
  }
  return worst;
}

const tests = {
  async 'follow is off by default and taps stay straight'(browser) {
    const { ctx, page, traces, errors } = await open(browser);
    await drawTwo(page);
    await page.waitForTimeout(200);
    assert.equal(traces.length, 0, 'no trace request');
    assert.equal((await points(page)).length, 2);
    assert.equal(await page.getAttribute('#tool-follow', 'aria-pressed'), 'false');
    assert.ok(await page.isVisible('#tool-follow'), 'the button shows while drawing');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'with follow on, a new segment gets the server bends, and one undo straightens it'(browser) {
    const { ctx, page, traces, errors } = await open(browser);
    await page.click('#tagged li');
    await page.click('#tool-follow');
    assert.equal(await page.getAttribute('#tool-follow', 'aria-pressed'), 'true');
    assert.ok(await page.evaluate(() => document.getElementById('tool-follow').classList.contains('on')));
    const st = await page.locator('#stage').boundingBox();
    const cx = st.x + st.width / 2, cy = st.y + st.height / 2;
    await page.mouse.click(cx, cy + 150);
    await page.waitForTimeout(150);
    assert.equal(traces.length, 0, 'one tap is not a segment yet');
    const depth1 = await undoDepth(page);
    await page.mouse.click(cx + 20, cy - 150);
    await waitFor(page, async () => (await points(page)).length === 4, 'the bends');
    assert.equal(traces.length, 1);
    const pts = await points(page);
    assert.deepEqual(traces[0].from, pts[0], 'sent from the first tap');
    assert.deepEqual(traces[0].to, pts[3], 'to the second tap');
    const expect = bent(traces[0].from, traces[0].to).points;
    for (let i = 1; i < 3; i++) {
      assert.ok(Math.abs(pts[i][0] - expect[i][0]) < 1e-4 && Math.abs(pts[i][1] - expect[i][1]) < 1e-4, `bend ${i} in order`);
    }
    assert.equal(await undoDepth(page), depth1 + 2, 'the tap and the bends are two undo steps');
    assert.match(await page.textContent('#hint'), /Followed the rock/);
    assert.match(await page.textContent('#lines li'), /4 pts/);

    await page.click('#undo');
    assert.deepEqual(await points(page), [pts[0], pts[3]], 'one undo: straight again');
    await page.click('#undo');
    assert.deepEqual(await points(page), [pts[0]], 'two: the tap is gone');
    await page.click('#redo');
    await page.click('#redo');
    assert.equal((await points(page)).length, 4, 'redo brings the bends back');
    await page.click('#save');
    await waitFor(page, async () => (traces.saves || []).length === 1, 'the save');
    assert.equal(traces.saves[0].sidecar.lines[0].points.length, 4);
    assert.deepEqual(JSON.parse(traces.saves[0].methods || '{}'), { c1: 'traced' }, 'the save says the line was traced');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a third tap traces only the new segment'(browser) {
    const { ctx, page, traces, errors } = await open(browser, {}, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => (await points(page)).length === 4, 'first bends');
    const st = await page.locator('#stage').boundingBox();
    await page.mouse.click(st.x + st.width / 2 + 60, st.y + st.height / 2 - 250);
    await waitFor(page, async () => (await points(page)).length === 7, 'second bends');
    assert.equal(traces.length, 2);
    const pts = await points(page);
    assert.deepEqual(traces[1].from, pts[3], 'from the old end');
    assert.deepEqual(traces[1].to, pts[6], 'to the new tap');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a segment with nothing to follow stays straight and adds no undo step'(browser) {
    const { ctx, page, traces, errors } = await open(browser, {
      onTrace: (b) => ({ json: { points: [b.from, b.to], followed: false } }),
    }, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => traces.length === 1, 'the request');
    await page.waitForTimeout(150);
    assert.equal((await points(page)).length, 2);
    assert.equal(await undoDepth(page), 3, 'new line, two taps');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a server error or no signal leaves the segment straight and says so'(browser) {
    for (const answer of [{ status: 500, json: { error: 'boom' } }, { abort: true }]) {
      const { ctx, page, traces, errors } = await open(browser, { onTrace: () => answer }, { storage: { 'climbid-desk-follow': '1' } });
      await drawTwo(page);
      await waitFor(page, async () => traces.length === 1, 'the request');
      await waitFor(page, async () => /Couldn't follow the rock/.test(await page.textContent('#hint')), 'the hint');
      assert.equal((await points(page)).length, 2);
      assert.equal(await page.textContent('#tool-follow'), 'Follow', 'not stuck on Following');
      assert.deepEqual(errors, []);
      await ctx.close();
    }
  },

  async 'a reply that arrives after an undo is dropped'(browser) {
    const { ctx, page, traces, errors } = await open(browser, {
      onTrace: (b) => ({ json: bent(b.from, b.to), delay: 600 }),
    }, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => traces.length === 1, 'the request');
    assert.equal(await page.textContent('#tool-follow'), 'Follow…', 'shows it is working');
    await page.click('#undo');
    await page.waitForTimeout(900);
    assert.equal((await points(page)).length, 1, 'the bends did not come back');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a reply for a segment that was moved meanwhile is dropped'(browser) {
    const { ctx, page, traces, errors } = await open(browser, {
      onTrace: (b) => ({ json: bent(b.from, b.to), delay: 500 }),
    }, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => traces.length === 1, 'the request');
    // Move the end point (as a drag does) before the reply lands.
    await page.evaluate(() => { cur.sidecar.lines[0].points[1] = [0.7, 0.2]; render(); });
    await page.waitForTimeout(800);
    assert.equal((await points(page)).length, 2);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'bends outside the photo or malformed are ignored'(browser) {
    const { ctx, page, traces, errors } = await open(browser, {
      onTrace: (b) => ({ json: { points: [b.from, [1.4, 0.5], 'x', [0.5], [0.4, 0.5], b.to], followed: true } }),
    }, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => (await points(page)).length === 3, 'the one good bend');
    assert.deepEqual((await points(page))[1], [0.4, 0.5]);
    assert.equal(traces.length, 1);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'with the route-line module, a segment follows the crack in the browser, with no trip to the server'(browser) {
    const { ctx, page, traces, errors } = await open(browser, { local: true, photo: CRACKED }, { storage: { 'climbid-desk-follow': '1' } });
    await page.click('#tagged li');
    const a = [crackX(150) / CW, 150 / CH], b = [crackX(850) / CW, 850 / CH];
    await tapAt(page, a);
    await tapAt(page, b);
    await waitFor(page, async () => (await points(page)).length > 3, 'the bends');
    assert.equal(traces.length, 0, 'nothing sent to the server');
    assert.ok(traces.served.includes('/lines.wasm'), 'the module was loaded');
    const pts = await points(page);
    // The taps land near the crack (a click is rounded to a screen pixel); the
    // bends between them follow it, where the straight segment strays far off.
    assert.ok(offCrack([a, b]) > 40, 'the straight segment is off the crack');
    const off = offCrack(pts.slice(1, -1));
    assert.ok(off < 12, `bends stray ${off.toFixed(1)} px from the crack: ${JSON.stringify(pts)}`);
    assert.match(await page.textContent('#hint'), /Followed the rock/);
    await page.click('#save');
    await waitFor(page, async () => (traces.saves || []).length === 1, 'the save');
    assert.deepEqual(JSON.parse(traces.saves[0].methods || '{}'), { c1: 'traced' });
    await page.click('#undo');
    assert.equal((await points(page)).length, 2, 'one undo: straight again');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'with the route-line module, plain rock stays straight without asking the server'(browser) {
    const { ctx, page, traces, errors } = await open(browser, { local: true }, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => page.evaluate(() => following === 0 && rock.built !== null), 'the trace');
    await page.waitForTimeout(300);
    assert.equal((await points(page)).length, 2);
    assert.equal(traces.length, 0, 'nothing sent to the server');
    assert.equal(await page.evaluate(() => rock.broken), false);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'when the route-line module will not load, segments go to the server'(browser) {
    const { ctx, page, traces, errors } = await open(browser, { local: true, noModule: true }, { storage: { 'climbid-desk-follow': '1' } });
    await drawTwo(page);
    await waitFor(page, async () => (await points(page)).length === 4, 'the server bends');
    assert.equal(traces.length, 1);
    assert.ok(traces.served.includes('/trace-worker.js'), 'the worker was tried');
    assert.equal(await page.evaluate(() => rock.broken), true, 'and given up on for this visit');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'R toggles follow, and the choice is kept on this device'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('#tagged li');
    await page.focus('#stage');
    await page.keyboard.press('r');
    assert.equal(await page.getAttribute('#tool-follow', 'aria-pressed'), 'true');
    assert.equal(await page.evaluate(() => localStorage.getItem('climbid-desk-follow')), '1');
    await page.reload();
    await page.waitForFunction(() => document.getElementById('img').complete && document.getElementById('img').naturalWidth > 0);
    await page.click('#tagged li');
    assert.equal(await page.getAttribute('#tool-follow', 'aria-pressed'), 'true', 'still on after a reload');
    await page.focus('#stage');
    await page.keyboard.press('r');
    assert.equal(await page.getAttribute('#tool-follow', 'aria-pressed'), 'false');
    assert.equal(await page.evaluate(() => localStorage.getItem('climbid-desk-follow')), '0');
    // R typed in a text box is just a letter.
    await page.fill('#note', '');
    await page.focus('#note');
    await page.keyboard.press('r');
    assert.equal(await page.getAttribute('#tool-follow', 'aria-pressed'), 'false');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'on a phone the tools stay in two rows with Follow, even while it is working'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, deviceScaleFactor: 1 });
    const page = await ctx.newPage();
    await fakeServer(page);
    await page.goto('http://desk.test/');
    await page.waitForFunction(() => document.getElementById('img').complete && document.getElementById('img').naturalWidth > 0);
    await page.tap('#tagged li');
    const rows = () => page.evaluate(() => new Set([...document.querySelectorAll('#tools button')]
      .filter((b) => !b.hidden).map((b) => Math.round(b.getBoundingClientRect().y))).size);
    assert.ok(await rows() <= 2, `${await rows()} rows`);
    await page.evaluate(() => { following = 1; renderTools(); });
    assert.equal(await page.textContent('#tool-follow'), 'Follow…');
    assert.ok(await rows() <= 2, `${await rows()} rows while following`);
    await ctx.close();
  },

  async 'the suggest page has no Follow rock, even if it was left on'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
    await ctx.addInitScript(() => localStorage.setItem('climbid-desk-follow', '1'));
    const page = await ctx.newPage();
    await fakeServer(page);
    await page.goto('http://desk.test/suggest/');
    await page.waitForLoadState('load');
    const state = await page.evaluate(() => {
      setFollow(true);
      renderTools();
      return { follow, hidden: document.getElementById('tool-follow').hidden };
    });
    assert.deepEqual(state, { follow: false, hidden: true });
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
