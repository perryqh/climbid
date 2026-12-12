// Browser test for /suggest/: the desk cut down to the one photo a climber just
// identified. The photo and the answer come from the phone's identify history
// (IndexedDB), and nothing is sent until the climber agrees to keep the photo.
// The server is faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/suggest_page.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const ORIGIN = 'http://climbid.test';

// What /web/identify answered: one drawn line (dense, part dashed), one climb with no line.
const RESP = {
  request_id: '3f9c2a7e61b04d0c', status: 'match', image: { width: 80, height: 60 },
  area_uuid: '0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10', area_name: 'Pine Wall', photo_kept: false,
  climbs: [
    {
      climb_uuid: 'c-left', name: 'Left Crack', tier: 'solid',
      line: {
        points: Array.from({ length: 11 }, (_, i) => [0.3 + i * 0.01, 0.9 - i * 0.08]),
        dashed: Array.from({ length: 10 }, (_, i) => i >= 6),
      },
    },
    { climb_uuid: 'c-right', name: 'Right Face', tier: 'legend_only', line: null },
  ],
};

async function fakeServer(page, editor) {
  const s = { posts: [], near: [], searches: [], listing: null, down: false };
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const p = url.pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (p === '/blank') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>blank</title>' });
    if (p === '/suggest/') {
      // As the server marks it (suggest.rs SUGGEST_HTML): suggest mode, with the
      // web app's copy of the route-line module.
      const html = fs.readFileSync(path.join(WEB, 'index.html'), 'utf8').replace('<body>', '<body data-mode="suggest">')
        .replace('<script src="lines.js"></script>', '<script src="/web/lines.js"></script>');
      return route.fulfill({ contentType: 'text/html', body: html });
    }
    if (deskScript(p)) return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(WEB, deskScript(p))) });
    if (p === '/web/lines.js' || p === '/web/lines-glue.js') {
      return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(WEB, 'app', p.slice(5))) });
    }
    if (p === '/web/lines.wasm') {
      s.wasm = (s.wasm || 0) + 1;
      if (s.wasmDown) return route.abort('internetdisconnected');
      return route.fulfill({ contentType: 'application/wasm', body: fs.readFileSync(path.join(WEB, 'app', 'lines.wasm')) });
    }
    if (p === '/suggest/desk.css') return route.fulfill({ contentType: 'text/css', body: fs.readFileSync(path.join(WEB, 'desk.css')) });
    if (p === '/web/me') return json({ email: 'friend@example.com', role: editor ? 'crag_admin' : 'regular', editor });
    if (s.down && p.startsWith('/suggest/api/')) return route.abort('internetdisconnected');
    if (p === '/suggest/api/climbs/all') {
      s.listed = (s.listed || 0) + 1;
      // A server with no climb data answers an empty list.
      return json(s.listing || { climbs: [], areas: [] });
    }
    if (p === '/suggest/api/near') {
      s.near.push(Object.fromEntries(url.searchParams));
      return json({
        area_name: 'Pine Wall',
        tagged: [{ uuid: 'c-left', name: 'Left Crack' }, { uuid: 'c-right', name: 'Right Face' }],
        areas: [],
      });
    }
    if (p === '/suggest/api/climbs') { s.searches.push(url.searchParams.get('q')); return json([]); }
    if (p === '/web/suggestions' && req.method() === 'POST') {
      s.posts.push(req.postDataBuffer().toString('latin1'));
      return json({ id: 'web_1_x', state: editor ? 'applied' : 'pending', issues: [] }, 201);
    }
    if (p.startsWith('/api/')) return route.fulfill({ status: 500, body: 'the suggest page must not call the desk API: ' + p });
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** Puts one identify answer, with a small JPEG, in the phone's history. */
async function seedHistory(page) {
  await page.goto(`${ORIGIN}/blank`);
  await page.evaluate(async (resp) => {
    const c = document.createElement('canvas');
    c.width = 80; c.height = 60;
    const g = c.getContext('2d');
    g.fillStyle = '#887766'; g.fillRect(0, 0, 80, 60);
    const blob = await new Promise((ok) => c.toBlob(ok, 'image/jpeg', 0.9));
    await new Promise((ok, fail) => {
      const r = indexedDB.open('climbid-identify', 2);
      r.onupgradeneeded = () => { r.result.createObjectStore('waiting', { keyPath: 'id' }); r.result.createObjectStore('history', { keyPath: 'id' }); };
      r.onsuccess = () => {
        const t = r.result.transaction('history', 'readwrite');
        t.objectStore('history').put({ id: 'e1', at: 1764806400000, blob, resp, lat: 43.41, lng: -89.71, accuracy_m: 9 });
        t.oncomplete = ok; t.onerror = fail;
      };
      r.onerror = fail;
    });
  }, RESP);
}

