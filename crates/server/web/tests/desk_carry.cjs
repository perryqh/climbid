// Browser tests for carrying lines from another photo by matching spots: the
// dialog takes taps in pairs (left photo, then this one), sends them once there
// are four, and reopens the photo with the guessed lines. Once the spots are
// enough, the dialog shows where the lines will land, worked out in the browser
// by the server's own carry code (the checked-in lines.wasm, issue 184). The
// server is faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_carry.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const browserEngine = require('./browser.cjs');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const APP = path.join(WEB, 'app');
const W = 400, H = 300;
// A picture big enough to tap on.
const IMAGE = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}"><rect width="${W}" height="${H}" fill="#776"/></svg>`;

const line = (uuid, name) => ({ climb_uuid: uuid, climb_name: name, points: [[0.2, 0.9], [0.3, 0.1]] });

// Every photo here is in one sector, so the photo list shows them all.
const BLUFF = { uuid: 'bluff', name: 'East Bluff' };

async function fakeServer(page, opts = {}) {
  const s = {
    photos: [
      { id: 'steep', rel: 'steep.jpg', area: { uuid: 'a', name: 'Pine Wall' }, area_path: [BLUFF, { uuid: 'a', name: 'Pine Wall' }], name: 'Steep shot', status: 'none', lines: 0 },
      { id: 'far', rel: 'far.jpg', area: { uuid: 'b', name: 'Elsewhere' }, area_path: [BLUFF, { uuid: 'b', name: 'Elsewhere' }], name: 'Far wall', status: 'ok', lines: 1 },
      { id: 'face', rel: 'face.jpg', area: { uuid: 'a', name: 'Pine Wall' }, area_path: [BLUFF, { uuid: 'a', name: 'Pine Wall' }], name: 'Pine face', status: 'ok', lines: 2 },
      { id: 'blank', rel: 'blank.jpg', area: { uuid: 'a', name: 'Pine Wall' }, area_path: [BLUFF, { uuid: 'a', name: 'Pine Wall' }], name: 'Blank', status: 'none', lines: 0 },
    ],
    lines: { steep: [line('c-old', 'Old line')], far: [line('c-x', 'X')], face: [line('c-crack', 'Crack'), line('c-face', 'Face')], blank: [] },
    origins: { steep: [], far: [], face: [], blank: [] },
    carries: [],
    opened: [],
    answer: null,  // [status, body] for the next carry
  };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const u = new URL(req.url()), p = u.pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    const mod = { '/lines.js': ['lines.js', 'text/javascript'], '/lines-glue.js': ['lines-glue.js', 'text/javascript'], '/lines.wasm': ['lines.wasm', 'application/wasm'] }[p];
    if (mod) {
      if (opts.noModule && p !== '/lines.js') return route.fulfill({ status: 404, body: 'gone' });
      return route.fulfill({ contentType: mod[1], body: fs.readFileSync(path.join(APP, mod[0])) });
    }
    if (p === '/api/photos') return json(s.photos);
    if (p === '/api/trash') return json([]);
    if (p === '/api/areas') return json([]);
    const mt = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (mt) {
      const [, id, rest = ''] = mt;
      if (rest === '/image') return route.fulfill({ contentType: 'image/svg+xml', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [] });
      if (rest === '/origins') return json(s.origins[id]);
      if (rest === '/history') return json({ versions: [], more: false });
      if (rest === '/annotation') {
        s.opened.push(id);
        return json({ sidecar: { photo: { width: W, height: H, role: 'reference' }, lines: s.lines[id] }, saved: true, issues: [], version: 'v1' });
      }
      if (rest === '/carry' && req.method() === 'POST') {
        const body = JSON.parse(req.postData());
        s.carries.push([id, body]);
        if (s.answer) { const [st, b] = s.answer; s.answer = null; return json(b, st); }
        s.lines[id] = [...s.lines[id], line('c-crack', 'Crack'), line('c-face', 'Face')];
        s.origins[id] = ['c-crack', 'c-face'].map((c) => ({ climb_uuid: c, photo_id: id, photo_name: 'Steep shot',
          status: 'guess', kind: 'guess', from_photo: body.from, from_name: 'Pine face', by: 'perry@example.com', at: '2026-12-08T21:00:00Z' }));
        return json({ carried: ['c-crack', 'c-face'], unplaced: [], skipped: [] });
      }
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(browser, opts = {}) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.dismiss());
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/');
  await page.click('nav#photos .photo >> text=Steep shot');
  await page.waitForFunction(() => document.querySelector('#lines li')?.textContent.includes('Old line'));
  return { ctx, page, server, errors };
}

