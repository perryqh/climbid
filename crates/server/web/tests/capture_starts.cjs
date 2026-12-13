// Browser test for tapping where climbs start on the capture page: right after
// a photo with tagged climbs, the page asks "Tap where <climb> starts" for each
// climb, left to right; the taps are fractions of the photo as shown upright
// (a sideways phone JPEG included); Skip, Undo, Done and taking the next photo
// all work; the starts wait on the phone (through a reload) and go to the
// desk's API only after their photo has uploaded; a refusal says so; removing a
// photo drops its starts; and a photo with no climbs tagged asks nothing. The
// server and Google's sign-in script are faked with Playwright routes, so this
// needs only crates/server/web.
//
//   node crates/server/web/tests/capture_starts.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';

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

// Tagged in this order, but OpenBeta lists Left Crack left of Right Arete.
const CLIMBS = [
  { uuid: 'c-right', name: 'Right Arete', grade: '5.9', area_uuid: 'a-wall', left_right_index: 2 },
  { uuid: 'c-left', name: 'Left Crack', grade: '5.6', area_uuid: 'a-wall', left_right_index: 1 },
  { uuid: 'c-mid', name: 'Middle Way', grade: '5.8', area_uuid: 'a-wall', left_right_index: null },
];

/**
 * The fake server. `s.online` false makes every call fail as with no signal.
 * Starts land in `s.starts`; `s.refuseStarts` answers them 404.
 */
async function fakeServer(page) {
  const s = { online: true, posts: [], starts: [], refuseStarts: false };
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
    if (p === '/desk/api/climbs/all') return json({ climbs: CLIMBS, areas: [{ uuid: 'a-wall', name: 'Pine Wall', parent_uuid: null, lat: null, lng: null }] });
    if (p === '/web/captures' && req.method() === 'POST') {
      if (!s.online) return route.abort('internetdisconnected');
      const id = /filename="([^"]+)\.jpg"/.exec(req.postDataBuffer().toString('latin1'))[1];
      s.posts.push(id);
      return json({ id, created: true }, 201);
    }
    const m = /^\/desk\/api\/photos\/([^/]+)\/(starts|note|voice)$/.exec(p);
    if (m) {
      if (!s.online) return route.abort('internetdisconnected');
      const id = decodeURIComponent(m[1]);
      if (m[2] !== 'starts') return json({ id, note: null, voice: null });
      if (s.refuseStarts) return json({ error: `no photo ${id}` }, 404);
      const body = JSON.parse(req.postData());
      s.starts.push({ id, method: req.method(), type: req.headers()['content-type'], starts: body.starts });
      return json({ id, saved: true, placed: body.starts.map((x) => x.climb_uuid), kept: [], issues: [] });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(context) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const fake = await fakeServer(page);
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  await page.waitForFunction(() => catalog !== null);
  return { page, server: fake, errors };
}

/**
 * A real JPEG, `w` x `h` as stored, drawn in the browser. `orientation` 6 adds
 * an EXIF block saying "turn 90° clockwise to show", as a Pixel writes it.
 */
