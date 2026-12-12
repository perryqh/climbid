// Browser test for the sign-in page (/app signed out) and the invite page
// (/join#<code>): Google's button is asked for at the card's width with Google's
// own wording, and the stand-in Google draws before its frame loads stays
// button-sized under our CSP (it styles itself inline, which the CSP blocks;
// unstyled, its "G" filled the screen). The server and Google's script are faked.
//
//   node crates/server/web/tests/sign_in_page.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';
const CODE = '0123456789abcdef0123456789abcdef';
// The same policy the server sends (src/web.rs), so inline styles are blocked here too.
const CSP = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'web.rs'), 'utf8')
  .match(/const CSP: &str = "([^"]+)"/)[1].replace(/\\\n\s*/g, '');

// Draws what Google's script draws while its frame loads: a role=button div with
// an unsized 48x48 "G" whose look is set by inline styles, then (no frame here) stops.
const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el, opts) {
    window.__opts = opts;
    el.innerHTML = '<div class="S9gUrf-YoZ4jf"><div><div tabindex="0" role="button" aria-labelledby="button-label">' +
      '<div></div><div><div><svg viewBox="0 0 48 48" xmlns="http://www.w3.org/2000/svg"><g><rect width="48" height="48" fill="#4285f4"/></g></svg></div>' +
      '<span>Sign in with Google</span><span id="button-label">Sign in with Google. Opens in new tab</span></div></div></div></div>';
    el.querySelector('svg').setAttribute('style', 'width: 100%');
  },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/join': ['join.html', 'text/html'],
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
  '/web/join.js': ['join.js', 'text/javascript'],
  '/signin': ['signin.html', 'text/html'],
  '/web/signin.js': ['signin.js', 'text/javascript'],
};
const TOKEN = 'ab'.repeat(32);

async function open(browser, url, { me = null, width = 390, scheme = 'light', email = false, linkStatus = 202, redeem = [200, { email: 'friend@example.com', role: 'regular', editor: false }] } = {}) {
  const page = await browser.newPage({ viewport: { width, height: 800 }, colorScheme: scheme });
  await page.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  page.calls = [];
  await page.route(`${ORIGIN}/**`, (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    if (req.method() === 'POST') page.calls.push([p, JSON.parse(req.postData())]);
    const json = (b, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)), headers: { 'content-security-policy': CSP } });
    }
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client', email_sign_in: email });
    if (p === '/web/email-link') return json(linkStatus === 202 ? { sent: true } : { error: { code: 'x', message: 'no' } }, linkStatus);
    if (p === '/web/session/email') return json(redeem[1], redeem[0]);
    if (p === '/app' && me) return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>app</title>' });
    if (p === '/sw.js') return route.fulfill({ contentType: 'text/javascript', body: '' });
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.goto(ORIGIN + url);
  return page;
}

async function buttonLooks(page) {
  await page.waitForFunction(() => window.__opts);
  return page.evaluate(() => {
    const r = (el) => el.getBoundingClientRect();
    const g = r(document.querySelector('#google-button svg'));
    const b = r(document.querySelector('#google-button [role=button]'));
    const label = r(document.getElementById('button-label'));
    const card = r(document.querySelector('.auth-card'));
    return { opts: window.__opts, g: [g.width, g.height], b: [b.width, b.height], label: [label.width, label.height], card: card.width };
  });
}

