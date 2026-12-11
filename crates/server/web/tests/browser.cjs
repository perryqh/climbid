// Which browser engine a browser test runs in. Chromium unless CLIMBID_BROWSER
// says otherwise, so CI can run a few key tests in WebKit as well (Safari's
// engine) and catch Safari-only breakage in the module loading and main flows:
//
//   npx playwright install webkit
//   CLIMBID_BROWSER=webkit node crates/server/web/tests/lines_module.cjs
'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const playwright = require('playwright');

const NAME = process.env.CLIMBID_BROWSER || 'chromium';
if (!['chromium', 'webkit', 'firefox'].includes(NAME)) {
  throw new Error(`CLIMBID_BROWSER=${NAME}: expected chromium, webkit or firefox`);
}

/**
 * Launches the chosen engine, saying which in the test's output.
 *
 * WebKit's contexts are each a persistent profile in a new folder, not
 * Playwright's usual ephemeral ones. Those behave like Safari's Private
 * Browsing, where IndexedDB refuses a Blob or File (the transaction errors), so
 * the waiting queue and History couldn't keep a photo there. Persistent, the
 * tests see what Safari does in a normal window. It answers newContext,
 * newPage and close, which is all the tests use.
 */
async function launch(options = {}) {
  console.log(`browser: ${NAME}`);
  if (NAME !== 'webkit') return playwright[NAME].launch(options);
  const contexts = [];
  const dirs = [];
  return {
    async newContext(contextOptions = {}) {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'climbid-webkit-'));
      dirs.push(dir);
      const context = await playwright.webkit.launchPersistentContext(dir, { ...options, ...contextOptions });
      contexts.push(context);
      return context;
    },
    async newPage(contextOptions) {
      const context = await this.newContext(contextOptions);
      return context.pages()[0] || context.newPage();
    },
    async close() {
      for (const c of contexts) await c.close().catch(() => {});
      for (const d of dirs) fs.rmSync(d, { recursive: true, force: true });
    },
  };
}

/**
 * Records every multipart form the context's pages send with fetch, read in the
 * page. A route can't be trusted with a form's files: Playwright's WebKit hands
 * it the text fields but every File or Blob part empty (request.postDataBuffer()),
 * though Safari itself sends them. Tests that check uploaded bytes read them with
 * sentForms instead, the same in every engine. Call before the page opens.
 */
async function recordForms(context) {
  await context.addInitScript(() => {
    const sent = [];
    Object.defineProperty(window, '__sentForms', { value: sent });
    const original = window.fetch;
    window.fetch = function fetch(input, init) {
      const body = init && init.body;
      if (body instanceof FormData) {
        const url = new URL(typeof input === 'string' ? input : input.url, location.href).pathname;
        const entries = [...body.entries()];
        sent.push((async () => {
          const parts = {};
          for (const [k, v] of entries) {
            parts[k] = typeof v === 'string' ? v : Array.from(new Uint8Array(await v.arrayBuffer()));
          }
          return { url, parts };
        })());
      }
      return original.apply(this, arguments);
    };
  });
}

/** The forms a page sent to `url` (a path), oldest first: [{name: Buffer}]. */
async function sentForms(page, url) {
  const all = await page.evaluate(() => Promise.all(window.__sentForms));
  return all.filter((f) => f.url === url).map((f) => Object.fromEntries(
    Object.entries(f.parts).map(([k, v]) => [k, Buffer.from(v)])));
}

module.exports = { NAME, launch, recordForms, sentForms };
