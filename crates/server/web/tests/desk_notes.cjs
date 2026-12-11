// Browser test for photo notes on the desk: a note and voice clip taken at the
// crag show in the photo list and the side panel (with who uploaded the photo), the clip plays from the
// server, the note can be edited or cleared, and the clip removed. The server
// is faked with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/desk_notes.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');
const { deskScript } = require('./desk_scripts.cjs');

const WEB = path.join(__dirname, '..');
const IMAGE = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==', 'base64');
const VOICE = { mime: 'audio/webm', duration_ms: 4200, bytes: 9000, recorded_at: '2026-12-08T19:40:00Z' };

async function fakeServer(page) {
  const s = {
    photos: [
      { id: 'p1', rel: 'p1.jpg', area: { uuid: 'a-pine', name: 'Pine Wall' }, area_from: 'tagged', name: null,
        note: 'big roof right of the gully', voice: { ...VOICE }, status: 'none', lines: 0, captured_at: '2026-12-08T19:39:00Z',
        uploaded_by: 'friend@example.com' },
      { id: 'p2', rel: 'p2.jpg', area: null, name: null, note: null, voice: { ...VOICE }, status: 'none', lines: 0, captured_at: '2026-12-08T19:41:00Z' },
      { id: 'p3', rel: 'p3.jpg', area: null, name: null, note: null, voice: null, status: 'none', lines: 0, captured_at: '2026-12-08T19:42:00Z' },
    ],
    writes: [],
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
    if (p === '/api/trash' || p === '/api/areas') return json([]);
    const mt = p.match(/^\/api\/photos\/([^/]+)(\/.*)?$/);
    if (mt) {
      const [, id, rest = ''] = mt;
      const row = s.photos.find((x) => x.id === id);
      if (rest === '/image') return route.fulfill({ contentType: 'image/png', body: IMAGE });
      if (rest === '/climbs') return json({ tagged: [], areas: [], area_name: null });
      if (rest === '/annotation') return json({ sidecar: { photo: { width: 40, height: 30, role: 'reference' }, lines: [] }, saved: false, issues: [] });
      if (rest === '/note' && m === 'PUT') {
        const note = (JSON.parse(req.postData()).note || '').trim() || null;
        if (note === 'refuse me') return json({ error: 'a note has at most 1000 characters' }, 422);
        s.writes.push(['note', id, note]);
        row.note = note;
        return json({ id, note, voice: row.voice });
      }
      if (rest === '/voice' && m === 'DELETE') {
        s.writes.push(['delete voice', id]);
        row.voice = null;
        return json({ id, note: row.note, voice: null });
      }
      if (rest === '/voice' && m === 'GET') return route.fulfill({ status: 404, body: '' });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + m + ' ' + p });
  });
  return s;
}

(async () => {
  const browser = await chromium.launch();
  try {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    const server = await fakeServer(page);
    await page.goto('http://desk.test/');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo.current'));

    // The list shows each photo's note, a mic for a clip, and nothing for neither.
    const notes = await page.$$eval('nav#photos > .photo', (bs) => bs.map((b) => b.querySelector('.note')?.textContent ?? null));
    assert.deepEqual(notes, ['🎙 big roof right of the gully', '🎙 voice note', null]);

    // The open photo's note and clip in the side panel.
    const id = await page.evaluate(() => cur.id);
    const row = server.photos.find((x) => x.id === id);
    assert.equal(await page.inputValue('#photo-note'), row.note || '');
    assert.equal(await page.isVisible('#photo-voice'), !!row.voice);
    if (id !== 'p1') {
      await page.locator('nav#photos > .photo').first().click();
      await page.waitForFunction(() => cur && cur.id === 'p1');
    }
    assert.equal(await page.inputValue('#photo-note'), 'big roof right of the gully');
    assert.equal(await page.isVisible('#photo-voice'), true);
    assert.match(await page.getAttribute('#photo-voice-audio', 'src'), /^api\/photos\/p1\/voice\?at=/);

    // Who uploaded it shows beside the wall; a photo with no record says so.
    assert.equal(await page.textContent('#photo-uploader'), 'Uploaded by friend@example.com');
    await page.locator('nav#photos > .photo').nth(1).click();
    await page.waitForFunction(() => cur && cur.id !== 'p1');
    assert.equal(await page.textContent('#photo-uploader'), 'Uploader not recorded');
    await page.locator('nav#photos > .photo').first().click();
    await page.waitForFunction(() => cur && cur.id === 'p1');

    // Edit the note: saved when the box loses focus; Escape puts it back.
    await page.fill('#photo-note', 'roof, left of the gully');
    await page.click('#fit');
    await page.waitForFunction(() => document.querySelector('nav#photos .photo .note').textContent.includes('left of'));
    await page.fill('#photo-note', 'never mind');
    await page.press('#photo-note', 'Escape');
    assert.equal(await page.inputValue('#photo-note'), 'roof, left of the gully');

    // A refused note says why and keeps what was typed.
    await page.fill('#photo-note', 'refuse me');
    await page.click('#fit');
    await page.waitForFunction(() => document.getElementById('issues').textContent.includes('at most 1000'));

    // Remove the clip (after asking); the note stays.
    page.once('dialog', (d) => d.accept());
    await page.fill('#photo-note', 'roof, left of the gully');
    await page.click('#photo-voice-delete');
    await page.waitForFunction(() => document.getElementById('photo-voice').hidden);
    assert.equal(await page.$eval('nav#photos .photo .note', (n) => n.textContent), 'roof, left of the gully');

    // Clearing the note leaves nothing in the list.
    await page.fill('#photo-note', '');
    await page.click('#fit');
    await page.waitForFunction(() => !document.querySelector('nav#photos .photo')?.querySelector('.note'));

    assert.deepEqual(server.writes, [
      ['note', 'p1', 'roof, left of the gully'],
      ['delete voice', 'p1'],
      ['note', 'p1', null],
    ]);
    assert.deepEqual(errors, []);
    await ctx.close();
    console.log('desk_notes: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
