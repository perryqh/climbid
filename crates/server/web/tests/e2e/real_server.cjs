// End to end with the real server: the climbid-engine binary serves the web
// app on synthetic photos (examples/e2e_fixture.rs), and a browser walks the
// main flows through it with nothing faked but Google's sign-in:
//
//   - signed in, the home page knows who you are;
//   - the desk draws a line on a reference photo and saves it;
//   - Identify, given a photo of that rock, answers with that climb's line;
//   - "This is wrong" on that answer lands on the Reports page, and resolves;
//   - Field Mode takes a photo from the library and it reaches the desk.
//
// The feature-file tests beside this one fake the server; this one is the
// check that the pages and the server they talk to still fit together: the
// routes, the scripts each page loads, the field names, cookies and CSP.
//
//   cargo build -p climbid-engine
//   cargo run -p climbid-engine-server --features testing --example e2e_fixture -- <dir>
//   node crates/server/web/tests/e2e/real_server.cjs target/debug/climbid-engine <dir>
'use strict';

const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const browserEngine = require('../browser.cjs');

const BIN = path.resolve(process.argv[2] || 'target/debug/climbid-engine');
const DATA = path.resolve(process.argv[3] || '');
const PERRY = 'e2e-owner@example.com';
// Answers the pages expect to be missing now and then.
const EXPECTED_MISSING = [
  // A photo the nightly job hasn't split into rock pieces yet.
  /\/desk\/api\/photos\/[^/]+\/pieces$/,
];

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize() {}, renderButton() {}, disableAutoSelect() {},
} } };`;

/** Starts `serve` on the fixture the way the systemd unit does, and waits for health. */
async function startServer() {
  const port = 20000 + Math.floor(Math.random() * 20000);
  const origin = `http://127.0.0.1:${port}`;
  const run = fs.mkdtempSync(path.join(os.tmpdir(), 'climbid-e2e-'));
  fs.writeFileSync(path.join(run, 'allowed'), `${PERRY}\n`);
  fs.writeFileSync(path.join(run, 'editors'), `${PERRY}\n`);
  fs.writeFileSync(path.join(run, 'api-keys'), 'e2e-api-key\n');
  const db = path.join(run, 'climbid.db');
  const log = fs.openSync(path.join(run, 'server.log'), 'w');
  const child = spawn(BIN, [
    'serve', '--photos', path.join(DATA, 'photos'), '--db', db,
    '--cache', path.join(run, 'cache'), '--api-keys-file', path.join(run, 'api-keys'),
    '--keep-dir', path.join(run, 'kept'), '--captures', path.join(run, 'captures'),
    '--pack', path.join(DATA, 'pack.db'), '--google-client-id', 'e2e.apps.googleusercontent.com',
    '--allowed-emails', path.join(run, 'allowed'), '--editors', path.join(run, 'editors'),
    '--web-origin', origin, '--host', '127.0.0.1', '--port', String(port),
  ], { stdio: ['ignore', log, log] });
  const logText = () => fs.readFileSync(path.join(run, 'server.log'), 'utf8');
  for (let i = 0; i < 240; i++) {
    if (child.exitCode !== null) throw new Error(`the server exited:\n${logText()}`);
    try {
      const r = await fetch(`${origin}/v1/health`);
      if (r.ok) break;
    } catch (_) { /* not listening yet */ }
    if (i === 239) throw new Error(`the server never became healthy:\n${logText()}`);
    await new Promise((r) => setTimeout(r, 250));
  }
  execFileSync(BIN, ['users', '--db', db, 'set', PERRY, 'super_admin']);
  /** A real session for `email`, as sign-in would make. */
  const session = (email) => execFileSync(BIN, ['sessions', '--db', db, 'new', email], { stdio: ['ignore', 'pipe', 'ignore'] }).toString().trim().split(/\s+/).pop();
  return {
    origin, run, session, logText,
    async stop() {
      child.kill('SIGTERM');
      await new Promise((r) => (child.exitCode !== null ? r() : child.once('exit', r)));
      fs.rmSync(run, { recursive: true, force: true });
    },
  };
}

/** A phone-sized browser signed in as `email`, with Google's script stubbed out. */
async function signedIn(browser, server, email, viewport = { width: 390, height: 844 }) {
  const context = await browser.newContext({ viewport });
  await context.addCookies([{ name: 'climbid_session', value: server.session(email), url: server.origin }]);
  await context.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  // A script the page names but the server doesn't serve, or one the CSP blocks.
  page.on('console', (m) => { if (m.type() === 'error' && !/Failed to load resource/.test(m.text())) errors.push(`${m.text().slice(0, 140)} at ${JSON.stringify(m.location())}`); });
  page.on('response', (r) => { if (r.status() >= 400 && !EXPECTED_MISSING.some((re) => re.test(r.url()))) errors.push(`${r.status()} ${r.url()}`); });
  return { context, page, errors };
}

async function theHomePageKnowsWhoIsSignedIn(browser, server) {
  const { context, page, errors } = await signedIn(browser, server, PERRY);
  await page.goto(`${server.origin}/app`);
  await page.waitForSelector('#signed-in:not([hidden])');
  await page.click('.menu-button');
  assert.equal(await page.textContent('#menu .menu-email'), PERRY);
  assert.deepEqual(errors, []);
  await context.close();
}

