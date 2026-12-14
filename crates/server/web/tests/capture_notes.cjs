// Browser test for photo notes on the capture page: a typed note and a voice
// clip (Chromium's fake microphone) can be added to a photo while it waits for
// signal, survive a reload, and go to the desk's API only after their photo has
// uploaded; a note on an already saved photo goes at once; a note the server
// refuses says so; removing a waiting photo drops its note; and a note never
// holds up the next photo. The server and Google's sign-in script are faked
// with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/capture_notes.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
// HTTPS: the microphone is only offered to secure pages.
const ORIGIN = 'https://climbid.test';

const FILES = {
  '/capture': ['capture.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/capture.js': ['capture.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
};

const PHOTO = { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.alloc(2000, 0xff) };

/**
 * The fake server. `s.online` false makes photo uploads fail as with no signal.
 * Notes and voice clips land in `s.calls`; `s.refuseNotes` answers them 404.
 */
async function fakeServer(page, online) {
  const s = { online, posts: [], calls: [], refuseNotes: false };
  await page.route('https://accounts.google.com/**', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'perry@example.com', role: 'super_admin', editor: true });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/desk/api/climbs/all') return json({ climbs: [], areas: [] });
    if (p === '/web/captures' && req.method() === 'POST') {
      if (!s.online) return route.abort('internetdisconnected');
      // The real server answers with the id the page made up (web_<ms>_<client>).
      const id = /filename="([^"]+)\.jpg"/.exec(req.postDataBuffer().toString('latin1'))[1];
      s.posts.push(id);
      return json({ id, created: true }, 201);
    }
    const m = /^\/desk\/api\/photos\/([^/]+)\/(note|voice)$/.exec(p);
    if (m) {
      if (!s.online) return route.abort('internetdisconnected');
      const id = decodeURIComponent(m[1]);
      if (s.refuseNotes) return json({ error: `no photo ${id}` }, 404);
      const call = { id, what: m[2], method: req.method(), type: req.headers()['content-type'] || null, query: new URL(req.url()).search };
      if (m[2] === 'note') call.note = JSON.parse(req.postData()).note;
      else if (req.method() === 'PUT') call.bytes = req.postDataBuffer().length;
      s.calls.push(call);
      return json({ id, note: call.note ?? null, voice: null });
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** Opens the capture page. `online` false: no signal from the first request, so
 * the upload the page tries as it opens fails, as it would at the wall. */
async function open(context, { online = true } = {}) {
  const page = await context.newPage();
  const fake = await fakeServer(page, online);
  await page.goto(`${ORIGIN}/capture`);
  // Not just signed in: the photo inputs listen only once the page says it's ready.
  await page.waitForFunction(() => document.body.dataset.ready === 'true');
  return { page, server: fake };
}

const lastNote = (page) => page.locator('#last-note');
const queueText = (page) => page.locator('#queue').innerText();

async function typeNote(where, text) {
  await where.getByRole('button', { name: /Note|Edit note/ }).first().click();
  await where.locator('textarea').fill(text);
  await where.getByRole('button', { name: 'Save note' }).click();
}

async function notesWaitForTheirPhotoAndSurviveAReload(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, permissions: ['microphone'] });
  let { page, server } = await open(context);
  server.online = false;
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Waiting to upload'));
  const id = await page.evaluate(() => lastPhotoId);
  assert.match(id, /^web_\d+_[a-z0-9]+$/);

  // Typed, beside the camera button.
  await typeNote(lastNote(page), 'big roof right of the gully');
  await page.waitForFunction(() => document.getElementById('last-note').innerText.includes('Note waiting to upload'));
  assert.match(await lastNote(page).innerText(), /big roof right of the gully/);

  // Spoken: tap to record, tap to stop.
  await lastNote(page).getByRole('button', { name: '🎙 Voice' }).click();
  await page.waitForFunction(() => document.querySelector('#last-note .recording'));
  await page.waitForTimeout(1200);
  assert.match(await lastNote(page).innerText(), /■ Stop 0:\d\d/);
  await lastNote(page).locator('.recording').click();
  await lastNote(page).getByRole('button', { name: /^▶ 0:\d\d$/ }).waitFor();
  assert.equal(server.calls.length, 0, 'nothing sent while the photo waits');

  // The next photo isn't held up: the camera button still works and the note stays with the first.
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction((first) => lastPhotoId && lastPhotoId !== first, id);
  // The queue redraws for the new photo; wait for that before reading it.
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('big roof right of the gully'));
  const second = await page.evaluate(() => lastPhotoId);

  // Kept on the phone: a reload still shows the note under the first photo.
  await page.close();
  ({ page, server } = await open(context, { online: false }));
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('big roof right of the gully'));
  assert.match(await queueText(page), /▶ 0:\d\d/);
  // A redraw (a retry tick, signal coming back) never leaves the list empty
  // while it reads the queue, and two at once don't double the rows.
  const during = await page.evaluate(() => { render(); render(); return document.getElementById('queue').innerText; });
  assert.match(during, /big roof right of the gully/);
  await page.evaluate(() => Promise.all([render(), render()]));
  assert.equal(await page.locator('#queue > li').count(), 2, 'two photos, two rows');

  // Signal back: photos go first, then the note and the clip, for the right photo.
  server.online = true;
  await page.getByRole('button', { name: 'Try now' }).click();
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('✓ Note saved'));
  assert.deepEqual(server.posts, [id, second]);
  const note = server.calls.find((c) => c.what === 'note');
  assert.deepEqual([note.id, note.method, note.note], [id, 'PUT', 'big roof right of the gully']);
  const voice = server.calls.find((c) => c.what === 'voice');
  assert.equal(voice.id, id);
  assert.equal(voice.method, 'PUT');
  assert.match(voice.type, /^audio\/(webm|ogg|mp4)/);
  assert.ok(voice.bytes > 100, `${voice.bytes} bytes`);
  const ms = Number(new URLSearchParams(voice.query).get('ms'));
  assert.ok(ms >= 1000 && ms < 60000, `${ms} ms`);
  assert.equal(server.calls.length, 2, JSON.stringify(server.calls));
  assert.equal(await page.evaluate(() => notesDb.all().then((a) => a.length)), 0, 'nothing left waiting');

  // A saved photo's note is sent straight away; deleting its clip too.
  const row = page.locator('#queue li').first(); // the first photo, saved
  await typeNote(row, 'roof, left of the gully');
  await row.getByRole('button', { name: 'Delete clip' }).click();
  for (let i = 0; i < 100 && server.calls.length < 4; i++) await page.waitForTimeout(100);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('✓ Note saved')
    && !document.getElementById('queue').innerText.includes('waiting'));
  assert.doesNotMatch(await row.innerText(), /▶/, 'the clip is gone');
  const after = server.calls.slice(2).map((c) => `${c.method} ${c.what} ${c.note ?? ''}`.trim());
  assert.deepEqual(after, ['PUT note roof, left of the gully', 'DELETE voice']);
  await context.close();
}