async function jpeg(browser, w, h, orientation) {
  const page = await browser.newPage();
  const b64 = await page.evaluate(([w, h]) => {
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const g = c.getContext('2d');
    g.fillStyle = '#887766'; g.fillRect(0, 0, w, h);
    // Speckles, like rock: a flat photo would get Field Mode's "little rock" warning.
    for (let i = 0; i < w * h / 20; i++) {
      const v = Math.floor(Math.random() * 256);
      g.fillStyle = `rgb(${v},${v},${v})`;
      g.fillRect(Math.random() * w, Math.random() * h, 2, 2);
    }
    return c.toDataURL('image/jpeg', 0.8).split(',')[1];
  }, [w, h]);
  await page.close();
  let buf = Buffer.from(b64, 'base64');
  if (orientation) {
    // APP1 "Exif": a little-endian TIFF with one IFD entry, Orientation (0x0112).
    const tiff = Buffer.from([0x49, 0x49, 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00,
      0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, orientation, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    const body = Buffer.concat([Buffer.from('Exif\0\0', 'latin1'), tiff]);
    const len = body.length + 2;
    const app1 = Buffer.concat([Buffer.from([0xff, 0xe1, len >> 8, len & 0xff]), body]);
    buf = Buffer.concat([buf.subarray(0, 2), app1, buf.subarray(2)]);
  }
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: buf };
}

async function tag(page, name) {
  await page.fill('#search', name.slice(0, 5));
  await page.locator('#matches li', { hasText: name }).click();
}

const ask = (page) => page.textContent('#starts-ask');
const lastNote = (page) => page.locator('#last-note');

/** Taps the shown photo at fractions (u, v) of its on-screen box. */
async function tapAt(page, u, v) {
  await page.locator('#starts-img').scrollIntoViewIfNeeded();
  const box = await page.locator('#starts-img').boundingBox();
  await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
}

const near = (a, b) => Math.abs(a - b) < 0.02;

async function startsAreAskedLeftToRightAndWaitForTheirPhoto(browser, photo) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  let { page, server, errors } = await open(context);
  await tag(page, 'Right Arete');
  await tag(page, 'Left Crack');
  server.online = false;
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction(() => !document.getElementById('starts').hidden);
  await page.waitForFunction(() => document.getElementById('starts-img').naturalWidth > 0);
  assert.equal(await ask(page), 'Tap where Left Crack starts (1 of 2)');
  await tapAt(page, 0.25, 0.8);
  assert.equal(await ask(page), 'Tap where Right Arete starts (2 of 2)');
  assert.equal(await page.locator('.start-dot').count(), 1);
  await tapAt(page, 0.75, 0.9);
  // Every climb has its start: the panel closes by itself.
  await page.waitForFunction(() => document.getElementById('starts').hidden);
  await page.waitForFunction(() => document.getElementById('last-note').innerText.includes('Starts waiting to upload'));
  assert.match(await lastNote(page).innerText(), /📍 2 of 2 starts · Redo/);
  assert.equal(server.starts.length, 0, 'nothing sent while the photo waits');
  const id = await page.evaluate(() => lastPhotoId);

  // Kept on the phone: after a reload they still go, once the photo has.
  await page.close();
  ({ page, server, errors } = await open(context));
  server.online = true;
  await page.getByRole('button', { name: 'Try now' }).click().catch(() => {}); // it may already be going
  for (let i = 0; i < 100 && !server.starts.length; i++) await page.waitForTimeout(100);
  assert.deepEqual(server.posts, [id], 'the photo went first');
  assert.equal(server.starts.length, 1);
  const sent = server.starts[0];
  assert.deepEqual([sent.id, sent.method, sent.type], [id, 'PUT', 'application/json']);
  assert.deepEqual(sent.starts.map((x) => [x.climb_uuid, x.climb_name]), [['c-left', 'Left Crack'], ['c-right', 'Right Arete']]);
  const [l, r] = sent.starts.map((x) => x.at);
  assert.ok(near(l[0], 0.25) && near(l[1], 0.8), `left start ${l}`);
  assert.ok(near(r[0], 0.75) && near(r[1], 0.9), `right start ${r}`);
  assert.equal(await page.evaluate(() => startsDb.all().then((a) => a.length)), 0, 'nothing left waiting');
  assert.deepEqual(errors, []);
  await context.close();
}

async function aSidewaysPhotoIsTappedUpright(browser) {
  // Stored 400 x 300 with orientation 6: shown 300 wide, 400 tall.
  const photo = await jpeg(browser, 400, 300, 6);
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const { page, server, errors } = await open(context);
  await tag(page, 'Left Crack');
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction(() => !document.getElementById('starts').hidden && document.getElementById('starts-img').naturalWidth > 0);
  const box = await page.locator('#starts-img').boundingBox();
  assert.ok(box.height > box.width, `shown upright (${box.width} x ${box.height})`);
  await tapAt(page, 0.2, 0.9);
  for (let i = 0; i < 100 && !server.starts.length; i++) await page.waitForTimeout(100);
  const at = server.starts[0].starts[0].at;
  assert.ok(near(at[0], 0.2) && near(at[1], 0.9), `fractions of the upright photo: ${at}`);
  assert.deepEqual(errors, []);
  await context.close();
}

