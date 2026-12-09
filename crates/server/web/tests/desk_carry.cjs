// Browser tests for carrying lines from another photo by matching spots: the
// dialog takes taps in pairs (left photo, then this one), sends them once there
// are four, and reopens the photo with the guessed lines. The server is faked
// with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_carry.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');

const WEB = path.join(__dirname, '..');
const W = 400, H = 300;
// A picture big enough to tap on.
const IMAGE = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}"><rect width="${W}" height="${H}" fill="#776"/></svg>`;

const line = (uuid, name) => ({ climb_uuid: uuid, climb_name: name, points: [[0.2, 0.9], [0.3, 0.1]] });

async function fakeServer(page) {
  const s = {
    photos: [
      { id: 'steep', rel: 'steep.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Steep shot', status: 'none', lines: 0 },
      { id: 'far', rel: 'far.jpg', area: { uuid: 'b', name: 'Elsewhere' }, name: 'Far wall', status: 'ok', lines: 1 },
      { id: 'face', rel: 'face.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Pine face', status: 'ok', lines: 2 },
      { id: 'blank', rel: 'blank.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Blank', status: 'none', lines: 0 },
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
    if (p === '/desk.js') return file('desk.js', 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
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

async function open(browser) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.dismiss());
  const server = await fakeServer(page);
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
