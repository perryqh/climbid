// Browser tests for saving from a stale copy (refused, then reload) and for the
// "Earlier versions" panel on the desk. The server is faked with Playwright
// routes that keep versions and history like the real one, so this needs only
// the files in crates/server/web.
//
//   node crates/server/web/tests/desk_versions.cjs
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
// A 1x1 grey PNG, drawn at the sidecar's size.
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

const line = (uuid, name, x) => ({ climb_uuid: uuid, climb_name: name, points: [[x, 0.9], [x + 0.05, 0.3]], start: 'ground', end: 'top' });
const sidecar = (lines, at) => ({ schema: 'climbid-engine/topo@1', photo: { id: 'p1', width: W, height: H, role: 'reference' }, lines, updated_at: at });

/**
 * A fake desk server with one photo. `saved` is the current sidecar (null:
 * none yet), `history` the versions it replaced, oldest first. Saves check
 * If-Match / If-None-Match the way the real server does.
 */
async function fakeServer(page, { saved = null, history = [] } = {}) {
  const s = { saved, history, version: saved ? 1 : 0, puts: [], seq: 100 };
  s.otherSave = (lines) => {
    if (s.saved) s.history.push({ seq: ++s.seq, ...s.saved, replaced_at: '2026-12-05T10:00:00Z' });
    s.saved = sidecar(lines, '2026-12-05T10:00:00Z');
    s.version++;
  };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    const v = () => (s.saved ? `v${s.version}` : null);
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') {
      return json([{ id: 'p1', rel: 'p1.jpg', area: { uuid: 'a-pine', name: 'Pine Wall' }, area_from: 'tagged', name: null, status: s.saved ? 'ok' : 'none', lines: s.saved ? s.saved.lines.length : 0 }]);
    }
    if (p === '/api/trash') return json([]);
    if (p === '/api/areas') return json([]);
    if (p === '/api/photos/p1/image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (p === '/api/photos/p1/climbs') return json({ tagged: [], areas: [], area_name: 'Pine Wall' });
    if (p === '/api/photos/p1/origins') return json([]);
    if (p === '/api/photos/p1/history') {
      const versions = [...s.history].reverse().map((h) => ({ seq: h.seq, saved_at: h.updated_at, replaced_at: h.replaced_at, lines: h.lines, ...(h.rock_mask ? { rock_mask: h.rock_mask } : {}) }));
      return json({ versions, more: false });
    }
    if (p === '/api/photos/p1/annotation' && m === 'GET') {
      return json({ sidecar: s.saved || sidecar([], ''), saved: !!s.saved, issues: [], version: v() });
    }
    if (p === '/api/photos/p1/annotation' && m === 'PUT') {
      const h = req.headers();
      const body = JSON.parse(req.postData());
      s.puts.push({ ifMatch: h['if-match'] || null, ifNoneMatch: h['if-none-match'] || null, lines: body.lines, rock_mask: body.rock_mask });
      const stale = h['if-match'] ? h['if-match'] !== `"${v()}"` : h['if-none-match'] === '*' && !!s.saved;
      if (stale) {
        return json({ saved: false, stale: true, sidecar: null, issues: [{ level: 'error', at: '(save)', message: 'Someone else saved this photo after you opened it. Reload it to see their lines; your changes were not saved.' }] }, 409);
      }
      s.otherSave(body.lines);
      if (body.rock_mask) s.saved.rock_mask = body.rock_mask;
      return json({ saved: true, issues: [], sidecar: s.saved, version: v() });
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
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('issues').textContent.length > 0);
  return { ctx, page, server, errors };
}

const lineNames = (page) => page.$$eval('#lines > li', (ls) => ls.map((l) => l.children[1].textContent.trim()));
const isDirty = (page) => page.isVisible('#dirty');

/** Makes the open photo dirty: changes the first line's note. */
async function touch(page, note) {
  await page.click('#lines > li');
  await page.fill('#note', note);
  await page.dispatchEvent('#note', 'change');
  await page.waitForFunction(() => !document.getElementById('dirty').hidden);
}

const ONE = { saved: sidecar([line('c-left', 'Left Crack', 0.3)], '2026-12-04T15:00:00Z') };