async function tap(page, side, x, y) {
  const img = page.locator(`#carry-${side} img`);
  const box = await img.boundingBox();
  await page.mouse.click(box.x + x * box.width, box.y + y * box.height);
}

const SPOTS = [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]];

async function pickAll(page, spots = SPOTS) {
  for (const [x, y] of spots) {
    await tap(page, 'src', x, y);
    await tap(page, 'dst', 0.25 + x / 2, 0.2 + y / 2);
  }
}

async function openDialog(page) {
  await page.click('#carry-open');
  await page.waitForSelector('#carry:not([hidden])');
  await page.waitForFunction(() => [...document.querySelectorAll('#carry img')].every((i) => i.complete && i.naturalWidth > 0));
}

const status = (page) => page.textContent('#carry-status');
// The preview's lines on one side of the dialog, as [[x, y], ...] per line.
const drawn = (page, side, cls) => page.$$eval(`#carry-${side} svg.${cls} polyline`,
  (ls) => ls.map((l) => l.getAttribute('points').split(' ').map((q) => q.split(',').map(Number))));
const ready = (page) => page.waitForFunction(() => carry && carry.rust);
const close = (a, b) => Math.abs(a - b) < 0.02;

const tests = {
  async 'spots are tapped in pairs and sent once there are four'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await openDialog(page);
    // Photos with lines only, the same wall first.
    assert.deepEqual(await page.$$eval('#carry-from option', (os) => os.map((o) => o.textContent)), ['Pine face', 'Far wall']);
    assert.ok((await page.getAttribute('#carry-src img', 'src')).includes('/face/image'));
    assert.match(await status(page), /^0 of 4 spots/);
    assert.equal(await page.isDisabled('#carry-go'), true);

    // This photo first is refused; a second tap on the left photo moves the spot.
    await tap(page, 'dst', 0.5, 0.5);
    assert.match(await status(page), /left photo first/);
    await tap(page, 'src', 0.5, 0.5);
    await tap(page, 'src', 0.1, 0.1);
    assert.equal(await page.$$eval('#carry-src .spot', (xs) => xs.length), 1);
    assert.match(await status(page), /Now tap spot 1 on this photo/);
    await page.click('#carry-undo');
    assert.equal(await page.$$eval('#carry-src .spot', (xs) => xs.length), 0);

    await pickAll(page, SPOTS.slice(0, 3));
    assert.equal(await page.isDisabled('#carry-go'), true, 'three spots are not enough');
    await pickAll(page, SPOTS.slice(3));
    assert.equal(await page.isDisabled('#carry-go'), false);
    assert.match(await status(page), /^4 spots/);
    assert.equal(await page.$$eval('#carry-dst .spot', (xs) => xs.length), 4);

    const before = server.opened.length;
    await page.click('#carry-go');
    await page.waitForSelector('#carry', { state: 'hidden' });
    const [[id, body]] = server.carries;
    assert.equal(id, 'steep');
    assert.equal(body.from, 'face');
    assert.equal(body.picks.length, 4);
    body.picks.forEach((p, i) => {
      const [x, y] = SPOTS[i];
      assert.ok(close(p.from[0], x) && close(p.from[1], y) && close(p.to[0], 0.25 + x / 2) && close(p.to[1], 0.2 + y / 2), JSON.stringify(p));
    });
    // The photo is opened again, with the guesses dotted.
    assert.ok(server.opened.length > before);
    await page.waitForFunction(() => document.querySelectorAll('#overlay g.guess').length === 2);
    assert.match(await page.textContent('#hint'), /^Carried 2 lines as guesses\. Check each one/);
    assert.match((await page.$$eval('#lines .origin', (xs) => xs.map((x) => x.textContent)))[0],
      /^Guess from Pine face, lined up by perry@example.com, /);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a refusal says why and keeps the spots'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await openDialog(page);
    await pickAll(page);
    server.answer = [422, { error: "spread the spots out: they're bunched together, or three are nearly in a line" }];
    await page.click('#carry-go');
    await page.waitForFunction(() => /^Not carried: spread the spots out/.test(document.getElementById('carry-status').textContent));
    assert.equal(await page.isVisible('#carry'), true);
    assert.equal(await page.$$eval('#carry-src .spot', (xs) => xs.length), 4);
    assert.equal(await page.isDisabled('#carry-go'), false, 'can try again');

    // Nothing lands: says so and stays open.
    server.answer = [200, { carried: [], unplaced: ['c-crack'], skipped: ['c-face'] }];
    await page.click('#carry-go');
    await page.waitForFunction(() => /^No lines carried \(1 would land off this photo; 1 is on this photo already\)\.$/.test(document.getElementById('carry-status').textContent));
    assert.equal(await page.isVisible('#carry'), true);

    // Picking another photo starts the spots again; Escape closes.
    await page.selectOption('#carry-from', 'far');
    assert.equal(await page.$$eval('#carry-src .spot', (xs) => xs.length), 0);
    assert.ok((await page.getAttribute('#carry-src img', 'src')).includes('/far/image'));
    await page.keyboard.press('Escape');
    await page.waitForSelector('#carry', { state: 'hidden' });
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the lines show where they will land before anything is sent'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await openDialog(page);
    await ready(page);
    // The source photo's two lines are drawn on the left, nothing on the right yet.
    const src = await drawn(page, 'src', 'carry-lines');
    assert.equal(src.length, 2);
    assert.deepEqual(src[0], [[0.2, 0.9], [0.3, 0.1]]);
    assert.equal((await drawn(page, 'dst', 'carry-preview')).length, 0);

    // Spots that halve the picture and move it right and down: each line lands
    // halved and moved the same way, before any request goes out.
    await pickAll(page, SPOTS.slice(0, 3));
    assert.equal((await drawn(page, 'dst', 'carry-preview')).length, 0, 'three spots show nothing');
    await pickAll(page, SPOTS.slice(3));
    const out = await drawn(page, 'dst', 'carry-preview');
    assert.equal(out.length, 2);
    for (const l of out) {
      assert.ok(l.length >= 2);
      const [x0, y0] = l[0], [x1, y1] = l[l.length - 1];
      assert.ok(close(x0, 0.25 + 0.2 / 2) && close(y0, 0.2 + 0.9 / 2), JSON.stringify(l[0]));
      assert.ok(close(x1, 0.25 + 0.3 / 2) && close(y1, 0.2 + 0.1 / 2), JSON.stringify(l[l.length - 1]));
    }
    assert.match(await status(page), /^4 spots\. 2 of 2 lines land on this photo \(shown on the right\)/);
    assert.equal(await page.isDisabled('#carry-go'), false);
    // A waiting spot hides the preview until it has its pair.
    await tap(page, 'src', 0.5, 0.5);
    assert.equal((await drawn(page, 'dst', 'carry-preview')).length, 0);
    await page.click('#carry-undo');
    assert.equal((await drawn(page, 'dst', 'carry-preview')).length, 2);
    assert.deepEqual(server.carries, [], 'the preview sends nothing');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'spots the server would refuse are refused here first'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await openDialog(page);
    await ready(page);
    // Four spots nearly in a line: the server's own check says no, Go stays off.
    await pickAll(page, [[0.1, 0.1], [0.3, 0.31], [0.5, 0.5], [0.7, 0.71]]);
    assert.match(await status(page), /^These spots won't carry: .+\. Undo a spot and try again\.$/);
    assert.equal(await page.getAttribute('#carry-status', 'class'), 'bad');
    assert.equal(await page.isDisabled('#carry-go'), true);
    assert.equal((await drawn(page, 'dst', 'carry-preview')).length, 0);
    // Undo and spread the spots: the preview comes back and Go turns on.
    for (let i = 0; i < 2; i++) await page.click('#carry-undo');
    await pickAll(page, [[0.9, 0.15], [0.15, 0.85]]);
    assert.match(await status(page), /^4 spots\. 2 of 2 lines land/);
    assert.equal(await page.isDisabled('#carry-go'), false);
    assert.deepEqual(server.carries, []);

    // A line that would land off this photo is counted out.
    await page.selectOption('#carry-from', 'far');
    await ready(page);
    await page.waitForFunction(() => carry.from === 'far' && carry.srcLines.length === 1);
    // Spots close together on the left, spread out on the right: everything is
    // blown up 2.5 times about the middle, so the line near the left edge lands
    // off this photo.
    for (const [x, y] of [[0.35, 0.35], [0.65, 0.37], [0.63, 0.65], [0.37, 0.63]]) {
      await tap(page, 'src', x, y);
      await tap(page, 'dst', 0.5 + (x - 0.5) * 2.5, 0.5 + (y - 0.5) * 2.5);
    }
    assert.match(await status(page), /^4 spots\. 0 of 1 line land on this photo/);
    assert.equal((await drawn(page, 'dst', 'carry-preview')).length, 0);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the limits match the server and it works without the module'(browser) {
    const { ctx, page, errors } = await open(browser);
    await openDialog(page);
    await ready(page);
    assert.deepEqual(await page.evaluate(() => [MIN_PICKS, MAX_PICKS]),
      await page.evaluate(() => [climbidLinesWasm.carry_min_picks(), climbidLinesWasm.carry_max_picks()]));
    // Switching photos frees the old module object and loads the new lines.
    await page.selectOption('#carry-from', 'far');
    await page.waitForFunction(() => carry.from === 'far' && carry.srcLines.length === 1);
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => carry), null);
    assert.deepEqual(errors, []);
    await ctx.close();

    // No module: the dialog works as before, with no preview.
    const b = await open(browser, { noModule: true });
    await openDialog(b.page);
    await pickAll(b.page);
    assert.match(await status(b.page), /^4 spots\. Add more for a better fit/);
    assert.equal(await b.page.isDisabled('#carry-go'), false);
    assert.equal(await b.page.$$eval('#carry-dst svg.carry-preview polyline', (xs) => xs.length), 0);
    await b.page.click('#carry-go');
    await b.page.waitForSelector('#carry', { state: 'hidden' });
    assert.equal(b.server.carries.length, 1);
    assert.deepEqual(b.errors, []);
    await b.ctx.close();
  },

  async 'not while the photo has unsaved changes'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('#lines li:nth-child(1)');
    const box = await page.locator('#img').boundingBox();
    await page.mouse.click(box.x + 0.5 * box.width, box.y + 0.05 * box.height);
    await page.waitForSelector('#dirty:not([hidden])');
    await page.click('#carry-open');
    assert.equal(await page.isVisible('#carry'), false);
    assert.match(await page.textContent('#hint'), /Save or discard this photo's changes first/);
    assert.deepEqual(server.carries, []);
    assert.deepEqual(errors, []);
    await ctx.close();
  },
};

(async () => {
  const browser = await browserEngine.launch();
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
