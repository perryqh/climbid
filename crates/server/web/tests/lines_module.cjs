// Browser test for the route-line module (lines.js + lines-glue.js +
// lines.wasm, issue 166): the Rust code that turns an identify answer's dense
// lines into editable ones, run in the browser exactly as the pages run it, under
// the server's Content-Security-Policies (the app's and the desk's). The
// expected values are the ones crates/lines' unit tests check natively, so the
// browser and the server give the same lines. The server is faked with
// Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/lines_module.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const browserEngine = require('./browser.cjs');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://climbid.test';

// The pages' Content-Security-Policies, read from the server's source: the
// module only compiles where they allow it ('wasm-unsafe-eval').
const WEB_RS = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'web.rs'), 'utf8');
const policy = (name) => new RegExp(`const ${name}: &str = "([^"]+)";`).exec(WEB_RS)[1].replace(/\\\n\s*/g, '');
const CSP = policy('CSP');
const DESK_CSP = policy('DESK_CSP');

async function page(browser, { failFirst = false, csp = CSP } = {}) {
  const p = await browser.newPage();
  const errors = [];
  p.on('pageerror', (e) => errors.push(e.message));
  const s = { glue: 0, wasm: 0, errors };
  await p.route(`${ORIGIN}/**`, async (route) => {
    const u = new URL(route.request().url()).pathname;
    if (u === '/blank') {
      return route.fulfill({ contentType: 'text/html', headers: { 'content-security-policy': csp }, body: '<!doctype html><title>t</title><script src="/web/lines.js"></script>' });
    }
    if (u === '/web/lines.js') return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(APP, 'lines.js')) });
    if (u === '/web/lines-glue.js') {
      s.glue++;
      return route.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(path.join(APP, 'lines-glue.js')) });
    }
    if (u === '/web/lines.wasm') {
      s.wasm++;
      if (failFirst && s.wasm === 1) return route.abort('internetdisconnected');
      return route.fulfill({ contentType: 'application/wasm', body: fs.readFileSync(path.join(APP, 'lines.wasm')) });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + u });
  });
  await p.goto(`${ORIGIN}/blank`);
  return { p, s };
}

async function conversions(browser) {
  const { p, s } = await page(browser);
  // Nothing is fetched until a page asks for lines.
  assert.equal(s.glue + s.wasm, 0, 'loaded before it was needed');
  await p.evaluate(() => climbidLines.load());
  // Loading twice fetches once.
  await p.evaluate(() => climbidLines.load());
  assert.deepEqual([s.glue, s.wasm], [1, 1]);

  const ed = (pts, dashed) => p.evaluate(([a, b]) => climbidLines.editable(a, b), [pts, dashed]);

  // A dense straight line with a hidden end: its two ends and the switch point.
  const pts = Array.from({ length: 11 }, (_, i) => [0.3 + i * 0.01, 0.9 - i * 0.08]);
  assert.deepEqual(await ed(pts, Array.from({ length: 10 }, (_, i) => i >= 6)),
    { points: [[0.3, 0.9], [0.36, 0.42], [0.4, 0.1]], hidden: [[1, 2]] });
  // All seen: no hidden ranges.
  assert.deepEqual(await ed(pts, []), { points: [[0.3, 0.9], [0.4, 0.1]], hidden: [] });
  // A corner stays.
  assert.deepEqual(await ed([[0.1, 0.9], [0.2, 0.5], [0.3, 0.1], [0.5, 0.1], [0.7, 0.1]], []),
    { points: [[0.1, 0.9], [0.3, 0.1], [0.7, 0.1]], hidden: [] });
  // The part off the photo is dropped, not pressed onto the bottom edge (the old
  // JavaScript copies drew it as a stretch along the border).
  assert.deepEqual(await ed([[0.5, 1.4], [0.5, 1.2], [0.5, 0.9], [0.5, 0.5], [0.5, 0.1]], [true, true, false, false]),
    { points: [[0.5, 0.9], [0.5, 0.1]], hidden: [] });
  // Fewer than two points inside: no line.
  assert.equal(await ed([[2, 2], [3, 3]], [false]), null);
  assert.equal(await ed([], []), null);

  // A whole answer: legend-only climbs and lines wholly off the photo are left out.
  const lines = await p.evaluate(() => climbidLines.answerLines({
    climbs: [
      { climb_uuid: 'c1', name: 'Easy Street', line: { points: [[0.3, 0.9], [0.3, 0.5], [0.3, 0.1]], dashed: [false, true] } },
      { climb_uuid: 'c2', name: 'Legend Only', line: null },
      { climb_uuid: 'c3', name: 'Off The Edge', line: { points: [[1.5, 0.5], [1.6, 0.4]], dashed: [false] } },
      { climb_uuid: 'c4', name: 'Just A Start', line: { points: [[0.5, 0.5]], dashed: [] } },
    ],
  }));
  assert.deepEqual(lines, [
    { climb_uuid: 'c1', climb_name: 'Easy Street', points: [[0.3, 0.9], [0.3, 0.5], [0.3, 0.1]], start: 'ground', end: 'top', hidden: [[1, 2]] },
  ]);
  // No hidden key at all when nothing is hidden, as the annotation format writes it.
  const plain = await p.evaluate(() => climbidLines.answerLines({
    climbs: [{ climb_uuid: 'c1', name: 'A', line: { points: [[0.2, 0.9], [0.2, 0.1]], dashed: [false] } }],
  }));
  assert.equal('hidden' in plain[0], false);
  assert.equal(await p.evaluate(() => climbidLines.hasDrawnLines({ climbs: [{ line: null }] })), false);
  assert.equal(await p.evaluate(() => climbidLines.hasDrawnLines({ climbs: [{ line: { points: [[0, 0], [1, 1]] } }] })), true);
  assert.deepEqual(s.errors, []);
  await p.close();
}

