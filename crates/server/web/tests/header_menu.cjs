// Browser tests for the header's menu (☰) on the app pages: everyone signed
// in gets the same places, crag admins also get Crag tools with a count of
// what waits in Reports (shared with the home page's tile, so it's fetched
// once), super admins also get People and Health, and the page you're on is
// marked. Strangers get no menu. The server and Google's sign-in script are
// faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/header_menu.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://localhost:47812';

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize() {},
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/sends': ['sends.html', 'text/html'],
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
  '/web/sends.js': ['sends.js', 'text/javascript'],
};

const PEOPLE = {
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
  crag_admin: { email: 'admin@example.com', role: 'crag_admin', editor: true },
  super_admin: { email: 'perry@example.com', role: 'super_admin', editor: true },
};

/** `reports`, `suggestions`: how many are open, or null for a server error. */
async function open(browser, { me = null, reports = 0, suggestions = 0, url = '/app', dark = false } = {}) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, colorScheme: dark ? 'dark' : 'light' });
  const page = await context.newPage();
  const errors = [];
  const asked = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const p = new URL(route.request().url()).pathname;
    asked.push(p);
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    const list = (key, n) => (n == null ? json({ error: { message: 'boom' } }, 500) : json({ [key]: Array.from({ length: n }, (_, i) => ({ id: `${key}${i}` })) }));
    if (p === '/web/reports') return list('reports', reports);
    if (p === '/web/suggestions') return list('suggestions', suggestions);
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.goto(`${ORIGIN}${url}`);
  return { context, page, errors, asked };
}

/** The menu's links, in order, as [href, words]. */
const links = (page) => page.$$eval('#menu a', (as) => as.map((a) => [a.getAttribute('href'), a.querySelector('span').textContent]));