async function theDeskSavesALine(browser, server) {
  const { context, page, errors } = await signedIn(browser, server, PERRY, { width: 1440, height: 900 });
  await page.goto(`${server.origin}/desk/`);
  await page.click('nav#photos .photo:has-text("wall")');
  await page.waitForFunction(() => typeof cur !== 'undefined' && cur && cur.id === 'wall');
  await page.click('summary:has-text("Climb not in OpenBeta")');
  await page.fill('#local-name', 'Synthetic Crack');
  await page.click('#local-add');
  const box = await page.locator('#img').boundingBox();
  for (const [u, v] of [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]) {
    await page.mouse.click(box.x + u * box.width, box.y + v * box.height);
  }
  await page.click('#tool-done');
  await page.click('#save');
  await page.waitForFunction(() => /Saved at/.test(document.getElementById('save-status').textContent));
  // Saved on the server, not just on the page.
  const saved = await page.evaluate(async () => (await (await fetch('api/photos/wall/annotation')).json()).sidecar.lines);
  assert.deepEqual(saved.map((l) => l.climb_name), ['Synthetic Crack']);
  assert.equal(saved[0].points.length, 3);
  assert.deepEqual(errors, []);
  await context.close();
}

async function identifyAnswersWithThatLineAndTakesAReport(browser, server) {
  const { context, page, errors } = await signedIn(browser, server, PERRY);
  // The saved line reaches Identify's index in the background: wait until
  // the Health page's numbers count it, rather than racing it (WebKit lost).
  let references = 0;
  for (let attempt = 0; attempt < 60 && references < 1; attempt++) {
    if (attempt) await page.waitForTimeout(500);
    const health = await (await page.request.get(`${server.origin}/web/health`)).json();
    references = health.live.references;
  }
  assert.ok(references >= 1, 'the saved line never reached the identify index');
  await page.goto(`${server.origin}/identify`);
  await page.setInputFiles('#library', path.join(DATA, 'identify.jpg'));
  await page.waitForSelector('#result:not([hidden])', { timeout: 60000 });
  const names = await page.$$eval('#climbs li .climb > span:first-child', (els) => els.map((e) => e.textContent));
  assert.ok(names.includes('Synthetic Crack'), `the answer named ${JSON.stringify(names)}`);
  assert.ok(await page.locator('#lines polyline:not(.halo)').count() >= 1, 'the line is drawn on the photo');

  // "This is wrong" on the answer, then the Reports page lists it.
  await page.click('#report-slot .report-open');
  await page.check('#report-slot input[name=what][value=wrong_lines]');
  await page.fill('#report-slot textarea[name=note]', 'The crack is further left');
  await page.click('#report-slot button[type=submit]');
  await page.waitForFunction(() => /Thanks, report sent/.test(document.getElementById('report-slot').textContent));
  await page.goto(`${server.origin}/reports`);
  await page.waitForSelector('#reports li');
  const report = await page.textContent('#reports li');
  assert.match(report, /^Lines in the wrong place/);
  assert.match(report, /Synthetic Crack/);
  assert.match(report, /The crack is further left/);
  await page.click('#reports li button:has-text("Mark resolved")');
  await page.waitForSelector('#empty:not([hidden])');
  assert.deepEqual(errors, []);
  await context.close();
}

async function fieldModeAddsAPhotoToTheDesk(browser, server) {
  const { context, page, errors } = await signedIn(browser, server, PERRY);
  await page.goto(`${server.origin}/capture`);
  const state = () => page.evaluate(() => ({
    ready: document.body.dataset.ready || '',
    status: document.getElementById('status').innerText,
    queue: document.getElementById('queue').innerText,
    warning: document.getElementById('photo-warning').hidden ? '' : document.getElementById('photo-warning-text').innerText,
  }));
  const waitFor = (test, what) => page.waitForFunction(test, null, { timeout: 60000 })
    .catch(async (e) => { throw new Error(`${what}: ${e.message}\npage: ${JSON.stringify(await state())}`); });
  // The page opens its on-phone queues before its inputs listen: a photo
  // chosen sooner is never seen (it was in WebKit).
  await waitFor(() => document.body.dataset.ready === 'true', 'Field Mode never got ready');
  await page.setInputFiles('#library', path.join(DATA, 'capture.jpg'));
  // The phone's own photo check may question a synthetic photo: keep it, as
  // a person would, and say so in the log.
  await waitFor(() => document.getElementById('queue').innerText.includes('Saved')
    || !document.getElementById('photo-warning').hidden, 'the photo was neither saved nor questioned');
  const questioned = (await state()).warning;
  if (questioned) {
    console.log(`# the photo check said: ${questioned}; keeping it`);
    await page.click('#photo-keep');
    await waitFor(() => document.getElementById('queue').innerText.includes('Saved'), 'kept, but never saved');
  }
  const listed = await page.evaluate(async () => (await (await fetch('/desk/api/photos')).json()));
  const ids = (listed.photos || listed).map((p) => p.id);
  assert.ok(ids.some((id) => id.startsWith('web_')), `the desk lists ${JSON.stringify(ids)}`);
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  if (!fs.existsSync(BIN) || !fs.existsSync(path.join(DATA, 'photos', 'wall.jpg'))) {
    console.error('usage: real_server.cjs <climbid-engine binary> <folder from the e2e_fixture example>');
    process.exit(2);
  }
  const server = await startServer();
  const browser = await browserEngine.launch();
  const tests = {
    theHomePageKnowsWhoIsSignedIn,
    theDeskSavesALine,
    identifyAnswersWithThatLineAndTakesAReport,
    fieldModeAddsAPhotoToTheDesk,
  };
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try {
      await fn(browser, server);
      console.log(`ok - ${name}`);
    } catch (e) {
      failed++;
      console.log(`not ok - ${name}\n${e.stack}`);
    }
  }
  await browser.close();
  if (failed) console.log(`--- server log (last 40 lines)\n${server.logText().split('\n').slice(-40).join('\n')}`);
  await server.stop();
  process.exit(failed ? 1 : 0);
})();