async function catalogue(browser) {
  // The climb catalogue (issue 181): the server's search, walls near a point,
  // left to right and distances, from the listing /desk/api/climbs/all sends.
  // Under the desk's policy, where the desk runs it.
  const { p, s } = await page(browser, { csp: DESK_CSP });
  const out = await p.evaluate(async () => {
    const all = {
      climbs: [
        { uuid: 'b', name: 'Big Flat Iron', grade: '5.4', left_right_index: 2, area_uuid: 'flat' },
        { uuid: 't', name: 'The Flatiron', grade: '5.6', left_right_index: 1, area_uuid: 'flat' },
        { uuid: 'u', name: 'Unknown Spot', grade: null, left_right_index: 999999, area_uuid: 'flat' },
        { uuid: 'p', name: 'Pedestal Route', grade: '5.8', left_right_index: null, area_uuid: 'ped' },
      ],
      areas: [
        { uuid: 'park', name: 'East Bluff', parent_uuid: null, lat: 43.4136, lng: -89.7124 },
        { uuid: 'flat', name: '4. Flatiron', parent_uuid: 'park', lat: 43.41363, lng: -89.71238 },
        { uuid: 'ped', name: '05: Pedestal Buttress', parent_uuid: 'park', lat: null, lng: null },
      ],
    };
    const c = await climbidLines.catalog(all);
    const names = (v) => v.map((x) => x.name);
    const r = {
      size: c.size,
      search: names(c.search('FLAT')),
      first: names(c.search('flat', 1)),
      walls: c.wallsNear({ lat: 43.41363, lng: -89.71238 }, 150, 6).map((w) => [w.uuid, Math.round(w.distance_m)]),
      inFlat: names(c.climbsIn('flat')),
      tagged: names(c.taggedOrder([{ uuid: 'local:x', name: 'Mystery' }, { uuid: 'b', name: 'B' }, { uuid: 't', name: 'T' }])),
      near: c.near('', { lat: 43.41363, lng: -89.71238 }, ['p']).area_name,
      metres: climbidLines.metres({ lat: 43, lng: -89 }, { lat: 43.001, lng: -89 }),
    };
    c.free();
    return r;
  });
  assert.equal(out.size, 4);
  assert.deepEqual(out.search, ['Big Flat Iron', 'The Flatiron']);
  assert.deepEqual(out.first, ['Big Flat Iron']);
  // Pedestal has no point of its own, so it sits at East Bluff's, 4 m off.
  assert.deepEqual(out.walls, [['flat', 0], ['ped', 4]]);
  // OpenBeta's 999999 means "don't know": last.
  assert.deepEqual(out.inFlat, ['The Flatiron', 'Big Flat Iron', 'Unknown Spot']);
  assert.deepEqual(out.tagged, ['The Flatiron', 'Big Flat Iron', 'Mystery']);
  assert.equal(out.near, '4. Flatiron');
  assert.ok(Math.abs(out.metres - 111.19) < 0.1, String(out.metres));
  assert.deepEqual(s.errors, []);
  await p.close();
}

async function retriesAfterNoSignal(browser) {
  const { p, s } = await page(browser, { failFirst: true });
  const first = await p.evaluate(() => climbidLines.load().then(() => 'ok', (e) => e.message));
  assert.notEqual(first, 'ok', 'the first load had no signal');
  // The next ask tries again instead of keeping the failure.
  assert.equal(await p.evaluate(() => climbidLines.load().then(() => 'ok')), 'ok');
  assert.equal(s.wasm, 2);
  assert.deepEqual(await p.evaluate(() => climbidLines.editable([[0.1, 0.1], [0.2, 0.2]], [])),
    { points: [[0.1, 0.1], [0.2, 0.2]], hidden: [] });
  await p.close();
}

(async () => {
  for (const c of [CSP, DESK_CSP]) assert.ok(c.includes("'wasm-unsafe-eval'"), c);
  const browser = await browserEngine.launch();
  try {
    await conversions(browser);
    await catalogue(browser);
    await retriesAfterNoSignal(browser);
    console.log('lines module: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