(async () => {
  const browser = await chromium.launch();
  try {
    // Signed out at /app: the sign-in card, with Google's button sized to it.
    {
      const page = await open(browser, '/app');
      const l = await buttonLooks(page);
      assert.equal(await page.locator('#signed-out').isVisible(), true);
      assert.equal(await page.locator('#signed-in').isVisible(), false);
      assert.equal(await page.textContent('.auth-top h1'), 'Sign in to ClimbID');
      assert.deepEqual(
        { ...l.opts, width: undefined },
        { type: 'standard', theme: 'outline', size: 'large', shape: 'rectangular', text: 'signin_with', logo_alignment: 'left', width: undefined },
      );
      assert.ok(l.opts.width >= 200 && l.opts.width <= 400, `Google allows 200-400px, asked for ${l.opts.width}`);
      assert.ok(l.opts.width > l.card - 60, `button (${l.opts.width}) should span the card (${l.card})`);
      // The stand-in: an 18px G in a 40px-high button, its screen-reader label hidden.
      assert.deepEqual(l.g, [18, 18], 'the stand-in G must stay logo-sized');
      assert.ok(l.b[1] <= 44, `stand-in button is ${l.b[1]}px high`);
      assert.ok(l.label[0] <= 1, 'the "Opens in new tab" label is for screen readers only');
      await page.close();
    }
    // A wide screen: the card stays narrow and the width tops out at Google's 400.
    {
      const page = await open(browser, '/app', { width: 1280 });
      const l = await buttonLooks(page);
      assert.ok(l.card <= 440, `card is ${l.card}px wide`);
      assert.ok(l.opts.width <= 400);
      await page.close();
    }
    // Dark mode: Google's frame keeps a light colour scheme, so it isn't a white box.
    {
      const page = await open(browser, '/app', { scheme: 'dark' });
      await buttonLooks(page);
      assert.equal(await page.$eval('#google-button', (el) => getComputedStyle(el).colorScheme), 'light');
      await page.close();
    }
    // The invite page: same card, "Sign up with Google", and only the join parts showing.
    {
      const page = await open(browser, `/join#${CODE}`);
      const l = await buttonLooks(page);
      assert.equal(l.opts.text, 'signup_with');
      assert.deepEqual(l.g, [18, 18]);
      assert.equal(await page.textContent('#join h1'), "You're invited to ClimbID");
      assert.equal(await page.locator('.join-only.auth-options').isVisible(), true);
      assert.equal(await page.locator('.already-only').isVisible(), false);
      assert.equal(await page.locator('.broken-only').isVisible(), false);
      await page.close();
    }
    // Already signed in: no button, an Open ClimbID link.
    {
      const page = await open(browser, `/join#${CODE}`, { me: { email: 'friend@example.com', role: 'regular', editor: false } });
      await page.waitForSelector('#already:not([hidden])');
      assert.equal(await page.locator('.already-only a.button').isVisible(), true);
      assert.equal(await page.locator('.join-only.auth-options').isVisible(), false);
      assert.equal(await page.evaluate(() => window.__opts), undefined);
      await page.close();
    }
    // A broken link: the explanation and what to do, no button.
    {
      const page = await open(browser, '/join#nope');
      await page.waitForSelector('#broken:not([hidden])');
      assert.equal(await page.locator('.broken-only').isVisible(), true);
      assert.equal(await page.locator('.join-only.auth-options').isVisible(), false);
      await page.close();
    }
    // Without a mail sender the email option stays hidden.
    {
      const page = await open(browser, '/app');
      await buttonLooks(page);
      await page.waitForTimeout(100);
      assert.equal(await page.locator('#email-form').isVisible(), false);
      assert.equal(await page.locator('.auth-or').isVisible(), false);
      await page.close();
    }
    // With one: "or", the form, and the same answer whoever asks.
    {
      const page = await open(browser, '/app', { email: true });
      await page.waitForSelector('#email-form:not([hidden])');
      assert.equal(await page.locator('.auth-or').isVisible(), true);
      const g = await page.$eval('#google-button', (el) => el.getBoundingClientRect().width);
      const f = await page.$eval('#email-form', (el) => el.getBoundingClientRect().width);
      assert.ok(Math.abs(g - f) < 2, `Google (${g}) and the email form (${f}) line up`);
      await page.fill('#email', 'Friend@Example.com');
      await page.click('#email-form button');
      await page.waitForSelector('#email-sent:not([hidden])');
      assert.deepEqual(page.calls, [['/web/email-link', { email: 'Friend@Example.com' }]]);
      assert.match(await page.textContent('#email-sent'), /If Friend@Example.com can use ClimbID, a sign-in link is on its way/);
      assert.equal(await page.locator('#email-form').isVisible(), false);
      await page.click('#email-again');
      assert.equal(await page.locator('#email-form').isVisible(), true);
      assert.equal(await page.locator('#email-sent').isVisible(), false);
      await page.close();
    }
    // Too many tries: says so, keeps the form.
    {
      const page = await open(browser, '/app', { email: true, linkStatus: 503 });
      await page.waitForSelector('#email-form:not([hidden])');
      await page.fill('#email', 'friend@example.com');
      await page.click('#email-form button');
      await page.waitForSelector('#email-sent.error');
      assert.match(await page.textContent('#email-sent'), /Too many tries/);
      assert.equal(await page.locator('#email-form').isVisible(), true);
      await page.close();
    }
    // The invite page sends its code with the address.
    {
      const page = await open(browser, `/join#${CODE}`, { email: true });
      await page.waitForSelector('#email-form:not([hidden])');
      await page.fill('#email', 'new@example.com');
      await page.click('#email-form button');
      await page.waitForSelector('#email-sent:not([hidden])');
      assert.deepEqual(page.calls, [['/web/email-link', { email: 'new@example.com', invite: CODE }]]);
      await page.close();
    }
    // The emailed link: trades its token, then opens the app.
    {
      const page = await open(browser, `/signin#${TOKEN}`, { email: true, me: { email: 'friend@example.com' } });
      await page.waitForURL(`${ORIGIN}/app`);
      assert.deepEqual(page.calls, [['/web/session/email', { token: TOKEN }]]);
      await page.close();
    }
    // A spent link: says why, drops the token from the address bar, offers a new one.
    {
      const page = await open(browser, `/signin#${TOKEN}`, { email: true, redeem: [403, { error: { code: 'forbidden', message: 'this sign-in link has already been used or doesn\'t work; ask for a new one' } }] });
      await page.waitForSelector('#signin-error:not([hidden])');
      assert.equal(await page.textContent('#title'), "That link didn't work");
      assert.match(await page.textContent('#signin-error'), /^This sign-in link has already been used/);
      assert.equal(new URL(page.url()).hash, '');
      assert.equal(await page.locator('#again a').getAttribute('href'), '/app');
      await page.close();
    }
    // A cut-off link never reaches the server.
    {
      const page = await open(browser, '/signin#abc', { email: true });
      await page.waitForSelector('#signin-error:not([hidden])');
      assert.equal(await page.textContent('#title'), 'This sign-in link is incomplete');
      assert.deepEqual(page.calls, []);
      await page.close();
    }
    console.log('sign_in_page: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
