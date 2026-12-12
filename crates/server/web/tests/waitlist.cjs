// Browser test for the waiting list: a sign-in from someone not invited shows
// the waiting-list card (Google and emailed link), the crag admin request page
// works with a waiting-list token and with a regular user's session, and the
// People page lists who waits with one-tap Invite / Make crag admin / Dismiss.
// The server and Google's script are faked.
//
//   node crates/server/web/tests/waitlist.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';
const TOKEN = 'cd'.repeat(32);
const LINK = 'ab'.repeat(32);
const AREA = '0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10';
const AREA2 = '1c8b1f4d-3a2f-4d9b-8e7c-4b2d7f3a5c21';
const NOW = Math.floor(Date.now() / 1000);

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) {
    const b = document.createElement('button');
    b.id = 'fake-google'; b.textContent = 'Sign in with Google';
    b.addEventListener('click', () => window.__gsi.callback({ credential: 'google-id-token' }));
    el.append(b);
  },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/signin': ['signin.html', 'text/html'],
  '/help-out': ['help-out.html', 'text/html'],
  '/admin': ['admin.html', 'text/html'],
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
  '/web/signin.js': ['signin.js', 'text/javascript'],
  '/web/help-out.js': ['help-out.js', 'text/javascript'],
  '/web/admin.js': ['admin.js', 'text/javascript'],
};

const WAITLISTED = {
  error: { code: 'not_allowed', message: "you're on the waiting list; we'll email you when you're in" },
  waitlisted: true,
  email: 'sam@example.com',
  waitlist_token: TOKEN,
};

