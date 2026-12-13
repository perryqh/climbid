// Browser test for Field Mode faces (docs/faces.md): "Next photo is the key"
// makes the next photo a face's key, and every photo after it goes up as an
// angle of that face (form field face_key) until Done. Each angle is checked
// against the key's features on the phone, and the verdict, the key's view
// outlined and its start taps are shown. A test shot never joins; the face
// lasts a reload (the key's features don't); no module means no live check.
//
// The extraction module is a stand-in with the real one's exports (its
// face_check says "will carry" for a landscape angle and "different face" for
// a portrait one), and the server is faked with Playwright routes, so this
// needs only crates/server/web. The real check is tested in the matcher crate.
//
//   node crates/server/web/tests/capture_faces.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';
const JS = '/web/extract/0123456789abcdef/climbid_engine_extract_wasm.js';
const WASM = '/web/extract/0123456789abcdef/climbid_engine_extract_wasm_bg.wasm';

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
  '/web/extract-worker.js': ['extract-worker.js', 'text/javascript'],
};

/** The stand-in module's glue: strong features everywhere, and a face check by the angle's shape. */
const GLUE = `
export default async function init(opts) {
  const r = await fetch(opts.module_or_path);
  if (!r.ok) throw new Error('no module');
}
export function warm_up_for() {}
export function extract_rgba(w, h, px) {
  if (px.length !== w * h * 4) throw new Error('wrong pixel count');
  const n = 4096;
  const b = new Uint8Array(16 + n * 76);
  const v = new DataView(b.buffer);
  b.set([88, 70, 68, 49]);
  v.setUint16(4, w, true); v.setUint16(6, h, true); v.setUint16(8, w, true); v.setUint16(10, h, true);
  v.setUint32(12, n, true);
  for (let k = 0; k < n; k++) {
    const at = 16 + k * 76;
    v.setUint16(at, (k * 37) % w, true); v.setUint16(at + 2, (k * 53) % h, true);
    v.setFloat32(at + 4, 0.2, true);
  }
  return b;
}
export function face_check(key, angle, startsJson) {
  const head = (b) => { const v = new DataView(b.buffer, b.byteOffset); return [v.getUint16(4, true), v.getUint16(6, true)]; };
  if (String.fromCharCode(...key.subarray(0, 4)) !== 'XFD1') throw new Error('key is not XFD1');
  const [w, h] = head(angle);
  const starts = JSON.parse(startsJson);
  if (w < h) return JSON.stringify({ verdict: 'different_face', inliers: 3, view_deg: null, in_frame: 0, outline: [], starts: [] });
  return JSON.stringify({
    verdict: 'will_carry', inliers: 900, view_deg: 31.6, in_frame: 1,
    outline: [[0.1, 0.1], [0.9, 0.12], [0.88, 0.9], [0.12, 0.88]],
    starts: starts.map(([x, y]) => [0.1 + 0.8 * x, 0.1 + 0.8 * y]),
  });
}`;

/** A form field from a multipart body, or null. */
function field(body, name) {
  const m = body.match(new RegExp(`name="${name}"\\r\\n\\r\\n([^\\r]*)`));
  return m ? m[1] : null;
}

/** The fake server. `o.module`: false for phone features off. Records each upload's fields. */
async function fakeServer(context, o) {
  const s = { posts: [] };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === JS) return route.fulfill({ contentType: 'text/javascript', body: GLUE });
    if (p === WASM) return route.fulfill({ contentType: 'application/wasm', body: Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]) });
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') {
      const me = { email: 'perry@example.com', role: 'super_admin', editor: true };
      if (o.module) Object.assign(me, { phone_features: true, extract_js: JS, extract_wasm: WASM });
      return json(me);
    }
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') {
      return json({ climbs: [{ uuid: 'c1', name: 'Easy Street', area_uuid: 'a1' }], areas: [{ uuid: 'a1', name: 'Balanced Rock', lat: null, lng: null }] });
    }
    if (p.endsWith('/starts') && req.method() === 'PUT') return json({ ok: true });
    if (p === '/web/captures' && req.method() === 'POST') {
      const body = req.postDataBuffer().toString('latin1');
      const post = {
        id: `web_${field(body, 'captured_at_millis')}_${field(body, 'client_id')}`,
        shot_type: field(body, 'shot_type'),
        face_key: field(body, 'face_key'),
        face_name: field(body, 'face_name'),
      };
      s.posts.push(post);
      const out = { id: post.id, created: true };
      if (post.face_key) out.face = `face-${post.face_key}`;
      return json(out, 201);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(browser, o = {}) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const s = await fakeServer(context, { module: true, ...o });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await load(page, o);
  return { context, page, errors, s };
}

