// Browser test for Field Mode's photo check (issue 164): each photo is checked
// right after it's taken, and a poor one gets a warning with Retake and Keep it
// while its upload waits. A good photo goes at once; Keep it uploads; Retake
// drops it and opens the camera again (the library for a library photo); a new
// photo instead of an answer keeps the last one. Where the phone reads
// features, they decide; a slow module or none falls back to the pixels.
//
// The extraction module is a stand-in with the real one's exports, and the
// server and Google's script are faked with Playwright routes, so this needs
// only crates/server/web. photo_check_unit.cjs covers the measures themselves.
//
//   node crates/server/web/tests/capture_check.cjs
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

/**
 * The stand-in module's glue. `mode` says what features it reads: 'fine'
 * (4096 strong ones everywhere), 'weak' (everywhere, faint), 'strip' (strong,
 * only along the bottom), or 'slow' (5 s a read, over the page's 3 s budget).
 */
function glue(mode) {
  return `
export default async function init(opts) {
  const r = await fetch(opts.module_or_path);
  if (!r.ok) throw new Error('no module');
}
export function warm_up_for() {}
export function extract_rgba(w, h, px) {
  if (px.length !== w * h * 4) throw new Error('wrong pixel count');
  const mode = ${JSON.stringify(mode)};
  if (mode === 'slow') { const end = Date.now() + 5000; while (Date.now() < end) {} }
  const n = 4096;
  const b = new Uint8Array(16 + n * 76);
  const v = new DataView(b.buffer);
  b.set([88, 70, 68, 49]);
  v.setUint16(4, w, true); v.setUint16(6, h, true); v.setUint16(8, w, true); v.setUint16(10, h, true);
  v.setUint32(12, n, true);
  for (let k = 0; k < n; k++) {
    const at = 16 + k * 76;
    const x = (k * 37) % w, y = mode === 'strip' ? h - 1 - (k % 40) : (k * 53) % h;
    v.setUint16(at, x, true); v.setUint16(at + 2, y, true);
    v.setFloat32(at + 4, mode === 'weak' ? 0.05 : 0.2, true);
  }
  return b;
}`;
}

/** The fake server. `o.module`: the glue's mode, or null for phone features off. */
async function fakeServer(context, o) {
  const s = { posts: 0 };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === JS) return route.fulfill({ contentType: 'text/javascript', body: glue(o.module) });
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
    if (p === '/web/captures' && req.method() === 'POST') {
      s.posts++;
      return json({ id: `cap_${s.posts}`, created: true }, 201);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(browser, o = {}) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const s = await fakeServer(context, { module: null, ...o });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  if (o.module) await page.waitForFunction(() => phone.ready || phone.off);
  return { context, page, errors, s };
}

/**
 * A 2000 x 1500 JPEG drawn in the page: 'sharp' (fine grain on big shapes, like
 * rock), 'blurry' (big shapes only, smooth), or 'flat' (one colour).
 */