async function skipUndoDoneAndTheNextPhoto(browser, photo) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const { page, server, errors } = await open(context);
  for (const n of ['Left Crack', 'Middle Way', 'Right Arete']) await tag(page, n);
  server.online = false;
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction(() => !document.getElementById('starts').hidden && document.getElementById('starts-img').naturalWidth > 0);
  // Climbs OpenBeta has no order for go last.
  assert.equal(await ask(page), 'Tap where Left Crack starts (1 of 3)');
  assert.equal(await page.isDisabled('#starts-undo'), true);
  await tapAt(page, 0.2, 0.8);
  await page.click('#starts-undo');
  assert.equal(await ask(page), 'Tap where Left Crack starts (1 of 3)');
  assert.equal(await page.locator('.start-dot').count(), 0);
  await page.click('#starts-skip');
  assert.equal(await ask(page), 'Tap where Right Arete starts (2 of 3)');
  await tapAt(page, 0.7, 0.85);
  assert.equal(await ask(page), 'Tap where Middle Way starts (3 of 3)');
  await page.click('#starts-done');
  await page.waitForFunction(() => document.getElementById('last-note').innerText.includes('📍 1 of 3 starts · Redo'));
  assert.equal(await page.isHidden('#starts'), true);
  const first = await page.evaluate(() => lastPhotoId);

  // Redo: asks the untapped ones first; the next photo closes the panel and keeps the taps.
  await lastNote(page).getByRole('button', { name: /Redo/ }).click();
  assert.equal(await ask(page), 'Tap where Left Crack starts (1 of 3)');
  await tapAt(page, 0.15, 0.9);
  assert.equal(await ask(page), 'Tap where Middle Way starts (3 of 3)');
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction((f) => lastPhotoId && lastPhotoId !== f, first);
  const kept = await page.evaluate((f) => startsDb.get(f), first);
  assert.deepEqual(kept.starts.map((x) => x.climb_uuid), ['c-left', 'c-right']);
  // The new photo asks for its own starts.
  await page.waitForFunction(() => !document.getElementById('starts').hidden);
  assert.equal(await ask(page), 'Tap where Left Crack starts (1 of 3)');
  await page.click('#starts-done');
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('📍 2 of 3 starts · Redo'));

  // Done with nothing tapped queues nothing for that photo.
  const second = await page.evaluate(() => lastPhotoId);
  assert.equal(await page.evaluate((s) => startsDb.get(s), second), undefined);
  server.online = true;
  await page.getByRole('button', { name: 'Try now' }).click();
  for (let i = 0; i < 100 && !server.starts.length; i++) await page.waitForTimeout(100);
  await page.waitForTimeout(300);
  assert.deepEqual(server.starts.map((x) => x.id), [first]);
  assert.deepEqual(errors, []);
  await context.close();
}

async function refusedStartsSaySoRemovingDropsThemAndNoClimbsAsksNothing(browser, photo) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const { page, server, errors } = await open(context);
  // No climbs tagged: nothing to ask.
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(await page.isHidden('#starts'), true);
  assert.doesNotMatch(await lastNote(page).innerText(), /📍/);

  // Removing a waiting photo drops its starts.
  await tag(page, 'Left Crack');
  server.online = false;
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction(() => !document.getElementById('starts').hidden && document.getElementById('starts-img').naturalWidth > 0);
  await tapAt(page, 0.5, 0.5);
  await page.waitForFunction(() => document.getElementById('last-note').innerText.includes('Starts waiting'));
  await page.locator('#queue li', { hasText: 'Waiting' }).getByRole('button', { name: 'Remove' }).click();
  await page.waitForFunction(() => !document.getElementById('queue').innerText.includes('Waiting'));
  assert.equal(await page.evaluate(() => startsDb.all().then((a) => a.length)), 0, 'its starts went with it');

  // Refused by the server: said so, not retried.
  server.online = true;
  server.refuseStarts = true;
  await page.setInputFiles('#camera', photo);
  await page.waitForFunction(() => !document.getElementById('starts').hidden && document.getElementById('starts-img').naturalWidth > 0);
  await tapAt(page, 0.5, 0.5);
  await page.waitForFunction(() => document.getElementById('last-note').innerText.includes('Starts not saved'));
  assert.match(await lastNote(page).innerText(), /Starts not saved: no photo web_/);
  assert.equal(server.posts.length, 2, 'the photos themselves saved');
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    const photo = await jpeg(browser, 300, 400, 0);
    await startsAreAskedLeftToRightAndWaitForTheirPhoto(browser, photo);
    await aSidewaysPhotoIsTappedUpright(browser);
    await skipUndoDoneAndTheNextPhoto(browser, photo);
    await refusedStartsSaySoRemovingDropsThemAndNoClimbsAsksNothing(browser, photo);
    console.log('capture_starts: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
