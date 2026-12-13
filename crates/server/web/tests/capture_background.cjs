// Browser test for capture photos uploading in the background: when the page is
// left with photos waiting, it asks for a Background Sync, and the service
// worker (sw.js) sends them, even after the page is closed. A refused photo is
// kept and marked, as the page does. The server is faked with Playwright
// routes on an https origin (service workers need a secure origin), so this
// needs only crates/server/web.
//
//   node crates/server/web/tests/capture_background.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';

const FILES = {
  '/capture': ['capture.html', 'text/html'],
  '/sw.js': ['sw.js', 'text/javascript'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
};

const PHOTO = { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.alloc(2000, 0xff) };

/** The multipart part names of a request body. */
function partNames(req) {
  const body = req.postDataBuffer().toString('latin1');
  return [...body.matchAll(/name="([^"]+)"/g)].map((m) => m[1]);
}

/**
 * The fake server, on the whole context so the worker's requests go through it
 * too. `s.answer` says what POST /web/captures does now: 'ok', 'offline' or
 * 'refused'.
 */
async function fakeServer(context) {
  const s = { answer: 'offline', posts: [] };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    if (p === '/manifest.webmanifest' || p.startsWith('/web/icon')) return route.fulfill({ status: 404, body: '' });
    if (p === '/web/captures' && req.method() === 'POST') {
      s.posts.push({ answer: s.answer, parts: partNames(req), fromWorker: !!req.serviceWorker() });
      if (s.answer === 'offline') return route.abort('internetdisconnected');
      if (s.answer === 'refused') return json({ error: { code: 'forbidden', message: 'not your crag' } }, 403);
      return json({ id: `cap_${s.posts.length}`, created: true }, 201);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** The capture page with its service worker running and in control. */
async function openCapture(context) {
  const page = await context.newPage();
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  await page.evaluate(() => navigator.serviceWorker.ready);
  return page;
}

/** What the capture queue holds, read from IndexedDB in `page`. */
function queued(page) {
  return page.evaluate(() => new Promise((ok, fail) => {
    const r = indexedDB.open('climbid-capture', 1);
    r.onsuccess = () => {
      const all = r.result.transaction('queue').objectStore('queue').getAll();
      all.onsuccess = () => { ok(all.result.map((i) => ({ id: i.id, error: i.error }))); r.result.close(); };
      all.onerror = () => fail(all.error);
    };
    r.onerror = () => fail(r.error);
  }));
}

/** Makes the page think it was hidden (switching apps), as a phone would. */
function hide(page) {
  return page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    document.dispatchEvent(new Event('visibilitychange'));
  });
}

async function until(fn, what) {
  for (let i = 0; i < 100; i++) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error('timed out waiting for ' + what);
}

/** Fires the worker's sync event, as the browser does when signal is back. */
async function fireSync(context, cdpPage) {
  const cdp = await context.newCDPSession(cdpPage);
  const regs = [];
  cdp.on('ServiceWorker.workerRegistrationUpdated', (e) => regs.push(...e.registrations));
  await cdp.send('ServiceWorker.enable');
  await until(() => regs.some((r) => r.scopeURL.startsWith(ORIGIN)), 'the worker registration');
  const reg = regs.find((r) => r.scopeURL.startsWith(ORIGIN));
  await cdp.send('ServiceWorker.dispatchSyncEvent', { origin: ORIGIN, registrationId: reg.registrationId, tag: 'climbid-capture', lastChance: false });
  await cdp.detach();
}

async function leavingThePageHandsPhotosToTheWorker(browser) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const server = await fakeServer(context);
  const page = await openCapture(context);
  assert.ok(await page.evaluate(() => 'SyncManager' in window), 'Chromium has Background Sync');

  // No signal: the page can't send the photo, and says Chrome will keep trying.
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes("couldn't reach the server"));
  assert.match(await page.locator('#status').innerText(), /If you leave this page, Chrome keeps trying in the background/);
  assert.equal((await queued(page)).length, 1);

  // Switching apps asks for a sync; with signal back, the worker sends it.
  server.answer = 'ok';
  await hide(page);
  await until(() => server.posts.some((p) => p.fromWorker && p.answer === 'ok'), 'the worker to upload');
  await until(async () => (await queued(page)).length === 0, 'the queue to empty');
  // The worker sends the same form as the page.
  const fromPage = server.posts.find((p) => !p.fromWorker).parts;
  const fromWorker = server.posts.find((p) => p.fromWorker).parts;
  assert.deepEqual(fromWorker, fromPage);
  // The page, still open, hears about it.
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  await context.close();
}

async function theWorkerUploadsWithThePageClosed(browser) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const server = await fakeServer(context);
  const page = await openCapture(context);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes("couldn't reach the server"));
  // Still no signal when the tab is closed: the sync the page asked for fails.
  await hide(page);
  await until(() => server.posts.some((p) => p.fromWorker), 'the worker to try');
  await page.close();

  // Later, with signal, the browser fires the sync again: no page open.
  server.answer = 'ok';
  const blank = await context.newPage();
  await fireSync(context, blank);
  await until(() => server.posts.some((p) => p.fromWorker && p.answer === 'ok'), 'the worker to upload');
  await blank.goto(`${ORIGIN}/capture`);
  await until(async () => (await queued(blank)).length === 0, 'the queue to empty');
  await context.close();
}

async function aRefusedPhotoIsKeptAndMarked(browser) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const server = await fakeServer(context);
  const page = await openCapture(context);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes("couldn't reach the server"));
  server.answer = 'refused';
  await hide(page);
  await until(async () => (await queued(page)).some((i) => i.error === 'not your crag'), 'the photo to be marked');
  await context.close();
}

(async () => {
  // Full Chromium in new headless mode: the old headless shell has Background
  // Sync turned off ("Background Sync is disabled").
  const browser = await chromium.launch({ channel: 'chromium' });
  try {
    await leavingThePageHandsPhotosToTheWorker(browser);
    await theWorkerUploadsWithThePageClosed(browser);
    await aRefusedPhotoIsKeptAndMarked(browser);
    console.log('capture_background: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
