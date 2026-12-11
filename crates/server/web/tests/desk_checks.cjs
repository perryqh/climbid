// Browser tests for "checked at the crag" (issue 93): a saved line can be
// marked checked today (the phone's own day), the line list and its panel say
// so, a line changed since says its check is out of date, a check can be
// cleared, and an unsaved line can't be checked. The server is faked with
// Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_checks.cjs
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
async function fakeServer(page, { check = null, fail = false } = {}) {
  const s = { saved: { p1: [line('c-left', 'Left Crack', 0.3)] }, version: { p1: 1 }, check, calls: [] };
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

const tests = {
  async 'a saved line is checked today and says so in its panel and the list'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await pick(page, 'Left Crack');
    assert.equal(await stateText(page), 'Not checked at the crag.');
    assert.equal(await page.isHidden('#uncheck-line'), true);
    await page.click('#check-line');
    await page.waitForFunction(() => /Checked at the crag \d/.test(document.getElementById('check-state').textContent));
    const day = await today(page);
    assert.match(day, /^\d{4}-\d{2}-\d{2}$/);
    assert.deepEqual(server.calls, [{ m: 'PUT', climb: 'c-left', body: { checked_on: day } }]);
    assert.equal(await stateText(page), `Checked at the crag ${day} by perry@example.com.`);
    assert.equal(await page.isDisabled('#check-line'), true, 'already checked today');
    assert.equal(await page.isVisible('#uncheck-line'), true);
    assert.match(await page.textContent('#lines > li:has-text("Left Crack") .origin'), new RegExp(`checked at the crag ${day}`));
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a line changed since its check says the check is out of date'(browser) {
    const { ctx, page, errors } = await open(browser, { check: { checked_on: '2026-11-30', current: true } });
    await pick(page, 'Left Crack');
    assert.equal(await stateText(page), 'Checked at the crag 2026-11-30.');
    // Moved and saved: the server now calls the check out of date.
    await page.evaluate(() => { cur.sidecar.lines[0].points[0] = [0.31, 0.88]; });
    await pick(page, 'Left Crack');
    assert.equal(await stateText(page), 'Save this line before marking it checked.');
    assert.equal(await page.isDisabled('#check-line'), true);
    await page.click('#save');
    await page.waitForFunction(() => /saved/i.test(document.getElementById('save-status').textContent));
    await page.waitForFunction(() => !/checked at the crag/.test(document.querySelector('#lines > li .origin').textContent));
    await pick(page, 'Left Crack');
    assert.equal(await stateText(page), 'Checked at the crag 2026-11-30, but the line has changed since.');
    assert.equal(await page.isDisabled('#check-line'), false, 'can be checked again');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a check is cleared'(browser) {
    const { ctx, page, server, errors } = await open(browser, { check: { checked_on: '2026-11-30', current: true } });
    await pick(page, 'Left Crack');
    await page.click('#uncheck-line');
    await page.waitForFunction(() => document.getElementById('check-state').textContent === 'Not checked at the crag.');
    assert.equal(server.calls.at(-1).m, 'DELETE');
    assert.equal(await page.isHidden('#uncheck-line'), true);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a refused check says why and nothing changes'(browser) {
    const { ctx, page, errors } = await open(browser, { fail: true });
    await pick(page, 'Left Crack');
    await page.click('#check-line');
    await page.waitForFunction(() => /^Not checked:/.test(document.getElementById('check-state').textContent));
    assert.match(await stateText(page), /save it first/);
    assert.equal(await page.isHidden('#uncheck-line'), true);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the suggest page has no check button'(browser) {
    const { ctx, page } = await open(browser);
    await page.evaluate(() => { document.body.dataset.mode = 'suggest'; });
    await pick(page, 'Left Crack');
    assert.equal(await page.isVisible('#line-check'), false);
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