async function strangersGetNoMenu(browser) {
  const { context, page, errors } = await open(browser, { me: null });
  await page.waitForSelector('#fake-google');
  assert.equal(await page.locator('.menu-button').count(), 0);
  assert.equal(await page.locator('#menu').count(), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function regularGetsTheBasics(browser) {
  const { context, page, errors, asked } = await open(browser, { me: PEOPLE.regular, reports: 4 });
  await page.waitForSelector('.menu-button');
  assert.equal(await page.locator('#who').isVisible(), false, 'the email moves into the menu');
  assert.equal(await page.locator('#menu').isVisible(), false, 'closed until tapped');
  await page.click('.menu-button');
  assert.equal(await page.locator('#menu').isVisible(), true);
  assert.deepEqual(await links(page), [
    ['/app', 'Home'], ['/history', 'History'], ['/sends', 'Sends'], ['/coverage', 'Where Identify works'],
    ['/help-out', 'Help map your crag'], ['/app#account', 'Account and sign out'],
  ]);
  assert.equal(await page.textContent('#menu .menu-email'), 'friend@example.com');
  assert.equal(await page.locator('#menu .menu-who span').isVisible(), false, 'no role line for a regular climber');
  assert.equal(await page.locator('#menu h2').count(), 0, 'no admin sections');
  assert.ok(!asked.includes('/web/reports'), 'a regular climber never asks for reports');
  assert.equal(await page.locator('.menu-dot').isVisible(), false);
  assert.deepEqual(errors, []);
  await context.close();
}

async function cragAdminGetsToolsAndADot(browser) {
  const { context, page, errors, asked } = await open(browser, { me: PEOPLE.crag_admin, reports: 2, suggestions: 1 });
  await page.waitForSelector('.menu-dot:not([hidden])');
  assert.match(await page.getAttribute('.menu-button', 'aria-label'), /3 waiting in Reports/);
  await page.click('.menu-button');
  const hrefs = (await links(page)).map(([h]) => h);
  for (const h of ['/capture', '/desk/', '/reports']) assert.ok(hrefs.includes(h), h);
  assert.ok(!hrefs.includes('/admin') && !hrefs.includes('/health') && !hrefs.includes('/kept'), 'People, Health and Kept photos are for super admins');
  assert.ok(!hrefs.includes('/help-out'), 'already a crag admin');
  assert.deepEqual(await page.$$eval('#menu h2', (hs) => hs.map((h) => h.textContent)), ['Crag tools']);
  assert.equal(await page.textContent('#menu a[href="/reports"] .badge'), '3');
  assert.equal(await page.textContent('#menu .menu-who span'), 'Crag admin');
  // The home page's Reports tile shows the same count, from the same fetch.
  await page.waitForSelector('#reports-badge:not([hidden])');
  assert.equal(await page.textContent('#reports-badge'), '3');
  assert.equal(asked.filter((p) => p === '/web/reports').length, 1);
  assert.equal(asked.filter((p) => p === '/web/suggestions').length, 1);
  assert.deepEqual(errors, []);
  await context.close();
}

async function superAdminGetsPeopleAndHealth(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.super_admin });
  await page.waitForSelector('.menu-button');
  await page.waitForTimeout(200);
  assert.equal(await page.locator('.menu-dot').isVisible(), false, 'nothing waiting: no dot');
  await page.click('.menu-button');
  assert.deepEqual(await page.$$eval('#menu h2', (hs) => hs.map((h) => h.textContent)), ['Crag tools', 'Super admin']);
  const hrefs = (await links(page)).map(([h]) => h);
  assert.ok(hrefs.includes('/admin') && hrefs.includes('/health') && hrefs.includes('/kept'));
  assert.equal(await page.textContent('#menu .menu-who span'), 'Super admin');
  assert.equal(await page.locator('#menu a[href="/reports"] .badge').count(), 0);
  // The page you're on is marked, and only that one.
  assert.deepEqual(await page.$$eval('#menu a[aria-current="page"]', (as) => as.map((a) => a.getAttribute('href'))), ['/app']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function menuClosesEveryWay(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.super_admin });
  await page.waitForSelector('.menu-button');
  await page.click('.menu-button');
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#menu').isVisible(), false, 'Escape closes');
  await page.click('.menu-button');
  await page.mouse.click(20, 400); // the dimmed page, left of the panel
  assert.equal(await page.locator('#menu').isVisible(), false, 'a tap outside closes');
  // Account on the home page only scrolls to the sign-out buttons: close too.
  await page.click('.menu-button');
  await page.click('#menu a[href="/app#account"]');
  await page.waitForFunction(() => location.hash === '#account');
  assert.equal(await page.locator('#menu').isVisible(), false);
  assert.equal(await page.locator('#account #sign-out').isVisible(), true);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aFailedCountLeavesTheMenuWorking(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.crag_admin, reports: null });
  await page.waitForSelector('.menu-button');
  await page.waitForTimeout(300);
  assert.equal(await page.locator('.menu-dot').isVisible(), false);
  await page.click('.menu-button');
  assert.equal(await page.locator('#menu a[href="/reports"]').isVisible(), true);
  assert.equal(await page.locator('#menu .badge').count(), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function otherPagesGetItTooAndMarkThemselves(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.regular, url: '/sends' });
  await page.waitForSelector('.menu-button');
  await page.click('.menu-button');
  assert.deepEqual(await page.$$eval('#menu a[aria-current="page"]', (as) => as.map((a) => a.getAttribute('href'))), ['/sends']);
  await page.click('#menu a[href="/app"]');
  await page.waitForURL(`${ORIGIN}/app`);
  assert.deepEqual(errors, []);
  await context.close();
}

async function darkModeIconsStayReadable(browser) {
  const { context, page, errors } = await open(browser, { me: PEOPLE.super_admin, dark: true });
  await page.waitForSelector('.menu-button');
  await page.click('.menu-button');
  const [icon, card] = await page.evaluate(() => [
    getComputedStyle(document.querySelector('#menu a .i')).color,
    getComputedStyle(document.getElementById('menu')).backgroundColor,
  ]);
  assert.notEqual(icon, card);
  assert.equal(icon, 'rgb(232, 196, 160)', 'sand icons on the dark panel');
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      strangersGetNoMenu,
      regularGetsTheBasics,
      cragAdminGetsToolsAndADot,
      superAdminGetsPeopleAndHealth,
      menuClosesEveryWay,
      aFailedCountLeavesTheMenuWorking,
      otherPagesGetItTooAndMarkThemselves,
      darkModeIconsStayReadable,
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
