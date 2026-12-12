// Browser tests for the Kept photos page (/kept): super admins only, newest
// first with what Identify said, how the photo was kept, where it was taken and
// how long until it's deleted; Delete now removes one, and a failed delete keeps
// it and says so. Everyone else is sent home. The server is faked with
// Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/kept_page.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FILES = {
  '/kept': ['kept.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/kept.js': ['kept.js', 'text/javascript'],
};

const PEOPLE = {
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
  crag_admin: { email: 'admin@example.com', role: 'crag_admin', editor: true },
  super_admin: { email: 'perry@example.com', role: 'super_admin', editor: true },
};

const NOW = Math.floor(Date.now() / 1000);
const DAY = 86400;

/** Two kept photos: one from 89 days ago with a location, one from today without. */
const KEPT = [
  {
    id: 'req-new', received_unix: NOW - 60, status: 'no_match', consent: 'keep_after_answer',
    gps: null, accuracy_m: null, suggestions: [],
  },
  {
    id: 'req/old', received_unix: NOW - 89 * DAY, status: 'match', consent: 'keep_photo=true',
    gps: [43.41234567, -89.7111111], accuracy_m: 7.6, suggestions: ['a', 'b'],
  },
];

async function open(browser, { me = PEOPLE.super_admin, photos = KEPT, more = false, loadFails = false, deleteFails = false } = {}) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  const s = { deleted: [], asked: [] };
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    s.asked.push(p);
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/app') return route.fulfill({ contentType: 'text/html', body: '<h1>home</h1>' });
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/kept' && req.method() === 'GET') {
      if (loadFails) return json({ error: { message: 'database is locked' } }, 500);
      return json({ keep_days: 90, photos, more });
    }
    if (p.startsWith('/web/kept/') && p.endsWith('/photo')) {
      return route.fulfill({ status: 404, body: '' });
    }
    if (p.startsWith('/web/kept/') && req.method() === 'DELETE') {
      s.deleted.push(decodeURIComponent(p.slice('/web/kept/'.length)));
      if (deleteFails) return json({ error: { message: 'disk full' } }, 500);
      return route.fulfill({ status: 204, body: '' });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.goto(`${ORIGIN}/kept`);
  return { context, page, errors, s };
}

const rows = (page) => page.$$eval('#photos li', (lis) => lis.map((li) => li.textContent));

async function onlySuperAdminsStay(browser) {
  for (const me of [null, PEOPLE.regular, PEOPLE.crag_admin]) {
    const { context, page, errors, s } = await open(browser, { me });
    await page.waitForURL(`${ORIGIN}/app`);
    assert.ok(!s.asked.includes('/web/kept'), `${me ? me.role : 'signed out'}: never asks for kept photos`);
    assert.deepEqual(errors, []);
    await context.close();
  }
}

async function listsEachPhotoWithWhatAndWhereAndWhen(browser) {
  const { context, page, errors } = await open(browser);
  await page.waitForSelector('#photos li');
  assert.equal(await page.textContent('#who'), 'perry@example.com');
  assert.equal(await page.textContent('#days'), '90');
  const [fresh, old] = await rows(page);
  assert.match(fresh, /Identify found no wall · kept after the answer · deleted in 90 days/);
  assert.match(fresh, /No location\./);
  assert.match(old, /Identify matched it · kept when sent · deleted in 1 day(?!s)/);
  assert.match(old, /43\.41235, -89\.71111 \(±8 m\)/);
  assert.match(old, /Might be one of 2 nearby walls\./);
  // The location links to the coverage map there, and the photo comes from the
  // server with its id escaped.
  assert.equal(await page.getAttribute('#photos li:nth-child(2) a', 'href'), '/coverage#near=43.41235,-89.71111');
  assert.equal(await page.getAttribute('#photos li:nth-child(2) img', 'src'), '/web/kept/req%2Fold/photo');
  assert.equal(await page.isVisible('#none'), false);
  assert.equal(await page.isVisible('#more'), false);
  assert.deepEqual(errors, []);
  await context.close();
}

async function saysWhenThereAreNoneOrMore(browser) {
  let { context, page, errors } = await open(browser, { photos: [] });
  await page.waitForSelector('#none:not([hidden])');
  assert.deepEqual(await rows(page), []);
  assert.deepEqual(errors, []);
  await context.close();

  ({ context, page, errors } = await open(browser, { more: true }));
  await page.waitForSelector('#more:not([hidden])');
  assert.equal((await rows(page)).length, 2);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aFailedLoadSaysSo(browser) {
  const { context, page, errors } = await open(browser, { loadFails: true });
  await page.waitForSelector('#error:not([hidden])');
  assert.match(await page.textContent('#error'), /Couldn't load kept photos: database is locked/);
  assert.deepEqual(errors, []);
  await context.close();
}

async function deleteNowRemovesItAndTheLastSaysNone(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.waitForSelector('#photos li');
  await page.click('#photos li:nth-child(2) .kept-delete');
  await page.waitForFunction(() => document.querySelectorAll('#photos li').length === 1);
  assert.deepEqual(s.deleted, ['req/old']);
  assert.equal(await page.isVisible('#none'), false);
  await page.click('#photos li .kept-delete');
  await page.waitForSelector('#none:not([hidden])');
  assert.deepEqual(s.deleted, ['req/old', 'req-new']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aFailedDeleteKeepsThePhotoAndSaysSo(browser) {
  const { context, page, errors, s } = await open(browser, { deleteFails: true });
  await page.waitForSelector('#photos li');
  await page.click('#photos li:first-child .kept-delete');
  await page.waitForFunction(() => /Couldn't delete: disk full/.test(document.querySelector('#photos li').textContent));
  assert.deepEqual(s.deleted, ['req-new']);
  assert.equal((await rows(page)).length, 2, 'both still listed');
  assert.equal(await page.isEnabled('#photos li:first-child .kept-delete'), true, 'can try again');
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await browserEngine.launch();
  const tests = {
    onlySuperAdminsStay,
    listsEachPhotoWithWhatAndWhereAndWhen,
    saysWhenThereAreNoneOrMore,
    aFailedLoadSaysSo,
    deleteNowRemovesItAndTheLastSaysNone,
    aFailedDeleteKeepsThePhotoAndSaysSo,
  };
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try {
      await fn(browser);
      console.log(`ok - ${name}`);
    } catch (e) {
      failed++;
      console.log(`not ok - ${name}\n${e.stack}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
