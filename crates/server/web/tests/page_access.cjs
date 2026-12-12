// Browser test for who each app page lets in. Signed-out visitors and people
// without the role a page needs are sent home (/app) before the page asks the
// server for anything; the people it's for stay. The server still checks the
// role on every call (the Rust tests cover that); this is the page's side.
//
// Each page and every script its HTML loads come from crates/server/web/app,
// found from the page's own <script> tags, and the server is faked with
// Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/page_access.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const PEOPLE = {
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
  crag_admin: { email: 'admin@example.com', role: 'crag_admin', editor: true },
  super_admin: { email: 'perry@example.com', role: 'super_admin', editor: true },
};

// Page, its file, and who may use it, least first.
const PAGES = [
  ['/history', 'history.html', ['regular', 'crag_admin', 'super_admin']],
  ['/sends', 'sends.html', ['regular', 'crag_admin', 'super_admin']],
  ['/coverage', 'coverage.html', ['regular', 'crag_admin', 'super_admin']],
  ['/capture', 'capture.html', ['crag_admin', 'super_admin']],
  ['/reports', 'reports.html', ['crag_admin', 'super_admin']],
  ['/admin', 'admin.html', ['super_admin']],
  ['/health', 'health.html', ['super_admin']],
  ['/kept', 'kept.html', ['super_admin']],
];

const TYPES = { '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm', '.html': 'text/html' };

/** Opens `url` as `who` (null: signed out); returns the API paths it asked for. */
async function visit(browser, url, file, who) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  const api = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (p === url) return route.fulfill({ contentType: 'text/html', body: fs.readFileSync(path.join(APP, file)) });
    if (p === '/app') return route.fulfill({ contentType: 'text/html', body: '<h1>home</h1>' });
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    const asset = /^\/web\/([\w.-]+)$/.exec(p);
    if (asset && fs.existsSync(path.join(APP, asset[1]))) {
      return route.fulfill({ contentType: TYPES[path.extname(asset[1])] || 'application/octet-stream', body: fs.readFileSync(path.join(APP, asset[1])) });
    }
    if (p === '/web/me') return who ? json(PEOPLE[who]) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    api.push(p);
    return json({ error: { code: 'not_found', message: 'not faked' } }, 404);
  });
  await page.route('https://**', (route) => route.abort());
  await page.goto(`${ORIGIN}${url}`);
  return { context, page, errors, api };
}

/** Every script the page's HTML loads is in crates/server/web/app. */
function scriptsOf(file) {
  const html = fs.readFileSync(path.join(APP, file), 'utf8');
  return [...html.matchAll(/<script src="\/web\/([\w.-]+)"/g)].map((m) => m[1]);
}

async function everyScriptAPageLoadsExists() {
  for (const [, file] of PAGES) {
    const scripts = scriptsOf(file);
    assert.ok(scripts.includes('common.js'), `${file} loads common.js`);
    for (const s of scripts) assert.ok(fs.existsSync(path.join(APP, s)), `${file} loads ${s}, which isn't there`);
  }
}

async function theWrongPeopleAreSentHomeBeforeAnyCall(browser) {
  for (const [url, file, allowed] of PAGES) {
    for (const who of [null, ...Object.keys(PEOPLE)]) {
      if (who && allowed.includes(who)) continue;
      const { context, page, errors, api } = await visit(browser, url, file, who);
      await page.waitForURL(`${ORIGIN}/app`);
      // The header menu counts what waits in Reports for anyone who can edit.
      const pageCalls = api.filter((a) => !(PEOPLE[who]?.editor && ['/web/reports', '/web/suggestions'].includes(a)));
      assert.deepEqual(pageCalls, [], `${url} as ${who || 'signed out'} asked the server for these first`);
      assert.deepEqual(errors, [], `${url} as ${who || 'signed out'}`);
      await context.close();
    }
  }
}

async function thePeopleItsForStay(browser) {
  for (const [url, file, allowed] of PAGES) {
    for (const who of allowed) {
      const { context, page } = await visit(browser, url, file, who);
      // The page shows who is signed in once it has let them in.
      await page.waitForFunction((email) => document.body.textContent.includes(email), PEOPLE[who].email);
      await page.waitForTimeout(150);
      assert.equal(new URL(page.url()).pathname, url, `${url} as ${who} stays`);
      await context.close();
    }
  }
}

(async () => {
  const browser = await browserEngine.launch();
  const tests = { everyScriptAPageLoadsExists, theWrongPeopleAreSentHomeBeforeAnyCall, thePeopleItsForStay };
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
