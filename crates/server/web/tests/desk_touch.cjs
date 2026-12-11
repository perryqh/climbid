// Browser tests for the desk on phones and tablets: layout in portrait and
// landscape, and drawing a line with fingers. The server is faked with
// Playwright routes, so this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_touch.cjs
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
const W = 1200, H = 800; // the fake photo, landscape like most wall shots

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
  ihdr[8] = 8; ihdr[9] = 0; // 8-bit greyscale
  const row = Buffer.concat([Buffer.from([0]), Buffer.alloc(w, 0x80)]);
  const raw = Buffer.concat(Array.from({ length: h }, () => row));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

const IMAGE = png(W, H);
const CLIMB = { uuid: 'c1', name: 'Pine Crack', grade: '5.7' };

/** Serves the desk from disk and fakes its API. Returns the saved sidecars. */
async function fakeServer(page) {
  const saves = [];
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const p = url.pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    if (p === '/' || p === '/index.html') return route.fulfill({ contentType: 'text/html', body: fs.readFileSync(path.join(WEB, 'index.html')) });
    if (deskScript(p)) return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(WEB, deskScript(p))) });
    if (p === '/desk.css') return route.fulfill({ contentType: 'text/css', body: fs.readFileSync(path.join(WEB, 'desk.css')) });
    if (p === '/api/trash') return json([]);
    if (p === '/api/photos') return json([{ id: 'p1', rel: 'p1.jpg', area: { name: 'Pine Wall' }, status: 'none', lines: 0, captured_at: '2026-12-02T16:19:23Z' }]);
    if (p === '/api/photos/p1/image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (p === '/api/photos/p1/climbs') return json({ tagged: [CLIMB], areas: [], area_name: 'Pine Wall' });
    if (p === '/api/photos/p1/annotation' && req.method() === 'GET') {
      return json({ sidecar: { photo: { width: W, height: H, role: 'reference' }, lines: [] }, saved: false, issues: [] });
    }
    if (p === '/api/photos/p1/annotation' && req.method() === 'PUT') {
      const sidecar = JSON.parse(req.postData());
      saves.push(sidecar);
      return json({ saved: true, sidecar, issues: [] });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return saves;
}

async function open(browser, viewport) {
  const ctx = await browser.newContext({ viewport, hasTouch: true, isMobile: true, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const saves = await fakeServer(page);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.getElementById('img').complete && document.getElementById('img').naturalWidth > 0);
  await page.waitForTimeout(100); // the fit after load
  return { ctx, page, saves, errors };
}

const box = (page, sel) => page.locator(sel).boundingBox();

/** The photo as shown on screen, clipped to the stage. */
async function shownPhoto(page) {
  return page.evaluate(() => {
    const st = document.getElementById('stage').getBoundingClientRect();
    const im = document.getElementById('img').getBoundingClientRect();
    const w = Math.min(st.right, im.right) - Math.max(st.left, im.left);
    const h = Math.min(st.bottom, im.bottom) - Math.max(st.top, im.top);
    return { stage: { w: st.width, h: st.height }, w: Math.max(0, w), h: Math.max(0, h) };
  });
}

// Finger input through the DevTools protocol, which makes real touch pointer events.
async function touch(page) {
  const cdp = await page.context().newCDPSession(page);
  const send = (type, points) => cdp.send('Input.dispatchTouchEvent', {
    type, touchPoints: points.map(([x, y], id) => ({ x, y, id })),
  });
  // Chrome drops the click of a tap that comes straight after a drag or pinch
  // gesture; a person's finger is never that quick, so pause like one.
  const settle = () => page.waitForTimeout(300);
  return {
    async tap(x, y) { await send('touchStart', [[x, y]]); await send('touchEnd', []); },
    async tapOn(selector) {
      const b = await page.locator(selector).boundingBox();
      await this.tap(b.x + b.width / 2, b.y + b.height / 2);
    },
    async drag(from, to, steps = 8) {
      await send('touchStart', [from]);
      for (let i = 1; i <= steps; i++) {
        await send('touchMove', [[from[0] + (to[0] - from[0]) * i / steps, from[1] + (to[1] - from[1]) * i / steps]]);
      }
      await send('touchEnd', []);
      await settle();
    },
    async pinch(center, from, to, steps = 8) {
      const at = (d) => [[center[0] - d, center[1]], [center[0] + d, center[1]]];
      await send('touchStart', at(from));
      for (let i = 1; i <= steps; i++) await send('touchMove', at(from + (to - from) * i / steps));
      await send('touchEnd', []);
      await settle();
    },
  };
}

const scale = (page) => page.evaluate(() => new DOMMatrix(getComputedStyle(document.getElementById('view')).transform).a);

const tests = {
  async 'phone portrait shows the photo'(browser) {
    const { ctx, page, errors } = await open(browser, { width: 412, height: 915 });
    const s = await shownPhoto(page);
    assert.ok(s.stage.w >= 400 && s.stage.h >= 300, `stage ${JSON.stringify(s.stage)}`);
    assert.ok(s.w >= 300 && s.h >= 150, `photo shown ${s.w}x${s.h}`);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'tablet portrait: photo on top, list in a drawer'(browser) {
    const { ctx, page, errors } = await open(browser, { width: 800, height: 1280 });
    const s = await shownPhoto(page);
    assert.ok(s.stage.w >= 790 && s.stage.h >= 600, `stage ${JSON.stringify(s.stage)}`);
    assert.ok(s.w >= 700, `photo shown ${s.w}x${s.h}`);
    const aside = await box(page, 'aside');
    assert.ok(aside.y >= s.stage.h, 'the panel is below the photo');
    const navClosed = await box(page, 'nav#photos');
    assert.ok(navClosed.x + navClosed.width <= 0, 'photo list starts hidden');
    // The drawer slides; wait for it to arrive rather than for a fixed time,
    // which a slow CI runner can overrun.
    const navLeft = () => page.evaluate(() => {
      const r = document.querySelector('nav#photos').getBoundingClientRect();
      return { x: r.x, right: r.x + r.width };
    });
    const settle = async (ok) => {
      for (let i = 0; i < 40 && !ok(await navLeft()); i++) await page.waitForTimeout(50);
      return navLeft();
    };
    await page.tap('#photos-toggle');
    assert.ok((await settle((n) => n.x >= 0)).x >= 0, 'Photos opens the list');
    await page.tap('nav#photos .photo');
    assert.ok((await settle((n) => n.right <= 0)).right <= 0, 'picking a photo closes it');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'tablet landscape keeps the side panel beside the photo'(browser) {
    const { ctx, page, errors } = await open(browser, { width: 1280, height: 800 });
    const s = await shownPhoto(page);
    assert.ok(s.stage.w >= 900 && s.stage.h >= 650, `stage ${JSON.stringify(s.stage)}`);
    const aside = await box(page, 'aside');
    assert.ok(aside.x >= s.stage.w - 1 && aside.y < 100, 'the panel is to the right');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'fingers draw a line: taps add points, drags pan, pinch zooms'(browser) {
    const { ctx, page, saves, errors } = await open(browser, { width: 800, height: 1280 });
    const t = await touch(page);
    const st = await box(page, '#stage');
    const cx = st.x + st.width / 2, cy = st.y + st.height / 2;

    await page.tap('#tagged li');
    assert.ok(await page.isVisible('#tools'), 'drawing tools show while a line is selected');
    await t.tap(cx, cy + 150);
    await t.tap(cx + 20, cy);
    await t.tap(cx + 40, cy - 150);
    assert.match(await page.textContent('#lines li'), /3 pts/);

    const before = await page.evaluate(() => document.getElementById('view').style.transform);
    await t.drag([cx - 200, cy + 200], [cx - 100, cy + 200]);
    assert.notEqual(await page.evaluate(() => document.getElementById('view').style.transform), before, 'a drag pans');
    assert.match(await page.textContent('#lines li'), /3 pts/, 'a drag adds no point');

    const s0 = await scale(page);
    await t.pinch([cx, cy], 60, 180);
    const s1 = await scale(page);
    assert.ok(s1 > s0 * 2, `pinch zooms in (${s0} -> ${s1})`);
    assert.match(await page.textContent('#lines li'), /3 pts/, 'a pinch adds no point');

    // A finger on a point drags it, and the line keeps three points.
    await page.tap('#fit');
    const pt = await page.evaluate(() => {
      const c = [...document.querySelectorAll('#overlay circle')].find((n) => n.getAttribute('fill') === '#fff');
      const r = c.getBoundingClientRect();
      return [r.x + r.width / 2, r.y + r.height / 2];
    });
    await t.drag(pt, [pt[0] + 60, pt[1]]);
    assert.match(await page.textContent('#lines li'), /3 pts/);

    await t.tapOn('#tools [data-tool=bolt]');
    await t.tap(cx + 30, cy - 60);
    assert.match(await page.textContent('#lines li'), /1 markers/);

    await page.tap('#tool-done');
    assert.ok(!(await page.isVisible('#tools')), 'Done finishes the line');
    await page.tap('#save');
    await page.waitForTimeout(100);
    assert.equal(saves.length, 1);
    const line = saves[0].lines[0];
    assert.equal(line.climb_uuid, 'c1');
    assert.equal(line.points.length, 3);
    assert.ok(line.points[0][0] > line.points[2][0] - 0.2 && line.points[0][1] > line.points[2][1], 'drawn upward');
    assert.equal(line.markers.length, 1);
    assert.equal(line.markers[0].kind, 'bolt');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a pen draws on press and the palm resting on the screen is ignored'(browser) {
    const { ctx, page, errors } = await open(browser, { width: 1280, height: 800 });
    const cdp = await page.context().newCDPSession(page);
    const pen = (type, x, y) => cdp.send('Input.dispatchMouseEvent', {
      type, x, y, button: 'left', buttons: type === 'mouseReleased' ? 0 : 1, clickCount: 1, pointerType: 'pen',
    });
    const st = await box(page, '#stage');
    const cx = st.x + st.width / 2, cy = st.y + st.height / 2;
    await page.tap('#tagged li');
    await pen('mousePressed', cx, cy + 100);
    // The palm lands while the pen is down: it must not pan, zoom or draw.
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: cx + 300, y: cy + 250, id: 5 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await pen('mouseReleased', cx, cy + 100);
    await pen('mousePressed', cx + 10, cy - 100);
    await pen('mouseReleased', cx + 10, cy - 100);
    assert.match(await page.textContent('#lines li'), /2 pts/);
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
