// Browser tests for saving on the desk: what Save covers, what it says when it
// can't save, the saved/unsaved mark on each line and photo, drafts kept on the
// device across photos and reloads, and Save all. The server is faked with
// Playwright routes, so this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_save.cjs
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

const startOnly = (uuid, name, at) => ({ climb_uuid: uuid, climb_name: name, points: [at], start: 'ground', end: 'top' });
const line = (uuid, name, x) => ({ climb_uuid: uuid, climb_name: name, points: [[x, 0.9], [x + 0.05, 0.3]], start: 'ground', end: 'top' });
const sidecar = (id, lines) => ({ schema: 'climbid-engine/topo@1', photo: { id, width: W, height: H, role: 'reference' }, lines, updated_at: '2026-12-05T10:00:00Z' });
const CLIMBS = [
  { uuid: 'c-left', name: 'Left Crack', grade: '5.6' },
  { uuid: 'c-mid', name: 'Middle Way', grade: '5.8' },
  { uuid: 'c-right', name: 'Right Arete', grade: '5.9' },
];

/**
 * A fake desk server. `saved` maps photo id -> its saved lines (missing: none
 * yet). `onPut(id, body)` may answer a save itself (return { status, json }),
 * or return 'hang' to never answer; otherwise the save succeeds.
 */
async function fakeServer(page, { saved = {}, onPut = null } = {}) {
  const s = { saved: { ...saved }, version: {}, puts: [] };
  for (const id of Object.keys(s.saved)) s.version[id] = 1;
  const ids = ['p1', 'p2'];
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') {
      return json(ids.map((id) => ({
        id, rel: `${id}.jpg`, area: null, name: id === 'p1' ? 'Pine Wall' : 'Oak Wall',
        status: s.saved[id] ? 'ok' : 'none',
        lines: (s.saved[id] || []).filter((l) => l.points.length >= 2).length,
        starts: (s.saved[id] || []).filter((l) => l.points.length === 1).length,
      })));
    }
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const mm = /^\/api\/photos\/(p\d)\/(\w+)$/.exec(p);
    if (!mm) return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
    const [, id, what] = mm;
    const v = () => (s.saved[id] ? `v${s.version[id]}` : null);
    if (what === 'image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
    if (what === 'climbs') return json({ tagged: CLIMBS, areas: [], area_name: 'Pine Wall' });
    if (what === 'origins') return json([]);
    if (what === 'history') return json({ versions: [], more: false });
    if (what === 'annotation' && m === 'GET') {
      return json({ sidecar: sidecar(id, s.saved[id] || []), saved: !!s.saved[id], issues: [], version: v() });
    }
    if (what === 'annotation' && m === 'PUT') {
      const h = req.headers();
      const body = JSON.parse(req.postData());
      s.puts.push({ id, ifMatch: h['if-match'] || null, ifNoneMatch: h['if-none-match'] || null, lines: body.lines });
      const own = onPut && onPut(id, body);
      if (own === 'hang') return; // never answers
      if (own) return json(own.json, own.status);
      const stale = h['if-match'] ? h['if-match'] !== `"${v()}"` : h['if-none-match'] === '*' && !!s.saved[id];
      if (stale) return json({ saved: false, stale: true, issues: [{ level: 'error', at: '(save)', message: 'stale' }] }, 409);
      s.saved[id] = body.lines;
      s.version[id] = (s.version[id] || 0) + 1;
      return json({ saved: true, issues: [], sidecar: sidecar(id, body.lines), version: v() });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser, opts = {}, viewport = { width: 1440, height: 900 }) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const dialogs = [];
  page.on('dialog', (d) => { dialogs.push(d.message()); d.dismiss(); });
  const server = await fakeServer(page, opts);
  await page.goto('http://desk.test/' + (opts.query || ''));
  await ready(page);
  return { ctx, page, server, errors, dialogs };
}

async function ready(page) {
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  await page.waitForFunction(() => document.getElementById('img').naturalWidth > 0);
}

/** Picks a climb in the list and taps `pts` (fractions of the photo) up the stage. */
async function draw(page, name, pts) {
  await page.click(`#tagged li:has-text("${name}")`);
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of pts) await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
  await page.click('#tool-done');
}

const states = (page) => page.$$eval('#lines > li', (ls) => ls.map((l) => [l.children[1].textContent.trim(), l.querySelector('.state')?.textContent]));
const status = (page) => page.textContent('#save-status');
const waitStatus = (page, re) => page.waitForFunction((src) => new RegExp(src).test(document.getElementById('save-status').textContent), re.source);

