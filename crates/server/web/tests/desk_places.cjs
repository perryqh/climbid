// Browser tests for the desk's photo list by place (web/desk/list.js): one
// place at a time, picked at the top and remembered; its sectors, each with its
// walls; photos with no wall always listed last, under Unsorted; search across
// every place; "To do only"; and the open photo's place shown. The server is
// faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_places.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const browserEngine = require('./browser.cjs');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const W = 400, H = 300;
const IMAGE = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}"><rect width="${W}" height="${H}" fill="#776"/></svg>`;

// Two crags, as a pack's areas name them: place, sector, wall.
const DL = { uuid: 'dl', name: "Devil's Lake" };
const RAMPART = { uuid: 'eb4', name: 'East Bluff 04 - East Rampart' };
const BALANCED = { uuid: 'eb6', name: 'East Bluff 06 - Balanced Rock' };
const PEDESTAL = { uuid: 'ped', name: '05: Pedestal Buttress' };
const GILL = { uuid: 'gill', name: "06: Gill's Buttress" };
const BR_WALL = { uuid: 'brw', name: '2. Balanced Rock Wall' };
const GB = { uuid: 'gb', name: 'Gibraltar Rock' };
const GB_MAIN = { uuid: 'gbm', name: 'Main Wall' };

const photo = (id, name, area_path, extra = {}) => ({
  id, rel: `${id}.jpg`, name, area: area_path.at(-1) || null, area_path, status: 'ok', lines: 2, ...extra,
});

function photos() {
  return [
    photo('ped1', 'Pedestal head-on', [DL, RAMPART, PEDESTAL]),
    photo('ped2', 'Pedestal from the left', [DL, RAMPART, PEDESTAL], { status: 'none', lines: 0 }),
    photo('gill1', 'Gill’s left side', [DL, RAMPART, GILL], { starts: 2 }),
    photo('br1', 'Balanced Rock', [DL, BALANCED, BR_WALL], { note: 'big roof' }),
    photo('gb1', 'Gibraltar main', [GB, GB_MAIN]),
    photo('loose', null, [], { area: null, status: 'none', lines: 0 }),
  ];
}

