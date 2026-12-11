// Browser test for offering a new view of a wall as a reference photo: when
// Identify matched a photo only just (`new_view`), the answer offers to send
// it, with Identify's lines, as a suggestion. Nothing is sent until the
// climber taps the offer, ticks the box and taps Send. The server and
// Google's sign-in script are faked with Playwright routes, so this needs only
// crates/server/web.
//
//   node crates/server/web/tests/new_view_offer.cjs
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
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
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

/** An identify answer: a match, a new view unless told otherwise. */
function answer(more = {}) {
  return {
    request_id: '3f9c2a7e61b04d0c',
    status: 'match',
    image: { width: 64, height: 48 },
    area_uuid: AREA,
    area_name: 'Balanced Rock',
    climbs: [
      { climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', line: line() },
      { climb_uuid: 'c2', name: 'Legend Only', tier: 'legend_only', line: null },
    ],
    suggestions: [],
    new_view: true,
    photo_kept: false,
    ...more,
  };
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
 * The fake server. `resp`: what POST /web/identify answers. `suggest`: how POST
 * /web/suggestions answers, one entry per call: 'pending', 'applied', 'offline'
 * or 'too_many'; the last one repeats. `editor`: what /web/me says.
 */
async function fakeServer(page, { resp = answer(), suggest = ['pending'], editor = false } = {}) {
  const s = { identifies: [], suggestions: [] };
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
    if (p === '/web/suggestions' && req.method() === 'POST') {
      const what = suggest[Math.min(s.suggestions.length, suggest.length - 1)];
      s.suggestions.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      if (what === 'offline') return route.abort('internetdisconnected');
      if (what === 'too_many') {
        return json({ error: { code: 'too_many_pending', message: 'You have 20 suggestions waiting for a crag admin.' } }, 429);
      }
      return json({ id: 'sugg1', state: what, issues: [] }, 201);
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

/** The one history entry the page kept. */
async function historyEntry(page) {
  return page.evaluate(async () => {
    const all = await store.all('history');
    return all.map(({ blob, ...rest }) => ({ ...rest, hasBlob: !!blob }));
  });
}

async function offeredOnlyForANewViewWithALine(browser) {
  const cases = [
    ['a new view', answer(), true],
    ['a match that covers the wall', answer({ new_view: undefined }), false],
    ['new_view false', answer({ new_view: false }), false],
    ['not a match', answer({ status: 'no_match', climbs: [], area_uuid: null }), false],
    ['no line to send', answer({ climbs: [{ climb_uuid: 'c2', name: 'Legend Only', tier: 'legend_only', line: null }] }), false],
  ];
  for (const [what, resp, offered] of cases) {
    const { context, page, errors } = await open(browser, { resp });
    await identify(page);
    assert.equal(await page.locator('.offer.new-view').count(), offered ? 1 : 0, what);
    // The usual actions are still there.
    assert.equal(await page.locator('.lines-open').count(), 1, what);
    assert.deepEqual(errors, [], what);
    await context.close();
  }
}

async function nothingIsSentUntilTheBoxIsTicked(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  const offer = page.locator('.offer.new-view');
  assert.match(await offer.textContent(), /new angle on this wall/i);
  // The consent step is hidden until asked for.
  assert.equal(await page.locator('.offer-consent').isVisible(), false);
  await page.click('.offer-open');
  assert.equal(await page.locator('.offer-consent').isVisible(), true);
  assert.match(await page.textContent('.offer-consent'), /keeps your photo on ClimbID/);
  assert.match(await page.textContent('.offer-consent'), /crag admin reviews it first/);
  assert.equal(await page.isChecked('.offer-tick'), false, 'never ticked for them');
  assert.equal(await page.isDisabled('.offer-send'), true);
  // A tap on the disabled button, and one forced through script, send nothing.
  await page.click('.offer-send', { force: true });
  await page.evaluate(() => {
    const b = document.querySelector('.offer-send');
    b.disabled = false;
    b.click();
  });
  await page.waitForTimeout(300);
  assert.equal(s.suggestions.length, 0, 'nothing sent without the tick');
  // Tick and untick: back to disabled.
  await page.check('.offer-tick');
  assert.equal(await page.isDisabled('.offer-send'), false);
  await page.uncheck('.offer-tick');
  assert.equal(await page.isDisabled('.offer-send'), true);
  // Cancel goes back to the offer and forgets the tick.
  await page.check('.offer-tick');
  await page.click('.offer-cancel');
  assert.equal(await page.locator('.offer-consent').isVisible(), false);
  assert.equal(await page.locator('.offer-open').isVisible(), true);
  await page.click('.offer-open');
  assert.equal(await page.isChecked('.offer-tick'), false, 'cancel unticks');
  assert.equal(await page.isDisabled('.offer-send'), true);
  await page.waitForTimeout(200);
  assert.equal(s.suggestions.length, 0);
  // Only the identify request left the phone.
  assert.equal(s.identifies.length, 1);
  assert.deepEqual(errors, []);
  await context.close();
}

async function sendsThePhotoWithIdentifysLinesAndConsent(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  await page.click('.offer-open');
  await page.check('.offer-tick');
  await page.click('.offer-send');
  await page.waitForFunction(() => /^Sent\./.test(document.querySelector('.offer-status').textContent));
  assert.equal(s.suggestions.length, 1);
  const f = s.suggestions[0];
  const text = (k) => f[k] && f[k].toString();
  assert.equal(text('consent'), 'true');
  assert.equal(text('reason'), 'new_view');
  assert.equal(text('answer'), 'match');
  assert.equal(text('request_id'), '3f9c2a7e61b04d0c');
  assert.equal(text('area_uuid'), AREA);
  assert.equal(text('edited'), '', 'none of the lines are the climber\'s');
  assert.match(text('client_id'), /^[a-z0-9]{12}$/);
  assert.match(text('captured_at_millis'), /^\d+$/);
  // The same photo Identify got, byte for byte.
  assert.ok(f.photo.equals(s.identifies[0].photo), 'the photo identify saw');
  // Identify's drawn line, cut to the points that matter, with its hidden stretch
  // (by the Rust module, lines.wasm); the legend-only climb has no line and isn't sent.
  const lines = JSON.parse(text('lines'));
  assert.equal(lines.length, 1);
  assert.equal(lines[0].climb_uuid, 'c1');
  assert.equal(lines[0].climb_name, 'Easy Street');
  assert.deepEqual(lines[0].points, [[0.3, 0.9], [0.3, 0.66], [0.3, 0.38], [0.3, 0.1]]);
  assert.deepEqual(lines[0].hidden, [[1, 2]]);
  assert.equal(lines[0].start, 'ground');
  assert.equal(lines[0].end, 'top');
  // The phone remembers it was sent, and the offer doesn't come back.
  const [entry] = await historyEntry(page);
  assert.equal(entry.suggested, 'pending');
  assert.equal(entry.suggestId, text('client_id'));
  assert.equal(await page.locator('.offer-send').isVisible(), false);
  assert.match(await page.textContent('.lines-open'), /Fix or add lines/);
  await page.goto(`${ORIGIN}/history#${encodeURIComponent(entry.id)}`);
  await page.waitForSelector('#detail:not([hidden])');
  await page.waitForSelector('.lines-open');
  assert.equal(await page.locator('.offer.new-view').count(), 0, 'sent: not offered again');
  assert.match(await page.textContent('.lines-open'), /Lines sent for review/);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aRetryAfterNoSignalSendsTheSameId(browser) {
  const { context, page, errors, s } = await open(browser, { suggest: ['offline', 'too_many', 'pending'] });
  await identify(page);
  await page.click('.offer-open');
  await page.check('.offer-tick');
  await page.click('.offer-send');
  await page.waitForFunction(() => /No signal/.test(document.querySelector('.offer-status').textContent));
  assert.equal(await page.isDisabled('.offer-send'), false, 'can try again');
  await page.click('.offer-send');
  await page.waitForFunction(() => /20 suggestions waiting/.test(document.querySelector('.offer-status').textContent));
  await page.click('.offer-send');
  await page.waitForFunction(() => /^Sent\./.test(document.querySelector('.offer-status').textContent));
  assert.equal(s.suggestions.length, 3);
  const ids = s.suggestions.map((f) => f.client_id.toString());
  assert.equal(new Set(ids).size, 1, 'one photo, one id');
  for (const f of s.suggestions) assert.equal(f.consent.toString(), 'true');
  assert.deepEqual(errors, []);
  await context.close();
}

async function noThanksIsRemembered(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  await page.click('.offer-no');
  assert.equal(await page.locator('.offer.new-view').count(), 0);
  await page.waitForFunction(async () => (await store.all('history'))[0].declinedReference === true);
  const [entry] = await historyEntry(page);
  assert.equal(entry.declinedReference, true);
  await page.goto(`${ORIGIN}/history#${encodeURIComponent(entry.id)}`);
  await page.waitForSelector('#detail:not([hidden])');
  await page.waitForSelector('.lines-open');
  assert.equal(await page.locator('.offer.new-view').count(), 0, 'not offered again');
  assert.equal(s.suggestions.length, 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function historyOffersAnAnswerNotYetSent(browser) {
  const { context, page, errors, s } = await open(browser);
  await identify(page);
  const [entry] = await historyEntry(page);
  assert.equal(entry.hasBlob, true);
  await page.goto(`${ORIGIN}/history#${encodeURIComponent(entry.id)}`);
  await page.waitForSelector('#detail:not([hidden])');
  await page.waitForSelector('.offer.new-view');
  await page.click('.offer-open');
  assert.equal(await page.isDisabled('.offer-send'), true);
  await page.check('.offer-tick');
  await page.click('.offer-send');
  await page.waitForFunction(() => /^Sent\./.test(document.querySelector('.offer-status').textContent));
  assert.equal(s.suggestions.length, 1);
  assert.equal(s.suggestions[0].reason.toString(), 'new_view');
  assert.deepEqual(errors, []);
  await context.close();
}

async function aCragAdminsOfferSavesAtOnce(browser) {
  const { context, page, errors, s } = await open(browser, { editor: true, suggest: ['applied'] });
  await identify(page);
  await page.click('.offer-open');
  assert.match(await page.textContent('.offer-consent'), /On your own crags it's used straight away/);
  assert.equal(await page.textContent('.offer-send'), 'Save');
  assert.equal(await page.isDisabled('.offer-send'), true, 'a crag admin ticks too');
  await page.check('.offer-tick');
  await page.click('.offer-send');
  await page.waitForFunction(() => /^Saved\./.test(document.querySelector('.offer-status').textContent));
  assert.equal(s.suggestions[0].consent.toString(), 'true');
  const [entry] = await historyEntry(page);
  assert.equal(entry.suggested, 'applied');
  assert.deepEqual(errors, []);
  await context.close();
}

async function theHomePageOffersToo(browser) {
  const { context, page, errors } = await open(browser, {}, '/app');
  await page.waitForSelector('#signed-in:not([hidden])');
  await identify(page);
  assert.equal(await page.locator('.offer.new-view').count(), 1);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      offeredOnlyForANewViewWithALine,
      nothingIsSentUntilTheBoxIsTicked,
      sendsThePhotoWithIdentifysLinesAndConsent,
      aRetryAfterNoSignalSendsTheSameId,
      noThanksIsRemembered,
      historyOffersAnAnswerNotYetSent,
      aCragAdminsOfferSavesAtOnce,
      theHomePageOffersToo,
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
