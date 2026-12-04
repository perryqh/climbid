// Browser test for invite links: a super admin makes, copies and turns off a
// link on the people page, and a friend opens /join#<code> and signs in with it.
// The server and Google's sign-in script are faked with Playwright routes, so
// this needs only crates/server/web.
//
//   node crates/server/web/tests/invite_links.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';
const CODE = '0123456789abcdef0123456789abcdef';
const DAY = 86400;

// Stands in for https://accounts.google.com/gsi/client: the button signs in at once.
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
  '/admin': ['admin.html', 'text/html'],
  '/join': ['join.html', 'text/html'],
  '/web/admin.js': ['admin.js', 'text/javascript'],
  '/web/join.js': ['join.js', 'text/javascript'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/app.css': ['app.css', 'text/css'],
};

/** `me`: who /web/me says is signed in (null: nobody). `signIn`: how POST /web/session answers. */
async function fakeServer(page, { me = null, signIn = null } = {}) {
  const now = Math.floor(Date.now() / 1000);
  const s = {
    posts: [], deletes: [], sessions: [],
    invites: [
      {
        id: 1, role: 'regular', note: '', created_by: 'perry@example.com', created_unix: now - 3 * DAY,
        expires_unix: now - DAY, max_uses: 10, uses: 2, revoked_unix: null, status: 'expired',
        joined: [{ email: 'a@example.com', used_unix: now - 2 * DAY }, { email: 'b@example.com', used_unix: now - 2 * DAY }],
      },
    ],
  };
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
    if (p === '/app') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>app</title>' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/session' && req.method() === 'POST') {
      s.sessions.push(JSON.parse(req.postData()));
      const [status, body] = signIn;
      return json(body, status);
    }
    if (p === '/web/admin/users') {
      return json({ me: 'perry@example.com', users: [{ email: 'perry@example.com', role: 'super_admin', updated_unix: now, updated_by: 'config', last_used_unix: now }] });
    }
    if (p === '/web/admin/invites' && req.method() === 'GET') return json({ invites: s.invites });
    if (p === '/web/admin/invites' && req.method() === 'POST') {
      const b = JSON.parse(req.postData());
      s.posts.push(b);
      const invite = {
        id: 2, role: b.role, note: b.note || '', created_by: 'perry@example.com', created_unix: now,
        expires_unix: b.expires_in_days ? now + b.expires_in_days * DAY : null, max_uses: b.max_uses,
        uses: 0, revoked_unix: null, status: 'active', joined: [],
      };
      s.invites.unshift(invite);
      return json({ invite, code: CODE }, 201);
    }
    const del = p.match(/^\/web\/admin\/invites\/(\d+)$/);
    if (del && req.method() === 'DELETE') {
      s.deletes.push(Number(del[1]));
      const inv = s.invites.find((i) => i.id === Number(del[1]));
      inv.status = 'turned_off'; inv.revoked_unix = now;
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

async function newPage(browser) {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('dialog', (d) => d.accept());
  return { page, errors };
}

async function adminMakesALink(browser) {
  const { page, errors } = await newPage(browser);
  const s = await fakeServer(page, { me: { email: 'perry@example.com', role: 'super_admin', editor: true } });
  await page.goto(`${ORIGIN}/admin`);
  await page.waitForFunction(() => document.querySelectorAll('#links li').length === 1);
  // The old link: expired, who joined, and nothing to turn off.
  const old = await page.locator('#links li').first().textContent();
  assert.match(old, /Link #1 · Regular/);
  assert.match(old, /Expired · 2 of 10 used/);
  assert.match(old, /Joined: a@example\.com, b@example\.com/);
  assert.equal(await page.locator('#links li').first().locator('button').count(), 0);
  // A link can't give super admin, and the form starts on 7 days, 10 people.
  const roles = await page.locator('#link-role option').evaluateAll((os) => os.map((o) => o.value));
  assert.deepEqual(roles, ['regular', 'crag_admin']);
  assert.equal(await page.inputValue('#link-days'), '7');
  assert.equal(await page.inputValue('#link-uses'), '10');
  assert.equal(await page.locator('#link-made').isVisible(), false);

  await page.fill('#link-note', '  Tuesday crew ');
  await page.selectOption('#link-role', 'crag_admin');
  await page.selectOption('#link-days', '');
  await page.selectOption('#link-uses', '5');
  await page.click('#new-link button[type=submit]');
  await page.waitForFunction(() => !document.getElementById('link-made').hidden);
  assert.deepEqual(s.posts, [{ role: 'crag_admin', note: 'Tuesday crew', expires_in_days: null, max_uses: 5 }]);
  assert.equal(await page.inputValue('#link-url'), `${ORIGIN}/join#${CODE}`);
  assert.equal(await page.inputValue('#link-note'), '', 'the note clears for the next link');
  // No Web Share here (plain http), so no Share button.
  assert.equal(await page.locator('#link-share').isVisible(), false);
  // No clipboard either: Copy selects the link to copy by hand.
  await page.click('#link-copy');
  const selected = await page.evaluate(() => {
    const i = document.getElementById('link-url');
    return i.value.slice(i.selectionStart, i.selectionEnd);
  });
  assert.equal(selected, `${ORIGIN}/join#${CODE}`);

  await page.waitForFunction(() => document.querySelectorAll('#links li').length === 2);
  const row = page.locator('#links li').first();
  assert.match(await row.textContent(), /Tuesday crew · Crag admin/);
  assert.match(await row.textContent(), /0 of 5 used · never expires/);
  await row.locator('button', { hasText: 'Turn off' }).click();
  await page.waitForFunction(() => /Turned off/.test(document.querySelector('#links li').textContent));
  assert.deepEqual(s.deletes, [2]);
  assert.deepEqual(errors, []);
  await page.close();
}

async function friendJoins(browser) {
  const { page, errors } = await newPage(browser);
  const s = await fakeServer(page, { signIn: [200, { email: 'new@example.com', role: 'regular', editor: false }] });
  await page.goto(`${ORIGIN}/join#${CODE.toUpperCase()}`);
  await page.waitForSelector('#fake-google');
  assert.equal(await page.locator('#join').isVisible(), true);
  assert.equal(await page.locator('#broken').isVisible(), false);
  await page.click('#fake-google');
  await page.waitForURL(`${ORIGIN}/app`);
  assert.deepEqual(s.sessions, [{ id_token: 'google-id-token', invite: CODE }]);
  // The code doesn't stay in the tab's history.
  await page.goBack().catch(() => {});
  assert.notEqual(page.url(), `${ORIGIN}/join#${CODE.toUpperCase()}`);
  assert.deepEqual(errors, []);
  await page.close();
}

async function aDeadLinkSaysWhy(browser) {
  const { page, errors } = await newPage(browser);
  const message = 'this invite link has expired; ask for a new one';
  await fakeServer(page, { signIn: [403, { error: { code: 'not_allowed', message } }] });
  await page.goto(`${ORIGIN}/join#${CODE}`);
  await page.click('#fake-google');
  await page.waitForFunction(() => !document.getElementById('join-error').hidden);
  assert.equal(await page.locator('#join-error').textContent(), 'This invite link has expired; ask for a new one.');
  assert.equal(page.url(), `${ORIGIN}/join#${CODE}`);
  assert.deepEqual(errors, []);
  await page.close();
}

async function brokenAndAlreadyIn(browser) {
  for (const hash of ['', '#', '#0123', `#${CODE}zz`]) {
    const { page, errors } = await newPage(browser);
    const s = await fakeServer(page);
    await page.goto(`${ORIGIN}/join${hash}`);
    await page.waitForFunction(() => !document.getElementById('broken').hidden);
    assert.equal(await page.locator('#join').isVisible(), false, hash);
    assert.deepEqual(s.sessions, []);
    assert.deepEqual(errors, []);
    await page.close();
  }
  const { page, errors } = await newPage(browser);
  const s = await fakeServer(page, { me: { email: 'friend@example.com', role: 'regular', editor: false } });
  await page.goto(`${ORIGIN}/join#${CODE}`);
  await page.waitForFunction(() => !document.getElementById('already').hidden);
  assert.equal(await page.locator('#who').textContent(), 'friend@example.com');
  assert.deepEqual(s.sessions, [], 'already signed in: the link is not used');
  assert.deepEqual(errors, []);
  await page.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    await adminMakesALink(browser);
    await friendJoins(browser);
    await aDeadLinkSaysWhy(browser);
    await brokenAndAlreadyIn(browser);
    console.log('invite links: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
