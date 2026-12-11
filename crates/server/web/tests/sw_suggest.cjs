// Browser test for the service worker keeping the suggest page (Add or fix
// lines) for a phone with no signal: a signed-in browser keeps the page, its
// files and the climb list, and gets them back offline; a signed-out one, whose
// /suggest/ redirects to sign-in, keeps nothing under that path. The server is
// faked with Playwright routes on an https origin (service workers need a
// secure origin), so this needs only crates/server/web.
//
//   node crates/server/web/tests/sw_suggest.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const ORIGIN = 'https://climbid.test';
const LISTING = { climbs: [{ uuid: 'c1', name: 'Left Crack', grade: null, left_right_index: 0, area_uuid: 'a1' }], areas: [] };

async function fakeServer(context, signedIn) {
  const s = { offline: false };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const p = new URL(route.request().url()).pathname;
    if (s.offline) return route.abort('internetdisconnected');
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/sw.js') return file('app/sw.js', 'text/javascript');
    if (p === '/blank') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>blank</title>' });
    if (p === '/app') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>home</title>' });
    if (p === '/suggest/') {
      if (!signedIn) return route.fulfill({ status: 303, headers: { location: '/app' } });
      return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>Add or fix lines</title><body data-mode="suggest">' });
    }
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/suggest/desk.css') return file('desk.css', 'text/css');
    if (p === '/suggest/api/climbs/all') {
      if (!signedIn) return route.fulfill({ status: 401, contentType: 'application/json', body: '{"error":"sign in"}' });
      return route.fulfill({ contentType: 'application/json', body: JSON.stringify(LISTING) });
    }
    // The rest of the shell: present, but not what this test looks at.
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function start(browser, signedIn) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  const s = await fakeServer(context, signedIn);
  const page = await context.newPage();
  await page.goto(`${ORIGIN}/blank`);
  await page.evaluate(async () => {
    await navigator.serviceWorker.register('/sw.js');
    await navigator.serviceWorker.ready;
  });
  await page.reload(); // now controlled by the worker
  await page.waitForFunction(() => !!navigator.serviceWorker.controller);
  return { context, page, s };
}

/** What the shell cache holds for `paths`: path -> body text, or null. */
function kept(page, paths) {
  return page.evaluate(async (paths) => {
    const name = (await caches.keys()).find((k) => k.startsWith('climbid-shell-'));
    const c = await caches.open(name);
    const out = {};
    for (const p of paths) {
      const r = await c.match(p);
      out[p] = r ? await r.text() : null;
    }
    return out;
  }, paths);
}

(async () => {
  const browser = await chromium.launch({ channel: 'chromium' });
  try {
    // Signed in: the page and its files are kept at install.
    {
      const { context, page, s } = await start(browser, true);
      const k = await kept(page, ['/suggest/', '/suggest/desk/main.js', '/suggest/desk.css']);
      assert.match(k['/suggest/'], /Add or fix lines/);
      assert.ok(k['/suggest/desk/main.js'] && k['/suggest/desk/main.js'].includes('suggestCatalog'));
      assert.ok(k['/suggest/desk.css']);
      // The climb list is kept once fetched...
      const first = await page.evaluate(() => fetch('/suggest/api/climbs/all').then((r) => r.json()));
      assert.deepEqual(first, LISTING);
      // ...and with no signal, the page and the list come from the worker.
      s.offline = true;
      const again = await page.evaluate(() => fetch('/suggest/api/climbs/all').then((r) => r.json()));
      assert.deepEqual(again, LISTING);
      await page.goto(`${ORIGIN}/suggest/?h=e1`);
      assert.equal(await page.title(), 'Add or fix lines');
      await context.close();
    }
    // Signed out: /suggest/ redirects, and the sign-in page is never kept in its place.
    {
      const { context, page } = await start(browser, false);
      const k = await kept(page, ['/suggest/', '/suggest/api/climbs/all']);
      assert.equal(k['/suggest/'], null);
      // A visit follows the redirect, and still nothing is kept as /suggest/.
      await page.goto(`${ORIGIN}/suggest/`);
      assert.equal(new URL(page.url()).pathname, '/app');
      assert.equal(await page.evaluate(() => fetch('/suggest/api/climbs/all').then((r) => r.status)), 401);
      const after = await kept(page, ['/suggest/', '/suggest/api/climbs/all']);
      assert.deepEqual(after, { '/suggest/': null, '/suggest/api/climbs/all': null });
      await context.close();
    }
    console.log('sw suggest: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
