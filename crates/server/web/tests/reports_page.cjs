// Browser tests for the Reports page (/reports): crag admins and super admins.
// Climbers' "This is wrong" reports and ClimbID's own set-aside lines, marked
// resolved or opened again; suggested lines drawn on the climber's photo,
// approved, or rejected only after a confirm; the daily summary email box, shown
// only when the server sends them and put back when saving fails. Regular
// climbers are sent home. The server is faked with Playwright routes, so this
// needs only crates/server/web.
//
//   node crates/server/web/tests/reports_page.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

const FILES = {
  '/reports': ['reports.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
  '/web/reports.js': ['reports.js', 'text/javascript'],
};

const PEOPLE = {
  regular: { email: 'friend@example.com', role: 'regular', editor: false },
  crag_admin: { email: 'admin@example.com', role: 'crag_admin', editor: true },
};

const T = 1796228769;

const REPORTS = [
  {
    id: 'r1', what: 'wrong_wall', created_unix: T, reporter: 'friend@example.com', status: 'match',
    area_name: 'Pedestal Buttress', climbs: [{ name: 'Brinton\'s Crack' }, { climb_uuid: 'c-2' }],
    note: 'This is the next wall over', request_id: 'req-1', lat: 43.4123456, lng: -89.7111111,
    accuracy_m: 4.4, has_photo: true, resolved_unix: null,
  },
  {
    id: 'r2', what: 'line_set_aside', created_unix: T, reporter: 'climbid', status: 'match',
    area_name: null, climbs: [], note: null, request_id: 'photo 7', lat: null, lng: null,
    has_photo: false, resolved_unix: null,
  },
];
const RESOLVED = {
  id: 'r0', what: 'other', created_unix: T - 100, reporter: 'friend@example.com', status: 'no_match',
  area_name: null, climbs: [], note: null, request_id: 'req-0', lat: null, lng: null, has_photo: false,
  resolved_unix: T, resolved_by: 'admin@example.com',
};

const SUGGESTION = {
  id: 's1', state: 'pending', created_unix: T, suggester: 'friend@example.com', answer: 'no_match',
  request_id: 'req-9', area_name: 'Pedestal Buttress', reason: 'new_view', edited: ['c-1'],
  lines: [
    { climb_uuid: 'c-1', climb_name: 'Brinton\'s Crack', points: [[0.1, 0.9], [0.2, 0.5], [0.3, 0.1]], hidden: [[1, 2]] },
    { climb_uuid: 'c-2', climb_name: 'Easy Street', points: [[0.6, 0.9], [0.6, 0.1]] },
  ],
};
const DECIDED = [
  { ...SUGGESTION, id: 's0', state: 'approved', decided_by: 'admin@example.com', reason: null, edited: null },
  { ...SUGGESTION, id: 's2', state: 'applying', decided_by: 'perry@example.com', reason: null, edited: null },
];

async function open(browser, {
  me = PEOPLE.crag_admin, suggestions = 'on', digest = { available: true, daily: false },
  digestFails = false, resolveFails = false,
} = {}) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const errors = [];
  const s = { asked: [], puts: [], posts: [], digestPuts: [] };
  let reports = REPORTS.map((r) => ({ ...r }));
  let pending = [{ ...SUGGESTION }];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const p = url.pathname;
    s.asked.push(p + url.search);
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/app') return route.fulfill({ contentType: 'text/html', body: '<h1>home</h1>' });
    if (p === '/sw.js' || p.endsWith('/photo')) return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/reports') {
      const all = url.searchParams.get('all') === 'true';
      return json({ reports: all ? [...reports, RESOLVED] : reports.filter((r) => !r.resolved_unix) });
    }
    if (p.startsWith('/web/reports/') && req.method() === 'PUT') {
      const id = p.split('/')[3];
      const { resolved } = req.postDataJSON();
      s.puts.push([id, resolved]);
      if (resolveFails) return json({ error: { message: 'not your crag' } }, 403);
      reports = reports.map((r) => (r.id === id ? { ...r, resolved_unix: resolved ? T : null, resolved_by: me.email } : r));
      return json({ ok: true });
    }
    if (p === '/web/suggestions') {
      if (suggestions === 'off') return json({ error: { message: 'not found' } }, 404);
      if (suggestions === 'broken') return json({ error: { message: 'boom' } }, 500);
      const all = url.searchParams.get('all') === 'true';
      return json({ suggestions: all ? [...pending, ...DECIDED] : pending });
    }
    const decide = /^\/web\/suggestions\/([^/]+)\/(approve|reject)$/.exec(p);
    if (decide && req.method() === 'POST') {
      s.posts.push([decide[1], decide[2]]);
      pending = pending.filter((x) => x.id !== decide[1]);
      return json({ ok: true });
    }
    if (p === '/web/digest') {
      if (!digest) return json({ error: { message: 'not found' } }, 404);
      if (req.method() === 'PUT') {
        const { daily } = req.postDataJSON();
        s.digestPuts.push(daily);
        if (digestFails) return json({ error: { message: 'try later' } }, 503);
        return json({ ...digest, daily });
      }
      return json(digest);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.goto(`${ORIGIN}/reports`);
  return { context, page, errors, s };
}

