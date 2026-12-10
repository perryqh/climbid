// Browser test for the "Climb data" card on the health page (/health): what
// pack is in use, Check for update, the comparison a dry run gives, Install,
// the extra tick a pack that drops climbs in use needs, errors, and no card on
// a server without pack updates. The server is faked with Playwright routes.
//
//   node crates/server/web/tests/pack_update.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';
const PHONE = { width: 390, height: 844 };

const FILES = {
  '/health': ['health.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/health.js': ['health.js', 'text/javascript'],
};

const SUPER = { email: 'perry@example.com', role: 'super_admin', editor: true };
const NOW = 1_765_400_000;
const OLD = 'devils_lake-2026-12-07-2d035f64';
const NEW = 'devils_lake-2026-12-14-9a8b7c6d';

function win() {
  return {
    requests: 0, answered: 0, match: 0, no_match: 0, no_coverage: 0, busy: 0, limited: 0, refused: 0, failed: 0,
    match_rate: null, no_match_rate: null, no_coverage_rate: null, busy_rate: null, p50_ms: null, p95_ms: null,
  };
}

function health() {
  return {
    now_unix: NOW, last_hour: win(), last_day: win(), last_week: win(), days: [],
    ms_bounds: [250], week_ms: [0], reports: null,
    live: { uptime_s: 60, references: 1, desk_photos: 1, slots_free: 1 },
  };
}

function diff(inUse = []) {
  return {
    climbs: { before: 2642, after: 2650, added: 9, removed: inUse.length ? 1 : 0, changed: 3 },
    areas: { before: 529, after: 529, added: 0, removed: 0, changed: 0 },
    in_use: inUse,
    in_use_total: inUse.length,
  };
}

/**
 * A fake server. `pack`: the GET /web/admin/pack answer, or a status number.
 * `check`: the check answer. `dropped`: what the new pack drops that photos use.
 */
async function open(browser, { pack, check, dropped = [], installFails = null } = {}) {
  const page = await browser.newPage({ viewport: PHONE });
  const s = { posts: [], pack };
  page.s = s;
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (b, st = 200) => route.fulfill({ status: st, contentType: 'application/json', body: JSON.stringify(b) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ contentType: 'text/javascript', body: '' });
    if (p === '/web/me') return json(SUPER);
    if (p === '/web/config') return json({ google_client_id: 'test-client', email_sign_in: false });
    if (p === '/web/health') return json(health());
    if (p === '/web/reports' || p === '/web/suggestions') return json({ reports: [], suggestions: [] });
    if (p === '/web/admin/pack') {
      if (typeof s.pack === 'number') return json({ error: { code: 'not_found', message: 'pack updates aren\'t set up' } }, s.pack);
      return json(s.pack);
    }
    if (p === '/web/admin/pack/check') {
      s.posts.push({ path: p, origin: req.headers().origin });
      return json(check);
    }
    if (p === '/web/admin/pack/install') {
      const body = JSON.parse(req.postData());
      s.posts.push({ path: p, body });
      if (body.dry_run) return json({ installed: false, release: { tag: body.tag }, diff: diff(dropped) });
      if (installFails) return json({ error: { code: 'upstream', message: installFails } }, 502);
      if (dropped.length && !body.force) return json({ error: { code: 'in_use', message: 'drops' }, diff: diff(dropped) }, 409);
      s.pack = { ...s.pack, installed: { tag: body.tag, installed_at: NOW, installed_by: SUPER.email }, climbs: 2650 };
      return json({ installed: true, release: { tag: body.tag }, diff: diff(dropped) });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.route('https://accounts.google.com/**', (r) => r.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.goto(ORIGIN + '/health');
  return page;
}

// SCREENSHOTS=<dir> saves full-page screenshots, for a look by eye.
async function shot(page, name) {
  if (!process.env.SCREENSHOTS) return;
  fs.mkdirSync(process.env.SCREENSHOTS, { recursive: true });
  await page.screenshot({ path: path.join(process.env.SCREENSHOTS, `${name}.png`), fullPage: true });
}

const BY_HAND = { pack_id: 'devils_lake', installed: null, file: { bytes: 946176, sha256: '2d035f642184e77c' + '0'.repeat(48) }, climbs: 2642, areas: 529, previous: false };
const LATEST = { tag: NEW, published_at: '2026-12-14T23:56:15Z', bytes: 950000, sha256: 'ab'.repeat(32), schema_version: 3, stats: { climbs: 2650, areas: 529 } };

const tests = {
  async showsThePackInUse(browser) {
    const page = await open(browser, { pack: BY_HAND });
    await page.waitForSelector('#pack-section:not([hidden])');
    const now = await page.textContent('#pack-now');
    assert.match(now, /copied onto the server by hand \(SHA-256 2d035f64\)/);
    assert.match(now, /2642 climbs in 529 areas/);
    await page.close();

    const p2 = await open(browser, { pack: { ...BY_HAND, installed: { tag: OLD, installed_at: NOW, installed_by: SUPER.email } } });
    await p2.waitForSelector('#pack-section:not([hidden])');
    assert.match(await p2.textContent('#pack-now'), new RegExp(`Release ${OLD}, installed .* by perry@example.com`));
    await p2.close();

    const p3 = await open(browser, { pack: { ...BY_HAND, file: null, climbs: 0, areas: 0 } });
    await p3.waitForSelector('#pack-section:not([hidden])');
    assert.match(await p3.textContent('#pack-now'), /No pack yet/);
    await p3.close();
  },

  async noCardWithoutPackUpdates(browser) {
    const page = await open(browser, { pack: 404 });
    await page.waitForSelector('#live:not(:empty)');
    await page.waitForTimeout(200);
    assert.equal(await page.locator('#pack-section').isVisible(), false);
    await page.close();
  },

  async upToDateSaysSoAndDownloadsNothing(browser) {
    const page = await open(browser, { pack: BY_HAND, check: { latest: { ...LATEST, tag: OLD }, up_to_date: true } });
    await page.click('#pack-check');
    await page.waitForSelector('#pack-result:not([hidden])');
    assert.match(await page.textContent('#pack-result'), new RegExp(`Up to date: ${OLD}`));
    assert.deepEqual(page.s.posts.map((x) => x.path), ['/web/admin/pack/check']);
    assert.equal(await page.locator('#pack-install').count(), 0);
    await page.close();
  },

  async noReleasesSaysSo(browser) {
    const page = await open(browser, { pack: BY_HAND, check: { latest: null, up_to_date: false } });
    await page.click('#pack-check');
    await page.waitForSelector('#pack-result:not([hidden])');
    assert.match(await page.textContent('#pack-result'), /No releases/);
    await page.close();
  },

  async checkComparesThenInstalls(browser) {
    const page = await open(browser, { pack: BY_HAND, check: { latest: LATEST, up_to_date: false } });
    await page.click('#pack-check');
    await page.waitForSelector('#pack-install');
    const text = await page.textContent('#pack-result');
    assert.match(text, new RegExp(`${NEW} is available, published`));
    assert.match(text, /Climbs: 2650 \(9 added, 3 changed\)/);
    assert.match(text, /Areas: 529, no change/);
    assert.equal(await page.isEnabled('#pack-install'), true);
    // The check button is back for another go.
    assert.equal(await page.textContent('#pack-check'), 'Check for update');
    await shot(page, 'pack-offer');
    await page.click('#pack-install');
    await page.waitForFunction(() => /Installed/.test(document.getElementById('pack-result').textContent));
    const installs = page.s.posts.filter((x) => x.path.endsWith('/install'));
    assert.deepEqual(installs.map((x) => x.body), [{ tag: NEW, dry_run: true }, { tag: NEW, force: false }]);
    await page.waitForFunction((t) => document.getElementById('pack-now').textContent.includes(t), NEW);
    assert.match(await page.textContent('#pack-now'), /2650 climbs/);
    await shot(page, 'pack-installed');
    await page.close();
  },

  async droppingClimbsInUseNeedsATick(browser) {
    const dropped = [{ kind: 'climb', uuid: 'c1', name: 'Big Flat Iron', photos: ['flat_1', 'flat_2'], photo_count: 2 }];
    const page = await open(browser, { pack: BY_HAND, check: { latest: LATEST, up_to_date: false }, dropped });
    await page.click('#pack-check');
    await page.waitForSelector('#pack-install');
    assert.match(await page.textContent('#pack-result'), /drops 1 climb or area that desk photos still use/);
    assert.match(await page.textContent('#pack-result'), /Big Flat Iron \(climb\) on 2 photos/);
    assert.equal(await page.isEnabled('#pack-install'), false, 'needs the tick first');
    await shot(page, 'pack-in-use');
    await page.check('#pack-force');
    assert.equal(await page.isEnabled('#pack-install'), true);
    await page.click('#pack-install');
    await page.waitForFunction(() => /Installed/.test(document.getElementById('pack-result').textContent));
    const last = page.s.posts[page.s.posts.length - 1];
    assert.deepEqual(last.body, { tag: NEW, force: true });
    await page.close();
  },

  async aFailedInstallShowsWhyAndCanBeRetried(browser) {
    const page = await open(browser, { pack: BY_HAND, check: { latest: LATEST, up_to_date: false }, installFails: `${NEW}: pack.db's SHA-256 is 00, the manifest says ab` });
    await page.click('#pack-check');
    await page.waitForSelector('#pack-install');
    await page.click('#pack-install');
    await page.waitForSelector('#pack-error:not([hidden])');
    assert.match(await page.textContent('#pack-error'), /SHA-256/);
    assert.equal(await page.isEnabled('#pack-install'), true);
    assert.equal(await page.textContent('#pack-install'), `Install ${NEW}`);
    await page.close();
  },

  async noSidewaysScrollOnAPhone(browser) {
    const dropped = Array.from({ length: 3 }, (_, i) => ({ kind: 'area', uuid: `a${i}`, name: `A very long wall name number ${i} that has to wrap on a phone`, photos: ['x'], photo_count: 1 }));
    const page = await open(browser, { pack: BY_HAND, check: { latest: LATEST, up_to_date: false }, dropped });
    await page.click('#pack-check');
    await page.waitForSelector('#pack-install');
    const w = await page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= PHONE.width, `the page scrolls sideways: ${w}px wide`);
    await page.close();
  },
};

(async () => {
  const browser = await chromium.launch();
  let failed = 0;
  for (const [name, t] of Object.entries(tests)) {
    try {
      await t(browser);
      console.log(`ok - ${name}`);
    } catch (e) {
      failed++;
      console.log(`not ok - ${name}\n${e.stack}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
