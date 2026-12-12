// Browser test for Field Mode's layout on a phone: Take a photo is on screen
// from the start and stays there (a sticky bar at the bottom) while the
// settings above scroll by; the shot types are one segmented control with
// thumb-sized parts; the Test hint shows only for Test; and the long
// explanations on Field Mode, Reports, Coverage and People are one line with
// the rest behind a tap. The server is faked with Playwright routes, so this
// needs only crates/server/web.
//
//   node crates/server/web/tests/field_mode_layout.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://localhost:47815';
const TYPES = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.wasm': 'application/wasm' };
const PAGES = { '/capture': 'capture.html', '/reports': 'reports.html', '/coverage': 'coverage.html', '/admin': 'admin.html' };

async function open(browser, url) {
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 }, permissions: ['geolocation'],
    geolocation: { latitude: 43.41, longitude: -89.71, accuracy: 10 },
  });
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await context.route(`${ORIGIN}/**`, (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
    const file = PAGES[p] || (p.startsWith('/web/') && p.slice(5));
    if (file && fs.existsSync(path.join(APP, file))) {
      return route.fulfill({ contentType: TYPES[path.extname(file)], body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    return route.fulfill({ status: 404, body: '' });
  });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(ORIGIN + url);
  return { context, page, errors };
}

/** Where `sel` is on screen, as a bounding box. */
const box = (page, sel) => page.locator(sel).boundingBox();

async function takeAPhotoIsAlwaysOnScreen(browser) {
  const { context, page, errors } = await open(browser, '/capture');
  await page.waitForSelector('.action-bar label[for=camera]');
  const onScreen = async (why) => {
    const b = await box(page, '.action-bar label[for=camera]');
    assert.ok(b.y >= 0 && b.y + b.height <= 844, `${why}: Take a photo at ${b.y}..${b.y + b.height}`);
    assert.ok(b.height >= 52, `a big button (${b.height} px)`);
  };
  await onScreen('on opening the page');
  for (const y of [200, 500]) {
    await page.evaluate((to) => window.scrollTo(0, to), y);
    await onScreen(`scrolled to ${y}`);
  }
  // Library and Check coverage ride along under it.
  for (const sel of ['label[for=library]', 'label[for=coverage-camera]']) {
    const b = await box(page, `.action-bar ${sel}`);
    assert.ok(b.y + b.height <= 844 && b.height >= 44, sel);
  }
  assert.deepEqual(errors, []);
  await context.close();
}

async function shotTypesAreOneSegmentedControl(browser) {
  const { context, page, errors } = await open(browser, '/capture');
  await page.waitForSelector('#shot-types');
  const parts = await page.$$eval('#shot-types label', (ls) => ls.map((l) => {
    const r = l.getBoundingClientRect();
    return { text: l.textContent.trim(), h: r.height, w: r.width };
  }));
  assert.deepEqual(parts.map((p) => p.text), ['Wide', 'Base', 'Up', 'Test']);
  for (const p of parts) assert.ok(p.h >= 44 && p.w >= 60, `${p.text}: ${p.w}x${p.h}`);
  // The picked one is filled in; the Test hint shows only for Test.
  const filled = () => page.$$eval('#shot-types label', (ls) => ls.map((l) => getComputedStyle(l).fontWeight >= 600));
  assert.deepEqual(await filled(), [false, true, false, false]);
  assert.equal(await page.isVisible('#test-shot-hint'), false);
  await page.click('#shot-types label:has-text("Test")');
  assert.equal(await page.isChecked('input[value=test]'), true);
  assert.deepEqual(await filled(), [false, false, false, true]);
  assert.equal(await page.isVisible('#test-shot-hint'), true);
  // The face name box is a real input, as tall as a button.
  const face = await box(page, '#face-name');
  assert.ok(face.height >= 40, `face name box ${face.height} px`);
  assert.deepEqual(errors, []);
  await context.close();
}

async function introsAreOneLineWithMoreBehindATap(browser) {
  for (const [url, more] of [['/capture', 'How this works'], ['/reports', 'What approving does'], ['/coverage', 'What the colours mean'], ['/admin', 'What the roles may do']]) {
    const { context, page } = await open(browser, url);
    await page.waitForSelector('main .lede');
    const lede = await page.locator('main .lede').first().boundingBox();
    assert.ok(lede.height <= 48, `${url}: one or two lines (${lede.height} px)`);
    const details = page.locator('main details.more').first();
    assert.equal(await details.locator('summary').textContent(), more, url);
    assert.equal(await details.evaluate((d) => d.open), false, `${url}: closed at first`);
    assert.equal(await details.locator('p').isVisible(), false);
    const summary = await details.locator('summary').boundingBox();
    assert.ok(summary.height >= 44, `${url}: summary is a tap target`);
    await details.locator('summary').click();
    assert.equal(await details.locator('p').isVisible(), true, `${url}: the rest is a tap away`);
    await context.close();
  }
}

(async () => {
  const browser = await browserEngine.launch();
  let failed = 0;
  for (const t of [takeAPhotoIsAlwaysOnScreen, shotTypesAreOneSegmentedControl, introsAreOneLineWithMoreBehindATap]) {
    try {
      await t(browser);
      console.log(`ok - ${t.name}`);
    } catch (e) {
      failed++;
      console.log(`not ok - ${t.name}`);
      console.log(e);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
