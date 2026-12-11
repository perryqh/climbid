// Browser tests for linking local climbs to OpenBeta (issue 95): the panel
// lists local climbs drawn on photos with OpenBeta climbs of the same name, a
// link asks first and then says how many photos moved (and which kept both),
// a refusal says why, and an open photo that moved is reloaded. The server is
// faked with Playwright routes.
//
//   node crates/server/web/tests/desk_aliases.cjs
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
async function fakeServer(page, { check = null, fail = false, gold = null, refuse = false } = {}) {
  const s = { golds: 0, aliasPuts: [], linked: false, saved: { p1: [line('c-left', 'Left Crack', 0.3)] }, version: { p1: 1 }, check, calls: [] };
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
    if (p === '/api/aliases' && m === 'GET') {
      return json({
        aliases: s.linked ? [{ local_uuid: 'local:pedestal-route', climb_uuid: 'ob-ped', at: '2026-12-08T21:00:00Z' }] : [],
        local: s.linked ? [] : [
          { local_uuid: 'local:pedestal-route', name: 'Pedestal Route', photos: 2,
            candidates: [{ climb_uuid: 'ob-ped', name: 'Pedestal Route', area_name: 'Pedestal Buttress', grade: '5.8' }] },
          { local_uuid: 'local:mystery', name: 'Mystery', photos: 1, candidates: [] },
        ],
      });
    }
    const am = /^\/api\/aliases\/(.+)$/.exec(p);
    if (am && m === 'PUT') {
      s.aliasPuts.push({ local: decodeURIComponent(am[1]), body: JSON.parse(req.postData()) });
      if (refuse) return json({ error: "Pedestal Route isn't on one of your crags" }, 403);
      s.linked = true;
      s.saved.p1 = s.saved.p1.map((l) => (l.climb_uuid === 'c-left' ? { ...l, climb_uuid: 'ob-ped', climb_name: 'Pedestal Route' } : l));
      return json({ alias: { local_uuid: decodeURIComponent(am[1]), climb_uuid: 'ob-ped', at: 'x' }, moved: ['p1'], both: ['p2'] });
    }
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

const tests = {
  async 'local climbs are listed with OpenBeta climbs of the same name'(browser) {
    const { ctx, page, errors } = await open(browser);
    await page.click('#aliases > summary');
    await page.waitForFunction(() => document.querySelectorAll('#alias-list li').length === 2);
    const rows = await page.$$eval('#alias-list li', (ls) => ls.map((l) => l.textContent));
    assert.deepEqual(rows, [
      'Pedestal Route (2 photos) Same as Pedestal Route, Pedestal Buttress (5.8)',
      'Mystery (1 photo) · no OpenBeta climb of that name yet',
    ]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'linking asks first, then moves the lines and reloads the open photo'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const page = await ctx.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    const dialogs = [];
    let accept = false;
    page.on('dialog', (d) => { dialogs.push(d.message()); if (accept) d.accept(); else d.dismiss(); });
    const server = await fakeServer(page);
    await page.goto('http://desk.test/');
    await page.waitForFunction(() => document.querySelectorAll('#lines > li .origin').length > 0);
    await page.click('#aliases > summary');
    await page.waitForSelector('.alias-link');
    // Cancelled: nothing sent.
    await page.click('.alias-link');
    assert.equal(dialogs.length, 1);
    assert.match(dialogs[0], /Move every Pedestal Route line on this crag to OpenBeta's Pedestal Route\?/);
    assert.equal(server.aliasPuts.length, 0);
    // Confirmed.
    accept = true;
    await page.click('.alias-link');
    await page.waitForFunction(() => /^Linked/.test(document.getElementById('alias-status').textContent));
    assert.deepEqual(server.aliasPuts, [{ local: 'local:pedestal-route', body: { climb_uuid: 'ob-ped' } }]);
    assert.equal(await page.textContent('#alias-status'),
      'Linked: lines moved on 1 photo. 1 photo already had Pedestal Route and kept both lines.');
    // The open photo moved, so it was read again with the new id.
    await page.waitForFunction(() => cur.sidecar.lines.some((l) => l.climb_uuid === 'ob-ped'));
    await page.waitForFunction(() => /local:pedestal-route → ob-ped/.test(document.getElementById('alias-list').textContent));
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a refused link says why'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const page = await ctx.newPage();
    page.on('dialog', (d) => d.accept());
    const server = await fakeServer(page, { refuse: true });
    await page.goto('http://desk.test/');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
    await page.click('#aliases > summary');
    await page.waitForSelector('.alias-link');
    await page.click('.alias-link');
    await page.waitForFunction(() => /^Not linked/.test(document.getElementById('alias-status').textContent));
    assert.match(await page.textContent('#alias-status'), /isn't on one of your crags/);
    assert.equal(server.aliasPuts.length, 1);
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
