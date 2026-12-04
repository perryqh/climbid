// Browser tests for where lines came from on the desk: each line says how it got
// there, and finding a climb lists every photo with its line and how it stands.
// The server is faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_origins.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');

const WEB = path.join(__dirname, '..');
const W = 40, H = 30;
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const line = (uuid, name) => ({ climb_uuid: uuid, climb_name: name, points: [[0.2, 0.9], [0.3, 0.1]] });

async function fakeServer(page) {
  const s = {
    photos: [
      { id: 'p1', rel: 'p1.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Pine left', status: 'ok', lines: 2 },
      { id: 'p2', rel: 'p2.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Pine far', status: 'ok', lines: 1 },
    ],
    lines: {
      p1: [line('c-crack', 'Crack'), line('c-face', 'Face')],
      p2: [line('c-crack', 'Crack')],
    },
    origins: {
      p1: [
        { climb_uuid: 'c-crack', photo_id: 'p1', photo_name: 'Pine left', status: 'in_sync', kind: 'redrawn',
          from_photo: 'p2', from_name: 'Pine far', at: '2026-12-04T20:00:00Z', newest_photo: 'p2', newest_name: 'Pine far' },
        { climb_uuid: 'c-face', photo_id: 'p1', photo_name: 'Pine left', status: 'guess', kind: 'identify',
          at: '2026-12-04T19:00:00Z' },
      ],
      p2: [
        { climb_uuid: 'c-crack', photo_id: 'p2', photo_name: 'Pine far', status: 'newest', kind: 'drawn',
          by: 'perry@example.com', at: '2026-12-04T19:30:00Z', newest_photo: 'p2', newest_name: 'Pine far' },
      ],
    },
    asked: [],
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
    if (p === '/api/lines') {
      s.asked.push(u.searchParams.get('q'));
      return json(/cr/i.test(u.searchParams.get('q')) ? [{ uuid: 'c-crack', name: 'Crack', photos: 2 }] : []);
    }
    if (p === '/api/lines/c-crack') {
      return json({ climb_uuid: 'c-crack', photos: [s.origins.p2[0], s.origins.p1[0]] });
    }
    const mt = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (mt) {
      const [, id, rest = ''] = mt;
      if (rest === '/image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [] });
      if (rest === '/origins') return json(s.origins[id]);
      if (rest === '/annotation') {
        return json({ sidecar: { photo: { width: W, height: H, role: 'reference' }, lines: s.lines[id] }, saved: true, issues: [] });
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
  const server = await fakeServer(page);
  await page.goto('http://desk.test/');
  await page.click('nav#photos .photo >> text=Pine left');
  await page.waitForSelector('#lines .origin');
  return { ctx, page, server, errors };
}

const originTexts = (page, sel) => page.$$eval(sel, (xs) => xs.map((x) => x.textContent));

const tests = {
  async 'each line says where it came from'(browser) {
    const { ctx, page, errors } = await open(browser);
    const [crack, face] = await originTexts(page, '#lines .origin');
    assert.match(crack, /^Redrawn from Pine far, .+ · up to date$/);
    assert.match(face, /^Identify's guess, not changed/);
    assert.deepEqual(await page.$$eval('#lines .origin', (xs) => xs.map((x) => x.className)),
      ['origin in_sync', 'origin guess']);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'finding a climb lists its photos, newest first, and opens one'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.fill('#find-climb', 'cra');
    await page.waitForSelector('#find-results li');
    assert.equal(await page.textContent('#find-results li'), 'Crack2 photos');
    await page.click('#find-results li');
    await page.waitForSelector('#find-photos li');
    assert.equal(await page.textContent('#find-name'), 'Crack');
    const rows = await page.$$eval('#find-photos li', (xs) => xs.map((x) => [x.firstChild.textContent, x.lastChild.textContent, x.className]));
    assert.equal(rows.length, 2);
    assert.equal(rows[0][0], 'Pine far');
    assert.match(rows[0][1], /^Newest line · drawn here by perry@example.com, /);
    assert.deepEqual([rows[1][0], rows[1][2]], ['Pine left', 'current']);
    assert.ok(server.asked.includes('cra'));
    // Picking a photo opens it on the desk.
    await page.click('#find-photos li >> text=Pine far');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current')?.firstChild.textContent === 'Pine far');
    await page.waitForFunction(() => /Newest line/.test(document.querySelector('#lines .origin')?.textContent || ''));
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