const tests = {
  async 'a first save says nothing was there, the next sends the version it started from'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await page.evaluate(() => pickClimb({ uuid: 'c-left', name: 'Left Crack' }));
    await page.click('#overlay', { position: { x: 10, y: 25 }, force: true });
    await page.click('#overlay', { position: { x: 12, y: 5 }, force: true });
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('dirty').hidden);
    assert.equal(server.puts[0].ifNoneMatch, '*');
    assert.equal(server.puts[0].ifMatch, null);
    await touch(page, 'first note');
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('dirty').hidden);
    assert.equal(server.puts[1].ifMatch, '"v1"');
    await touch(page, 'second note');
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('dirty').hidden);
    assert.equal(server.puts[2].ifMatch, '"v2"', 'the version from the last save, not the first load');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a save over someone else\'s newer one is refused and reloading shows their lines'(browser) {
    const { ctx, page, server, errors } = await open(browser, ONE);
    await touch(page, 'mine');
    server.otherSave([line('c-left', 'Left Crack', 0.5), line('c-right', 'Right Face', 0.7)]);
    let asked = '';
    page.once('dialog', (d) => { asked = d.message(); d.accept(); });
    await page.click('#save');
    await page.waitForFunction(() => document.querySelectorAll('#lines > li').length === 2);
    assert.match(asked, /Someone else saved this photo/);
    assert.match(asked, /Reload/);
    assert.deepEqual(await lineNames(page), ['Left Crack', 'Right Face']);
    assert.equal(await isDirty(page), false);
    // The reloaded copy saves cleanly from their version.
    await touch(page, 'after reload');
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('dirty').hidden);
    assert.equal(server.puts.at(-1).ifMatch, '"v2"', 'their version, read on reload');
    assert.equal(server.puts.length, 2);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'choosing not to reload keeps the edits on screen, unsaved'(browser) {
    const { ctx, page, server, errors } = await open(browser, ONE);
    await touch(page, 'mine');
    server.otherSave([line('c-right', 'Right Face', 0.7)]);
    page.once('dialog', (d) => d.dismiss());
    await page.click('#save');
    await page.waitForFunction(() => /Someone else saved/.test(document.getElementById('issues').textContent));
    assert.deepEqual(await lineNames(page), ['Left Crack']);
    assert.equal(await page.inputValue('#note'), 'mine');
    assert.equal(await isDirty(page), true);
    assert.equal(server.saved.lines[0].climb_name, 'Right Face', 'their save stands');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'earlier versions list newest first, and using one is an unsaved edit that Save restores'(browser) {
    const history = [
      { seq: 1, ...sidecar([line('c-left', 'Left Crack', 0.2)], '2026-12-03T09:00:00Z'), replaced_at: '2026-12-03T12:00:00Z' },
      { seq: 2, ...sidecar([line('c-left', 'Left Crack', 0.3), line('c-right', 'Right Face', 0.6)], '2026-12-03T12:00:00Z'), replaced_at: '2026-12-04T15:00:00Z', rock_mask: [[0, 0], [1, 0], [1, 1]] },
    ];
    const { ctx, page, server, errors } = await open(browser, { ...ONE, history });
    assert.ok(await page.isHidden('#history-list li'), 'not fetched until opened');
    await page.click('#history summary');
    await page.waitForFunction(() => document.querySelectorAll('#history-list li').length === 2);
    const rows = await page.$$eval('#history-list li small', (s) => s.map((x) => x.textContent));
    assert.deepEqual(rows, ['2 lines: Left Crack, Right Face', '1 line: Left Crack']);

    await page.click('#history-list li:first-child button');
    assert.deepEqual(await lineNames(page), ['Left Crack', 'Right Face']);
    assert.equal(await isDirty(page), true);
    assert.match(await page.textContent('#hint'), /Save to restore/);
    assert.equal(server.puts.length, 0, 'nothing saved until Save');
    // Undo goes back to what is saved now.
    await page.click('#undo');
    assert.deepEqual(await lineNames(page), ['Left Crack']);
    await page.click('#redo');

    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('dirty').hidden);
    const put = server.puts[0];
    assert.equal(put.ifMatch, '"v1"');
    assert.deepEqual(put.lines.map((l) => l.climb_name), ['Left Crack', 'Right Face']);
    assert.deepEqual(put.lines[0].points, [[0.3, 0.9], [0.35, 0.3]]);
    assert.deepEqual(put.rock_mask, [[0, 0], [1, 0], [1, 1]]);
    // The list refreshes: the version just replaced is now the newest earlier one.
    await page.waitForFunction(() => document.querySelectorAll('#history-list li').length === 3);
    assert.equal(await page.textContent('#history-list li:first-child small'), '1 line: Left Crack');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'using a version without a rock mask clears the mask'(browser) {
    const saved = { ...sidecar([line('c-left', 'Left Crack', 0.3)], '2026-12-04T15:00:00Z'), rock_mask: [[0, 0], [1, 0], [1, 1]] };
    const history = [{ seq: 1, ...sidecar([], '2026-12-03T09:00:00Z'), replaced_at: '2026-12-04T15:00:00Z' }];
    const { ctx, page, server, errors } = await open(browser, { saved, history });
    await page.click('#history summary');
    await page.waitForFunction(() => document.querySelectorAll('#history-list li button').length === 1);
    assert.equal(await page.textContent('#history-list li small'), 'No lines');
    await page.click('#history-list li button');
    assert.deepEqual(await lineNames(page), []);
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('dirty').hidden);
    assert.deepEqual(server.puts[0].lines, []);
    assert.equal(server.puts[0].rock_mask, undefined);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a photo with no earlier versions says so'(browser) {
    const { ctx, page, errors } = await open(browser, ONE);
    await page.click('#history summary');
    await page.waitForFunction(() => /No earlier versions yet/.test(document.getElementById('history-list').textContent));
    assert.equal(await page.$$eval('#history-list button', (b) => b.length), 0);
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
