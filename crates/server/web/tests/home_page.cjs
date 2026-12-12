// Browser test for the app's home page (/app): the Identify card works right
// there, History says what's kept, and Crag tools show by role with a count of
// what waits on the Reports tile. Signing out (and "Delete my data") clears what
// the phone keeps. The server and Google's sign-in script are
// faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/home_page.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
// localhost is a secure context, so Cache Storage exists as on the real site.
const ORIGIN = 'http://localhost:47811';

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
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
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
async function fakeServer(page, { me = null, reports = 0, suggestions = 0, deleteFails = false } = {}) {
  const s = { identifies: 0, asked: [], deleted: [], me };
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
    if (req.method() === 'DELETE' && (p === '/web/session' || p === '/web/me')) {
      s.deleted.push(req.url().slice(ORIGIN.length));
      if (p === '/web/me' && deleteFails) return json({ error: { code: 'internal', message: 'internal error' } }, 500);
      s.me = null;
      return p === '/web/me' ? json({ suggestions: 1, reports: 0, report_photos: 0, lines: 0, sessions: 2 }) : route.fulfill({ status: 204, body: '' });
    }
    if (p === '/web/me') return s.me ? json(s.me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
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
  assert.equal(await page.textContent('#status .answer-wall'), 'Balanced Rock');
  assert.match(await page.textContent('#status'), /^Balanced Rock\s*2 climbs/);
  assert.deepEqual(await page.locator('#climbs li .climb').allTextContents(), ['Easy Street 5.6', 'Hard Times 5.11a']);
  assert.equal(await page.locator('#lines polyline:not(.halo)').count(), 2);
  assert.equal(new URL(page.url()).pathname, '/app', 'the answer shows on the home page');
  await answerFillsTheScreen(page);
  // The answer went to History, and the History line counts it on the next visit.
  await page.reload();
  await page.waitForFunction(() => /1 wall identified/.test(document.getElementById('history-sub').textContent));
  assert.deepEqual(errors, []);
  await context.close();
}

/**
 * After an answer: the hero is one row (Take another, Library), the page has
 * scrolled to it, and each climb has a number on its line's start and beside its
 * name, in the line's colour. Picking a climb dims the others; picking it again
 * shows them all.
 */
async function answerFillsTheScreen(page) {
  assert.equal(await page.evaluate(() => document.querySelector('.hero').classList.contains('compact')), true);
  assert.equal(await visible(page, '.hero h1'), false, 'the hero\'s title goes');
  assert.equal(await visible(page, '#fix'), false);
  assert.equal((await page.innerText('.hero label[for=camera]')).trim(), 'Take another');
  assert.equal((await page.innerText('.hero label[for=library]')).trim(), 'Library');
  const hero = await page.locator('.hero').boundingBox();
  assert.ok(hero.height < 90, `the hero is one row (${hero.height} px)`);
  await page.waitForFunction(() => Math.abs(document.querySelector('.hero').getBoundingClientRect().top) < 2);
  const photo = await page.locator('#result .photo-wrap').boundingBox();
  assert.ok(photo.y < 260, `the photo starts near the top of the screen (${photo.y} px)`);

  const badges = await page.$$eval('.photo-wrap .line-badge', (bs) => bs.map((b) => ({
    n: b.textContent, left: b.style.left, top: b.style.top, bg: getComputedStyle(b).backgroundColor,
  })));
  assert.deepEqual(badges.map((b) => [b.n, b.left, b.top]), [['1', '20%', '90%'], ['2', '60%', '90%']], 'at each line\'s start');
  const numbers = await page.$$eval('#climbs li .swatch', (ss) => ss.map((x) => [x.textContent, getComputedStyle(x).backgroundColor]));
  assert.deepEqual(numbers.map((x) => x[0]), ['1', '2']);
  assert.deepEqual(numbers.map((x) => x[1]), badges.map((b) => b.bg), 'badge and list number share the line\'s colour');
  const strokes = await page.$$eval('#lines polyline:not(.halo)', (ls) => ls.map((l) => l.getAttribute('stroke')));
  assert.deepEqual(strokes, ['#f97316', '#22d3ee'], 'the shared palette (lines.js)');

  // Climb 1's line and badge, then climb 2's (a picked line is moved on top, so go by colour).
  const opacity = () => page.evaluate(() => ['#f97316', '#22d3ee'].flatMap((c, i) => [
    document.querySelector(`#lines polyline[stroke="${c}"]`), document.querySelectorAll('.photo-wrap .line-badge')[i],
  ]).map((e) => getComputedStyle(e).opacity));
  await page.locator('#climbs li').nth(1).click();
  assert.deepEqual(await opacity(), ['0.25', '0.35', '1', '1'], 'Hard Times picked, Easy Street dimmed');
  assert.equal(await page.locator('#climbs li.selected .climb').textContent(), 'Hard Times 5.11a');
  await page.locator('.photo-wrap .line-badge').nth(0).click();
  assert.deepEqual(await opacity(), ['1', '1', '0.25', '0.35'], 'tapping a badge picks its climb');
  await page.locator('.photo-wrap .line-badge').nth(0).click();
  assert.deepEqual(await opacity(), ['1', '1', '1', '1'], 'tapping it again shows them all');
  assert.equal(await page.locator('#climbs li.selected').count(), 0);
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

/**
 * Puts in IndexedDB a history entry, a waiting photo of this climber's and one
 * of someone else's, and in Cache Storage a kept /web/me and a kept page.
 */
async function seedPhone(page) {
  await page.evaluate(async () => {
    const blob = new Blob(['x'], { type: 'image/jpeg' });
    await store.put('history', { id: 'h1', at: 1, blob, resp: { status: 'no_match', climbs: [] } });
    await store.put('waiting', { id: 'w-mine', at: 2, blob, account: 'friend@example.com' });
    await store.put('waiting', { id: 'w-theirs', at: 3, blob, account: 'someone@example.com' });
    const c = await caches.open('climbid-shell-v2');
    await c.put('/web/me', new Response('{"email":"friend@example.com"}'));
    await c.put('/app', new Response('<html>'));
  });
}

/** What the phone still keeps: IndexedDB database names and cached paths. */
async function phoneKeeps(page) {
  return page.evaluate(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    const c = await caches.open('climbid-shell-v2');
    const cached = (await c.keys()).map((r) => new URL(r.url).pathname).sort();
    return { dbs, cached };
  });
}

async function waitingPhotosAreSentOnlyAsWhoTookThem(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForSelector('#signed-in:not([hidden])');
  await seedPhone(page);
  await page.reload();
  await page.waitForSelector('#signed-in:not([hidden])');
  // This climber's photo is sent once there's signal; someone else's never is.
  await page.waitForFunction(() => /1 photo waiting/.test(document.getElementById('history-sub').textContent));
  assert.equal(s.identifies, 1);
  assert.deepEqual(await page.evaluate(async () => (await store.all('waiting')).map((w) => w.id)), ['w-theirs']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function signOutClearsThePhoneAfterSayingSo(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForSelector('#signed-in:not([hidden])');
  await seedPhone(page);
  // Cancelled: nothing is deleted, here or on the server.
  page.once('dialog', (d) => d.dismiss());
  await page.click('#sign-out');
  await page.waitForTimeout(300);
  assert.deepEqual(s.deleted, []);
  assert.ok((await phoneKeeps(page)).dbs.includes('climbid-identify'));

  let said = '';
  page.once('dialog', (d) => { said = d.message(); d.accept(); });
  await page.click('#sign-out');
  await page.waitForSelector('#signed-out:not([hidden])');
  assert.match(said, /2 photos waiting for signal will be deleted from this phone/);
  assert.deepEqual(s.deleted, ['/web/session']);
  const left = await phoneKeeps(page);
  assert.ok(!left.dbs.includes('climbid-identify'), `IndexedDB left: ${left.dbs}`);
  assert.deepEqual(left.cached, ['/app'], 'who was signed in is forgotten; the page stays for offline');
  assert.equal(await visible(page, '#deleted'), false);
  assert.deepEqual(errors, []);
  await context.close();
}

async function signOutWithNothingWaitingDoesNotAsk(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForSelector('#signed-in:not([hidden])');
  let asked = false;
  page.on('dialog', (d) => { asked = true; d.accept(); });
  await page.click('#sign-out');
  await page.waitForSelector('#signed-out:not([hidden])');
  assert.equal(asked, false);
  assert.deepEqual(s.deleted, ['/web/session']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function signOutEverywhereClearsThePhoneToo(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForSelector('#signed-in:not([hidden])');
  await seedPhone(page);
  page.once('dialog', (d) => d.accept());
  await page.click('#sign-out-everywhere');
  await page.waitForSelector('#signed-out:not([hidden])');
  assert.deepEqual(s.deleted, ['/web/session?everywhere=true']);
  assert.ok(!(await phoneKeeps(page)).dbs.includes('climbid-identify'));
  assert.deepEqual(errors, []);
  await context.close();
}

async function deleteMyDataAsksThenClearsEverything(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForSelector('#signed-in:not([hidden])');
  assert.equal(await visible(page, '#delete-data'), true);
  await seedPhone(page);
  page.once('dialog', (d) => d.dismiss());
  await page.click('#delete-data');
  await page.waitForTimeout(300);
  assert.deepEqual(s.deleted, [], 'cancelled: nothing sent');

  let said = '';
  page.once('dialog', (d) => { said = d.message(); d.accept(); });
  await page.click('#delete-data');
  await page.waitForURL(`${ORIGIN}/app?deleted=1`);
  await page.waitForSelector('#signed-out:not([hidden])');
  assert.match(said, /signs you out on every device/);
  assert.deepEqual(s.deleted, ['/web/me']);
  assert.equal(await visible(page, '#deleted'), true);
  assert.match(await page.textContent('#deleted'), /Your data is deleted/);
  const left = await phoneKeeps(page);
  assert.ok(!left.dbs.includes('climbid-identify'));
  assert.deepEqual(left.cached, ['/app']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aFailedDeleteKeepsEverythingAndSaysSo(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular, deleteFails: true });
  await page.waitForSelector('#signed-in:not([hidden])');
  await seedPhone(page);
  page.once('dialog', (d) => d.accept());
  await page.click('#delete-data');
  await page.waitForFunction(() => /Couldn't delete/.test(document.getElementById('delete-status').textContent));
  assert.deepEqual(s.deleted, ['/web/me']);
  assert.equal(await visible(page, '#signed-in'), true, 'still signed in');
  assert.ok((await phoneKeeps(page)).dbs.includes('climbid-identify'), 'the phone keeps its history');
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
      waitingPhotosAreSentOnlyAsWhoTookThem,
      signOutClearsThePhoneAfterSayingSo,
      signOutWithNothingWaitingDoesNotAsk,
      signOutEverywhereClearsThePhoneToo,
      deleteMyDataAsksThenClearsEverything,
      aFailedDeleteKeepsEverythingAndSaysSo,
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