const tests = {
  async 'a climb picked but not drawn no longer blocks the save; it stays marked unsaved'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    // Tapping a climb adds it with no points yet: the server refuses such a line.
    await page.click('#tagged li:has-text("Middle Way")');
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.equal(server.puts.length, 1);
    assert.deepEqual(server.puts[0].lines.map((l) => l.climb_name), ['Left Crack']);
    assert.match(await status(page), /Not saved yet: Middle Way \(no points yet; tap its start or delete it\)/);
    assert.deepEqual(await states(page), [['Left Crack', 'saved'], ['Middle Way', 'not saved: no points yet']]);
    assert.equal(await page.isVisible('#dirty'), true);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'one tap saves as a start only, marked as such'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Middle Way', [[0.4, 0.9]]);
    assert.equal(await page.textContent('#lines > li .count'), 'start only');
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.deepEqual(server.puts[0].lines.map((l) => [l.climb_name, l.points]), [['Middle Way', [[0.4, 0.9]]]]);
    assert.doesNotMatch(await status(page), /Not saved yet/);
    assert.deepEqual(await states(page), [['Middle Way', 'saved']]);
    assert.equal(await page.isVisible('#dirty'), false);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a start tapped at the crag shows as a dot, and drawing carries on up from it'(browser) {
    const { ctx, page, server, errors } = await open(browser, { saved: { p1: [line('c-left', 'Left Crack', 0.2), startOnly('c-mid', 'Middle Way', [0.5, 0.92])] } });
    // The photo list says what's left to draw.
    assert.match(await page.textContent('nav#photos .photo.current'), /1 line, 1 start to draw/);
    assert.deepEqual(await states(page), [['Left Crack', 'saved'], ['Middle Way', 'saved']]);
    assert.equal(await page.textContent('#lines > li:nth-child(2) .count'), 'start only');
    // The start is drawn on the photo: its dot and its number badge.
    const dots = await page.$$eval('#overlay g:nth-of-type(2) circle', (cs) => cs.length);
    assert.ok(dots >= 2, `start dot and badge drawn (${dots} circles)`);
    await page.click('#tagged li:has-text("Middle Way")');
    assert.match(await page.textContent('#hint'), /Middle Way starts at its dot/);
    const box = await page.locator('#img').boundingBox();
    await page.mouse.click(box.x + 0.55 * box.width, box.y + 0.4 * box.height);
    await page.mouse.click(box.x + 0.58 * box.width, box.y + 0.1 * box.height);
    await page.click('#tool-done');
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    const mid = server.puts[0].lines.find((l) => l.climb_uuid === 'c-mid');
    assert.equal(mid.points.length, 3);
    assert.deepEqual(mid.points[0], [0.5, 0.92], 'the start stays the first point');
    assert.ok(mid.points[1][1] < mid.points[0][1] && mid.points[2][1] < mid.points[1][1], 'drawn upward from it');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a help-draw link opens its photo with the climb picked, ready to draw'(browser) {
    const { ctx, page, server, errors } = await open(browser, { query: '?photo=p2&climb=c-mid&name=Middle%20Way' });
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current')?.textContent.includes('Oak Wall'));
    await page.waitForFunction(() => document.getElementById('mode').textContent === 'Drawing Middle Way');
    const box = await page.locator('#img').boundingBox();
    await page.mouse.click(box.x + 0.4 * box.width, box.y + 0.9 * box.height);
    await page.mouse.click(box.x + 0.45 * box.width, box.y + 0.3 * box.height);
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.deepEqual(server.puts.map((x) => [x.id, x.lines.map((l) => [l.climb_uuid, l.points.length])]), [['p2', [['c-mid', 2]]]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a help-draw link for a climb not listed on the photo still picks it by name'(browser) {
    const { ctx, page, errors } = await open(browser, { query: '?photo=p2&climb=c-far&name=Far%20Away' });
    await page.waitForFunction(() => document.getElementById('mode').textContent === 'Drawing Far Away');
    assert.equal(await page.evaluate(() => cur.sidecar.lines[0].climb_uuid), 'c-far');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a repeated point from a double tap is dropped before saving'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.3, 0.9], [0.35, 0.3]]);
    const onScreen = await page.evaluate(() => cur.sidecar.lines[0].points.length);
    assert.equal(onScreen, 2, 'the second tap on the same spot adds nothing');
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.equal(server.puts[0].lines[0].points.length, 2);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a refused save says why in the header and marks the line'(browser) {
    const { ctx, page, errors } = await open(browser, {
      onPut: () => ({ status: 422, json: { saved: false, issues: [{ level: 'error', at: 'lines[0].climb_uuid', message: '"c-left" (Left Crack) is not in the pack' }] } }),
    });
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    await page.click('#save');
    await waitStatus(page, /Not saved/);
    assert.match(await status(page), /Not saved: Left Crack: "c-left" \(Left Crack\) is not in the pack/);
    const [[, st]] = await states(page);
    assert.match(st, /^not saved: /);
    assert.equal(await page.isVisible('#dirty'), true);
    assert.equal(await page.textContent('#save'), 'Save');
    assert.equal(await page.isEnabled('#save'), true);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'no signal: the save says so, keeps the lines, and Save works again'(browser) {
    let drop = true;
    const { ctx, page, server, errors } = await open(browser);
    await page.route('http://desk.test/api/photos/p1/annotation', (route) => (drop && route.request().method() === 'PUT' ? route.abort('internetdisconnected') : route.fallback()));
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    await page.click('#save');
    await waitStatus(page, /Not saved/);
    assert.match(await status(page), /No connection to the server\. Your changes are kept on this device; tap Save to try again\./);
    assert.deepEqual(await states(page), [['Left Crack', 'unsaved']]);
    drop = false;
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.equal(server.puts.length, 1);
    assert.deepEqual(await states(page), [['Left Crack', 'saved']]);
    assert.equal(await page.isVisible('#dirty'), false);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a save that never answers gives up and says so'(browser) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const page = await ctx.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.clock.install();
    await fakeServer(page, { onPut: () => 'hang' });
    await page.goto('http://desk.test/');
    await ready(page);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    await page.click('#save');
    await waitStatus(page, /Saving/);
    assert.equal(await page.textContent('#save'), 'Saving…');
    assert.equal(await page.isEnabled('#save'), false);
    assert.equal(await page.textContent('#save-mark'), 'saving…');
    assert.equal(await page.textContent('nav#photos .photo.current .save-mark'), ' saving…');
    await page.clock.runFor(46000);
    await waitStatus(page, /Not saved/);
    assert.match(await status(page), /didn't answer in time/);
    assert.equal(await page.textContent('#save-mark'), 'not saved');
    assert.equal(await page.textContent('nav#photos .photo.current .save-mark'), ' not saved');
    assert.equal(await page.isEnabled('#save'), true);
    assert.equal(await page.isVisible('#dirty'), true);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'each line says whether it is saved; a deleted saved line counts as unsaved'(browser) {
    const { ctx, page, errors } = await open(browser, { saved: { p1: [line('c-left', 'Left Crack', 0.2), line('c-right', 'Right Arete', 0.6)] } });
    assert.deepEqual(await states(page), [['Left Crack', 'saved'], ['Right Arete', 'saved']]);
    assert.equal(await page.isVisible('#dirty'), false);
    await draw(page, 'Middle Way', [[0.4, 0.9], [0.45, 0.3]]);
    assert.deepEqual(await states(page), [['Left Crack', 'saved'], ['Right Arete', 'saved'], ['Middle Way', 'unsaved']]);
    assert.equal(await page.textContent('#dirty'), '1 unsaved');
    // The climb list marks it too.
    assert.equal(await page.textContent('#tagged li:has-text("Middle Way") .state'), 'unsaved');
    assert.equal(await page.textContent('#tagged li:has-text("Left Crack") .state'), 'saved');
    await page.click('#lines > li:has-text("Left Crack")');
    await page.click('#delete-line');
    assert.equal(await page.textContent('#lines-removed'), '1 saved line deleted here, not saved yet');
    assert.equal(await page.textContent('#dirty'), '2 unsaved');
    // Undo back to the saved lines (the delete, two points, the pick): nothing is unsaved.
    for (let i = 0; i < 4; i++) await page.click('#undo');
    assert.equal(await page.isVisible('#dirty'), false);
    assert.equal(await page.isVisible('#lines-removed'), false);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'opening another photo keeps unsaved lines, the list marks the photo, and Save all saves it'(browser) {
    const { ctx, page, server, errors, dialogs } = await open(browser);
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    assert.equal(await page.isVisible('#save-all'), false, 'only the open photo is unsaved');
    await page.click('nav#photos .photo:has-text("Oak Wall")');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current')?.textContent.includes('Oak Wall'));
    assert.deepEqual(dialogs, [], 'no discard question');
    assert.match(await page.textContent('#hint'), /unsaved changes to Pine Wall are kept on this device/);
    assert.equal(await page.textContent('nav#photos .photo:has-text("Pine Wall") .unsaved'), 'unsaved changes');
    assert.equal(await page.isVisible('#save-all'), true);
    assert.equal(await page.textContent('#save-all'), 'Save all (1)');
    // Save covers the open photo only: Oak Wall has nothing to save.
    await page.click('#save');
    await waitStatus(page, /Already saved/);
    assert.equal(server.puts.length, 0);
    // Draw on Oak Wall too, then save both.
    await draw(page, 'Right Arete', [[0.6, 0.9], [0.65, 0.3]]);
    assert.equal(await page.textContent('#save-all'), 'Save all (2)');
    await page.click('#save-all');
    await waitStatus(page, /Saved 2 photos/);
    assert.equal(await page.textContent('nav#photos .photo:has-text("Pine Wall") .save-mark'), ' ✓ saved');
    assert.equal(await page.textContent('nav#photos .photo:has-text("Oak Wall") .save-mark'), ' ✓ saved');
    assert.equal(await page.textContent('#save-mark'), '✓ saved');
    assert.deepEqual(server.puts.map((p) => [p.id, p.lines.map((l) => l.climb_name)]).sort(), [['p1', ['Left Crack']], ['p2', ['Right Arete']]]);
    assert.equal(await page.isVisible('#save-all'), false);
    assert.equal(await page.locator('nav#photos .unsaved').count(), 0);
    assert.equal(await page.evaluate(() => Object.keys(localStorage).filter((k) => k.startsWith('desk-draft:')).length), 0);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Save all shows other photos as queued, then saving, then saved'(browser) {
    let release;
    const gate = new Promise((r) => { release = r; });
    const { ctx, page, errors } = await open(browser);
    // Hold Pine Wall's save so the queue can be seen.
    await page.route('http://desk.test/api/photos/p1/annotation', async (route) => {
      if (route.request().method() === 'PUT') await gate;
      return route.fallback();
    });
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    await page.click('nav#photos .photo:has-text("Oak Wall")');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current')?.textContent.includes('Oak Wall'));
    await draw(page, 'Right Arete', [[0.6, 0.9], [0.65, 0.3]]);
    await page.click('#save-all');
    // The open photo saves first; Pine Wall waits its turn.
    await page.waitForFunction(() => /saving/.test(document.querySelector('nav#photos .photo:not(.current) .save-mark')?.textContent || '')
      || /queued/.test(document.querySelector('nav#photos .photo:not(.current) .save-mark')?.textContent || ''));
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current .save-mark')?.textContent === ' ✓ saved');
    // Pine Wall goes from queued to saving once the open photo's save (and the
    // photo-list refresh after it) is done; wait for it rather than read it at once.
    await page.waitForFunction(() => [...document.querySelectorAll('nav#photos .photo')]
      .find((b) => b.textContent.includes('Pine Wall'))?.querySelector('.save-mark')?.textContent === ' saving…');
    release();
    await waitStatus(page, /Saved 2 photos/);
    assert.equal(await page.textContent('nav#photos .photo:has-text("Pine Wall") .save-mark'), ' ✓ saved');
    // Changing it again takes the tick away: it's unsaved once more.
    await draw(page, 'Middle Way', [[0.4, 0.9], [0.45, 0.3]]);
    assert.equal(await page.isVisible('#save-mark'), false);
    assert.equal(await page.locator('nav#photos .photo.current .save-mark').textContent(), '');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'unsaved lines survive a reload and save from the version they started on'(browser) {
    const { ctx, page, server, errors } = await open(browser, { saved: { p1: [line('c-left', 'Left Crack', 0.2)] } });
    await draw(page, 'Middle Way', [[0.4, 0.9], [0.45, 0.3]]);
    await page.reload();
    await ready(page);
    await page.waitForFunction(() => document.querySelectorAll('#lines > li').length === 2);
    assert.deepEqual(await states(page), [['Left Crack', 'saved'], ['Middle Way', 'unsaved']]);
    assert.match(await page.textContent('#hint'), /Unsaved changes from .* are back/);
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.equal(server.puts[0].ifMatch, '"v1"');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Discard puts the saved lines back and forgets the draft'(browser) {
    const { ctx, page, errors } = await open(browser, { saved: { p1: [line('c-left', 'Left Crack', 0.2)] } });
    page.removeAllListeners('dialog');
    page.on('dialog', (d) => d.accept());
    await draw(page, 'Middle Way', [[0.4, 0.9], [0.45, 0.3]]);
    assert.equal(await page.isVisible('#discard'), true);
    await page.click('#discard');
    await page.waitForFunction(() => document.querySelectorAll('#lines > li').length === 1);
    assert.equal(await page.isVisible('#dirty'), false);
    assert.equal(await page.evaluate(() => localStorage.getItem('desk-draft:p1')), null);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Save all reports a photo it could not save, by name, and keeps its draft'(browser) {
    const { ctx, page, server, errors } = await open(browser, {
      onPut: (id) => (id === 'p1' ? { status: 422, json: { saved: false, issues: [{ level: 'error', at: 'lines[0].points', message: 'needs at least 1 point (its start), has 0' }] } } : null),
    });
    await draw(page, 'Left Crack', [[0.3, 0.9], [0.35, 0.3]]);
    await page.click('nav#photos .photo:has-text("Oak Wall")');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current')?.textContent.includes('Oak Wall'));
    await draw(page, 'Right Arete', [[0.6, 0.9], [0.65, 0.3]]);
    await page.click('#save-all');
    await waitStatus(page, /Saved 1\. Not saved: Pine Wall \(Left Crack: needs at least 1 point \(its start\), has 0\)/);
    assert.equal(server.puts.length, 2);
    assert.notEqual(await page.evaluate(() => localStorage.getItem('desk-draft:p1')), null);
    assert.equal(await page.textContent('#save-all'), 'Save all (1)');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'names that look swapped are flagged in the header after a save that went through'(browser) {
    const swap = (at, a, b) => ({ level: 'warning', at, message: `"${a}" and "${b}" look swapped: OpenBeta lists ${a} left of ${b}, but this line starts right of ${b}'s. Fine if their starts cross.` });
    let issues = [swap('lines[0].points[0]', 'Left Crack', 'Middle Way')];
    const { ctx, page, server, errors } = await open(browser, {
      onPut: (id, body) => ({ status: 200, json: { saved: true, issues, sidecar: sidecar(id, body.lines), version: 'v9' } }),
    });
    await draw(page, 'Left Crack', [[0.6, 0.9], [0.65, 0.3]]);
    await draw(page, 'Middle Way', [[0.2, 0.9], [0.25, 0.3]]);
    await page.click('#save');
    await waitStatus(page, /Saved at/);
    assert.match(await status(page), /Saved at .*\. Check the names: "Left Crack" and "Middle Way" look swapped\.$/);
    assert.equal(await page.getAttribute('#save-status', 'class'), 'warn');
    assert.equal(server.puts.length, 1, 'a warning, not a block: the save went through');
    assert.deepEqual(await states(page), [['Left Crack', 'saved'], ['Middle Way', 'saved']]);
    assert.match(await page.textContent('#issues'), /look swapped/);
    // Two warnings: the first is named, the rest counted.
    issues = [swap('lines[0].points[0]', 'Left Crack', 'Middle Way'), swap('lines[0].points[0]', 'Left Crack', 'Right Arete')];
    await draw(page, 'Right Arete', [[0.1, 0.9], [0.15, 0.3]]);
    await page.click('#save');
    await waitStatus(page, /and 1 more/);
    assert.match(await status(page), /Check the names: "Left Crack" and "Middle Way" look swapped \(and 1 more under Check\)\.$/);
    // Other warnings (a local climb, a renamed climb) don't turn the header amber.
    issues = [{ level: 'warning', at: 'lines[0].climb_uuid', message: 'local climb, not in OpenBeta yet' }];
    await page.evaluate(() => { edit(() => { cur.sidecar.lines[0].note = 'moved'; }); });
    await page.click('#save');
    await page.waitForFunction(() => document.getElementById('save-status').className === 'ok');
    assert.doesNotMatch(await status(page), /swapped/);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'on a phone the save result shows in the header'(browser) {
    const { ctx, page, errors } = await open(browser, {
      onPut: () => ({ status: 422, json: { saved: false, issues: [{ level: 'error', at: 'lines[0].points[1]', message: 'repeats the point before it' }] } }),
    }, { width: 390, height: 844 });
    await page.evaluate(() => { pickClimb(climbs.tagged[0]); });
    await page.evaluate(() => { edit(() => { cur.sidecar.lines[0].points = [[0.3, 0.9], [0.35, 0.3]]; }); });
    await page.click('#save');
    await waitStatus(page, /Not saved/);
    const box = await page.locator('#save-status').boundingBox();
    assert.ok(box && box.y + box.height <= 844 / 2, `status is near the top, at ${JSON.stringify(box)}`);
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
