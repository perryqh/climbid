// Browser test for keeping a photo Identify found no wall in: the answer
// (`keep_later_days`) offers "Keep this photo to help improve ClimbID", off by
// default. Nothing goes up again until the climber ticks the box and taps Keep;
// then the same photo goes to /web/identify/keep with the answer's request id.
// The server and Google's sign-in script are faked with Playwright routes, so
// this needs only crates/server/web.
//
//   node crates/server/web/tests/keep_offer.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/identify': ['identify.html', 'text/html'],
  '/history': ['history.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/history.js': ['history.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
};

const AREA = '0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10';

/** A straight line of 21 points up the wall, dashed (hidden) from point 6 to 12. */
function line() {
  const points = [];
  const dashed = [];
  for (let i = 0; i <= 20; i++) {
    points.push([0.3, 0.9 - i * 0.04]);
    dashed.push(i >= 6 && i <= 12);
  }
  return { points, dashed };
}

/** An identify answer: no wall found, with the offer to keep, unless told otherwise. */
function answer(more = {}) {
  return {
    request_id: '3f9c2a7e61b04d0c',
    status: 'no_match',
    image: { width: 64, height: 48 },
    area_uuid: null,
    climbs: [],
    suggestions: [],
    retake: 'different_angle',
    photo_kept: false,
    keep_later_days: 90,
    ...more,
  };
}

/** A match, for the cases that must not offer. */
function matched(more = {}) {
  return answer({
    status: 'match', area_uuid: AREA, area_name: 'Balanced Rock', retake: undefined, keep_later_days: undefined,
    climbs: [{ climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', line: line() }],
    ...more,
  });
}

/** The parts of a multipart body: {name: Buffer}. */
function parseMultipart(body, type) {
  const boundary = Buffer.from('--' + /boundary=(.+)$/.exec(type)[1]);
  const parts = {};
  let at = body.indexOf(boundary);
  while (at >= 0) {
    const next = body.indexOf(boundary, at + boundary.length);
    if (next < 0) break;
    const part = body.subarray(at + boundary.length + 2, next - 2);
    const split = part.indexOf('\r\n\r\n');
    const head = part.subarray(0, split).toString();
    parts[/name="([^"]+)"/.exec(head)[1]] = part.subarray(split + 4);
    at = next;
  }
  return parts;
}

/**
 * The fake server. `resp`: what POST /web/identify answers. `keep`: how POST
 * /web/identify/keep answers, one entry per call: 'ok', 'offline', 'gone' or
 * 'full'; the last one repeats.
 */
async function fakeServer(page, { resp = answer(), keep = ['ok'], editor = false } = {}) {
  const s = { identifies: [], keeps: [] };
  await page.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'friend@example.com', role: editor ? 'crag_admin' : 'regular', editor });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identifies.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      return json(resp);
    }
    if (p === '/web/identify/keep' && req.method() === 'POST') {
      const what = keep[Math.min(s.keeps.length, keep.length - 1)];
      s.keeps.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      if (what === 'offline') return route.abort('internetdisconnected');
      if (what === 'gone') return json({ error: { code: 'gone', message: 'that answer is too old' } }, 410);
      if (what === 'full') return json({ error: { code: 'storage_full', message: 'the server is low on space' } }, 507);
      return json({ kept: true, keep_days: 90 });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** A small JPEG drawn in the page. */
async function photo(page) {
  const b64 = await page.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 64; c.height = 48;
    const x = c.getContext('2d');
    x.fillStyle = '#8a7a6a'; x.fillRect(0, 0, 64, 48);
    x.fillStyle = '#3a2a1a'; x.fillRect(20, 5, 8, 40);
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  });
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

async function open(browser, opts, at = '/identify') {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, opts);
  await page.goto(`${ORIGIN}${at}`);
  await page.waitForFunction(() => document.getElementById('who') && document.getElementById('who').textContent === 'friend@example.com');
  return { context, page, errors, s };
}

/** Identifies a photo and waits for the answer. */
async function identify(page) {
  await page.setInputFiles('#library', await photo(page));
  await page.waitForFunction(() => /climb|No match|No reference/.test(document.getElementById('status').textContent));
}