const texts = (page, sel) => page.$$eval(sel, (els) => els.map((e) => e.textContent));

async function regularClimbersAreSentHome(browser) {
  const { context, page, errors, s } = await open(browser, { me: PEOPLE.regular });
  await page.waitForURL(`${ORIGIN}/app`);
  assert.ok(!s.asked.some((a) => /^\/web\/(reports|suggestions)(\?|\/|$)/.test(a)), 'never asks for reports or suggestions');
  assert.deepEqual(errors, []);
  await context.close();
}

async function listsReportsWithTheAnswerNoteAndPlace(browser) {
  const { context, page, errors } = await open(browser);
  await page.waitForSelector('#reports li');
  const [climber, auto] = await texts(page, '#reports li');
  assert.match(climber, /^Wrong wall · .* · friend@example\.com/);
  assert.match(climber, /Answer: matched, Pedestal Buttress \(Brinton's Crack, c-2\)/);
  assert.match(climber, /This is the next wall over/);
  assert.match(climber, /request req-1 · at 43\.41235, -89\.71111 ±4 m/);
  assert.equal(await page.getAttribute('#reports li:first-child img', 'src'), '/web/reports/r1/photo');
  assert.match(await page.getAttribute('#reports li:first-child a[target=_blank]', 'href'), /openstreetmap\.org\/\?mlat=43\.4123456&mlon=-89\.7111111/);
  // ClimbID's own: no answer line, a way to the photo on the desk instead.
  assert.match(auto, /^Old line set aside/);
  assert.doesNotMatch(auto, /Answer:/);
  assert.equal(await page.getAttribute('#reports li:nth-child(2) a', 'href'), '/desk/?photo=photo%207');
  assert.equal(await page.locator('#reports li:nth-child(2) img').count(), 0);
  assert.equal(await page.isVisible('#empty'), false);
  assert.deepEqual(errors, []);
  await context.close();
}

async function resolvingHidesItAndShowAllBringsItBack(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.waitForSelector('#reports li');
  await page.click('#reports li:first-child button');
  await page.waitForFunction(() => document.querySelectorAll('#reports li').length === 1);
  assert.deepEqual(s.puts, [['r1', true]]);
  await page.check('#show-all');
  await page.waitForFunction(() => document.querySelectorAll('#reports li').length === 3);
  assert.ok(s.asked.includes('/web/reports?all=true'));
  const resolved = page.locator('#reports li.resolved', { hasText: 'Resolved by admin@example.com' });
  assert.equal(await resolved.count(), 2, 'the one just resolved and the older one');
  await resolved.first().locator('button', { hasText: 'Open again' }).click();
  await page.waitForFunction(() => document.querySelectorAll('#reports li.resolved').length === 1);
  assert.deepEqual(s.puts, [['r1', true], ['r1', false]]);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aRefusedResolveSaysWhy(browser) {
  const { context, page, errors } = await open(browser, { resolveFails: true });
  await page.waitForSelector('#reports li');
  await page.click('#reports li:first-child button');
  await page.waitForSelector('#error:not([hidden])');
  assert.equal(await page.textContent('#error'), 'not your crag');
  assert.equal((await texts(page, '#reports li')).length, 2, 'still open');
  assert.deepEqual(errors, []);
  await context.close();
}

async function aSuggestionShowsItsLinesAndWhatApprovingDoes(browser) {
  const { context, page, errors } = await open(browser);
  await page.waitForSelector('#suggestions li');
  const li = page.locator('#suggestions > li').first();
  const text = await li.textContent();
  assert.match(text, /^2 lines near Pedestal Buttress · .* · friend@example\.com/);
  assert.match(text, /Drawn after no match · request req-9/);
  assert.match(text, /A new angle: Identify only just recognised this photo/);
  assert.match(text, /The climber drew or changed 1 line\. Approving redraws only that climb on other photos\./);
  // Both lines on the photo; the one the climber left alone is Identify's guess, dashed.
  assert.deepEqual(await li.locator('ol.climbs li .climb').allTextContents(), ["Brinton's Crack", "Easy Street (Identify's guess, not changed)"]);
  assert.equal(await li.locator('svg polyline:not(.halo)').count(), 2);
  assert.equal(await li.locator('svg polyline[stroke-dasharray]').count(), 1);
  assert.equal(await li.locator('img').getAttribute('src'), '/web/suggestions/s1/photo');
  assert.equal(await page.isVisible('#no-suggestions'), false);
  assert.deepEqual(errors, []);
  await context.close();
}

async function approveSendsAndTheListEmpties(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.waitForSelector('#suggestions li');
  await page.click('#suggestions button:has-text("Approve")');
  await page.waitForSelector('#no-suggestions:not([hidden])');
  assert.deepEqual(s.posts, [['s1', 'approve']]);
  assert.deepEqual(errors, []);
  await context.close();
}

async function rejectAsksFirst(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.waitForSelector('#suggestions li');
  let said = '';
  page.once('dialog', (d) => { said = d.message(); d.dismiss(); });
  await page.click('#suggestions button:has-text("Reject")');
  await page.waitForTimeout(200);
  assert.match(said, /The climber's photo is deleted/);
  assert.deepEqual(s.posts, [], 'cancelled: nothing sent');
  page.once('dialog', (d) => d.accept());
  await page.click('#suggestions button:has-text("Reject")');
  await page.waitForSelector('#no-suggestions:not([hidden])');
  assert.deepEqual(s.posts, [['s1', 'reject']]);
  assert.deepEqual(errors, []);
  await context.close();
}

async function decidedSuggestionsShowWhoAndNoButtons(browser) {
  const { context, page, errors } = await open(browser);
  await page.waitForSelector('#suggestions li');
  await page.check('#show-decided');
  await page.waitForFunction(() => document.querySelectorAll('#suggestions > li').length === 3);
  const [, approved, applying] = await texts(page, '#suggestions > li');
  assert.match(approved, /Approved by admin@example\.com, reference photo s0/);
  assert.match(applying, /Being approved by perry@example\.com right now/);
  assert.equal(await page.locator('#suggestions > li.resolved button').count(), 0);
  assert.deepEqual(errors, []);
  await context.close();
}

async function noSuggestionsOnThisServerIsQuiet(browser) {
  let { context, page, errors } = await open(browser, { suggestions: 'off' });
  await page.waitForSelector('#reports li');
  await page.waitForSelector('#no-suggestions:not([hidden])');
  assert.equal(await page.isVisible('#error'), false, 'a 404 says nothing');
  assert.deepEqual(errors, []);
  await context.close();

  ({ context, page, errors } = await open(browser, { suggestions: 'broken' }));
  await page.waitForSelector('#error:not([hidden])');
  assert.equal(await page.textContent('#error'), 'boom');
  assert.deepEqual(errors, []);
  await context.close();
}

async function theDigestBoxShowsOnlyWhenSentAndSaves(browser) {
  let { context, page, errors, s } = await open(browser, { digest: null });
  await page.waitForSelector('#reports li');
  assert.equal(await page.isVisible('#digest-box'), false, 'an older server: no box');
  await context.close();

  ({ context, page, errors, s } = await open(browser, { digest: { available: false, daily: false } }));
  await page.waitForSelector('#reports li');
  assert.equal(await page.isVisible('#digest-box'), false, 'no email on this server: no box');
  await context.close();

  ({ context, page, errors, s } = await open(browser));
  await page.waitForSelector('#digest-box:not([hidden])');
  assert.equal(await page.isChecked('#digest'), false);
  await page.check('#digest');
  await page.waitForFunction(() => document.getElementById('digest').checked);
  assert.deepEqual(s.digestPuts, [true]);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aFailedDigestSaveIsPutBack(browser) {
  const { context, page, errors, s } = await open(browser, { digestFails: true });
  await page.waitForSelector('#digest-box:not([hidden])');
  await page.click('#digest');
  await page.waitForSelector('#error:not([hidden])');
  assert.deepEqual(s.digestPuts, [true]);
  assert.equal(await page.isChecked('#digest'), false, 'back as it was');
  assert.equal(await page.textContent('#error'), 'try later');
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await browserEngine.launch();
  const tests = {
    regularClimbersAreSentHome,
    listsReportsWithTheAnswerNoteAndPlace,
    resolvingHidesItAndShowAllBringsItBack,
    aRefusedResolveSaysWhy,
    aSuggestionShowsItsLinesAndWhatApprovingDoes,
    approveSendsAndTheListEmpties,
    rejectAsksFirst,
    decidedSuggestionsShowWhoAndNoButtons,
    noSuggestionsOnThisServerIsQuiet,
    theDigestBoxShowsOnlyWhenSentAndSaves,
    aFailedDigestSaveIsPutBack,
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
