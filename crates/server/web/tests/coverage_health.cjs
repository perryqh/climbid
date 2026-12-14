// Browser test for the coverage map (/coverage) and the health page (/health)
// on a phone-sized screen: walls by status with a plot and a list, what a crag
// admin still has to photograph, the "where you were" note from an identify
// link (which never reaches the server), the health tables, and who gets
// sent home. The server is faked with Playwright routes.
//
//   node crates/server/web/tests/coverage_health.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';
const PHONE = { width: 390, height: 844 };
const LAPTOP = { width: 1366, height: 900 };

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/coverage': ['coverage.html', 'text/html'],
  '/health': ['health.html', 'text/html'],
  '/history': ['history.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
  '/web/history.js': ['history.js', 'text/javascript'],
  '/web/coverage.js': ['coverage.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
  '/web/health.js': ['health.js', 'text/javascript'],
};

const REGULAR = { email: 'friend@example.com', role: 'regular', editor: false };
const CRAG = { email: 'crag@example.com', role: 'crag_admin', editor: true };
const SUPER = { email: 'perry@example.com', role: 'super_admin', editor: true };

const FLATIRON = 'flat-uuid';
const PEDESTAL = 'ped-uuid';
const FAR = 'far-uuid';
const WEST = 'west-uuid';

function wall(uuid, name, crag, lat, lng, status, extra = {}) {
  return {
    uuid, name, crag_uuid: crag === 'East Bluff' ? 'park' : uuid, crag, lat, lng, status,
    photos: status === 'none' ? 0 : 2, references: status === 'lines' ? 1 : 0,
    climbs: 3, climbs_with_lines: status === 'lines' ? 2 : 0, editable: false, ...extra,
  };
}

function coverage(me) {
  const editPed = me === CRAG || me === SUPER;
  const walls = [
    wall(FLATIRON, '4. Flatiron', 'East Bluff', 43.41363, -89.71238, 'lines', me === SUPER
      ? { editable: true, missing: [{ uuid: 'c1', name: 'The Flatiron', grade: '5.6' }] } : {}),
    wall(PEDESTAL, '05: Pedestal Buttress', 'East Bluff', 43.41372, -89.71205, 'photos', editPed
      ? { editable: true, missing: [{ uuid: 'c2', name: 'Pedestal Route', grade: '5.8', photo: 'ped-1' }, { uuid: 'c3', name: 'No Grade', grade: null }] } : {}),
    wall(FAR, '12: Far Wall', 'East Bluff', 43.4170, -89.7050, 'none', me === SUPER ? { editable: true, missing: [] } : {}),
    wall(WEST, 'West Bluff', 'West Bluff', 43.42, -89.74, 'lines', { mountain_project_url: 'https://www.mountainproject.com/area/1' }),
  ];
  const out = { has_pack: true, walls, totals: { lines: 2, photos: 1, none: 1 }, more: 0 };
  if (me === SUPER) out.unplaced = 3;
  if (me === CRAG) {
    out.help_draw = [
      { climb_uuid: 'c2', name: 'Pedestal Route', grade: '5.8', wall_uuid: PEDESTAL, wall: '05: Pedestal Buttress', photo: 'ped-1', why: 'start' },
      { climb_uuid: 'c9', name: 'Ungraded Thing', grade: null, wall_uuid: PEDESTAL, wall: '05: Pedestal Buttress', photo: 'ped 2/x', why: 'wall' },
    ];
  }
  if (me === SUPER) out.help_draw = [];
  return out;
}

const NOW = 1796480000;
const DAY = 86400;

function win(n, extra = {}) {
  return {
    requests: n, answered: n, matched: Math.round(n * 0.6), no_match: Math.round(n * 0.3), no_coverage: n - Math.round(n * 0.6) - Math.round(n * 0.3),
    busy: 0, limited: 0, refused: 0, failed: 0,
    match_rate: n ? 0.6 : null, no_match_rate: n ? 0.3 : null, no_coverage_rate: n ? 0.1 : null, busy_rate: n ? 0 : null,
    p50_ms: n ? 1500 : null, p95_ms: n ? 5000 : null, ...extra,
  };
}

function health() {
  const today = NOW - (NOW % DAY);
  const days = [];
  for (let i = 29; i >= 0; i--) days.push({ day_unix: today - i * DAY, ...win(i % 7 === 0 ? 0 : 10 + i) });
  const weeks = [];
  for (let i = 0; i < 8; i++) weeks.push(NOW - (8 - i) * 7 * DAY + 1);
  return {
    now_unix: NOW,
    last_hour: win(3),
    last_day: win(40, { busy: 4, busy_rate: 0.09, failed: 1 }),
    last_week: win(300),
    days,
    ms_bounds: [250, 500, 750, 1000, 1500, 2000, 3000, 4000, 5000, 6000, 8000, 10000, 15000, 20000, 30000, 120000],
    week_ms: [0, 0, 0, 10, 120, 90, 50, 20, 10, 0, 0, 0, 0, 0, 0, 0],
    reports: {
      weeks,
      walls: [
        { area_uuid: FLATIRON, name: '4. Flatiron with a long wall name that wraps', weeks: [0, 0, 1, 0, 0, 2, 0, 3], total: 6 },
        { area_uuid: PEDESTAL, name: null, weeks: [0, 0, 0, 0, 0, 0, 0, 1], total: 1 },
      ],
    },
    live: { started_unix: NOW - 3 * 3600, uptime_s: 3 * 3600 + 120, references: 142, desk_photos: 230, slots_free: 1, memory_mb: 310, commit: '0123456789abcdef0123456789abcdef01234567', built_unix: NOW - 26 * 3600 },
  };
}

async function open(browser, url, { me = REGULAR, cov = null, hl = null, status = 200, viewport = PHONE } = {}) {
  const page = await browser.newPage({ viewport });
  const s = { urls: [] };
  page.s = s;
  await page.route(`${ORIGIN}/**`, (route) => {
    const req = route.request();
    s.urls.push(req.url());
    const p = new URL(req.url()).pathname;
    const json = (b, st = 200) => route.fulfill({ status: st, contentType: 'application/json', body: JSON.stringify(b) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ contentType: 'text/javascript', body: '' });
    if (p === '/web/me') return me ? json(me) : json({ error: { code: 'unauthorized', message: 'no' } }, 401);
    if (p === '/web/config') return json({ google_client_id: 'test-client', email_sign_in: false });
    if (p === '/web/coverage') return status === 200 ? json(cov || coverage(me)) : json({ error: { code: 'internal', message: 'internal error' } }, status);
    if (p === '/web/health') return status === 200 ? json(hl || health()) : json({ error: { code: 'not_allowed', message: 'only super admins can see server health' } }, status);
    if (p === '/web/reports' || p === '/web/suggestions') return json({ reports: [], suggestions: [] });
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  await page.route('https://accounts.google.com/**', (r) => r.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.goto(ORIGIN + url);
  return page;
}

// SCREENSHOTS=<dir> saves full-page screenshots, for a look by eye.
async function shot(page, name) {
  if (!process.env.SCREENSHOTS) return;
  fs.mkdirSync(process.env.SCREENSHOTS, { recursive: true });
  await page.screenshot({ path: path.join(process.env.SCREENSHOTS, `${name}.png`), fullPage: true });
}

async function noSidewaysScroll(page, viewport = PHONE) {
  const w = await page.evaluate(() => document.documentElement.scrollWidth);
  assert.ok(w <= viewport.width, `the page scrolls sideways: ${w}px wide`);
}

const tests = {
  async regularUserSeesWallsByStatusInAPlotAndAList(browser) {
    const page = await open(browser, '/coverage');
    await page.waitForSelector('.crag');
    const crags = await page.$$eval('.crag h2', (hs) => hs.map((h) => h.textContent));
    assert.deepEqual(crags, ['East Bluff', 'West Bluff'], 'the more covered crag first');
    assert.equal(await page.textContent('#totals'), '2 walls with lines, 1 with photos only, 1 with nothing yet');
    assert.equal(await page.locator('.crag').first().locator('.plot .mark').count(), 3);
    assert.equal(await page.locator('.plot .you').count(), 0, 'no location given');
    const rows = await page.$$eval('.crag:first-of-type .wall', (ls) => ls.map((l) => [l.dataset.uuid, l.querySelector('.muted').textContent]));
    assert.deepEqual(rows, [
      [FLATIRON, 'Lines for 2 of 3 climbs · 2 photos'],
      [PEDESTAL, '2 photos, no lines yet'],
      [FAR, 'No photos yet'],
    ]);
    // The status is in words for screen readers, not colour alone.
    assert.equal(await page.getAttribute(`#wall-${PEDESTAL} .dot`, 'aria-label'), 'Photos, no lines yet');
    assert.equal(await page.locator('.wall details').count(), 0, 'a regular user has nothing to fix');
    assert.equal(await page.locator('.wall-links').count(), 0);
    assert.equal(await page.locator('#unplaced').isVisible(), false);
    assert.equal(await page.getAttribute(`#wall-${WEST} a.mp-badge`, 'href'), 'https://www.mountainproject.com/area/1');
    assert.equal(await page.textContent(`#wall-${WEST} a.mp-badge`), 'MP');
    assert.equal(await page.getAttribute(`#wall-${WEST} a.mp-badge`, 'aria-label'), 'West Bluff on Mountain Project');
    // No help-draw queue: a way to ask to help instead.
    assert.equal(await page.locator('#help-draw').isVisible(), false);
    assert.equal(await page.textContent('#help-ask'), 'Know a crag well? Ask to help draw lines.');
    assert.equal(await page.getAttribute('#help-ask a', 'href'), '/help-out');
    await noSidewaysScroll(page);
    await page.close();
  },

  async tappingADotPicksItsWall(browser) {
    const page = await open(browser, '/coverage');
    await page.waitForSelector('.plot .mark');
    await page.click(`.plot [data-uuid="${FAR}"]`);
    await page.waitForSelector(`#wall-${FAR}.picked`);
    assert.equal(await page.locator('.wall.picked').count(), 1);
    assert.equal(await page.locator(`.plot [data-uuid="${FAR}"].picked`).count(), 1);
    // Keyboard works too.
    await page.focus(`.plot [data-uuid="${FLATIRON}"]`);
    await page.keyboard.press('Enter');
    await page.waitForSelector(`#wall-${FLATIRON}.picked`);
    assert.equal(await page.locator('.wall.picked').count(), 1, 'one at a time');
    await page.close();
  },

  async anIdentifyLinkSaysHowFarTheNearestCoveredWallIs(browser) {
    // ~120 m south of the Flatiron.
    const page = await open(browser, '/coverage#near=43.41255,-89.71238');
    await page.waitForSelector('#near:not([hidden])');
    assert.match(await page.textContent('#near'), /^4\. Flatiron has lines and is 120 m from where you took the photo/);
    assert.equal(await page.locator('.crag').first().locator('.plot .you').count(), 1, 'marked on the near crag');
    assert.equal(await page.locator('.crag').nth(1).locator('.plot .you').count(), 0, 'not on a crag 2 km off');
    assert.match(await page.textContent(`#wall-${FLATIRON} .muted`), /· 120 m away$/);
    await shot(page, 'coverage-near');
    // Where the photo was taken stays in the browser.
    const api = page.s.urls.filter((u) => u.includes('/web/'));
    assert.ok(api.length > 0);
    for (const u of page.s.urls) assert.ok(!u.includes('43.41255') && !u.includes('near='), u);
    await page.close();
  },

  async farFromEverythingSaysIdentifyCantAnswer(browser) {
    const page = await open(browser, '/coverage#near=44.5,-88.0');
    await page.waitForSelector('#near:not([hidden])');
    assert.match(await page.textContent('#near'), /No wall with lines within 3 km/);
    assert.equal(await page.locator('.plot .you').count(), 0);
    await page.close();
  },

  async aMiddlingDistanceNamesTheNearestWall(browser) {
    // About 1 km east of the Flatiron, nearer East Bluff than West Bluff.
    const page = await open(browser, '/coverage#near=43.41363,-89.70000');
    await page.waitForSelector('#near:not([hidden])');
    assert.match(await page.textContent('#near'), /^The nearest wall with lines is 4\. Flatiron, 1\.0 km from where you took the photo/);
    await page.close();
  },

  async aBadFragmentIsIgnored(browser) {
    const page = await open(browser, '/coverage#near=91,0');
    await page.waitForSelector('.crag');
    assert.equal(await page.locator('#near').isVisible(), false);
    await page.close();
  },

  async aCragAdminSeesWhatToPhotographNext(browser) {
    const page = await open(browser, '/coverage', { me: CRAG });
    await page.waitForSelector(`#wall-${PEDESTAL} details`);
    assert.equal(await page.locator('.wall details').count(), 1, 'only on their own wall');
    assert.equal(await page.textContent(`#wall-${PEDESTAL} summary`), 'Climbs without lines (2)');
    await page.click(`#wall-${PEDESTAL} summary`);
    const names = await page.$$eval(`#wall-${PEDESTAL} .missing li`, (ls) => ls.map((l) => l.textContent));
    assert.deepEqual(names, ['Pedestal Route 5.8 · Draw', 'No Grade']);
    assert.equal(await page.getAttribute(`#wall-${PEDESTAL} .missing a`, 'href'), '/desk/?photo=ped-1&climb=c2&name=Pedestal+Route');
    const links = await page.$$eval(`#wall-${PEDESTAL} .wall-links a`, (as) => as.map((a) => [a.textContent, a.getAttribute('href')]));
    assert.deepEqual(links, [['Add photos', '/capture'], ['Draw lines', '/desk/']]);
    await shot(page, 'coverage-crag-admin');
    await noSidewaysScroll(page);
    await page.close();
  },

  async aCragAdminGetsAHelpDrawQueueThatOpensTheDesk(browser) {
    const page = await open(browser, '/coverage', { me: CRAG });
    await page.waitForSelector('#help-draw:not([hidden])');
    assert.equal(await page.textContent('#help-draw h2'), 'Help draw these');
    const items = await page.$$eval('#help-draw li', (ls) => ls.map((l) => [l.textContent, l.querySelector('a').getAttribute('href')]));
    assert.deepEqual(items, [
      ['Pedestal Route 5.8 · 05: Pedestal Buttress · start tapped at the crag', '/desk/?photo=ped-1&climb=c2&name=Pedestal+Route'],
      ['Ungraded Thing · 05: Pedestal Buttress · photo of its wall', '/desk/?photo=ped+2%2Fx&climb=c9&name=Ungraded+Thing'],
    ]);
    assert.equal(await page.locator('#help-ask').isVisible(), false);
    await shot(page, 'coverage-help-draw');
    await noSidewaysScroll(page);
    await page.close();
  },

  async anEmptyQueueSaysTheWallsNeedPhotos(browser) {
    const page = await open(browser, '/coverage', { me: SUPER });
    await page.waitForSelector('#help-draw:not([hidden])');
    assert.equal(await page.locator('#help-draw li').count(), 0);
    assert.match(await page.textContent('#help-draw'), /Every climb with a photo has its line\. The walls below still need photos\./);
    await page.close();
  },

  async aSuperAdminSeesPhotosWithNoWall(browser) {
    const page = await open(browser, '/coverage', { me: SUPER });
    await page.waitForSelector('#unplaced:not([hidden])');
    assert.equal(await page.textContent('#unplaced'), '3 photos have no wall yet. Set one on the desk.');
    // A wall with nothing missing gets the photo link but no list; with no photos, no desk link.
    assert.equal(await page.locator(`#wall-${FAR} details`).count(), 0);
    const far = await page.$$eval(`#wall-${FAR} .wall-links a`, (as) => as.map((a) => a.textContent));
    assert.deepEqual(far, ['Add photos']);
    await page.close();
  },

  async signedOutGoesToSignIn(browser) {
    for (const url of ['/coverage', '/health']) {
      const page = await open(browser, url, { me: null });
      await page.waitForURL(`${ORIGIN}/app`);
      await page.close();
    }
  },

  async noPackAndErrorsAreSaid(browser) {
    let page = await open(browser, '/coverage', { cov: { has_pack: false, walls: [], totals: { lines: 0, photos: 0, none: 0 }, more: 0 } });
    await page.waitForSelector('#error:not([hidden])');
    assert.match(await page.textContent('#error'), /no climb data/);
    await page.close();
    page = await open(browser, '/coverage', { status: 500 });
    await page.waitForSelector('#error:not([hidden])');
    assert.match(await page.textContent('#error'), /Couldn't load coverage: internal error/);
    await page.close();
    page = await open(browser, '/coverage', { cov: { has_pack: true, walls: [], totals: { lines: 0, photos: 0, none: 0 }, more: 0 } });
    await page.waitForSelector('#empty:not([hidden])');
    await page.close();
  },

  async theNoCoverageLinkCarriesWhereThePhotoWasTaken(browser) {
    const page = await open(browser, '/history');
    await page.waitForFunction(() => typeof coverageLink === 'function');
    const hrefs = await page.evaluate(() => [
      coverageLink({ lat: 43.4136123, lng: -89.7124456 }).getAttribute('href'),
      coverageLink({}).getAttribute('href'),
      coverageLink({ lat: 43.4136123, lng: -89.7124456 }).textContent,
    ]);
    assert.deepEqual(hrefs, ['/coverage#near=43.41361,-89.71245', '/coverage', 'See where Identify works']);
    await page.close();
  },

  async onALaptopTheWallsUseTwoColumns(browser) {
    const page = await open(browser, '/coverage', { me: CRAG, viewport: LAPTOP });
    await page.waitForSelector('.walls .wall');
    const look = await page.evaluate(() => {
      const main = document.querySelector('main').getBoundingClientRect();
      const lede = document.querySelector('.lede').getBoundingClientRect();
      const cols = (sel) => new Set([...document.querySelectorAll(sel)].map((e) => Math.round(e.getBoundingClientRect().left))).size;
      return { main: main.width, lede: lede.width, walls: cols('.walls .wall'), wallsCols: getComputedStyle(document.querySelector('.walls')).gridTemplateColumns.split(' ').length };
    });
    assert.ok(look.main > 1000, `main is ${look.main}px wide`);
    assert.ok(look.lede <= 720, 'prose stays a readable width');
    assert.equal(look.wallsCols, 2, 'walls in two columns');
    assert.ok(look.walls >= 2, 'walls sit side by side');
    await noSidewaysScroll(page, LAPTOP);
    await shot(page, 'coverage-laptop');
    await page.close();
  },

  async onALaptopHealthPutsSectionsSideBySide(browser) {
    const page = await open(browser, '/health', { me: SUPER, viewport: LAPTOP });
    await page.waitForSelector('#windows tbody tr');
    const lefts = await page.$$eval('main > section:not([hidden])', (ss) => ss.slice(0, 2).map((s) => Math.round(s.getBoundingClientRect().left)));
    assert.ok(lefts[1] > lefts[0] + 300, `Identify and Matching time side by side: ${lefts}`);
    await noSidewaysScroll(page, LAPTOP);
    await shot(page, 'health-laptop');
    await page.close();
  },

  async onAPhoneHealthStaysOneColumn(browser) {
    const page = await open(browser, '/health', { me: SUPER });
    await page.waitForSelector('#windows tbody tr');
    const lefts = await page.$$eval('main > section:not([hidden])', (ss) => ss.map((s) => Math.round(s.getBoundingClientRect().left)));
    assert.equal(new Set(lefts).size, 1, 'one column');
    await page.close();
  },

  async superAdminSeesTheHealthTables(browser) {
    const page = await open(browser, '/health', { me: SUPER });
    await page.waitForSelector('#windows tbody tr');
    assert.equal(await page.textContent('#live'), 'Up 3 h 2 min · 142 reference photos with lines · 230 on the desk · 1 identify slot free · 310 MB memory · build 0123456789ab, built 1 d 2 h ago');
    const rows = await page.$$eval('#windows tbody tr', (trs) => trs.map((tr) => [...tr.children].map((c) => c.textContent)));
    assert.equal(rows.length, 10);
    assert.deepEqual(rows[0], ['Asked', '3', '40', '300']);
    assert.deepEqual(rows[2], ['Match', '60%', '60%', '60%']);
    assert.deepEqual(rows[5], ['Busy', '0%', '9% (4)', '0%']);
    assert.deepEqual(rows[8], ['p50 time', '≤ 1.5 s', '≤ 1.5 s', '≤ 1.5 s']);
    assert.deepEqual(rows[9], ['p95 time', '≤ 5 s', '≤ 5 s', '≤ 5 s']);
    // Errors and busy over 5% in the last day stand out.
    const warn = await page.$$eval('#windows td.warn', (tds) => tds.map((t) => [t.parentElement.firstChild.textContent, t.cellIndex, t.textContent]));
    assert.deepEqual(warn, [['Busy', 2, '9% (4)'], ['Errors', 2, '1']], 'only the 24-hour cells that need a look');
    // Time buckets: only the span that holds something.
    const bars = await page.$$eval('#times li', (ls) => ls.map((l) => l.querySelector('.bar-label').textContent));
    assert.deepEqual(bars, ['≤ 1 s', '≤ 1.5 s', '≤ 2 s', '≤ 3 s', '≤ 4 s', '≤ 5 s']);
    assert.equal(await page.locator('#times .bar-fill').count(), 6);
    // The chart's bar styles must not leak into the page header (`.bar`): that
    // once squashed the header to a 12px strip on every app page.
    const header = await page.$eval('header.bar', (h) => {
      const r = h.getBoundingClientRect(), logo = h.querySelector('.brand').getBoundingClientRect(), who = h.querySelector('.menu-button').getBoundingClientRect();
      return { height: r.height, logoInside: logo.top >= r.top && logo.bottom <= r.bottom, oneRow: Math.abs(who.top + who.height / 2 - (logo.top + logo.height / 2)) < 4 };
    });
    assert.ok(header.height >= 40, `header is ${header.height}px tall`);
    assert.ok(header.logoInside && header.oneRow, 'logo and menu button sit inside the header, on one row');
    assert.equal(await page.locator('#days tbody tr').count(), 30);
    assert.equal(await page.locator('#days tbody tr.quiet').count(), 5, 'days with nothing are muted');
    const head = await page.$$eval('#reports thead th', (ths) => ths.length);
    assert.equal(head, 10, 'wall, 8 weeks, total');
    const reportRows = await page.$$eval('#reports tbody th', (ths) => ths.map((t) => t.textContent));
    assert.deepEqual(reportRows, ['4. Flatiron with a long wall name that wraps', PEDESTAL]);
    assert.equal(await page.locator('#no-reports').isVisible(), false);
    await shot(page, 'health');
    // Wide tables scroll inside their box; the page itself doesn't.
    await noSidewaysScroll(page);
    await page.close();
  },

  async healthWithNoTrafficSaysSo(browser) {
    const quiet = health();
    quiet.week_ms = quiet.week_ms.map(() => 0);
    quiet.reports = { weeks: quiet.reports.weeks, walls: [] };
    const page = await open(browser, '/health', { me: SUPER, hl: quiet });
    await page.waitForSelector('#no-times:not([hidden])');
    assert.equal(await page.locator('#no-reports').isVisible(), true);
    assert.equal(await page.locator('#times li').count(), 0);
    await page.close();
    const off = health();
    off.reports = null;
    const p2 = await open(browser, '/health', { me: SUPER, hl: off });
    await p2.waitForSelector('#windows tbody tr');
    assert.equal(await p2.locator('#reports-section').isVisible(), false, 'reports off on this server');
    await p2.close();
  },

  async aLocalBuildSaysDevWithNoBuildTime(browser) {
    const local = health();
    local.live.commit = 'dev';
    local.live.built_unix = 0;
    const page = await open(browser, '/health', { me: SUPER, hl: local });
    await page.waitForSelector('#windows tbody tr');
    assert.ok((await page.textContent('#live')).endsWith('310 MB memory · build dev'));
    await page.close();
  },

  async onlySuperAdminsStayOnHealth(browser) {
    for (const me of [REGULAR, CRAG]) {
      const page = await open(browser, '/health', { me });
      await page.waitForURL(`${ORIGIN}/app`);
      assert.ok(!page.s.urls.some((u) => u.endsWith('/web/health')), `${me.role} never asks for the numbers`);
      await page.close();
    }
    const page = await open(browser, '/health', { me: SUPER, status: 403 });
    await page.waitForSelector('#error:not([hidden])');
    assert.match(await page.textContent('#error'), /only super admins/);
    await page.close();
  },

  async homeLinksCoverageForEveryoneAndHealthForSuperAdmins(browser) {
    for (const [me, health] of [[REGULAR, false], [CRAG, false], [SUPER, true]]) {
      const page = await open(browser, '/app', { me });
      await page.waitForSelector('#signed-in:not([hidden])');
      assert.equal(await page.locator('a.row[href="/coverage"]').isVisible(), true, me.role);
      assert.equal(await page.locator('a.tool[href="/health"]').isVisible(), health, me.role);
      await page.close();
    }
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
