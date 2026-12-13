// Browser tests for naming, deleting and restoring photos on the desk. The
// server is faked with Playwright routes that keep state like the real one, so
// this needs only the files in crates/server/web.
//
//   node crates/server/web/tests/desk_photos.cjs
//
// Needs the `playwright` package and its Chromium (CI installs both).
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const W = 40, H = 30;
// A 1x1 grey PNG, drawn at the sidecar's size.
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');

/** A fake desk server with two photos, one with a line. Records every write. */
async function fakeServer(page) {
  const s = {
    photos: [
      { id: 'p1', rel: 'p1.jpg', area: { uuid: 'a-pine', name: 'Pine Wall' }, area_from: 'tagged', name: null, status: 'ok', lines: 1, captured_at: '2026-12-02T16:19:23Z' },
      { id: 'p2', rel: 'p2.jpg', area: null, name: null, status: 'none', lines: 0, captured_at: '2026-12-02T16:25:00Z' },
    ],
    trash: [],
    writes: [],
    // The walls in this editor's crags.
    areas: [
      { uuid: 'a-oak', name: 'Oak Wall', path: 'Bluff › Oak Wall' },
      { uuid: 'a-pine', name: 'Pine Wall', path: 'Bluff › Pine Wall' },
      // Deep paths that share a long start, as OpenBeta's do: the part that tells them apart is at the end.
      { uuid: 'a-gill', name: "Gill's Buttress", path: "Devil's Lake › Devil's Lake Bouldering › East Bluff › East Bluff Bouldering › Gill's Buttress" },
      { uuid: 'a-darcy', name: "D'Arcy's Buttress", path: "Devil's Lake › Devil's Lake Bouldering › East Bluff › East Bluff Bouldering › D'Arcy's Buttress" },
      // Two walls with one name, in different places.
      { uuid: 'a-oak2', name: 'Oak Wall', path: 'Ridge › Oak Wall' },
    ],
  };
  await page.route('http://desk.test/**', async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname, m = req.method();
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    const file = (f, type) => route.fulfill({ contentType: type, body: fs.readFileSync(path.join(WEB, f)) });
    if (p === '/') return file('index.html', 'text/html');
    if (deskScript(p)) return file(deskScript(p), 'text/javascript');
    if (p === '/desk.css') return file('desk.css', 'text/css');
    if (p === '/api/photos') return json(s.photos);
    if (p === '/api/trash') return json(s.trash);
    if (p === '/api/areas') return json(s.areas);
    let mt = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (mt) {
      const [, id, rest = ''] = mt;
      const row = s.photos.find((x) => x.id === id);
      if (!row) return json({ error: `no photo ${id}` }, 404);
      if (rest === '/image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [], area_name: row.area?.name });
      if (rest === '/annotation') {
        return json({ sidecar: { photo: { width: W, height: H, role: 'reference' }, lines: [] }, saved: row.lines > 0, issues: [] });
      }
      if (rest === '/name' && m === 'PUT') {
        const name = (JSON.parse(req.postData()).name || '').trim() || null;
        s.writes.push(['rename', id, name]);
        row.name = name;
        return json({ id, name });
      }
      if (rest === '/area' && m === 'PUT') {
        const uuid = JSON.parse(req.postData()).area_uuid;
        s.writes.push(['area', id, uuid]);
        const a = s.areas.find((x) => x.uuid === uuid);
        row.area = a ? { uuid: a.uuid, name: a.name } : { uuid: 'a-pine', name: 'Pine Wall' };
        row.area_from = a ? 'desk' : 'tagged';
        return json({ id, area: row.area, area_from: row.area_from });
      }
      if (rest === '' && m === 'DELETE') {
        s.writes.push(['delete', id]);
        s.photos = s.photos.filter((x) => x.id !== id);
        s.trash.unshift({ ...row, deleted_at: '2026-12-04T15:00:00Z', deleted_by: 'perry@example.com' });
        return json({ id, deleted_at: '2026-12-04T15:00:00Z' });
      }
    }
    mt = p.match(/^\/api\/trash\/([^/]+)\/restore$/);
    if (mt && m === 'POST') {
      const row = s.trash.find((x) => x.id === mt[1]);
      if (!row) return json({ error: 'no deleted photo' }, 404);
      s.writes.push(['restore', row.id]);
      s.trash = s.trash.filter((x) => x !== row);
      const { deleted_at, deleted_by, ...back } = row;
      s.photos.push(back);
      s.photos.sort((a, b) => a.id.localeCompare(b.id));
      return json({ id: row.id, name: row.name });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

async function open(browser, viewport = { width: 1440, height: 900 }, opts = {}) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 1, locale: 'en-US', timezoneId: opts.timezoneId, acceptDownloads: true });
  const page = await ctx.newPage();
  if (opts.now) await page.clock.setFixedTime(opts.now);
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const server = await fakeServer(page);
  if (opts.photos) server.photos = opts.photos;
  await page.goto('http://desk.test/');
  await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));
  return { ctx, page, server, errors };
}