async function load(page, o = {}) {
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  if (o.module !== false) await page.waitForFunction(() => phone.ready || phone.off);
}

/** A sharp JPEG drawn in the page, landscape (2000 x 1500) or portrait. */
async function photo(page, portrait = false) {
  const b64 = await page.evaluate((portrait) => {
    const c = document.createElement('canvas');
    c.width = portrait ? 1500 : 2000; c.height = portrait ? 2000 : 1500;
    const x = c.getContext('2d');
    let seed = 7;
    const rnd = () => { seed = (seed * 16807) % 2147483647; return seed / 2147483647; };
    for (let i = 0; i < 40; i++) {
      const v = Math.floor(rnd() * 255);
      x.fillStyle = `rgb(${v},${v},${v})`;
      x.fillRect(rnd() * c.width, rnd() * c.height, 100 + rnd() * 400, 100 + rnd() * 400);
    }
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  }, portrait);
  return { name: 'shot.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

/** Takes a photo and waits for its photo check, and its face check when it's an angle. */
async function shoot(page, portrait = false) {
  await page.evaluate(() => { lastCheck = null; });
  await page.setInputFiles('#camera', await photo(page, portrait));
  await page.waitForFunction(() => lastCheck !== null);
  await page.waitForFunction(() => faceRoles.get(lastPhotoId) !== 'angle' || faceChecks.has(lastPhotoId));
  return page.evaluate(() => lastPhotoId);
}

async function uploaded(s, n) {
  for (let i = 0; i < 100 && s.posts.length < n; i++) await new Promise((r) => setTimeout(r, 50));
  assert.equal(s.posts.length, n, JSON.stringify(s.posts));
}

/**
 * Waits for the page to take uploaded photos off its queue. The server getting
 * a photo (uploaded) comes before that, and a reload in between sends the
 * photo again (retries are safe on the server, but the test counts posts).
 */
async function queueEmpty(page) {
  for (let i = 0; i < 100; i++) {
    if ((await page.evaluate(() => queue.all().then((q) => q.length))) === 0) return;
    await page.waitForTimeout(50);
  }
  assert.fail('the page kept an uploaded photo on its queue');
}

const visible = (page, sel) => page.locator(sel).isVisible();

async function aKeyAndItsAnglesGoUpAsOneFaceWithLiveVerdicts(browser) {
  const { context, page, errors, s } = await open(browser);
  assert.equal(await visible(page, '#face-idle'), true);
  await page.fill('#face-name', 'Pedestal left face');
  await page.click('#face-start');
  assert.equal(await visible(page, '#face-armed'), true);
  assert.match(await page.locator('#face-armed').innerText(), /Take the key photo now/);

  // The key: it names itself, with the face's name.
  const key = await shoot(page);
  await uploaded(s, 1);
  assert.deepEqual(s.posts[0], { id: key, shot_type: 'base', face_key: key, face_name: 'Pedestal left face' });
  assert.equal(await visible(page, '#face-active'), true);
  assert.match(await page.locator('#face-banner').innerText(), /Adding angles to Pedestal left face/);
  assert.equal(await visible(page, '#face-check'), false, 'no check for the key itself');
  assert.match(await page.locator('#queue').innerText(), /Key photo of this face/);

  // An angle that matches: it names the key, and shows where the key's view lands.
  const a1 = await shoot(page);
  await uploaded(s, 2);
  assert.deepEqual(s.posts[1], { id: a1, shot_type: 'base', face_key: key, face_name: null });
  assert.equal(await page.locator('#face-check').getAttribute('data-verdict'), 'will_carry');
  assert.match(await page.locator('#face-check-text').innerText(), /Lines will carry \(about 32° from the key\)/);
  assert.equal(await visible(page, '#face-check-photo'), true);
  assert.equal(await page.locator('#face-check-svg polygon.key-outline').getAttribute('points'), '0.1,0.1 0.9,0.12 0.88,0.9 0.12,0.88');
  assert.match(await page.locator('#face-banner').innerText(), /1 angle so far/);

  // An angle of another face: it still goes up as an angle, and says to draw by hand.
  const a2 = await shoot(page, true);
  await uploaded(s, 3);
  assert.equal(s.posts[2].face_key, key);
  assert.equal(await page.locator('#face-check').getAttribute('data-verdict'), 'different_face');
  assert.match(await page.locator('#face-check-text').innerText(), /won't carry.*drawn by hand/);
  assert.equal(await visible(page, '#face-check-photo'), false, 'nothing to outline');
  assert.notEqual(a1, a2);
  const list = await page.locator('#queue').innerText();
  assert.match(list, /Angle · Lines will carry/);
  assert.match(list, /Angle · Lines won't carry/);

  // Done: the next photo is in no face.
  await page.click('#face-done');
  assert.equal(await visible(page, '#face-idle'), true);
  assert.equal(await visible(page, '#face-check'), false);
  assert.equal(await page.inputValue('#face-name'), '');
  await shoot(page);
  await uploaded(s, 4);
  assert.equal(s.posts[3].face_key, null);
  assert.equal(await page.evaluate(() => localStorage.getItem('climbid-capture-face')), null);
  assert.deepEqual(errors, []);
  await context.close();
}

async function theKeysStartTapsLandOnTheAngle(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.fill('#search', 'Easy');
  await page.locator('#matches li:not(.muted)').first().click();
  await page.click('#face-start');
  await shoot(page);
  // Tap Easy Street's start on the key.
  await page.waitForFunction(() => !document.getElementById('starts').hidden && document.getElementById('starts-img').naturalWidth > 0);
  await page.locator('#starts-img').scrollIntoViewIfNeeded();
  const box = await page.locator('#starts-img').boundingBox();
  await page.mouse.click(box.x + 0.4 * box.width, box.y + 0.7 * box.height);
  await page.waitForFunction(() => starts.has(face.key));
  const tap = await page.evaluate(() => starts.get(face.key).starts[0].at);
  assert.ok(Math.abs(tap[0] - 0.4) < 0.02 && Math.abs(tap[1] - 0.7) < 0.02, `${tap}`);
  await shoot(page);
  await uploaded(s, 2);
  const dot = page.locator('#face-check-svg circle.key-start');
  assert.equal(await dot.count(), 1);
  const cx = Number(await dot.getAttribute('cx')), cy = Number(await dot.getAttribute('cy'));
  assert.ok(Math.abs(cx - (0.1 + 0.8 * tap[0])) < 1e-9 && Math.abs(cy - (0.1 + 0.8 * tap[1])) < 1e-9, `${cx},${cy} from ${tap}`);
  assert.deepEqual(errors, []);
  await context.close();
}

async function theFaceLastsAReloadButTheLiveCheckDoesNot(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.fill('#face-name', 'Boy Scout face');
  await page.click('#face-start');
  const key = await shoot(page);
  await uploaded(s, 1);
  await queueEmpty(page);
  await load(page);
  assert.equal(await visible(page, '#face-active'), true);
  assert.match(await page.locator('#face-banner').innerText(), /Adding angles to Boy Scout face/);
  await shoot(page);
  await uploaded(s, 2);
  assert.equal(s.posts[1].face_key, key, 'still an angle of the same face');
  assert.equal(s.posts[1].face_name, null);
  assert.match(await page.locator('#face-check-text').innerText(), /No live check: the key photo was taken before this page was reloaded/);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aTestShotNeverJoinsAndNoModuleMeansNoLiveCheck(browser) {
  const { context, page, errors, s } = await open(browser, { module: false });
  // Arming a face on a test shot switches to a reference shot: a key is never a test photo.
  await page.click('#shot-types label:has(input[value=test])'); // a segmented control: the label is what's tapped
  await page.click('#face-start');
  assert.equal(await page.isChecked('input[name=shot][value=base]'), true);
  const key = await shoot(page);
  await uploaded(s, 1);
  assert.equal(s.posts[0].face_key, key);
  await shoot(page);
  await uploaded(s, 2);
  assert.equal(s.posts[1].face_key, key);
  assert.match(await page.locator('#face-check-text').innerText(), /No live check on this phone/);
  // A held-out test photo taken while the face is on stays out of it.
  await page.click('#shot-types label:has(input[value=test])'); // a segmented control: the label is what's tapped
  await shoot(page);
  await uploaded(s, 3);
  assert.equal(s.posts[2].shot_type, 'test');
  assert.equal(s.posts[2].face_key, null);
  assert.equal(await visible(page, '#face-check'), false);
  assert.equal(await visible(page, '#face-active'), true, 'the face is still on for the next angle');
  // Cancel before a key: nothing is armed.
  await page.click('#face-done');
  await page.click('#face-start');
  await page.click('#face-cancel');
  await page.click('#shot-types label:has(input[value=base])'); // a segmented control: the label is what's tapped
  await shoot(page);
  await uploaded(s, 4);
  assert.equal(s.posts[3].face_key, null);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  let failed = 0;
  for (const t of [
    aKeyAndItsAnglesGoUpAsOneFaceWithLiveVerdicts,
    theKeysStartTapsLandOnTheAngle,
    theFaceLastsAReloadButTheLiveCheckDoesNot,
    aTestShotNeverJoinsAndNoModuleMeansNoLiveCheck,
  ]) {
    try {
      await t(browser);
      console.log(`ok   ${t.name}`);
    } catch (e) {
      failed++;
      console.log(`FAIL ${t.name}\n${e.stack}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