async function refusedNoteSaysSoAndRemovingAPhotoDropsItsNote(browser) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const { page, server } = await open(context);
  server.online = false;
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => lastPhotoId);
  await typeNote(lastNote(page), 'test shot');
  await page.locator('#queue li').getByRole('button', { name: 'Remove' }).click();
  await page.waitForFunction(() => !document.getElementById('queue').innerText.includes('Waiting'));
  assert.equal(await page.evaluate(() => notesDb.all().then((a) => a.length)), 0, 'its note went with it');
  assert.equal(await lastNote(page).isHidden(), true);

  server.online = true;
  server.refuseNotes = true;
  await page.setInputFiles('#camera', PHOTO);
  await page.waitForFunction(() => document.getElementById('queue').innerText.includes('Saved'));
  await typeNote(lastNote(page), 'the arete');
  await page.waitForFunction(() => document.getElementById('last-note').innerText.includes('Note not saved'));
  assert.match(await lastNote(page).innerText(), /Note not saved: no photo web_/);
  // The photo itself saved; only the note is refused.
  assert.equal(server.posts.length, 1);
  await context.close();
}

(async () => {
  // A fake microphone (a beep), allowed without asking.
  const browser = await chromium.launch({ args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] });
  try {
    await notesWaitForTheirPhotoAndSurviveAReload(browser);
    await refusedNoteSaysSoAndRemovingAPhotoDropsItsNote(browser);
    console.log('capture_notes: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