async function run(browser, editor) {
  const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, editor);
  await seedHistory(page);
  await page.goto(`${ORIGIN}/suggest/?h=e1`);
  await page.waitForFunction(() => document.querySelectorAll('#lines li').length > 0);

  // Only the one photo: no list, no photo admin, no mask or test switches.
  for (const sel of ['nav#photos', '#photos-toggle', '#photo-props', '#mask-mode', '#role-test']) {
    assert.equal(await page.locator(sel).isVisible(), false, `${sel} is hidden`);
  }
  assert.equal(await page.locator('#save').textContent(), editor ? 'Save' : 'Send for review');
  // Climbers' words, not the desk's: no "unnamed", no data-source names, no point counts.
  assert.equal(await page.locator('header strong').textContent(), 'Add or fix lines');
  assert.equal(await page.locator('#unnamed-new').textContent(), 'Draw a line, name it later');
  assert.equal(await page.locator('#local-climb summary').textContent(), "A climb that isn't listed");
  assert.equal(await page.locator('#lines li .count').first().isVisible(), false, 'no point counts');
  // The climb list was asked for this wall, near this photo, with its climbs.
  assert.equal(s.near[0].area, RESP.area_uuid);
  assert.equal(s.near[0].on, 'c-left,c-right');
  assert.equal(s.near[0].lat, '43.41');

  // Identify's line is there to fix, simplified, with its dashed end kept hidden.
  const sidecar = await page.evaluate(() => cur.sidecar);
  assert.equal(sidecar.lines.length, 1);
  const l = sidecar.lines[0];
  assert.equal(l.climb_uuid, 'c-left');
  assert.ok(l.points.length >= 2 && l.points.length < 11, `simplified to ${l.points.length} points`);
  assert.deepEqual(l.points[0], [0.3, 0.9]);
  // The point where it goes out of sight stays, and the rest is hidden.
  assert.equal(l.points.length, 3);
  assert.deepEqual(l.points[1], [0.36, 0.42]);
  assert.deepEqual(l.hidden, [[1, 2]]);
  assert.equal(sidecar.photo.width, 80);

  // Save asks first; nothing is sent until the box is ticked and Send pressed.
  await page.click('#save');
  assert.equal(await page.locator('#consent').isVisible(), true);
  assert.equal(await page.locator('#consent-review').isVisible(), !editor);
  assert.equal(await page.locator('#consent-send').isDisabled(), true);
  await page.click('#consent-cancel');
  assert.equal(s.posts.length, 0);
  // The editor run moves Left Crack's start; the other run leaves Identify's line alone.
  // It says the editor snapped that start onto another line (as the desk's
  // snap would), so the send names how it was made.
  if (editor) await page.evaluate(() => { cur.sidecar.lines[0].points[0] = [0.31, 0.88]; markMethod(cur.id, 'c-left', 'snapped'); });
  await page.click('#save');
  await page.check('#consent-tick');
  // Keeping the photo is not enough: the licence for the lines is its own tick.
  assert.equal(await page.locator('#consent-send').isDisabled(), true);
  assert.match(await page.locator('#consent').textContent(),
    /ClimbID may use, change and share the lines I draw, free and forever, including in paid features and in open data such as OpenBeta\. My photo stays inside ClimbID\. I keep my own rights to my lines too\./);
  await page.check('#licence-tick');
  assert.equal(await page.locator('#consent-send').isDisabled(), false);
  await page.uncheck('#consent-tick');
  assert.equal(await page.locator('#consent-send').isDisabled(), true);
  await page.check('#consent-tick');
  await page.click('#consent-send');
  await page.waitForFunction(() => !document.getElementById('suggest-done').hidden);
  assert.equal(s.posts.length, 1);
  const body = s.posts[0];
  const field = (name) => (body.match(new RegExp(`name="${name}"\\r\\n\\r\\n([^\\r]*)`)) || [])[1];
  assert.equal(field('consent'), 'true');
  assert.equal(field('licence'), 'lines-v1');
  assert.equal(field('request_id'), RESP.request_id);
  assert.equal(field('answer'), 'match');
  // Only lines the climber changed count; an untouched guess is not among them.
  assert.equal(field('edited'), editor ? 'c-left' : '');
  // How lines were made: only when the page knows something beyond "by hand".
  assert.equal(field('methods'), editor ? '{"c-left":"snapped"}' : undefined);
  assert.equal(field('area_uuid'), RESP.area_uuid);
  assert.equal(field('captured_at_millis'), '1764806400000');
  assert.match(field('client_id'), /^[a-z0-9]{12}$/);
  assert.equal(JSON.parse(field('lines'))[0].climb_uuid, 'c-left');
  assert.ok(body.includes('name="photo"; filename="photo.jpg"'));
  const done = await page.locator('#suggest-done').textContent();
  assert.match(done, editor ? /Identify uses these lines now/ : /crag admin will review/);

  // A resend uses the same id, so the server sees a retry, not a new photo.
  const id = field('client_id');
  const kept = await page.evaluate(() => new Promise((ok) => {
    const r = indexedDB.open('climbid-identify');
    r.onsuccess = () => { const g = r.result.transaction('history').objectStore('history').get('e1'); g.onsuccess = () => ok(g.result); };
  }));
  assert.equal(kept.suggestId, id);
  assert.equal(kept.suggested, editor ? 'applied' : 'pending');

  assert.deepEqual(errors, []);
  await page.close();
}