async function open(browser, url, { me = null, waiting = [], requestStatus = 202 } = {}) {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  const s = { calls: [], waiting: waiting.slice() };
  page.s = s;
  await page.route('https://accounts.google.com/**', (r) => r.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await page.route(`${ORIGIN}/**`, (route) => {
    const req = route.request();
    const p = decodeURIComponent(new URL(req.url()).pathname);
    const json = (b, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });
    if (req.method() !== 'GET') s.calls.push([req.method(), p, req.postData() ? JSON.parse(req.postData()) : null, req.headers()['x-waitlist-token'] || null]);
    else if (p === '/web/crag-choices') s.calls.push(['GET', p, null, req.headers()['x-waitlist-token'] || null]);
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ contentType: 'text/javascript', body: '' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client', email_sign_in: true });
    if (p === '/web/session' || p === '/web/session/email') return json(WAITLISTED, 403);
    if (p === '/web/crag-choices') return json([
      { uuid: AREA, name: 'Balanced Rock', path: "Devil's Lake › East Bluff › Balanced Rock" },
      { uuid: AREA2, name: 'Railroad Amphitheater', path: "Devil's Lake › East Bluff › Railroad Amphitheater" },
    ]);
    if (p === '/web/crag-admin-request') return json(requestStatus === 202 ? { requested: true } : { error: { code: 'not_allowed', message: 'expired' } }, requestStatus);
    if (p === '/web/admin/users') return json({ me: 'perry@example.com', users: [{ email: 'perry@example.com', role: 'super_admin', areas: [], updated_unix: NOW, updated_by: 'config', last_used_unix: NOW }] });
    if (p === '/web/admin/invites') return json({ invites: [] });
    if (p === '/web/admin/areas') return json([]);
    if (p === '/web/admin/waitlist') return json({ waiting: s.waiting, crag_names: { [AREA]: "Devil's Lake › East Bluff › Balanced Rock" } });
    let m = p.match(/^\/web\/admin\/waitlist\/([^/]+)\/approve$/);
    if (m) { s.waiting = s.waiting.filter((w) => w.email !== m[1]); return json({ email: m[1], role: JSON.parse(req.postData()).role, emailed: true }); }
    m = p.match(/^\/web\/admin\/waitlist\/([^/]+)$/);
    if (m && req.method() === 'DELETE') { s.waiting = s.waiting.filter((w) => w.email !== m[1]); return route.fulfill({ status: 204 }); }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.goto(ORIGIN + url);
  return page;
}

const tests = {
  async googleStrangerSeesTheWaitingList(browser) {
    const page = await open(browser, '/app');
    await page.click('#fake-google');
    await page.waitForSelector('#waitlisted:not([hidden])');
    assert.equal(await page.textContent('#waitlisted h2'), "You're on the waiting list");
    assert.equal(await page.textContent('.waitlisted-email'), 'sam@example.com');
    assert.equal(await page.locator('#signed-out .auth-options').isVisible(), false, 'no sign-in buttons now');
    assert.equal(await page.locator('#sign-in-error').isVisible(), false);
    const kept = await page.evaluate(() => JSON.parse(sessionStorage.getItem('climbid.waitlist')));
    assert.deepEqual(kept, { token: TOKEN, email: 'sam@example.com' });
    assert.equal(await page.getAttribute('#waitlisted a', 'href'), '/help-out');
    await page.close();
  },

  async emailedLinkStrangerSeesTheWaitingList(browser) {
    const page = await open(browser, `/signin#${LINK}`);
    await page.waitForSelector('#waitlisted:not([hidden])');
    assert.equal(await page.textContent('#title'), 'Thanks for confirming');
    assert.equal(new URL(page.url()).hash, '', 'the spent link leaves the address bar');
    assert.equal(await page.locator('#signin-error').isVisible(), false);
    await page.close();
  },

  async theWaitingListAsksToBeACragAdmin(browser) {
    const page = await open(browser, '/app');
    await page.click('#fake-google');
    await page.click('#waitlisted a');
    await page.waitForSelector('#ask:not([hidden])');
    await page.waitForFunction(() => document.querySelectorAll('#crag-list option').length === 2);
    await page.fill('#crag-search', "Devil's Lake › East Bluff › Balanced Rock");
    await page.waitForSelector('#picked .chip');
    assert.equal(await page.inputValue('#crag-search'), '', 'picked crags move to chips');
    await page.fill('#note', 'Weekends at the bluff');
    await page.click('#ask button[type=submit]');
    await page.waitForSelector('#done:not([hidden])');
    assert.match(await page.textContent('#done'), /We'll email sam@example.com when you're in/);
    const post = page.s.calls.find((c) => c[1] === '/web/crag-admin-request');
    assert.deepEqual(post.slice(0, 4), ['POST', '/web/crag-admin-request', { crags: [AREA], note: 'Weekends at the bluff' }, TOKEN]);
    const choices = page.s.calls.find((c) => c[1] === '/web/crag-choices');
    assert.equal(choices[3], TOKEN, 'the token goes in a header, not the URL');
    await page.close();
  },

  async anEmptyRequestIsStoppedOnThePage(browser) {
    const page = await open(browser, '/help-out', { me: { email: 'friend@example.com', role: 'regular', editor: false } });
    await page.waitForSelector('#ask:not([hidden])');
    await page.click('#ask button[type=submit]');
    await page.waitForSelector('#ask-error:not([hidden])');
    assert.match(await page.textContent('#ask-error'), /Pick a crag/);
    assert.equal(page.s.calls.filter((c) => c[1] === '/web/crag-admin-request').length, 0);
    await page.close();
  },

  async aRegularUserAsksWithTheirSession(browser) {
    const page = await open(browser, '/help-out', { me: { email: 'friend@example.com', role: 'regular', editor: false } });
    await page.waitForSelector('#ask:not([hidden])');
    await page.fill('#note', "Devil's Lake, any wall");
    await page.click('#ask button[type=submit]');
    await page.waitForSelector('#done:not([hidden])');
    assert.match(await page.textContent('#done'), /A super admin will look at it soon/);
    const post = page.s.calls.find((c) => c[1] === '/web/crag-admin-request');
    assert.equal(post[3], null, 'no token: the session says who');
    await page.close();
  },

  async anExpiredTokenSaysSignInAgain(browser) {
    const page = await open(browser, '/app', { requestStatus: 403 });
    await page.click('#fake-google');
    await page.click('#waitlisted a');
    await page.waitForSelector('#ask:not([hidden])');
    await page.fill('#note', 'hi');
    await page.click('#ask button[type=submit]');
    await page.waitForSelector('#ask-error:not([hidden])');
    assert.match(await page.textContent('#ask-error'), /expired/);
    await page.close();
  },

  async editorsAndStrangersAreToldWhy(browser) {
    let page = await open(browser, '/help-out', { me: { email: 'crag@example.com', role: 'crag_admin', editor: true } });
    await page.waitForSelector('#nope:not([hidden])');
    assert.match(await page.textContent('#nope'), /already a crag admin/);
    assert.equal(await page.locator('#ask').isVisible(), false);
    await page.close();
    page = await open(browser, '/help-out');
    await page.waitForSelector('#nope:not([hidden])');
    assert.match(await page.textContent('#nope'), /Sign in first/);
    await page.close();
  },

  async homeShowsTheAskRowToRegularsOnly(browser) {
    for (const [me, shown] of [
      [{ email: 'friend@example.com', role: 'regular', editor: false }, true],
      [{ email: 'crag@example.com', role: 'crag_admin', editor: true }, false],
    ]) {
      const page = await open(browser, '/app', { me });
      await page.waitForSelector('#signed-in:not([hidden])');
      assert.equal(await page.locator('a.row.regular-only').isVisible(), shown, me.role);
      await page.close();
    }
  },

  async peoplePageLetsPerryInOrDismiss(browser) {
    const waiting = [
      { email: 'sam@example.com', name: 'Sam Climber', via: 'google', first_unix: NOW - 86400, last_unix: NOW, tries: 2, role: null,
        request: { crags: [AREA], note: 'Weekends at the bluff', unix: NOW } },
      { email: 'lee@example.com', name: null, via: 'email', first_unix: NOW, last_unix: NOW, tries: 1, role: null, request: null },
      { email: 'friend@example.com', name: null, via: 'app', first_unix: NOW, last_unix: NOW, tries: 0, role: 'regular',
        request: { crags: [AREA], note: '', unix: NOW } },
    ];
    const page = await open(browser, '/admin', { me: { email: 'perry@example.com', role: 'super_admin', editor: true }, waiting });
    await page.waitForSelector('#waiting-section:not([hidden])');
    assert.equal(await page.textContent('#waiting-count'), '3');
    const rows = page.locator('#waiting li');
    const sam = rows.nth(0);
    assert.match(await sam.textContent(), /Sam Climber · sam@example.com/);
    assert.match(await sam.textContent(), /Tried 2 times with Google, last today/);
    assert.match(await sam.textContent(), /Wants to be a crag admin: Devil's Lake › East Bluff › Balanced Rock/);
    assert.match(await sam.textContent(), /Weekends at the bluff/);
    assert.deepEqual(await sam.locator('button').allTextContents(), ['Make crag admin', 'Invite', 'Dismiss']);
    assert.deepEqual(await rows.nth(1).locator('button').allTextContents(), ['Invite', 'Dismiss'], 'no crags asked: no crag admin button');
    assert.match(await rows.nth(2).textContent(), /Regular already/);
    assert.deepEqual(await rows.nth(2).locator('button').allTextContents(), ['Make crag admin', 'Dismiss request']);
    await sam.locator('button', { hasText: 'Make crag admin' }).click();
    await page.waitForFunction(() => document.querySelectorAll('#waiting li').length === 2);
    await page.locator('#waiting li').nth(0).locator('button', { hasText: 'Invite' }).click();
    await page.waitForFunction(() => document.querySelectorAll('#waiting li').length === 1);
    await page.locator('#waiting li').nth(0).locator('button', { hasText: 'Dismiss request' }).click();
    await page.waitForSelector('#waiting-section[hidden]', { state: 'attached' });
    const calls = page.s.calls.filter((c) => c[1].startsWith('/web/admin/waitlist')).map((c) => c.slice(0, 3));
    assert.deepEqual(calls, [
      ['POST', '/web/admin/waitlist/sam@example.com/approve', { role: 'crag_admin' }],
      ['POST', '/web/admin/waitlist/lee@example.com/approve', { role: 'regular' }],
      ['DELETE', '/web/admin/waitlist/friend@example.com', null],
    ]);
    assert.equal(await page.locator('#error').isVisible(), false);
    await page.close();
  },

  async anEmptyListStaysOutOfTheWay(browser) {
    const page = await open(browser, '/admin', { me: { email: 'perry@example.com', role: 'super_admin', editor: true } });
    await page.waitForSelector('#people li');
    await page.waitForTimeout(100);
    assert.equal(await page.locator('#waiting-section').isVisible(), false);
    await page.close();
  },
};

(async () => {
  const browser = await chromium.launch();
  let failed = 0;
  for (const [name, t] of Object.entries(tests)) {
    try {
      await t(browser);
      console.log(`ok - ${name}`);
    } catch (e) {
      failed++;
      console.log(`not ok - ${name}\n${e.stack}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
