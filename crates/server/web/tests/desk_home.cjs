// Browser tests for the desk's way back to the home page: the web desk at
// /desk/ has a "‹ ClimbID" link to /app, the local desk at / has none, and
// leaving by that link keeps the open photo's unsaved lines as a draft. The
// server is faked with Playwright routes, so this needs only the files in
// crates/server/web.
//
//   node crates/server/web/tests/desk_home.cjs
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
const CLIMBS = [{ uuid: 'c-left', name: 'Left Crack', grade: '5.6' }];
const sidecar = (id) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference' }, lines: [], updated_at: '2026-12-05T10:00:00Z' });

/** A fake server with the desk at `prefix` ('' or '/desk') and a home page at /app. */
async function fakeServer(page, prefix) {
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const full = new URL(req.url()).pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (full === '/app') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>home</title><h1>Home</h1>' });
    if (!full.startsWith(prefix + '/')) return route.fulfill({ status: 404, body: 'not faked: ' + full });
    const p = full.slice(prefix.length);
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') return json([{ id: 'p1', rel: 'p1.jpg', area: null, name: 'Pine Wall', status: 'none', lines: 0, starts: 0 }]);
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const mm = /^\/api\/photos\/(p\d)\/(\w+)$/.exec(p);
    if (!mm) return route.fulfill({ status: 404, body: 'not faked: ' + full });
    const [, id, what] = mm;
    if (what === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (what === 'climbs') return json({ tagged: CLIMBS, areas: [], area_name: 'Pine Wall' });
    if (what === 'origins') return json([]);
    if (what === 'history') return json({ versions: [], more: false });
    if (what === 'annotation' && req.method() === 'GET') return json({ sidecar: sidecar(id), saved: false, issues: [], version: null });
    return route.fulfill({ status: 404, body: 'not faked: ' + req.method() + ' ' + full });
  });
}

async function open(browser, prefix) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const dialogs = [];
  page.on('dialog', (d) => { dialogs.push(d.type()); d.accept(); });
  await fakeServer(page, prefix);
  await page.goto(`http://desk.test${prefix}/`);
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('img').naturalWidth > 0);
  return { ctx, page, errors, dialogs };
}

const tests = {
  async 'the web desk links back to the home page'(browser) {
    const { ctx, page, errors } = await open(browser, '/desk');
    const home = page.locator('header a#home');
    assert.equal(await home.isVisible(), true);
    assert.equal(await home.getAttribute('href'), '/app');
    assert.equal((await home.textContent()).trim(), '‹ ClimbID');
    await home.click();
    await page.waitForURL('http://desk.test/app');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the local desk has no home link'(browser) {
    const { ctx, page, errors } = await open(browser, '');
    assert.equal(await page.locator('#home').count(), 0);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'leaving by the home link keeps unsaved lines as a draft'(browser) {
    const { ctx, page, errors, dialogs } = await open(browser, '/desk');
    await page.click('#tagged li:has-text("Left Crack")');
    const box = await page.locator('#img').boundingBox();
    for (const [u, v] of [[0.3, 0.9], [0.35, 0.3]]) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
    await page.click('#tool-done');
    assert.equal(await page.isVisible('#dirty'), true);
    await page.click('#home');
    await page.waitForURL('http://desk.test/app');
    // Drafts are kept on the device, so the browser didn't need to ask.
    assert.deepEqual(dialogs, []);
    await page.goBack();
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
    await page.waitForFunction(() => /Unsaved changes from .* are back/.test(document.getElementById('hint').textContent));
    assert.equal(await page.isVisible('#dirty'), true);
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