async function photo(page, kind) {
  const b64 = await page.evaluate((kind) => {
    const c = document.createElement('canvas');
    c.width = 2000; c.height = 1500;
    const x = c.getContext('2d');
    x.fillStyle = '#887766';
    x.fillRect(0, 0, 2000, 1500);
    if (kind !== 'flat') {
      let seed = 7;
      const rnd = () => { seed = (seed * 16807) % 2147483647; return seed / 2147483647; };
      if (kind === 'blurry') x.filter = 'blur(24px)';
      for (let i = 0; i < 60; i++) {
        const v = Math.floor(rnd() * 255);
        x.fillStyle = `rgb(${v},${v},${v})`;
        x.beginPath();
        x.arc(rnd() * 2000, rnd() * 1500, 60 + rnd() * 200, 0, 7);
        x.fill();
      }
      x.filter = 'none';
      if (kind === 'sharp') {
        const img = x.getImageData(0, 0, 2000, 1500);
        for (let i = 0; i < img.data.length; i += 4) {
          const d = (rnd() - 0.5) * 80;
          img.data[i] += d; img.data[i + 1] += d; img.data[i + 2] += d;
        }
        x.putImageData(img, 0, 0);
      }
    }
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  }, kind);
  return { name: `${kind}.jpg`, mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

/** Takes a photo with the camera (or the library) and waits for its check. */
async function shoot(page, kind, input = 'camera') {
  await page.evaluate(() => { lastCheck = null; });
  await page.setInputFiles(`#${input}`, await photo(page, kind));
  await page.waitForFunction(() => lastCheck !== null);
  return page.evaluate(() => lastCheck);
}

const warning = (page) => page.locator('#photo-warning');
const queueText = (page) => page.locator('#queue').innerText();

async function waitSaved(page, n) {
  await page.waitForFunction((n) => document.getElementById('queue').innerText.split('Saved').length - 1 >= n, n);
}

async function aSharpPhotoGoesWithNoWarning(browser) {
  const { context, page, errors, s } = await open(browser);
  const r = await shoot(page, 'sharp');
  assert.equal(r.verdict, null, `sharpness ${r.sharpness}`);
  assert.equal(r.features, null, 'no module: pixels only');
  await waitSaved(page, 1);
  assert.equal(await warning(page).isHidden(), true);
  assert.equal(s.posts, 1);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aBlurryPhotoWaitsUntilKept(browser) {
  const { context, page, errors, s } = await open(browser);
  // A climb tagged, so Keep it goes on to tapping its start.
  await page.fill('#search', 'Easy');
  // A match, not "Climb list not loaded yet" while the list's module loads.
  await page.locator('#matches li:not(.muted)').first().click();
  const r = await shoot(page, 'blurry');
  assert.equal(r.verdict, 'blurry', `sharpness ${r.sharpness}, gray variance ${r.grayVar}`);
  assert.equal(await warning(page).isVisible(), true);
  assert.match(await page.locator('#photo-warning-text').innerText(), /looks blurry.*retake/i);
  assert.equal(await page.locator('#photo-retake').innerText(), 'Retake');
  assert.match(await queueText(page), /Waiting for you: keep or retake/);
  assert.equal(await page.locator('#starts').isHidden(), true, 'no start tapping until it is kept');
  await page.waitForTimeout(500);
  assert.equal(s.posts, 0, 'held while the warning is open');
  await page.click('#photo-keep');
  await waitSaved(page, 1);
  assert.equal(s.posts, 1);
  assert.equal(await warning(page).isHidden(), true);
  assert.equal(await page.locator('#starts').isVisible(), true, 'kept: now tap where it starts');
  assert.deepEqual(errors, []);
  await context.close();
}

async function retakeDropsThePhotoAndOpensTheCamera(browser) {
  const { context, page, errors, s } = await open(browser);
  const r = await shoot(page, 'flat');
  assert.equal(r.verdict, 'little_rock');
  assert.match(await page.locator('#photo-warning-text').innerText(), /little rock/i);
  await page.evaluate(() => {
    window.opened = [];
    for (const id of ['camera', 'library']) document.getElementById(id).addEventListener('click', (e) => { window.opened.push(id); e.preventDefault(); });
  });
  await page.click('#photo-retake');
  await page.waitForFunction(() => !document.getElementById('queue').innerText.trim());
  assert.deepEqual(await page.evaluate(() => window.opened), ['camera']);
  assert.equal(await warning(page).isHidden(), true);
  // Nothing was sent, and nothing is left to send.
  await page.evaluate(() => flush());
  await page.waitForTimeout(300);
  assert.equal(s.posts, 0);
  assert.equal(await page.evaluate(async () => (await queue.all()).length), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aLibraryPhotoOffersAnotherFromTheLibrary(browser) {
  const { context, page, errors } = await open(browser);
  await shoot(page, 'flat', 'library');
  assert.equal(await page.locator('#photo-retake').innerText(), 'Choose another');
  await page.evaluate(() => {
    window.opened = [];
    for (const id of ['camera', 'library']) document.getElementById(id).addEventListener('click', (e) => { window.opened.push(id); e.preventDefault(); });
  });
  await page.click('#photo-retake');
  await page.waitForFunction(() => window.opened.length > 0);
  assert.deepEqual(await page.evaluate(() => window.opened), ['library']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aNewPhotoKeepsTheOneWaiting(browser) {
  const { context, page, errors, s } = await open(browser);
  await shoot(page, 'blurry');
  assert.equal(await warning(page).isVisible(), true);
  // The admin shoots again instead of answering: both go.
  const r = await shoot(page, 'sharp');
  assert.equal(r.verdict, null);
  await waitSaved(page, 2);
  assert.equal(s.posts, 2);
  assert.equal(await warning(page).isHidden(), true);
  assert.deepEqual(errors, []);
  await context.close();
}

async function removingTheWaitingPhotoClosesItsWarning(browser) {
  const { context, page, errors, s } = await open(browser);
  await shoot(page, 'flat');
  await page.locator('#queue').getByRole('button', { name: 'Remove' }).click();
  await page.waitForFunction(() => document.getElementById('photo-warning').hidden);
  await page.waitForTimeout(300);
  assert.equal(s.posts, 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function featuresDecideWhereThePhoneReadsThem(browser) {
  // Blurry pixels, but the matcher would find plenty: no warning.
  {
    const { context, page, errors, s } = await open(browser, { module: 'fine' });
    const r = await shoot(page, 'blurry');
    assert.ok(r.features, 'features were read');
    assert.equal(r.features.count, 4096);
    assert.equal(r.features.cells, 64);
    assert.equal(r.verdict, null);
    await waitSaved(page, 1);
    assert.equal(s.posts, 1);
    assert.deepEqual(errors, []);
    await context.close();
  }
  // Sharp pixels, but faint features: blurry.
  {
    const { context, page, errors } = await open(browser, { module: 'weak' });
    const r = await shoot(page, 'sharp');
    assert.equal(r.verdict, 'blurry');
    assert.equal(await warning(page).isVisible(), true);
    assert.deepEqual(errors, []);
    await context.close();
  }
  // Features only along the bottom: little rock in the frame.
  {
    const { context, page, errors } = await open(browser, { module: 'strip' });
    const r = await shoot(page, 'sharp');
    assert.ok(r.features.cells < 20, `${r.features.cells} cells`);
    assert.equal(r.verdict, 'little_rock');
    assert.deepEqual(errors, []);
    await context.close();
  }
}

async function aSlowModuleFallsBackToThePixels(browser) {
  const { context, page, errors, s } = await open(browser, { module: 'slow' });
  const r = await shoot(page, 'blurry');
  assert.ok(r.ms >= 3000 && r.ms < 4500, `gave up on the module at its 3 s budget: ${r.ms} ms`);
  assert.equal(r.features, null);
  assert.equal(r.verdict, 'blurry', 'judged on the pixels');
  assert.equal(await page.evaluate(() => phone.off), 'slow');
  await page.click('#photo-keep');
  await waitSaved(page, 1);
  assert.equal(s.posts, 1);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      aSharpPhotoGoesWithNoWarning,
      aBlurryPhotoWaitsUntilKept,
      retakeDropsThePhotoAndOpensTheCamera,
      aLibraryPhotoOffersAnotherFromTheLibrary,
      aNewPhotoKeepsTheOneWaiting,
      removingTheWaitingPhotoClosesItsWarning,
      featuresDecideWhereThePhoneReadsThem,
      aSlowModuleFallsBackToThePixels,
    ]) {
      await t(browser);
      console.log(`ok - ${t.name}`);
    }
    console.log('capture_check: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
