// Browser test for "Pretend I'm at…" (pretend.js): try Identify and Field Mode
// from home. On the real server only a super admin gets the switch, on
// Identify only; picking a wall sends that wall's position with each photo.
// On a staging copy Field Mode has it too, its photos carry pretend=1, and
// the header says Staging. A wall saved on one page is ignored where the
// switch isn't offered. The server and Google's sign-in script are faked with
// Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/pretend.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FILES = {
  '/': ['landing.html', 'text/html'],
  '/web/landing.css': ['landing.css', 'text/css'],
  '/web/landing.js': ['landing.js', 'text/javascript'],
  '/identify': ['identify.html', 'text/html'],
  '/capture': ['capture.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
};

const PEDESTAL = { uuid: 'a-ped', name: 'Pedestal Buttress', parent_uuid: 'a-east', lat: 43.4185, lng: -89.7231 };
const CLIMBS = {
  climbs: [
    { uuid: 'c1', name: 'Pedestal Crack', grade: '5.7', area_uuid: 'a-ped' },
    { uuid: 'c2', name: 'Lost Climb', grade: '5.8', area_uuid: 'a-nopos' },
  ],
  areas: [
    { uuid: 'a-east', name: 'East Bluff', parent_uuid: null, lat: 43.42, lng: -89.72 },
    PEDESTAL,
    { uuid: 'a-nopos', name: 'Pedestal Annex', parent_uuid: 'a-east', lat: null, lng: null },
  ],
};

const ROLES = {
  super_admin: { email: 'perry@example.com', role: 'super_admin', editor: true },
  crag_admin: { email: 'crag@example.com', role: 'crag_admin', editor: true },
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
};

const PHOTO = { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.alloc(2000, 0xff) };

/** The fake server; keeps each identify and capture form's text fields. */
async function fakeServer(page, { role, staging }) {
  const s = { identify: [], captures: [] };
  await page.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json(ROLES[role]);
    if (p === '/web/config') return json({ google_client_id: 'test-client', email_sign_in: false, staging });
    if (p === '/desk/api/climbs/all') { await new Promise((ok) => setTimeout(ok, 300)); return json(CLIMBS); }
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identify.push(fields(req.postDataBuffer().toString('latin1')));
      return json({ status: 'no_match', climbs: [] });
    }
    if (p === '/web/captures' && req.method() === 'POST') {
      s.captures.push(fields(req.postDataBuffer().toString('latin1')));
      return json({ id: `cap_${s.captures.length}`, created: true }, 201);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** The text fields of a multipart body, by name. */
function fields(body) {
  const out = {};
  for (const m of body.matchAll(/name="([^"]+)"\r\n\r\n([^\r]*)\r\n/g)) out[m[1]] = m[2];
  return out;
}

async function open(browser, { role = 'super_admin', staging = false, at = '/identify', saved = null } = {}) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  if (saved) {
    await context.addInitScript((w) => localStorage.setItem('climbid-pretend', JSON.stringify(w)), saved);
  }
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const s = await fakeServer(page, { role, staging });
  await page.goto(`${ORIGIN}${at}`);
  await page.waitForFunction(() => document.getElementById('who').textContent.includes('@'));
  await page.waitForFunction(() => !document.getElementById('fix').textContent.includes('asking') || !!document.getElementById('pretend'));
  // config() and setup() settle within a tick or two of the sign-in.
  await page.waitForTimeout(200);
  return { context, page, errors, s };
}

const pretendBox = (page) => page.$('#pretend');