async function offeredOnlyWhenNoWallWasFoundAndTheServerOffers(browser) {
  const cases = [
    ['no match', answer(), true],
    ['no coverage', answer({ status: 'no_coverage', retake: undefined }), true],
    ['not sure, with suggestions', answer({ suggestions: [{ area_uuid: AREA, name: 'Balanced Rock' }] }), true],
    ['a match', matched(), false],
    ['no offer from the server', answer({ keep_later_days: undefined }), false],
    ['kept already', answer({ photo_kept: true }), false],
  ];
  for (const [what, resp, offered] of cases) {
    const { context, page, errors } = await open(browser, { resp });
    await identify(page);
    assert.equal(await page.locator('.keep-offer').count(), offered ? 1 : 0, what);
    if (offered) assert.match(await page.textContent('.keep-offer'), /deleted after 90 days/, what);
    // The usual actions are still there.
    assert.equal(await page.locator('.lines-open:not(.coverage-link)').count(), 1, what);
    assert.deepEqual(errors, [], what);
    await context.close();
  }
}

async function nothingGoesUpUntilTheBoxIsTicked(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  assert.match(await page.textContent('.keep-offer label'), /Keep this photo to help improve ClimbID/);
  assert.equal(await page.isChecked('.keep-tick'), false, 'off by default');
  assert.equal(await page.isDisabled('.keep-send'), true);
  // A tap on the disabled button, and one forced through script, send nothing.
  await page.click('.keep-send', { force: true });
  await page.evaluate(() => {
    const b = document.querySelector('.keep-send');
    b.disabled = false;
    b.click();
  });
  await page.waitForTimeout(300);
  assert.equal(s.keeps.length, 0, 'nothing sent without the tick');
  await page.check('.keep-tick');
  assert.equal(await page.isDisabled('.keep-send'), false);
  await page.uncheck('.keep-tick');
  assert.equal(await page.isDisabled('.keep-send'), true);
  await page.waitForTimeout(200);
  assert.equal(s.keeps.length, 0);
  assert.equal(s.identifies.length, 1, 'only the identify left the phone');
  assert.deepEqual(errors, []);
  await context.close();
}

async function keepSendsTheSamePhotoWithTheRequestId(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  await page.check('.keep-tick');
  await page.click('.keep-send');
  await page.waitForFunction(() => /^Thanks\./.test(document.querySelector('.keep-status').textContent));
  assert.match(await page.textContent('.keep-status'), /kept for 90 days/);
  assert.equal(s.keeps.length, 1);
  const f = s.keeps[0];
  assert.equal(f.request_id.toString(), '3f9c2a7e61b04d0c');
  assert.ok(f.photo.equals(s.identifies[0].photo), 'the photo identify saw, byte for byte');
  // A library photo has no location of ours, and none is made up.
  assert.equal(f.lat, undefined);
  // The choice is gone once made.
  assert.equal(await page.locator('.keep-tick').count(), 0);
  assert.equal(await page.locator('.keep-send').count(), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function noSignalCanBeRetriedAndTooLateSaysSo(browser) {
  {
    const { context, page, errors, s } = await open(browser, { keep: ['offline', 'ok'] });
    await identify(page);
    await page.check('.keep-tick');
    await page.click('.keep-send');
    await page.waitForFunction(() => /No signal/.test(document.querySelector('.keep-status').textContent));
    assert.equal(await page.isDisabled('.keep-send'), false, 'can try again');
    await page.click('.keep-send');
    await page.waitForFunction(() => /^Thanks\./.test(document.querySelector('.keep-status').textContent));
    assert.equal(s.keeps.length, 2);
    assert.deepEqual(errors, []);
    await context.close();
  }
  {
    const { context, page, errors } = await open(browser, { keep: ['full'] });
    await identify(page);
    await page.check('.keep-tick');
    await page.click('.keep-send');
    await page.waitForFunction(() => /low on space/.test(document.querySelector('.keep-status').textContent));
    assert.equal(await page.isDisabled('.keep-send'), false);
    assert.deepEqual(errors, []);
    await context.close();
  }
  {
    const { context, page, errors } = await open(browser, { keep: ['gone'] });
    await identify(page);
    await page.check('.keep-tick');
    await page.click('.keep-send');
    await page.waitForFunction(() => /too late/.test(document.querySelector('.keep-status').textContent));
    assert.equal(await page.locator('.keep-send').count(), 0, 'nothing left to tap');
    assert.deepEqual(errors, []);
    await context.close();
  }
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      offeredOnlyWhenNoWallWasFoundAndTheServerOffers,
      nothingGoesUpUntilTheBoxIsTicked,
      keepSendsTheSamePhotoWithTheRequestId,
      noSignalCanBeRetriedAndTooLateSaysSo,
    ]) {
      await t(browser);
      console.log(`ok - ${t.name}`);
    }
  } finally {
    await browser.close();
  }
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