const listNames = (page) => page.$$eval('nav#photos .photo', (bs) => bs.map((b) => b.firstChild.textContent));
/** Waits for the photo named `name` to be the open one: opening fetches first. */
const opened = (page, name) => page.waitForFunction(
  (n) => document.querySelector('nav#photos .photo.current')?.firstChild.textContent === n, name);

const listWhen = (page) => page.$$eval('nav#photos .photo .when', (ws) => ws.map((w) => w.textContent));
const row = (id, captured_at) => ({ id, rel: `${id}.jpg`, area: null, name: null, status: 'none', lines: 0, captured_at });

/** The wall list's rows: [name, where]. */
async function wallRows(page) {
  await page.waitForSelector('#wall-list:not([hidden])');
  return page.$$eval('#wall-list li:not(.none)', (lis) => lis.map((li) => [li.querySelector('b').textContent, li.querySelector('small').textContent]));
}

const tests = {
  async 'each photo shows its date and time in the viewer\'s time zone'(browser) {
    const { ctx, page, errors } = await open(browser, undefined, {
      timezoneId: 'America/Chicago',
      now: new Date('2026-12-08T19:00:00Z'), // 1 PM in Chicago
      photos: [
        row('today', '2026-12-08T18:42:10.123Z'),
        row('late-yesterday', '2026-12-08T05:30:00Z'), // 11:30 PM on Dec 7 in Chicago
        row('last-week', '2026-12-01T16:05:00Z'),
        row('last-year', '2025-11-30T15:00:00Z'),
        row('no-time', null),
        row('junk-time', 'not a time'),
      ],
    });
    assert.deepEqual(await listWhen(page), [
      ' · Today 12:42 PM',
      ' · Yesterday 11:30 PM',
      ' · Tue, Dec 1, 10:05 AM',
      ' · Sun, Nov 30, 2025, 9:00 AM',
      '',
      '',
    ]);
    // The full date and time is in the tooltip.
    assert.match(await page.getAttribute('nav#photos .photo .when', 'title'), /12\/8\/2026.*12:42:10 PM/);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the list keeps the server\'s newest-first order and opens the newest'(browser) {
    const { ctx, page, errors } = await open(browser, undefined, {
      photos: [row('web_new', '2026-12-08T18:00:00Z'), row('PXL_old', '2026-12-01T16:00:00Z')],
    });
    assert.deepEqual(await listNames(page), ['web_new.jpg', 'PXL_old.jpg']);
    await opened(page, 'web_new.jpg');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'coming back to the desk tab shows photos captured meanwhile, and keeps the open one'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    await opened(page, 'Pine Wall');
    server.photos.unshift(row('web_1796760000000_aaaaaaaa', '2026-12-08T18:00:00Z'));
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await page.waitForFunction(() => document.querySelectorAll('nav#photos .photo').length === 3);
    // Photos with no wall yet come after the walls, under Unsorted, newest first.
    assert.deepEqual(await listNames(page), ['Pine Wall', 'web_1796760000000_aaaaaaaa.jpg', 'p2.jpg']);
    await opened(page, 'Pine Wall');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a name shows in the list and the header, and clearing it goes back to the area'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    assert.deepEqual(await listNames(page), ['Pine Wall', 'p2.jpg']);
    assert.equal(await page.getAttribute('#photo-label', 'placeholder'), 'Pine Wall');
    await page.fill('#photo-label', '  Pine Wall, left side ');
    await page.press('#photo-label', 'Enter');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo').firstChild.textContent === 'Pine Wall, left side');
    assert.equal(await page.textContent('#photo-name'), 'Pine Wall, left side (p1.jpg)');
    await page.fill('#photo-label', '');
    await page.press('#photo-label', 'Enter');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo').firstChild.textContent === 'Pine Wall');
    assert.deepEqual(server.writes, [['rename', 'p1', 'Pine Wall, left side'], ['rename', 'p1', null]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the file name downloads the original photo, in the header and the Photo panel'(browser) {
    const { ctx, page, errors } = await open(browser);
    for (const sel of ['#photo-name a', '#photo-file a']) {
      assert.equal(await page.textContent(sel), 'p1.jpg');
      assert.equal(await page.getAttribute(sel, 'href'), 'api/photos/p1/image');
      assert.equal(await page.getAttribute(sel, 'download'), 'p1.jpg');
    }
    const [download] = await Promise.all([page.waitForEvent('download'), page.click('#photo-name a')]);
    assert.equal(download.suggestedFilename(), 'p1.jpg');
    // Opening another photo moves both links to it.
    await page.click('nav#photos .photo:not(.current)');
    await page.waitForFunction(() => document.querySelector('#photo-file a')?.textContent === 'p2.jpg');
    assert.equal(await page.getAttribute('#photo-name a', 'href'), 'api/photos/p2/image');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'Escape puts the name back without saving'(browser) {
    const { ctx, page, server } = await open(browser);
    await page.fill('#photo-label', 'Oops');
    await page.press('#photo-label', 'Escape');
    await page.click('#fit');
    assert.equal(await page.inputValue('#photo-label'), '');
    assert.deepEqual(server.writes, []);
    await ctx.close();
  },

  async 'delete asks first, and saying no changes nothing'(browser) {
    const { ctx, page, server } = await open(browser);
    let asked = '';
    page.once('dialog', (d) => { asked = d.message(); d.dismiss(); });
    await page.click('#delete-photo');
    assert.match(asked, /Delete Pine Wall and its 1 line\?/);
    assert.match(asked, /restore/i);
    assert.deepEqual(server.writes, []);
    assert.deepEqual(await listNames(page), ['Pine Wall', 'p2.jpg']);
    await ctx.close();
  },

  async 'delete takes the photo off the list, opens the next, and restore brings it back'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    page.once('dialog', (d) => d.accept());
    await page.click('#delete-photo');
    await page.waitForFunction(() => document.querySelectorAll('nav#photos .photo').length === 1);
    assert.deepEqual(await listNames(page), ['p2.jpg']);
    await opened(page, 'p2.jpg');
    assert.match(await page.textContent('#trash summary'), /Deleted photos \(1\)/);
    await page.click('#trash summary');
    assert.match(await page.textContent('#trash .trashed'), /Pine Wall.*1 line.*deleted 2026-12-04 by perry@example\.com/);
    await page.click('#trash .trashed button');
    await page.waitForFunction(() => document.querySelectorAll('nav#photos .photo').length === 2);
    assert.equal(await page.$('#trash'), null, 'no trash list when nothing is deleted');
    await opened(page, 'Pine Wall'); // the restored photo opens
    assert.deepEqual(server.writes, [['delete', 'p1'], ['restore', 'p1']]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'deleting the last photo leaves an empty desk'(browser) {
    const { ctx, page, errors } = await open(browser);
    for (let n = 2; n > 0; n--) {
      page.once('dialog', (d) => d.accept());
      await page.click('#delete-photo');
      await page.waitForFunction((k) => document.querySelectorAll('nav#photos .photo').length === k - 1, n);
    }
    assert.ok(await page.isHidden('#photo-props'), 'no photo, no rename or delete');
    assert.equal(await page.$$eval('#overlay > *', (e) => e.length), 0);
    assert.match(await page.textContent('#trash summary'), /\(2\)/);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'on a tablet the deleted list is in the photo drawer'(browser) {
    const { ctx, page, errors } = await open(browser, { width: 1280, height: 800 });
    page.once('dialog', (d) => d.accept());
    await page.click('#delete-photo');
    await page.waitForFunction(() => document.querySelectorAll('nav#photos .photo').length === 1);
    await page.click('#photos-toggle');
    await page.click('#trash summary');
    await page.click('#trash .trashed button');
    await page.waitForFunction(() => document.querySelectorAll('nav#photos .photo').length === 2);
    await opened(page, 'Pine Wall');
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'the Wall box shows where the area came from, and picking a wall moves the photo'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    assert.equal(await page.inputValue('#photo-area'), 'Pine Wall');
    assert.match(await page.textContent('#photo-area-from'), /^In Bluff\. tagged when taken/);
    // Focused with nothing typed: the current wall's neighbours.
    await page.click('#photo-area');
    assert.deepEqual(await wallRows(page), [['Oak Wall', 'Bluff'], ['Pine Wall', 'Bluff']]);
    assert.equal(await page.getAttribute('#photo-area', 'aria-expanded'), 'true');
    await page.locator('#wall-list li', { hasText: 'Oak Wall' }).click();
    await page.waitForFunction(() => document.querySelector('nav#photos .photo').firstChild.textContent === 'Oak Wall');
    assert.equal(await page.isHidden('#wall-list'), true);
    assert.equal(await page.inputValue('#photo-area'), 'Oak Wall');
    assert.match(await page.textContent('#photo-area-from'), /set here/);
    assert.match(await page.textContent('#area-name'), /in Oak Wall/);
    // Cleared: back to the area worked out for it.
    await page.fill('#photo-area', '');
    await page.press('#photo-area', 'Enter');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo').firstChild.textContent === 'Pine Wall');
    assert.deepEqual(server.writes, [['area', 'p1', 'a-oak'], ['area', 'p1', null]]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'long wall paths list by name, found by any word, picked with the keys'(browser) {
    const { ctx, page, server, errors } = await open(browser);
    // Words from anywhere in the path, in any order; the name, and where it is in short.
    await page.click('#photo-area');
    await page.fill('#photo-area', 'east buttress');
    assert.deepEqual(await wallRows(page), [
      ["D'Arcy's Buttress", '… › East Bluff › East Bluff Bouldering'],
      ["Gill's Buttress", '… › East Bluff › East Bluff Bouldering'],
    ]);
    assert.equal(await page.getAttribute('#wall-list li:first-child', 'title'), "Devil's Lake › Devil's Lake Bouldering › East Bluff › East Bluff Bouldering › D'Arcy's Buttress");
    // Names that start with what's typed come first.
    await page.fill('#photo-area', 'gil');
    assert.deepEqual((await wallRows(page)).map((r) => r[0]), ["Gill's Buttress"]);
    await page.fill('#photo-area', 'nowhere at all');
    assert.match(await page.textContent('#wall-list'), /No wall matches that/);
    // The first match is picked out as you type; the arrows move it, Enter takes it.
    await page.fill('#photo-area', 'buttress');
    await page.press('#photo-area', 'ArrowDown');
    assert.equal(await page.textContent('#wall-list li.active b'), "Gill's Buttress");
    assert.equal(await page.getAttribute('#photo-area', 'aria-activedescendant'), 'wall-1');
    await page.press('#photo-area', 'Enter');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo').firstChild.textContent === "Gill's Buttress");
    assert.equal(await page.inputValue('#photo-area'), "Gill's Buttress");
    assert.match(await page.textContent('#photo-area-from'), /^In … › East Bluff › East Bluff Bouldering\. set here/);
    // Opened again: its neighbours, with the current one marked.
    await page.click('#photo-area');
    assert.deepEqual((await wallRows(page)).map((r) => r[0]), ["Gill's Buttress", "D'Arcy's Buttress"]);
    assert.equal(await page.textContent('#wall-list li.current b'), "Gill's Buttress");
    await page.press('#photo-area', 'Escape');
    assert.deepEqual(server.writes, [['area', 'p1', 'a-gill']]);
    assert.deepEqual(errors, []);
    await ctx.close();
  },

  async 'a wall that is not offered, a name two walls share, or Escape, changes nothing'(browser) {
    const { ctx, page, server } = await open(browser);
    await page.fill('#photo-area', 'Somewhere Else');
    await page.press('#photo-area', 'Escape');
    assert.equal(await page.inputValue('#photo-area'), 'Pine Wall');
    await page.fill('#photo-area', 'Somewhere Else');
    await page.click('#fit'); // left the box with no match picked
    await page.waitForFunction(() => /No wall called Somewhere Else/.test(document.getElementById('hint').textContent));
    assert.equal(await page.inputValue('#photo-area'), 'Pine Wall');
    // Typed in full but two walls have that name: pick one from the list.
    await page.fill('#photo-area', 'Oak Wall');
    await page.click('#fit');
    await page.waitForFunction(() => /2 walls are called Oak Wall/.test(document.getElementById('hint').textContent));
    assert.equal(await page.inputValue('#photo-area'), 'Pine Wall');
    // The full path still works, typed or pasted.
    await page.fill('#photo-area', 'Ridge › Oak Wall');
    await page.click('#fit');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo').firstChild.textContent === 'Oak Wall');
    assert.deepEqual(server.writes, [['area', 'p1', 'a-oak2']]);
    // A photo with no area says who can see it.
    await page.click('nav#photos .photo:has-text("p2.jpg")');
    await opened(page, 'p2.jpg');
    assert.match(await page.textContent('#photo-area-from'), /only super admins/);
    await ctx.close();
  },

  async 'a refused wall change shows why and keeps the wall'(browser) {
    const { ctx, page } = await open(browser);
    await page.route('http://desk.test/api/photos/p1/area', (r) => r.fulfill({ status: 403, contentType: 'application/json', body: '{"error":"p1 is in Oak Wall, which isn\'t one of your crags"}' }));
    await page.fill('#photo-area', 'Bluff › Oak Wall');
    await page.press('#photo-area', 'Enter');
    await page.waitForFunction(() => /one of your crags/.test(document.getElementById('issues').textContent));
    assert.equal(await page.inputValue('#photo-area'), 'Pine Wall');
    await ctx.close();
  },

  async 'a refused delete shows the error and keeps the photo'(browser) {
    const { ctx, page } = await open(browser);
    await page.route('http://desk.test/api/photos/p1', (r) => r.fulfill({ status: 403, contentType: 'application/json', body: '{"error":"not allowed"}' }));
    page.once('dialog', (d) => d.accept());
    await page.click('#delete-photo');
    await page.waitForFunction(() => /not allowed/.test(document.getElementById('issues').textContent));
    assert.deepEqual(await listNames(page), ['Pine Wall', 'p2.jpg']);
    await ctx.close();
  },
};

(async () => {
  const browser = await chromium.launch();
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try {
      await fn(browser);
      console.log(`ok   ${name}`);
    } catch (e) {
      failed++;
      console.log(`FAIL ${name}\n     ${e.stack.split('\n').slice(0, 3).join('\n     ')}`);
    }
  }
  await browser.close();
  process.exit(failed ? 1 : 0);
})();
