// Browser tests for how the desk looks: the app's colours, the title, a small
// picture on each photo row, and buttons big enough for a finger on a phone.
// The server is faked with Playwright routes, so this needs only the files in
// crates/server/web.
//
//   node crates/server/web/tests/desk_look.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
// A 1x1 grey PNG.
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const PHOTOS = [
  { id: 'p1', rel: 'p1.jpg', area: { uuid: 'a-pine', name: 'Pine Wall' }, area_from: 'tagged', name: null, status: 'ok', lines: 1, captured_at: '2026-12-02T16:19:23Z' },
  { id: 'p2', rel: 'p2.jpg', area: { uuid: 'a-pine', name: 'Pine Wall' }, area_from: 'tagged', name: null, status: 'none', lines: 0, captured_at: '2026-12-02T16:25:00Z' },
];

/** A fake desk server. p2's thumbnail is missing (404), as for a photo file that's gone. */
async function fakeServer(page) {
  const thumbs = [];
  await page.route('http://desk.test/**', async (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') return json(PHOTOS);
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const m = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (m) {
      const [, id, rest = ''] = m;
      if (rest === '/thumb') {
        thumbs.push(id);
        return id === 'p1' ? route.fulfill({ contentType: 'image/png', body: IMAGE }) : json({ error: 'no photo' }, 404);
      }
      if (rest === '/image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [], area_name: 'Pine Wall' });
      if (rest === '/annotation') return json({ sidecar: { photo: { width: 40, height: 30, role: 'reference' }, lines: [] }, saved: false, issues: [] });
    }
    return json({ error: `not faked: ${p}` }, 404);
  });
  return { thumbs };
}

async function open(browser, opts = {}) {
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1, colorScheme: 'light', ...opts });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const server = await fakeServer(page);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  return { ctx, page, server, errors };
}

const tests = {
  async titledDeskInTheAppsColours(browser) {
    const { ctx, page, errors } = await open(browser);
    assert.equal(await page.locator('header strong').textContent(), 'Desk');
    const look = await page.evaluate(() => ({
      header: getComputedStyle(document.querySelector('header')).backgroundColor,
      body: getComputedStyle(document.body).backgroundColor,
      save: getComputedStyle(document.getElementById('save')).backgroundColor,
    }));
    assert.equal(look.header, 'rgb(36, 56, 46)', 'pine header, as the app');
    assert.equal(look.body, 'rgb(243, 236, 226)', 'sand page, as the app');
    assert.equal(look.save, 'rgb(194, 78, 47)', 'terracotta Save, as the app');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async darkUsesTheAppsDarkColours(browser) {
    const { ctx, page } = await open(browser, { colorScheme: 'dark' });
    const header = await page.evaluate(() => getComputedStyle(document.querySelector('header')).backgroundColor);
    assert.equal(header, 'rgb(27, 42, 34)');
    await ctx.close();
  },

  async eachPhotoRowHasASmallPicture(browser) {
    const { ctx, page, server } = await open(browser);
    await page.waitForFunction(() => document.querySelectorAll('nav#photos .photo .thumb').length === 2);
    await page.waitForFunction(() => {
      const t = document.querySelector('nav#photos .photo[data-id="p1"] .thumb, nav#photos .photo .thumb');
      return t && t.complete;
    });
    const rows = await page.$$eval('nav#photos .photo', (bs) => bs.map((b) => {
      const t = b.querySelector('.thumb');
      const r = t.getBoundingClientRect(), br = b.getBoundingClientRect();
      return { src: t.getAttribute('src'), w: r.width, h: r.height, inside: r.left >= br.left && r.bottom <= br.bottom, alt: t.alt };
    }));
    assert.deepEqual(rows.map((r) => r.src).sort(), ['api/photos/p1/thumb', 'api/photos/p2/thumb']);
    for (const r of rows) {
      assert.equal(r.w, 48); assert.equal(r.h, 48);
      assert.ok(r.inside, 'the picture sits inside its row');
      assert.equal(r.alt, '', 'decorative: the row already says which photo');
    }
    // A missing thumbnail hides, rather than showing a broken image.
    await page.waitForFunction(() => [...document.querySelectorAll('nav#photos .photo .thumb')].some((t) => t.style.visibility === 'hidden'));
    assert.ok(server.thumbs.includes('p1') && server.thumbs.includes('p2'));
    await ctx.close();
  },

  async fingerSizedButtonsOnATouchScreen(browser) {
    const { ctx, page } = await open(browser, { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
    const small = await page.$$eval('header button, aside button', (bs) => bs
      .filter((b) => b.offsetParent && getComputedStyle(b).visibility !== 'hidden')
      .map((b) => [b.id || b.textContent.trim(), b.getBoundingClientRect().height])
      .filter(([, h]) => h < 44));
    assert.deepEqual(small, [], `every visible button is at least 44 px tall: ${JSON.stringify(small)}`);
    // No keyboard on a phone, so no Keys button.
    assert.equal(await page.locator('#help-toggle').isVisible(), false);
    await ctx.close();
  },

  async keysButtonStaysWithAMouse(browser) {
    const { ctx, page } = await open(browser);
    assert.equal(await page.locator('#help-toggle').isVisible(), true);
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
