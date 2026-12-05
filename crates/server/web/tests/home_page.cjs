// Browser test for the app's home page (/app): the Identify card works right
// there, History says what's kept, and Crag tools show by role with a count of
// what waits on the Reports tile. The server and Google's sign-in script are
// faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/home_page.cjs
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
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
};

const ANSWER = {
  status: 'match',
  area_name: 'Balanced Rock',
  climbs: [
    { climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', line: { points: [[0.2, 0.9], [0.3, 0.1]] } },
    { climb_uuid: 'c2', name: 'Hard Times', grade: '5.11a', tier: 'dashed', line: { points: [[0.6, 0.9], [0.7, 0.1]] } },
  ],
};

const PEOPLE = {
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
  crag_admin: { email: 'admin@example.com', role: 'crag_admin', editor: true },
  super_admin: { email: 'perry@example.com', role: 'super_admin', editor: true },
};

/**
 * `me`: who /web/me says is signed in (null: nobody). `reports`, `suggestions`:
 * how many are open, or null for a server error.
 */
async function fakeServer(page, { me = null, reports = 0, suggestions = 0 } = {}) {
  const s = { identifies: 0, asked: [] };
  await page.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    s.asked.push(p);
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/reports') {
      return reports == null ? json({ error: { message: 'boom' } }, 500) : json({ reports: Array.from({ length: reports }, (_, i) => ({ id: `r${i}` })) });
    }
    if (p === '/web/suggestions') {
      return suggestions == null ? json({ error: { message: 'boom' } }, 500) : json({ suggestions: Array.from({ length: suggestions }, (_, i) => ({ id: `s${i}` })) });
    }
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identifies += 1;
      return json(ANSWER);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function open(browser, opts, url = '/app') {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, opts);
  await page.goto(`${ORIGIN}${url}`);
  return { context, page, errors, s };
}

const visible = (page, sel) => page.locator(sel).isVisible();

async function signedOutSeesSignInOnly(browser) {
  const { context, page, errors } = await open(browser, { me: null });
  await page.waitForSelector('#fake-google');
  assert.equal(await visible(page, '#signed-out'), true);
  assert.equal(await visible(page, '#signed-in'), false);
  // The identify script is on this page too, but it must not bounce a stranger
  // back to /app (a reload loop): only the identify page does that.
  await page.waitForTimeout(300);
  assert.equal(new URL(page.url()).pathname, '/app');
  assert.deepEqual(errors, []);
  await context.close();
}

async function regularSeesIdentifyAndHistoryOnly(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular, reports: 4 });
  await page.waitForSelector('#signed-in:not([hidden])');
  assert.equal(await visible(page, '.hero label[for=camera]'), true);
  assert.equal(await visible(page, '.hero label[for=library]'), true);
  assert.match(await page.textContent('.hero label[for=camera]'), /Take a photo/);
  assert.equal(await visible(page, 'a.row[href="/history"]'), true);
  await page.waitForFunction(() => /kept on this phone/.test(document.getElementById('history-sub').textContent));
  assert.equal(await page.textContent('#history-sub'), 'Walls you identify are kept on this phone.');
  assert.equal(await visible(page, '.editor-only'), false, 'no crag tools');
  assert.equal(await visible(page, 'a[href="/admin"]'), false);
  assert.equal(await visible(page, 'a[href="/capture"]'), false);
  assert.ok(!s.asked.includes('/web/reports'), 'a regular climber never asks for reports');
  assert.equal(await page.textContent('#who'), 'friend@example.com');
  assert.deepEqual(errors, []);
  await context.close();
}

async function cragAdminSeesToolsAndCount(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.crag_admin, reports: 2, suggestions: 1 });
  await page.waitForSelector('.editor-only:not([hidden])');
  for (const href of ['/capture', '/desk/', '/reports']) {
    assert.equal(await visible(page, `.tools a[href="${href}"]`), true, href);
  }
  assert.equal(await visible(page, 'a[href="/admin"]'), false, 'People is for super admins');
  await page.waitForSelector('#reports-badge:not([hidden])');
  assert.equal(await page.textContent('#reports-badge'), '3');
  assert.deepEqual(errors, []);
  await context.close();
}

async function superAdminSeesPeople(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.super_admin, reports: 0, suggestions: 0 });
  await page.waitForSelector('.editor-only:not([hidden])');
  assert.equal(await visible(page, '.tools a[href="/admin"]'), true);
  // Nothing waiting: no badge.
  await page.waitForTimeout(200);
  assert.equal(await visible(page, '#reports-badge'), false);
  assert.deepEqual(errors, []);
  await context.close();
}

async function badgeHidesWhenCountFails(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.crag_admin, reports: null, suggestions: 2 });
  await page.waitForSelector('.editor-only:not([hidden])');
  await page.waitForTimeout(300);
  assert.equal(await visible(page, '#reports-badge'), false);
  assert.equal(await visible(page, '.tools a[href="/reports"]'), true, 'the tile still works');
  assert.deepEqual(errors, []);
  await context.close();
}

/** A real JPEG, drawn in the page. */
async function jpeg(page) {
  const b64 = await page.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 64; c.height = 48;
    const x = c.getContext('2d');
    x.fillStyle = '#a08060'; x.fillRect(0, 0, 64, 48);
    return c.toDataURL('image/jpeg').split(',')[1];
  });
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

async function identifyFromTheHomePage(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForSelector('#signed-in:not([hidden])');
  await page.setInputFiles('#library', await jpeg(page));
  await page.waitForSelector('#result:not([hidden])');
  assert.equal(s.identifies, 1);
  assert.match(await page.textContent('#status'), /^Balanced Rock: 2 climbs/);
  assert.deepEqual(await page.locator('#climbs li .climb').allTextContents(), ['Easy Street 5.6', 'Hard Times 5.11a']);
  assert.equal(await page.locator('#lines polyline:not(.halo)').count(), 2);
  assert.equal(new URL(page.url()).pathname, '/app', 'the answer shows on the home page');
  // The answer went to History, and the History line counts it on the next visit.
  await page.reload();
  await page.waitForFunction(() => /1 wall identified/.test(document.getElementById('history-sub').textContent));
  assert.deepEqual(errors, []);
  await context.close();
}

async function identifyPageStillWorks(browser) {
  const signedOut = await open(browser, { me: null }, '/identify');
  await signedOut.page.waitForURL(`${ORIGIN}/app`);
  await signedOut.context.close();

  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular }, '/identify');
  await page.waitForFunction(() => document.getElementById('who').textContent === 'friend@example.com');
  await page.setInputFiles('#library', await jpeg(page));
  await page.waitForSelector('#result:not([hidden])');
  assert.equal(s.identifies, 1);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      signedOutSeesSignInOnly,
      regularSeesIdentifyAndHistoryOnly,
      cragAdminSeesToolsAndCount,
      superAdminSeesPeople,
      badgeHidesWhenCountFails,
      identifyFromTheHomePage,
      identifyPageStillWorks,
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
