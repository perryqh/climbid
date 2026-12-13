// Browser test for private tabs, which can't save photos: Safari's Private
// Browsing refuses to keep a Blob or File in IndexedDB. Identify with no signal
// says the photo couldn't be saved for later instead of "saved", an answer
// History couldn't keep says so, and Field Mode says a photo it couldn't keep is
// gone instead of failing silently. In WebKit (CLIMBID_BROWSER=webkit) this runs
// in a real ephemeral context; elsewhere browser.cjs stands in for one. The
// server and Google's script are faked with Playwright routes, so this needs
// only crates/server/web.
//
//   node crates/server/web/tests/private_tab.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'https://climbid.test';

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/capture': ['capture.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
};

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const MATCH = {
  request_id: 'r1', status: 'match', area_name: 'Balanced Rock', photo_kept: false,
  climbs: [{ climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', line: { points: [[0.2, 0.9], [0.3, 0.1]] } }],
  suggestions: [],
};

const SAYS = /This phone wouldn't save the photo\. Private tabs can't save photos, so open ClimbID in a normal tab to keep them\./;

/** A private tab on `page` ('/app' or '/capture'); `identify`: 'match' or 'offline'. */
async function open(browser, page, { identify = 'match' } = {}) {
  const context = await browserEngine.privateContext(browser, { ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 } });
  const s = { identify: 0, captures: 0 };
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await context.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    if (p === '/web/identify' && req.method() === 'POST') {
      s.identify++;
      return identify === 'offline' ? route.abort('internetdisconnected') : json(MATCH);
    }
    if (p === '/web/captures' && req.method() === 'POST') { s.captures++; return json({ id: 'x', created: true }, 201); }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  const tab = await context.newPage();
  const errors = [];
  tab.on('pageerror', (e) => errors.push(e.message));
  await tab.goto(`${ORIGIN}${page}`);
  if (page === '/app') {
    await tab.waitForSelector('#signed-in:not([hidden])');
  } else {
    // Not just signed in: the photo inputs listen only once the page says it's ready.
    await tab.waitForFunction(() => document.body.dataset.ready === 'true');
  }
  return { context, tab, errors, s };
}

async function photo(tab) {
  const b64 = await tab.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 800; c.height = 600;
    const x = c.getContext('2d');
    x.fillStyle = '#865'; x.fillRect(0, 0, 800, 600);
    x.fillStyle = '#ddd'; x.fillRect(200, 100, 300, 400);
    return c.toDataURL('image/jpeg', 0.9).split(',')[1];
  });
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

const status = (tab) => tab.locator('#status').innerText();

async function identifyWithNoSignalSaysItCantWait(browser) {
  const { context, tab, errors, s } = await open(browser, '/app', { identify: 'offline' });
  await tab.setInputFiles('#camera', await photo(tab));
  await tab.waitForFunction(() => /No signal/.test(document.getElementById('status').textContent));
  const text = await status(tab);
  assert.match(text, SAYS);
  assert.match(text, /Or move for a bar and try again\./);
  assert.doesNotMatch(text, /saved and will be identified/);
  assert.equal(s.identify, 1);
  assert.equal(await tab.evaluate(async () => (await store.all('waiting')).length), 0, 'nothing waits');
  assert.deepEqual(errors, []);
  await context.close();
}

async function anAnswerHistoryCantKeepSaysSo(browser) {
  const { context, tab, errors } = await open(browser, '/app');
  await tab.setInputFiles('#camera', await photo(tab));
  await tab.waitForSelector('#result:not([hidden])');
  const text = await status(tab);
  assert.match(text, /Balanced Rock\s*1 climb/);
  assert.match(text, /Not kept in History:/);
  assert.match(text, SAYS);
  assert.equal(await tab.evaluate(async () => (await store.all('history')).length), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function fieldModeSaysThePhotoIsGone(browser) {
  const { context, tab, errors, s } = await open(browser, '/capture');
  await tab.setInputFiles('#camera', await photo(tab));
  await tab.waitForFunction(() => /wouldn't save/.test(document.getElementById('status').textContent));
  assert.match(await status(tab), SAYS);
  await tab.waitForTimeout(300);
  assert.equal(s.captures, 0, 'nothing uploaded');
  assert.equal(await tab.evaluate(async () => (await queue.all()).length), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await browserEngine.launch();
  try {
    for (const t of [identifyWithNoSignalSaysItCantWait, anAnswerHistoryCantKeepSaysSo, fieldModeSaysThePhotoIsGone]) {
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
