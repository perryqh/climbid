// Browser tests for faces (docs/faces.md): the photo list groups each face's
// key photo and angles with what's left to check or draw, and the side panel
// makes a key photo, adds an angle, lists climbs to draw by hand and carries
// them by spots from the key. The server is faked with Playwright routes, so
// this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_faces.cjs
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
const IMAGE = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}"><rect width="${W}" height="${H}" fill="#776"/></svg>`;

const line = (uuid, name, x = 0.2) => ({ climb_uuid: uuid, climb_name: name, points: [[x, 0.9], [x + 0.1, 0.1]] });
const KEY_CLIMBS = [{ climb_uuid: 'c-crack', climb_name: 'Crack' }, { climb_uuid: 'c-face', climb_name: 'Face' }];

async function fakeServer(page) {
  const s = {
    photos: [
      { id: 'key', rel: 'key.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Head-on', status: 'ok', lines: 2 },
      { id: 'left', rel: 'left.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'From the left', status: 'ok', lines: 1 },
      { id: 'loose', rel: 'loose.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'Loose shot', status: 'ok', lines: 1 },
      { id: 'new', rel: 'new.jpg', area: { uuid: 'a', name: 'Pine Wall' }, name: 'New key', status: 'none', lines: 0 },
    ],
    lines: { key: [line('c-crack', 'Crack'), line('c-face', 'Face', 0.6)], left: [line('c-crack', 'Crack')], loose: [line('c-x', 'X')], new: [] },
    faces: [{
      id: 'face-key', name: 'Pine east', key_photo: 'key', key_climbs: KEY_CLIMBS, created_at: '2026-12-11T00:00:00Z',
      angles: [{ photo: 'left', carried: ['c-crack'], checked: [], pinned: [], to_draw: ['c-face'] }],
    }],
    calls: [],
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
    if (mod) return route.fulfill({ contentType: mod[1], body: fs.readFileSync(path.join(APP, mod[0])) });
    if (p === '/api/photos') return json(s.photos);
    if (p === '/api/trash') return json([]);
    if (p === '/api/areas') return json([]);
    if (p.startsWith('/api/faces')) {
      const body = req.postData() ? JSON.parse(req.postData()) : null;
      if (req.method() !== 'GET') s.calls.push([req.method(), p, body]);
      if (p === '/api/faces' && req.method() === 'GET') return json({ faces: s.faces });
      if (p === '/api/faces' && req.method() === 'POST') {
        const f = { id: `face-${body.key_photo}`, name: '', key_photo: body.key_photo, key_climbs: [], angles: [], created_at: 'now' };
        s.faces.push(f);
        return json(f);
      }
      const m = p.match(/^\/api\/faces\/([^/]+)\/angles$/);
      if (m && req.method() === 'POST') {
        const f = s.faces.find((x) => x.id === m[1]);
        f.angles.push({ photo: body.photo, carried: ['c-crack', 'c-face'], checked: [], pinned: [], to_draw: [] });
        return json(f);
      }
      const r = p.match(/^\/api\/faces\/([^/]+)$/);
      if (r && req.method() === 'PUT') {
        const f = s.faces.find((x) => x.id === r[1]);
        if (body.name !== undefined) f.name = body.name;
        return json(f);
      }
      if (p.endsWith('/recarry')) return json({ started: true });
      return json({ error: 'not faked' }, 404);
    }
    const mt = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (mt) {
      const [, id, rest = ''] = mt;
      if (rest === '/image') return route.fulfill({ contentType: 'image/svg+xml', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [] });
      if (rest === '/origins') return json([]);
      if (rest === '/history') return json({ versions: [], more: false });
      if (rest === '/pieces') return json({ error: 'none' }, 404);
      if (rest === '/annotation') {
        return json({ sidecar: { photo: { width: W, height: H, role: 'reference' }, lines: s.lines[id] }, saved: true, issues: [], version: 'v1' });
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
  page.on('dialog', (d) => d.accept());
  const server = await fakeServer(page);
  await page.goto('http://desk.test/');
  await page.waitForSelector('nav#photos .face-group');
  return { ctx, page, server, errors };
}

// Inside its sectors, the list as faces (with their rows) and photos (by name).
const listed = (page) => page.$$eval('nav#photos .sector-group > :is(.face-group, .photo)', (els) => els.map((e) => e.classList.contains('face-group')
  ? { face: e.querySelector('.face-head').textContent,
      rows: [...e.querySelectorAll('.photo')].map((b) => `${b.firstChild.textContent} | ${b.querySelector('.face-status')?.textContent}`) }
  : e.firstChild?.textContent));

const tests = {
  async 'the photo list groups a face: key photo first, then angles with what is left'(browser) {
    const { ctx, page, errors } = await open(browser);
    assert.deepEqual(await listed(page), [
      { face: 'Face: Pine east', rows: ['Head-on | key photo · 2 lines', 'From the left | 1 to check · 1 to draw'] },
      'Loose shot',
      'New key',
    ]);
    assert.equal(await page.$$eval('nav#photos .face-status.todo', (xs) => xs.length), 1);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'an angle lists climbs to draw by hand, and carries them by spots from the key'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('nav#photos .photo >> text=From the left');
    await page.waitForFunction(() => /Angle of/.test(document.querySelector('#face-roles').textContent));
    const text = await page.textContent('#face-roles');
    assert.match(text, /Angle of Pine east: its lines come from the key photo\. 1 to check · 1 to draw\./);
    assert.match(text, /Couldn't be carried here\. Draw by hand:/);
    // An angle can still be the key of a face of its own (a shot of two faces).
    assert.equal(await page.isVisible('#face-make-key'), true);
    assert.equal(await page.isVisible('#face-add-row'), false, 'no other face to join');
    // Picking the climb to draw starts its line.
    await page.click('#face-roles .face-draw button >> text=Face');
    assert.match(await page.textContent('#hint'), /Tap or click up Face from its start/);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'carry by spots starts from the key photo'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('nav#photos .photo >> text=From the left');
    await page.waitForFunction(() => /Angle of/.test(document.querySelector('#face-roles').textContent));
    await page.click('#face-roles button >> text=Carry by spots…');
    await page.waitForSelector('#carry:not([hidden])');
    assert.equal(await page.inputValue('#carry-from'), 'key');
    assert.ok((await page.getAttribute('#carry-src img', 'src')).includes('/key/image'));
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a key photo names its face and carries to its angles again'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('nav#photos .photo >> text=Head-on');
    await page.waitForFunction(() => /Key photo of/.test(document.querySelector('#face-roles').textContent));
    // Let the photo finish opening: its last step clears the hint, which on a
    // busy machine could wipe "Carrying the lines" below before it was seen.
    await page.waitForLoadState('networkidle');
    assert.match(await page.textContent('#face-roles'), /Key photo of Pine east\. Lines drawn here are carried to its 1 angle; 1 needs a look\./);
    assert.equal(await page.isVisible('#face-make-key'), false, 'already a key');
    await page.fill('#face-name', 'Pine east face');
    await page.press('#face-name', 'Tab');
    await page.waitForFunction(() => document.querySelector('.face-head')?.textContent === 'Face: Pine east face');
    await page.click('#face-roles button >> text=Carry to angles again');
    await page.waitForFunction(() => /Carrying the lines/.test(document.querySelector('#hint').textContent));
    assert.deepEqual(server.calls, [
      ['PUT', '/api/faces/face-key', { name: 'Pine east face' }],
      ['POST', '/api/faces/face-key/recarry', {}],
    ]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a new key photo, then another photo joins it as an angle'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.click('nav#photos .photo >> text=New key');
    await page.waitForSelector('#face-props:not([hidden])');
    await page.click('#face-make-key');
    await page.waitForFunction(() => [...document.querySelectorAll('.face-head')].some((h) => h.textContent === 'Face: New key'));
    assert.match(await page.textContent('#hint'), /This is now a key photo/);
    // A photo with hand-drawn lines may give them up for the key's.
    await page.click('nav#photos .photo >> text=Loose shot');
    await page.waitForFunction(() => cur?.id === 'loose' && !document.querySelector('#face-add-row').hidden);
    assert.deepEqual(await page.$$eval('#face-add option', (os) => os.map((o) => o.textContent)), ['Pine east', 'New key']);
    assert.equal(await page.isVisible('#face-replace-label'), true);
    await page.selectOption('#face-add', 'face-new');
    await page.check('#face-replace');
    await page.click('#face-add-go');
    await page.waitForFunction(() => /Added to New key/.test(document.querySelector('#hint').textContent));
    assert.deepEqual(server.calls.at(-1), ['POST', '/api/faces/face-new/angles', { photo: 'loose', replace_drawn: true }]);
    // The hint comes before the list is reloaded, so wait for the angle to be listed.
    await page.waitForFunction(() => [...document.querySelectorAll('nav#photos .face-group')]
      .some((g) => g.querySelector('.face-head').textContent === 'Face: New key' && g.querySelector('.face-angle')));
    const groups = await listed(page);
    assert.deepEqual(groups.find((g) => g.face === 'Face: New key').rows, ['New key | key photo · 0 lines', 'Loose shot | 2 to check']);
    assert.ok(!groups.includes('Loose shot'), 'listed under its face, not again below');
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
      console.log(`FAIL ${name}\n     ${e.message}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
