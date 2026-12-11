// Browser tests for the desk's gold test set panel (issue 94): it loads only
// when opened, lists each formation's gold photos against the target (short
// ones as the server sorted them), says when lines on test photos don't count,
// and says so when it can't load. The server is faked with Playwright routes.
//
//   node crates/server/web/tests/desk_gold.cjs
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
const line = (uuid, name, x) => ({ climb_uuid: uuid, climb_name: name, points: [[x, 0.9], [x + 0.05, 0.3]], start: 'ground', end: 'top' });
const sidecar = (id, lines) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference' }, lines, updated_at: '2026-12-05T10:00:00Z' });
const CLIMBS = [{ uuid: 'c-left', name: 'Left Crack', grade: '5.6' }, { uuid: 'c-mid', name: 'Middle Way', grade: '5.8' }];

/** A fake desk server. `check` is the stored check for c-left, or null; `fail` makes PUT checks refuse. */
async function fakeServer(page, { check = null, fail = false, gold = null } = {}) {
  const s = { golds: 0, saved: { p1: [line('c-left', 'Left Crack', 0.3)] }, version: { p1: 1 }, check, calls: [] };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') return json([{ id: 'p1', rel: 'p1.jpg', area: null, name: 'Pine Wall', status: 'ok', lines: 1 }]);
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    if (p === '/api/gold') {
      s.golds++;
      return gold ? json(gold) : json({ error: 'database is locked' }, 500);
    }
    const cm = /^\/api\/photos\/p1\/checks\/([^/]+)$/.exec(p);
    if (cm) {
      const climb = decodeURIComponent(cm[1]);
      s.calls.push({ m, climb, body: req.postData() ? JSON.parse(req.postData()) : null });
      if (m === 'PUT') {
        if (fail) return json({ error: "p1 has no saved line for c-left; save it first" }, 404);
        s.check = { checked_on: JSON.parse(req.postData()).checked_on, by: 'perry@example.com', current: true };
        return json(s.check);
      }
      if (m === 'DELETE') { const had = !!s.check; s.check = null; return route.fulfill({ status: had ? 204 : 404, body: '' }); }
    }
    const mm = /^\/api\/photos\/(p1)\/(\w+)$/.exec(p);
    if (!mm) return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
    const [, id, what] = mm;
    if (what === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (what === 'climbs') return json({ tagged: CLIMBS, areas: [], area_name: 'Pine Wall' });
    if (what === 'origins') {
      return json(s.saved[id].map((l) => ({
        photo_id: id, photo_name: 'Pine Wall', climb_uuid: l.climb_uuid, status: 'newest', kind: 'drawn', at: '2026-12-05T10:00:00Z',
        ...(l.climb_uuid === 'c-left' && s.check ? { check: s.check } : {}),
      })));
    }
    if (what === 'history') return json({ versions: [], more: false });
    if (what === 'annotation' && m === 'GET') return json({ sidecar: sidecar(id, s.saved[id]), saved: true, issues: [], version: `v${s.version[id]}` });
    if (what === 'annotation' && m === 'PUT') {
      const body = JSON.parse(req.postData());
      s.saved[id] = body.lines; s.version[id]++;
      // Like the server: a check of a line that changed is no longer current.
      if (s.check) s.check = { ...s.check, current: false };
      return json({ saved: true, issues: [], sidecar: sidecar(id, body.lines), version: `v${s.version[id]}` });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser, opts) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.dismiss());
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.querySelectorAll('#lines > li .origin').length > 0);
  return { ctx, page, server, errors };
}

const pick = (page, name) => page.click(`#lines > li:has-text("${name}")`);
const stateText = (page) => page.textContent('#check-state');
const today = (page) => page.evaluate(() => localDay());

const GOLD = {
  per_area: 2,
  areas: [
    { area_uuid: 'a2', area_name: 'Pedestal', references: 3, test_photos: 2, gold_photos: 1, gold_lines: 4, not_gold_lines: 1 },
    { area_uuid: null, area_name: null, references: 0, test_photos: 0, gold_photos: 0, gold_lines: 0, not_gold_lines: 0 },
    { area_uuid: 'a1', area_name: 'Flatiron', references: 5, test_photos: 2, gold_photos: 2, gold_lines: 1, not_gold_lines: 0 },
  ],
};

const tests = {
  async 'the panel loads when opened and lists each formation against the target'(browser) {
    const { ctx, page, server, errors } = await open(browser, { gold: GOLD });
    assert.equal(server.golds, 0, 'not loaded until opened');
    await page.click('#gold > summary');
    await page.waitForFunction(() => document.querySelectorAll('#gold-list li').length === 3);
    const rows = await page.$$eval('#gold-list li', (ls) => ls.map((l) => [l.className, l.textContent]));
    assert.deepEqual(rows, [
      ['gold-short', 'Pedestal 1 of 2 gold, 4 lines (1 carried or guessed, not counted) · 3 references'],
      ['gold-short', 'No area yet 0 of 2 gold · 0 references'],
      ['gold-ok', 'Flatiron 2 of 2 gold, 1 line · 5 references'],
    ]);
    assert.equal(await page.textContent('#gold-per-area'), '2');
    assert.equal(server.golds, 1);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a failed load says so'(browser) {
    const { ctx, page, errors } = await open(browser, { gold: null });
    await page.click('#gold > summary');
    await page.waitForFunction(() => /Couldn't load/.test(document.getElementById('gold-list').textContent));
    assert.match(await page.textContent('#gold-list'), /database is locked/);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the suggest page has no gold panel'(browser) {
    const { ctx, page } = await open(browser, { gold: GOLD });
    await page.evaluate(() => { document.body.dataset.mode = 'suggest'; });
    assert.equal(await page.isVisible('#gold'), false);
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
  if (failed) process.exit(1);
})();