// The climb list a pack gives (/suggest/api/climbs/all): the photo's wall with
// a climb not on the photo, a wall next to it, and one far away.
const PARK = 'a0000000-0000-4000-8000-000000000001';
const OAK = 'a0000000-0000-4000-8000-000000000002';
const FAR = 'a0000000-0000-4000-8000-000000000003';
const LISTING = {
  climbs: [
    { uuid: 'c-left', name: 'Left Crack', grade: '5.6', left_right_index: 0, area_uuid: RESP.area_uuid },
    { uuid: 'c-middle', name: 'Middle Way', grade: '5.8', left_right_index: 1, area_uuid: RESP.area_uuid },
    { uuid: 'c-right', name: 'Right Face', grade: '5.9', left_right_index: 2, area_uuid: RESP.area_uuid },
    { uuid: 'c-oak', name: 'Oak Arete', grade: '5.7', left_right_index: 0, area_uuid: OAK },
    { uuid: 'c-far', name: 'Far Off Crack', grade: '5.10a', left_right_index: 0, area_uuid: FAR },
  ],
  areas: [
    { uuid: PARK, name: 'Test Park', parent_uuid: null, lat: 43.41, lng: -89.71 },
    { uuid: RESP.area_uuid, name: 'Pine Wall', parent_uuid: PARK, lat: 43.4101, lng: -89.7101 },
    { uuid: OAK, name: 'Oak Wall', parent_uuid: PARK, lat: 43.4106, lng: -89.7104 },
    { uuid: FAR, name: 'Far Wall', parent_uuid: PARK, lat: 44.5, lng: -90.5 },
  ],
};

/**
 * With the climb list from the server, the page offers climbs and searches
 * them in this browser (the server's Rust catalogue in lines.wasm): no call to
 * the server's near or search routes, and search still answers with no signal.
 */
async function runWithCatalog(browser) {
  const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, false);
  s.listing = LISTING;
  await seedHistory(page);
  await page.goto(`${ORIGIN}/suggest/?h=e1`);
  await page.waitForFunction(() => document.querySelectorAll('#lines li').length > 0);
  assert.equal(s.listed, 1);
  assert.deepEqual(s.near, [], 'nearby climbs came from the catalogue here');
  const offered = await page.evaluate(() => climbs);
  assert.equal(offered.area_name, 'Pine Wall');
  assert.deepEqual(offered.tagged.map((c) => c.name), ['Left Crack', 'Right Face']);
  const groups = offered.areas.map((a) => [a.name, a.reason, a.climbs.map((c) => c.name)]);
  assert.deepEqual(groups[0], ['Pine Wall', 'photo', ['Middle Way']]);
  assert.ok(groups.some(([n, r, cs]) => n === 'Oak Wall' && r === 'nearby' && cs[0] === 'Oak Arete'), JSON.stringify(groups));
  // Nearest first, as the server lists them.
  const names = groups.map(([n]) => n);
  assert.ok(names.indexOf('Oak Wall') < names.indexOf('Far Wall') || !names.includes('Far Wall'), JSON.stringify(names));
  // The offered climbs show on the page, ready to pick.
  assert.match(await page.locator('aside').textContent(), /Middle Way/);

  // Signal gone: search still answers, from the catalogue.
  s.down = true;
  await page.fill('#search', 'crack');
  await page.waitForFunction(() => document.querySelectorAll('#search-results li').length === 2);
  const found = await page.locator('#search-results li').allTextContents();
  assert.match(found[0], /Far Off Crack/);
  assert.match(found[1], /Left Crack/);
  assert.deepEqual(s.searches, [], 'search never asked the server');
  assert.deepEqual(errors, []);
  await page.close();
}

/** A server with no climb data: the page asks the server's routes, as before. */
async function runWithoutCatalog(browser) {
  const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
  const s = await fakeServer(page, false);
  await seedHistory(page);
  await page.goto(`${ORIGIN}/suggest/?h=e1`);
  await page.waitForFunction(() => document.querySelectorAll('#lines li').length > 0);
  assert.equal(s.listed, 1);
  assert.equal(s.near.length, 1);
  await page.fill('#search', 'crack');
  await page.waitForTimeout(400);
  assert.deepEqual(s.searches, ['crack']);
  await page.close();
}

/** With no signal for the route-line module, the editor still opens, to draw from scratch. */
async function runWithoutModule(browser) {
  const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, false);
  s.wasmDown = true;
  await seedHistory(page);
  await page.goto(`${ORIGIN}/suggest/?h=e1`);
  await page.waitForFunction(() => typeof cur !== 'undefined' && cur && cur.id === 'e1');
  assert.ok(s.wasm >= 1, 'the module was asked for');
  assert.deepEqual(await page.evaluate(() => cur.sidecar.lines), []);
  await page.waitForFunction(() => /Couldn't load Identify's lines/.test(document.body.textContent));
  assert.deepEqual(errors, []);
  await page.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    await run(browser, false);
    await run(browser, true);
    await runWithoutModule(browser);
    await runWithCatalog(browser);
    await runWithoutCatalog(browser);
    console.log('suggest page: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