async function fakeServer(page, list) {
  const s = { photos: list };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') return json(s.photos);
    if (p === '/api/trash') return json([]);
    if (p === '/api/areas') return json([]);
    if (p === '/api/faces') return json({ faces: [] });
    const mt = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (mt) {
      const [, , rest = ''] = mt;
      if (rest === '/image') return route.fulfill({ contentType: 'image/svg+xml', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [] });
      if (rest === '/origins') return json([]);
      if (rest === '/history') return json({ versions: [], more: false });
      if (rest === '/pieces') return json({ error: 'none' }, 404);
      if (rest === '/annotation') {
        return json({ sidecar: { photo: { width: W, height: H, role: 'reference' }, lines: [] }, saved: true, issues: [], version: 'v1' });
      }
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(browser, { url = 'http://desk.test/', list = photos(), ctx: given } = {}) {
  const ctx = given || await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.accept());
  const server = await fakeServer(page, list);
  await page.goto(url);
  await page.waitForSelector('nav#photos .photo.current');
  return { ctx, page, server, errors };
}

// The list as it reads: each sector's name and counts, then its walls and photos.
const listed = (page) => page.$$eval('nav#photos .sector-group', (gs) => gs.map((g) => ({
  sector: g.querySelector('.sector-name').textContent,
  count: g.querySelector('.sector-count').textContent,
  open: g.open,
  rows: [...g.children].filter((e) => e.tagName !== 'SUMMARY')
    .map((e) => (e.classList.contains('wall-head') ? `# ${e.textContent}` : e.firstChild.textContent)),
})));
const options = (page) => page.$$eval('#photo-place option', (os) => os.map((o) => o.textContent));
const visibleRows = (page) => page.$$eval('nav#photos .photo', (bs) => bs.filter((b) => b.offsetParent).map((b) => b.firstChild.textContent));

const tests = {
  async 'one place at a time: its sectors and walls, with unsorted photos last'(browser) {
    const { ctx, page, errors } = await open(browser);
    assert.deepEqual(await options(page), [
      'All places (6 · 3 to do)', "Devil's Lake (4 · 2 to do)", 'Gibraltar Rock (1)',
    ]);
    assert.equal(await page.inputValue('#photo-place'), 'dl');
    assert.deepEqual(await listed(page), [
      { sector: 'East Bluff 04 - East Rampart', count: '3 photos · 2 to do', open: true,
        rows: ['# 05: Pedestal Buttress', 'Pedestal head-on', 'Pedestal from the left', "# 06: Gill's Buttress", 'Gill’s left side'] },
      { sector: 'East Bluff 06 - Balanced Rock', count: '1 photo', open: true, rows: ['# 2. Balanced Rock Wall', 'Balanced Rock'] },
      { sector: 'Unsorted: needs a wall', count: '1 photo · 1 to do', open: true, rows: ['loose.jpg'] },
    ]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the picked place is remembered, and All places names each place'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const first = await open(browser, { ctx });
    await first.page.selectOption('#photo-place', 'gb');
    // A crag with a shallower tree: its Main Wall is a sector with the photo straight in it.
    assert.deepEqual((await listed(first.page)).map((g) => g.sector), ['Main Wall', 'Unsorted: needs a wall']);
    assert.deepEqual((await listed(first.page))[0].rows, ['Gibraltar main']);
    await first.page.close();
    // Back on this device later: the same place.
    const again = await open(browser, { ctx });
    assert.equal(await again.page.inputValue('#photo-place'), 'gb');
    await again.page.selectOption('#photo-place', '*');
    assert.deepEqual((await listed(again.page)).map((g) => g.sector), [
      "Devil's Lake › East Bluff 04 - East Rampart", "Devil's Lake › East Bluff 06 - Balanced Rock",
      'Gibraltar Rock › Main Wall', 'Unsorted: needs a wall',
    ]);
    assert.deepEqual([...first.errors, ...again.errors], []);
    await ctx.close();
  },

  async 'search looks through every place, by name, wall or note'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.fill('#photo-search', 'gibraltar');
    assert.deepEqual(await visibleRows(page), ['Gibraltar main']);
    await page.fill('#photo-search', 'gill');
    assert.deepEqual(await visibleRows(page), ['Gill’s left side']);
    await page.fill('#photo-search', 'ROOF');
    assert.deepEqual(await visibleRows(page), ['Balanced Rock']);
    await page.fill('#photo-search', 'nothing like this');
    assert.equal(await page.textContent('nav#photos .list-empty'), 'No photos match.');
    // Typing keeps the box focused while the list is rebuilt.
    assert.equal(await page.evaluate(() => document.activeElement.id), 'photo-search');
    await page.fill('#photo-search', '');
    assert.equal((await listed(page)).length, 3);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'To do only keeps photos with no lines, starts to draw or refused lines'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.check('#photo-todo');
    assert.deepEqual(await visibleRows(page), ['Pedestal from the left', 'Gill’s left side', 'loose.jpg']);
    assert.ok(!(await page.$('nav#photos .wall-head:has-text("Balanced Rock Wall")')), 'a wall with nothing to do is left out');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a photo opened by link shows its own place'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    await ctx.addInitScript(() => localStorage.setItem('climbid-desk-place', 'dl'));
    const { page, errors } = await open(browser, { ctx, url: 'http://desk.test/?photo=gb1' });
    assert.equal(await page.inputValue('#photo-place'), 'gb');
    assert.equal(await page.textContent('nav#photos .photo.current span'), 'Gibraltar main');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a long list starts with sectors closed, except the open photo’s, and remembers a toggle'(browser) {
    const many = [];
    for (let i = 0; i < 45; i++) many.push(photo(`r${i}`, `Rampart ${i}`, [DL, RAMPART, PEDESTAL]));
    many.push(photo('b0', 'Balanced 0', [DL, BALANCED, BR_WALL]));
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const { page, errors } = await open(browser, { ctx, list: many });
    const openState = async () => Object.fromEntries((await listed(page)).map((g) => [g.sector, g.open]));
    assert.deepEqual(await openState(), { 'East Bluff 04 - East Rampart': true, 'East Bluff 06 - Balanced Rock': false });
    const balancedOpen = () => page.waitForFunction(() => document.querySelector('nav#photos .sector-group[data-key="dl/eb6"]')?.open);
    await page.click('nav#photos .sector-group:has-text("Balanced Rock") > summary');
    await balancedOpen();
    // A rebuild of the list keeps it open.
    await page.evaluate(() => renderPhotoList());
    assert.equal((await openState())['East Bluff 06 - Balanced Rock'], true);
    await page.reload();
    await page.waitForSelector('nav#photos .photo.current');
    await balancedOpen();
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'one place needs no picker'(browser) {
    const list = photos().filter((p) => p.id !== 'gb1');
    const { ctx, page, errors } = await open(browser, { list });
    assert.equal(await page.isVisible('#photo-place'), false);
    assert.equal(await page.isVisible('#photo-search'), true);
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
