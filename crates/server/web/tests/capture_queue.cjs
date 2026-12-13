// Browser test for the capture page's upload queue on a weak signal: a stalled
// upload is given up and tried again instead of holding the queue forever, the
// list says why each photo is still waiting (stalled, no signal, the server's
// own words), a signed-out phone is told to sign in, and coming back to the page
// tries again at once. The server and Google's sign-in script are faked with
// Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/capture_queue.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FILES = {
  '/capture': ['capture.html', 'text/html'],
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

// Not a real JPEG: the fake server doesn't read it, and the page sends a small
// image/jpeg as it is.
const PHOTO = { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.alloc(2000, 0xff) };

/**
 * The fake server. `next` is a list of what each POST /web/captures does, in
 * order: 'ok', 'stall' (never answers), 'offline', 'full' (507), 'signed_out'
 * (401) or 'refused' (403). Past the end of the list, 'ok'.
 */
async function fakeServer(page, next) {
  const s = { posts: 0, stalled: [] };
  await page.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    if (p === '/web/captures' && req.method() === 'POST') {
      const what = next[s.posts++] || 'ok';
      if (what === 'stall') { s.stalled.push(route); return; } // never answered
      if (what === 'offline') return route.abort('internetdisconnected');
      if (what === 'full') return json({ error: { code: 'storage_full', message: 'the server is low on space' } }, 507);
      if (what === 'signed_out') return json({ error: { code: 'unauthorized', message: 'sign in' } }, 401);
      if (what === 'refused') return json({ error: { code: 'forbidden', message: 'not your crag' } }, 403);
      return json({ id: `cap_${s.posts}`, created: true }, 201);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(browser, next, { clock = false } = {}) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  if (clock) await page.clock.install();
  const server = await fakeServer(page, next);
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  return { context, page, server };
}

const queueText = (page) => page.locator('#queue').innerText();
const statusText = (page) => page.locator('#status').innerText();

async function stalledUploadIsRetried(browser) {
  const { context, page, server } = await open(browser, ['stall'], { clock: true });
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Uploading'));
  assert.match(await statusText(page), /Uploading 1 photo… Keep this page open on screen/);
  // Well past the deadline for a 2 KB photo (30 s + size at 25 KB/s).
  await page.clock.runFor(35000);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('stalled'));
  assert.match(await queueText(page), /Waiting to upload: the upload stalled on a weak signal/);
  assert.match(await statusText(page), /1 photo waiting\. Keep this page open on screen until it's done\. Trying again in \d+ s/);
  // The retry after 30 s goes through.
  await page.clock.runFor(31000);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(server.posts, 2);
  assert.equal(await statusText(page), '');
  await context.close();
}

async function serverReasonIsShownAndKept(browser) {
  const { context, page, server } = await open(browser, ['full']);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('server said'));
  const q = await queueText(page);
  assert.match(q, /Waiting to upload: the server said: the server is low on space \(HTTP 507\)/);
  assert.doesNotMatch(q, /Not saved/);
  // "Try now" sends it again without waiting the 30 s.
  await page.getByRole('button', { name: 'Try now' }).click();
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(server.posts, 2);
  await context.close();
}

async function signedOutSaysSo(browser) {
  const { context, page } = await open(browser, ['signed_out']);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('status').innerText.includes('signed out'));
  assert.equal(await page.locator('#status a').getAttribute('href'), '/app');
  assert.match(await statusText(page), /Your photos are kept on this phone/);
  assert.match(await queueText(page), /Waiting to upload/);
  await context.close();
}

async function comingBackTriesAgain(browser) {
  const { context, page, server } = await open(browser, ['offline']);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes("couldn't reach the server"));
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(server.posts, 2);
  await context.close();
}

async function refusedPhotoDoesNotBlockTheRest(browser) {
  const { context, page, server } = await open(browser, ['refused', 'ok']);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Not saved'));
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.match(await queueText(page), /Not saved: not your crag/);
  assert.equal(server.posts, 2);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    await stalledUploadIsRetried(browser);
    await serverReasonIsShownAndKept(browser);
    await signedOutSaysSo(browser);
    await comingBackTriesAgain(browser);
    await refusedPhotoDoesNotBlockTheRest(browser);
    console.log('capture_queue: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