async function superAdminPicksAWallAndIdentifySendsItsPosition(browser) {
  // The context keeps localStorage across the reload the pick does.
  const { context, page, errors, s } = await open(browser);
  assert.ok(await pretendBox(page), 'super admin gets the switch on identify');
  await page.click("#pretend button:has-text('Pretend I')");
  // Typed before the walls arrive (they're held back here): listed once they do.
  await page.fill('#pretend input[type=search]', 'pedestal');
  await page.waitForSelector('.pretend-walls button');
  const options = await page.$$eval('.pretend-walls button', (bs) => bs.map((b) => b.textContent));
  assert.deepEqual(options, ['Pedestal Buttress · East Bluff'], 'only walls with climbs and a position');
  await Promise.all([page.waitForNavigation(), page.click('.pretend-walls button')]);
  await page.waitForSelector('#pretend.on');
  assert.match(await page.textContent('#pretend'), /Pretending you're at Pedestal Buttress \(East Bluff\)/);
  assert.match(await page.textContent('#pretend'), /Suggestions and reports are turned away/);
  assert.match(await page.textContent('#fix'), /pretending you're at Pedestal Buttress/);

  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction((n) => document.getElementById('status').textContent && n, 1);
  await page.waitForTimeout(300);
  assert.equal(s.identify.length, 1);
  assert.equal(Number(s.identify[0].lat), PEDESTAL.lat);
  assert.equal(Number(s.identify[0].lng), PEDESTAL.lng);
  assert.equal(s.identify[0].pretend, undefined, 'identify itself keeps nothing, so needs no flag');

  // Stop: back to the phone's own location.
  await Promise.all([page.waitForNavigation(), page.click("#pretend button:has-text('Stop')")]);
  await page.waitForTimeout(200);
  assert.equal(await page.evaluate(() => localStorage.getItem('climbid-pretend')), null);
  assert.ok(!(await page.$('#pretend.on')));
  assert.doesNotMatch(await page.textContent('#fix'), /pretending/);
  assert.deepEqual(errors, []);
  await context.close();
}

async function othersGetNoSwitchOnTheRealServer(browser) {
  for (const role of ['crag_admin', 'regular']) {
    const { context, page, errors, s } = await open(browser, { role, saved: PEDESTAL });
    assert.equal(await pretendBox(page), null, `${role}: no switch`);
    assert.doesNotMatch(await page.textContent('#fix'), /pretending/, `${role}: a saved wall is ignored`);
    await page.setInputFiles('#camera', PHOTO);
    await page.waitForTimeout(500);
    assert.equal(s.identify.length, 1);
    assert.equal(s.identify[0].lat, undefined, `${role}: no pretend position sent`);
    assert.deepEqual(errors, []);
    await context.close();
  }
}

async function fieldModeOnTheRealServerIgnoresAPretendWall(browser) {
  const { context, page, errors, s } = await open(browser, { at: '/capture', saved: PEDESTAL });
  assert.equal(await pretendBox(page), null, 'no switch in Field Mode on the real server');
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(s.captures.length, 1);
  assert.equal(s.captures[0].pretend, undefined);
  assert.equal(s.captures[0].lat, undefined, 'the phone has no fix here, and the wall is not used');
  assert.equal(await page.$('.staging-badge'), null);
  assert.deepEqual(errors, []);
  await context.close();
}

async function fieldModeOnStagingFilesPhotosAtTheWall(browser) {
  const { context, page, errors, s } = await open(browser, { role: 'crag_admin', staging: true, at: '/capture', saved: PEDESTAL });
  await page.waitForSelector('#pretend.on');
  assert.match(await page.textContent('#pretend'), /filed as if taken there/);
  assert.match(await page.textContent('header'), /Staging/);
  assert.match(await page.title(), /^Staging · /);
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  assert.equal(s.captures.length, 1);
  const f = s.captures[0];
  assert.equal(f.pretend, '1');
  assert.equal(Number(f.lat), PEDESTAL.lat);
  assert.equal(Number(f.lng), PEDESTAL.lng);
  assert.equal(f.accuracy_m, '5');
  assert.deepEqual(errors, []);
  await context.close();
}

async function theLandingPageSaysStagingToo(browser) {
  for (const staging of [true, false]) {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
    const page = await context.newPage();
    await fakeServer(page, { role: 'regular', staging });
    await page.goto(`${ORIGIN}/`);
    if (staging) {
      await page.waitForSelector('header .staging-badge');
      assert.match(await page.title(), /^Staging · /);
    } else {
      await page.waitForTimeout(500);
      assert.equal(await page.$('.staging-badge'), null, 'no badge on the real server');
    }
    await context.close();
  }
}

(async () => {
  const browser = await chromium.launch();
  try {
    await superAdminPicksAWallAndIdentifySendsItsPosition(browser);
    await othersGetNoSwitchOnTheRealServer(browser);
    await fieldModeOnTheRealServerIgnoresAPretendWall(browser);
    await fieldModeOnStagingFilesPhotosAtTheWall(browser);
    await theLandingPageSaysStagingToo(browser);
    console.log('pretend: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
