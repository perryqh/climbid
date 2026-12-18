// Browser test for "Ask what went wrong" after Identify finds no wall: the
// answer (`coach_left`) offers it; nothing goes up until the climber taps it;
// then the same photo goes to /web/identify/coach with the answer's request id
// and the advice shows. Caps, no signal and "too late" each say so. The
// server and Google's sign-in script are faked with Playwright routes, so this
// needs only crates/server/web.
//
//   node crates/server/web/tests/coach_offer.cjs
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

/** An identify answer: no wall found, with coaching on, unless told otherwise. */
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
    coach_left: 3,
    ...more,
  };
}

/** A match, for the cases that must not offer. */
function matched(more = {}) {
  return answer({
    status: 'match', area_uuid: AREA, area_name: 'Balanced Rock', retake: undefined, coach_left: undefined,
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

const ADVICE = 'A tree covers most of the wall. Step left so it is out of the frame.';

/**
 * The fake server. `resp`: what POST /web/identify answers. `coach`: how POST
 * /web/identify/coach answers, one entry per call: 'ok', 'offline', 'gone',
 * 'daily', 'resting' or 'down'; the last one repeats.
 */
async function fakeServer(page, { resp = answer(), coach = ['ok'] } = {}) {
  const s = { identifies: [], coaches: [] };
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
    if (p === '/web/me') return json({ email: 'friend@example.com', role: 'regular', editor: false });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identifies.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      return json(resp);
    }
    if (p === '/web/identify/coach' && req.method() === 'POST') {
      const what = coach[Math.min(s.coaches.length, coach.length - 1)];
      s.coaches.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      if (what === 'offline') return route.abort('internetdisconnected');
      if (what === 'gone') return json({ error: { code: 'gone', message: 'that answer is too old' } }, 410);
      if (what === 'daily') return json({ error: { code: 'limit', message: "you've asked 5 times" } }, 429);
      if (what === 'resting') return json({ error: { code: 'resting', message: 'photo coaching is resting until next month' } }, 503);
      if (what === 'down') return json({ error: { code: 'upstream', message: "couldn't get advice just now; try again in a minute" } }, 502);
      return json({ advice: ADVICE, left_today: 2 });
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

async function offeredOnlyWhenNoWallWasFoundAndTheServerCoaches(browser) {
  const cases = [
    ['no match', answer(), 'button'],
    ['no coverage', answer({ status: 'no_coverage', retake: undefined }), 'button'],
    ['not sure, with suggestions', answer({ suggestions: [{ area_uuid: AREA, name: 'Balanced Rock' }] }), 'button'],
    ['used up', answer({ coach_left: 0 }), 'used up'],
    ['a match', matched(), 'none'],
    ['coaching off', answer({ coach_left: undefined }), 'none'],
  ];
  for (const [what, resp, offered] of cases) {
    const { context, page, errors, s } = await open(browser, { resp });
    await identify(page);
    assert.equal(await page.locator('.coach-offer').count(), offered === 'none' ? 0 : 1, what);
    assert.equal(await page.locator('.coach-send').count(), offered === 'button' ? 1 : 0, what);
    if (offered === 'button') {
      const text = await page.textContent('.coach-offer');
      assert.match(text, /Anthropic's Claude/, what);
      assert.match(text, /doesn't keep it/, what);
      assert.match(text, /3 left today/, what);
    }
    if (offered === 'used up') assert.match(await page.textContent('.coach-offer'), /used up/, what);
    // The free hint is still shown, and the usual actions are still there.
    if (resp.retake) assert.equal(await page.isVisible('#hint'), true, what);
    assert.equal(await page.locator('.lines-open:not(.coverage-link)').count(), 1, what);
    assert.equal(s.coaches.length, 0, `${what}: nothing sent without a tap`);
    assert.deepEqual(errors, [], what);
    await context.close();
  }
}

async function aTapSendsTheSamePhotoAndShowsTheAdvice(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  await page.click('.coach-send');
  await page.waitForFunction((a) => document.querySelector('.coach-status').textContent === a, ADVICE);
  assert.equal(s.coaches.length, 1);
  const f = s.coaches[0];
  assert.equal(f.request_id.toString(), '3f9c2a7e61b04d0c');
  assert.ok(f.photo.equals(s.identifies[0].photo), 'the photo identify saw, byte for byte');
  assert.deepEqual(Object.keys(f).sort(), ['photo', 'request_id'], 'no location or anything else');
  assert.match(await page.textContent('.coach-offer'), /2 left today/);
  assert.equal(await page.locator('.coach-send').count(), 0, 'asked once');
  assert.deepEqual(errors, []);
  await context.close();
}

async function failuresSaySoAndOnlyRetryableOnesCanBeRetried(browser) {
  for (const [what, coach, says, retry] of [
    ['no signal', ['offline', 'ok'], /No signal/, true],
    ['the model is down', ['down', 'ok'], /try again in a minute/, true],
    ['too late', ['gone'], /Too late/, false],
    ['used up today', ['daily'], /used today's/, false],
    ['resting this month', ['resting'], /resting until next month/, false],
  ]) {
    const { context, page, errors, s } = await open(browser, { coach });
    await identify(page);
    await page.click('.coach-send');
    await page.waitForFunction((re) => new RegExp(re).test(document.querySelector('.coach-status').textContent), says.source);
    if (retry) {
      assert.equal(await page.isDisabled('.coach-send'), false, `${what}: can try again`);
      await page.click('.coach-send');
      await page.waitForFunction((a) => document.querySelector('.coach-status').textContent === a, ADVICE);
      assert.equal(s.coaches.length, 2, what);
    } else {
      assert.equal(await page.locator('.coach-send').count(), 0, `${what}: nothing left to tap`);
    }
    assert.deepEqual(errors, [], what);
    await context.close();
  }
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      offeredOnlyWhenNoWallWasFoundAndTheServerCoaches,
      aTapSendsTheSamePhotoAndShowsTheAdvice,
      failuresSaySoAndOnlyRetryableOnesCanBeRetried,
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
