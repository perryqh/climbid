// Browser tests for three Identify extras:
//   - auto-shoot: a live camera view that takes the photo once the phone is
//     steady and the frame looks like rock (autoshoot.js);
//   - share: the photo with its lines and a ClimbID mark as one image, through
//     the Web Share API or a download (share.js);
//   - sends: climbs marked as sent from an answer, listed on /sends with links
//     to Mountain Project (store.js, sends.js).
// The camera is faked with a canvas stream, and the server and Google's script
// with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/identify_extras.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
// https, so the page is a secure context: camera, location and sharing need one.
const ORIGIN = 'https://climbid.test';

const FAKE_GSI = `
window.google = { accounts: { id: {
  initialize(o) { window.__gsi = o; },
  renderButton(el) { const b = document.createElement('button'); b.id = 'fake-google'; el.append(b); },
  disableAutoSelect() {},
} } };`;

const FILES = {
  '/app': ['index.html', 'text/html'],
  '/identify': ['identify.html', 'text/html'],
  '/history': ['history.html', 'text/html'],
  '/sends': ['sends.html', 'text/html'],
  '/web/app.css': ['app.css', 'text/css'],
  '/web/common.js': ['common.js', 'text/javascript'],
  '/web/store.js': ['store.js', 'text/javascript'],
  '/web/reference.js': ['reference.js', 'text/javascript'],
  '/web/sensors.js': ['sensors.js', 'text/javascript'],
  '/web/pretend.js': ['pretend.js', 'text/javascript'],
  '/web/share.js': ['share.js', 'text/javascript'],
  '/web/lines.js': ['lines.js', 'text/javascript'],
  '/web/lines-glue.js': ['lines-glue.js', 'text/javascript'],
  '/web/lines.wasm': ['lines.wasm', 'application/wasm'],
  '/web/autoshoot.js': ['autoshoot.js', 'text/javascript'],
  '/web/phone.js': ['phone.js', 'text/javascript'],
  '/web/photo-check.js': ['photo-check.js', 'text/javascript'],
  '/web/identify.js': ['identify.js', 'text/javascript'],
  '/web/index.js': ['index.js', 'text/javascript'],
  '/web/history.js': ['history.js', 'text/javascript'],
  '/web/sends.js': ['sends.js', 'text/javascript'],
};

const MP_URL = 'https://www.mountainproject.com/route/105123456';
const ANSWER = {
  status: 'match',
  request_id: 'r1',
  area_name: '05: Balanced Rock',
  area_uuid: 'a1',
  climbs: [
    { climb_uuid: 'c1', name: 'Easy Street', grade: '5.6', tier: 'solid', mountain_project_url: MP_URL, line: { points: [[0.2, 0.9], [0.3, 0.1]] } },
    { climb_uuid: 'c2', name: 'Upper Diagonal', grade: '5.8', tier: 'dashed', line: { points: [[0.7, 0.9], [0.6, 0.2]] } },
    { climb_uuid: 'c3', name: 'Somewhere Left', grade: '5.4', tier: 'legend_only', line: null },
  ],
};

/**
 * A fake camera: getUserMedia hands back a canvas stream showing `window.__scene`
 * ('rock', 'sky', 'dark' or 'shaky': rock that moves every frame). Records the
 * tracks it stops in window.__stopped. `camera`: 'ok', 'denied' or 'none'.
 */
function fakeCamera(camera) {
  return `(() => {
    const camera = ${JSON.stringify(camera)};
    window.__scene = 'rock';
    window.__stopped = 0;
    window.__gums = 0;
    if (camera === 'none') { Object.defineProperty(navigator, 'mediaDevices', { value: undefined }); return; }
    const W = 640, H = 480;
    // Rock: warm grey in 8 px blocks of varying brightness (texture at any size).
    function rock(seed, k) {
      const img = new ImageData(W, H);
      let s = seed;
      const rnd = () => ((s = (s * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff);
      const blocks = [];
      for (let i = 0; i < (W / 8) * (H / 8); i++) blocks.push(rnd() * 80 - 40);
      for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
        const v = blocks[(y >> 3) * (W / 8) + (x >> 3)];
        const o = 4 * (y * W + x);
        img.data[o] = (150 + v) * k; img.data[o + 1] = (130 + v) * k; img.data[o + 2] = (110 + v) * k; img.data[o + 3] = 255;
      }
      return img;
    }
    const still = rock(7, 1), dark = rock(7, 0.12);
    const sky = rock(7, 1);
    for (let y = 0; y < H * 0.7; y++) for (let x = 0; x < W; x++) {
      const o = 4 * (y * W + x); sky.data[o] = 110; sky.data[o + 1] = 160; sky.data[o + 2] = 235;
    }
    let tick = 0;
    navigator.mediaDevices.getUserMedia = async (c) => {
      window.__gums++;
      window.__constraints = c;
      if (camera === 'denied') throw new DOMException('no', 'NotAllowedError');
      const canvas = document.createElement('canvas');
      canvas.width = W; canvas.height = H;
      const x = canvas.getContext('2d');
      const draw = () => {
        const sc = window.__scene;
        x.putImageData(sc === 'sky' ? sky : sc === 'dark' ? dark : sc === 'shaky' ? rock(++tick, 1) : still, 0, 0);
      };
      draw();
      const timer = setInterval(draw, 50);
      const stream = canvas.captureStream(20);
      for (const t of stream.getTracks()) {
        const stop = t.stop.bind(t);
        t.stop = () => { window.__stopped++; clearInterval(timer); stop(); };
      }
      return stream;
    };
  })();`;
}

/**
 * The fake server. Records each identify upload and every other request that
 * isn't a GET, so a test can check nothing else left the page.
 */
async function fakeServer(page) {
  const s = { uploads: [], writes: [] };
  await page.route('https://accounts.google.com/**', (route) =>
    route.fulfill({ contentType: 'text/javascript', body: FAKE_GSI }));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const p = new URL(req.url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (req.method() !== 'GET') s.writes.push(`${req.method()} ${p}`);
    if (FILES[p]) {
      const [file, type] = FILES[p];
      return route.fulfill({ contentType: type, body: fs.readFileSync(path.join(APP, file)) });
    }
    if (p === '/sw.js') return route.fulfill({ status: 404, body: '' });
    if (p === '/web/me') return json({ email: 'friend@example.com', role: 'regular', editor: false });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    if (p === '/web/identify' && req.method() === 'POST') {
      s.uploads.push(parseMultipart(req.postDataBuffer(), req.headers()['content-type']));
      return json(ANSWER);
    }
    return route.fulfill({ status: 404, body: 'not faked: ' + p });
  });
  return s;
}

/** The parts of a multipart body: {name: Buffer}. */
function parseMultipart(body, type) {
  const boundary = Buffer.from('--' + /boundary=(.+)$/.exec(type)[1]);
  const parts = {};
  let at = body.indexOf(boundary);
  while (at >= 0) {
    const next = body.indexOf(boundary, at + boundary.length);
    if (next < 0) break;
    const part = body.subarray(at + boundary.length + 2, next - 2);
    const split = part.indexOf('\r\n\r\n');
    const head = part.subarray(0, split).toString();
    parts[/name="([^"]+)"/.exec(head)[1]] = part.subarray(split + 4);
    at = next;
  }
  return parts;
}

/** Width and height from a JPEG's SOF marker. */
function jpegSize(buf) {
  let at = 2;
  while (at < buf.length) {
    const marker = buf.readUInt16BE(at);
    const len = buf.readUInt16BE(at + 2);
    if (marker >= 0xffc0 && marker <= 0xffc3) return { width: buf.readUInt16BE(at + 7), height: buf.readUInt16BE(at + 5) };
    at += 2 + len;
  }
  throw new Error('no SOF');
}

/** A plain mid-grey photo, `w` x `h`, as a file for an input. */
async function greyPhoto(page, w = 1600, h = 1200) {
  const b64 = await page.evaluate(([w, h]) => {
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const x = c.getContext('2d');
    x.fillStyle = '#808080';
    x.fillRect(0, 0, w, h);
    return c.toDataURL('image/jpeg', 0.95).split(',')[1];
  }, [w, h]);
  return { name: 'wall.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(b64, 'base64') };
}

async function open(browser, { camera = 'ok', url = '/identify', share = null } = {}) {
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 },
    // Motion too: Chromium, like an iPhone, asks before handing out the gyro.
    permissions: ['geolocation', 'accelerometer', 'gyroscope'],
    geolocation: { latitude: 43.41, longitude: -89.71, accuracy: 12 },
    acceptDownloads: true,
  });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.addInitScript(fakeCamera(camera));
  if (share) await page.addInitScript(fakeShare(share));
  const s = await fakeServer(page);
  await page.goto(`${ORIGIN}${url}`);
  await page.waitForFunction(() => document.getElementById('who').textContent === 'friend@example.com');
  return { context, page, errors, s };
}

/**
 * The Web Share API, faked: 'files' (takes files; records them in
 * window.__shared), 'abort' (the climber closes the sheet) or 'none'.
 */
function fakeShare(mode) {
  return `(() => {
    const mode = ${JSON.stringify(mode)};
    window.__shared = [];
    if (mode === 'none') {
      Object.defineProperty(navigator, 'canShare', { value: undefined });
      Object.defineProperty(navigator, 'share', { value: undefined });
      return;
    }
    navigator.canShare = (d) => !!(d && d.files && d.files.every((f) => f instanceof File));
    navigator.share = async (d) => {
      if (mode === 'abort') throw new DOMException('closed', 'AbortError');
      window.__shared.push(d);
    };
  })();`;
}

async function waitUploads(s, n, page, ms = 5000) {
  const until = Date.now() + ms;
  while (s.uploads.length < n) {
    if (Date.now() > until) throw new Error(`expected ${n} upload(s), got ${s.uploads.length}`);
    await page.waitForTimeout(25);
  }
}

// ---- Auto-shoot ----

async function framesAreJudgedLikeRock(browser) {
  const { context, page, errors } = await open(browser);
  const out = await page.evaluate(() => {
    const W = autoshoot.SAMPLE_W, H = autoshoot.SAMPLE_H;
    const frame = (fn) => {
      const d = new Uint8ClampedArray(W * H * 4);
      for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
        const [r, g, b] = fn(x, y);
        const o = 4 * (y * W + x);
        d[o] = r; d[o + 1] = g; d[o + 2] = b; d[o + 3] = 255;
      }
      return d;
    };
    const checker = (x, y) => ((x >> 2) + (y >> 2)) % 2;
    const judge = (fn) => {
      const s = autoshoot.frameStats(frame(fn), W, H);
      return { why: autoshoot.verdict(s), s };
    };
    const rock = judge((x, y) => (checker(x, y) ? [160, 140, 120] : [120, 105, 90]));
    const rock2 = judge((x, y) => (checker(x, y) ? [161, 140, 120] : [120, 105, 90]));
    return {
      rock: rock.why,
      texture: rock.s.texture,
      dark: judge((x, y) => (checker(x, y) ? [30, 28, 25] : [20, 18, 15])).why,
      bright: judge((x, y) => (checker(x, y) ? [250, 248, 245] : [235, 232, 230])).why,
      sky: judge((x, y) => (y < H * 0.6 ? [110, 160, 235] : checker(x, y) ? [160, 140, 120] : [120, 105, 90])).why,
      white_sky: judge((x, y) => (y < H * 0.6 ? [250, 250, 252] : checker(x, y) ? [160, 140, 120] : [120, 105, 90])).why,
      trees: judge((x, y) => (x < W * 0.6 ? (checker(x, y) ? [60, 120, 50] : [40, 90, 30]) : checker(x, y) ? [160, 140, 120] : [120, 105, 90])).why,
      some_sky: judge((x, y) => (y < H * 0.2 ? [110, 160, 235] : checker(x, y) ? [160, 140, 120] : [120, 105, 90])).why,
      flat: judge(() => [130, 120, 110]).why,
      still: autoshoot.motion(rock.s.gray, rock2.s.gray),
      moved: autoshoot.motion(rock.s.gray, judge((x, y) => (checker(x + 4, y) ? [160, 140, 120] : [120, 105, 90])).s.gray),
      first: autoshoot.motion(null, rock.s.gray),
      steady: [autoshoot.steady(1, null), autoshoot.steady(1, 5), autoshoot.steady(1, 90), autoshoot.steady(30, null)],
      hold: [autoshoot.hold(0, true, 120), autoshoot.hold(840, true, 120), autoshoot.hold(840, false, 120)],
    };
  });
  assert.equal(out.rock, null, 'textured warm grey is rock');
  assert.ok(out.texture > 2 * 4, `texture ${out.texture}`);
  assert.equal(out.dark, 'dark');
  assert.equal(out.bright, 'bright');
  assert.equal(out.sky, 'more_rock', 'mostly blue sky');
  assert.equal(out.white_sky, 'more_rock', 'mostly overcast sky');
  assert.equal(out.trees, 'more_rock', 'mostly trees');
  assert.equal(out.some_sky, null, 'a strip of sky over the wall is fine');
  assert.equal(out.flat, 'flat');
  assert.ok(out.still < 1, `still ${out.still}`);
  assert.ok(out.moved > 7, `moved ${out.moved}`);
  assert.equal(out.first, Infinity, 'no earlier frame: not steady yet');
  assert.deepEqual(out.steady, [true, true, false, false]);
  assert.deepEqual(out.hold, [120, 960, 0]);
  assert.deepEqual(errors, []);
  await context.close();
}

async function autoShootTakesThePhotoOnceSteadyOnRock(browser) {
  for (const url of ['/identify', '/app']) {
    const { context, page, errors, s } = await open(browser, { url });
    await page.waitForSelector('#autoshoot:not([hidden])');
    await page.waitForFunction(() => /±12 m/.test(document.getElementById('fix').textContent));
    const t0 = Date.now();
    await page.click('#autoshoot');
    await page.waitForSelector('#viewfinder:not([hidden])');
    const c = await page.evaluate(() => window.__constraints);
    assert.deepEqual(c.video.facingMode, { ideal: 'environment' }, 'the back camera');
    assert.equal(c.audio, false);
    await waitUploads(s, 1, page);
    const took = Date.now() - t0;
    assert.ok(took >= 900, `waited for a steady hold first (${took} ms)`);
    // The viewfinder closes and the camera turns off once the photo is taken.
    await page.waitForSelector('#viewfinder', { state: 'hidden' });
    assert.equal(await page.evaluate(() => window.__stopped), 1);
    assert.equal(await page.evaluate(() => document.body.classList.contains('vf-open')), false);
    // It goes like a camera photo: the phone's location, and the camera's frame.
    const up = s.uploads[0];
    assert.equal(up.lat.toString(), '43.41');
    assert.equal(up.lng.toString(), '-89.71');
    assert.equal(up.accuracy_m.toString(), '12');
    assert.deepEqual(jpegSize(up.photo), { width: 640, height: 480 });
    await page.waitForSelector('#result:not([hidden])');
    assert.match(await page.textContent('#status'), /Balanced Rock\s*3 climbs/);
    assert.deepEqual(errors, []);
    await context.close();
  }
}

async function autoShootWaitsForRockAndStillness(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.evaluate(() => { window.__scene = 'sky'; });
  await page.click('#autoshoot');
  await page.waitForFunction(() => document.getElementById('viewfinder').dataset.state === 'more_rock');
  assert.match(await page.textContent('.vf-say'), /Fill the frame with rock/);
  await page.evaluate(() => { window.__scene = 'dark'; });
  await page.waitForFunction(() => document.getElementById('viewfinder').dataset.state === 'dark');
  assert.match(await page.textContent('.vf-say'), /Too dark/);
  await page.evaluate(() => { window.__scene = 'shaky'; });
  await page.waitForFunction(() => document.getElementById('viewfinder').dataset.state === 'shaky');
  assert.match(await page.textContent('.vf-say'), /Hold steady/);
  // Rock and a still picture, but the gyro says the phone is turning.
  await page.evaluate(() => {
    window.__scene = 'rock';
    window.__spin = setInterval(() => window.dispatchEvent(new DeviceMotionEvent('devicemotion', {
      rotationRate: { alpha: 60, beta: 10, gamma: 0 }, interval: 16,
    })), 50);
  });
  await page.waitForTimeout(1600);
  assert.equal(s.uploads.length, 0, 'nothing sent while it was sky, dark, shaking or turning');
  assert.equal(await page.evaluate(() => document.getElementById('viewfinder').dataset.state), 'shaky');
  // Held still: the gyro calms down and it shoots.
  await page.evaluate(() => {
    clearInterval(window.__spin);
    window.__spin = setInterval(() => window.dispatchEvent(new DeviceMotionEvent('devicemotion', {
      rotationRate: { alpha: 1, beta: 0.5, gamma: 0 }, interval: 16,
    })), 50);
  });
  await waitUploads(s, 1, page);
  await page.evaluate(() => clearInterval(window.__spin));
  assert.deepEqual(errors, []);
  await context.close();
}

async function shutterShootsNowAndCancelSendsNothing(browser) {
  const { context, page, errors, s } = await open(browser);
  await page.evaluate(() => { window.__scene = 'sky'; });
  await page.click('#autoshoot');
  await page.waitForSelector('#viewfinder:not([hidden])');
  await page.click('.vf-cancel');
  await page.waitForSelector('#viewfinder', { state: 'hidden' });
  assert.equal(await page.evaluate(() => window.__stopped), 1, 'cancel turns the camera off');
  await page.waitForTimeout(400);
  assert.equal(s.uploads.length, 0);
  // Opened again, the shutter takes it at once, sky or not: the climber decides.
  await page.click('#autoshoot');
  await page.waitForFunction(() => document.getElementById('viewfinder').dataset.state === 'more_rock');
  await page.click('.vf-shutter');
  await waitUploads(s, 1, page, 2000);
  assert.equal(await page.evaluate(() => window.__stopped), 2);
  // Leaving the page (switching apps) turns the camera off too.
  await page.click('#autoshoot');
  await page.waitForSelector('#viewfinder:not([hidden])');
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { value: true, configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await page.waitForSelector('#viewfinder', { state: 'hidden' });
  assert.equal(await page.evaluate(() => window.__stopped), 3);
  assert.deepEqual(errors, []);
  await context.close();
}

async function noCameraMeansNoButtonAndDeniedSaysWhy(browser) {
  {
    const { context, page, errors } = await open(browser, { camera: 'none' });
    await page.waitForTimeout(200);
    assert.equal(await page.isHidden('#autoshoot'), true, 'no live camera: only Take a photo');
    assert.equal(await page.isVisible('label[for=camera]'), true);
    assert.deepEqual(errors, []);
    await context.close();
  }
  {
    const { context, page, errors, s } = await open(browser, { camera: 'denied' });
    await page.click('#autoshoot');
    await page.waitForFunction(() => /Camera access is off/.test(document.getElementById('status').textContent));
    assert.equal(await page.isHidden('#viewfinder'), true);
    assert.equal(s.uploads.length, 0);
    assert.deepEqual(errors, []);
    await context.close();
  }
}

// ---- Share ----

async function identifyWithPhoto(page, s) {
  await page.setInputFiles('#camera', await greyPhoto(page));
  await waitUploads(s, 1, page);
  await page.waitForSelector('#result:not([hidden])');
  await page.waitForSelector('.share-open');
}

/** The pixels of `window.__shared[0]`'s file, sampled where the test asks. */
async function sharedImage(page, file) {
  return page.evaluate(async (file) => {
    const f = file ? await fetch(file).then((r) => r.blob()) : window.__shared[0].files[0];
    const bmp = await createImageBitmap(f);
    const c = document.createElement('canvas');
    c.width = bmp.width; c.height = bmp.height;
    const x = c.getContext('2d');
    x.drawImage(bmp, 0, 0);
    const px = (fx, fy) => Array.from(x.getImageData(Math.round(fx), Math.round(fy), 1, 1).data.slice(0, 3));
    return {
      name: f.name, type: f.type, width: bmp.width, height: bmp.height,
      // On the first climb's line, halfway up; on the second, the dashed one.
      line1: px(0.25 * 1600, 0.5 * 1200),
      // Plain photo, away from any line.
      photo: px(0.45 * 1600, 0.5 * 1200),
      // The legend band under the photo, left edge.
      band: px(4, 1200 + 4),
    };
  }, file);
}

const close = (a, b, tol = 40) => a.every((v, i) => Math.abs(v - b[i]) <= tol);

async function shareSendsTheImageWithLinesAndMark(browser) {
  const { context, page, errors, s } = await open(browser, { share: 'files' });
  await identifyWithPhoto(page, s);
  await page.click('.share-open');
  await page.waitForFunction(() => window.__shared.length === 1);
  const d = await page.evaluate(() => ({ title: window.__shared[0].title, text: window.__shared[0].text, n: window.__shared[0].files.length }));
  assert.equal(d.n, 1);
  assert.equal(d.title, 'ClimbID');
  assert.equal(d.text, '05: Balanced Rock: Easy Street (5.6), Upper Diagonal (5.8), Somewhere Left (5.4). Identified with ClimbID, climbid.app');
  const img = await sharedImage(page);
  assert.equal(img.name, 'climbid-balanced-rock.jpg');
  assert.equal(img.type, 'image/jpeg');
  assert.equal(img.width, 1600, 'as wide as the photo');
  assert.ok(img.height > 1200 + 100, `a legend band under the photo (${img.height})`);
  assert.ok(close(img.line1, [0xf9, 0x73, 0x16], 60), `the first line is orange: ${img.line1}`);
  assert.ok(close(img.photo, [128, 128, 128], 12), `the photo itself: ${img.photo}`);
  assert.ok(close(img.band, [0x24, 0x38, 0x2e], 16), `the legend band is pine: ${img.band}`);
  // Drawn on the phone: the only thing sent was the identify photo.
  assert.deepEqual(s.writes, ['POST /web/identify']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function shareFallsBackToADownload(browser) {
  const { context, page, errors, s } = await open(browser, { share: 'none' });
  await identifyWithPhoto(page, s);
  const [dl] = await Promise.all([page.waitForEvent('download'), page.click('.share-open')]);
  assert.equal(dl.suggestedFilename(), 'climbid-balanced-rock.jpg');
  const buf = fs.readFileSync(await dl.path());
  assert.deepEqual([buf[0], buf[1]], [0xff, 0xd8], 'a JPEG');
  assert.equal(jpegSize(buf).width, 1600);
  assert.match(await page.textContent('.share-status'), /Saved the image/);
  assert.deepEqual(s.writes, ['POST /web/identify']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function closingTheShareSheetDoesNothingMore(browser) {
  const { context, page, errors, s } = await open(browser, { share: 'abort' });
  await identifyWithPhoto(page, s);
  let downloads = 0;
  page.on('download', () => downloads++);
  await page.click('.share-open');
  await page.waitForTimeout(500);
  assert.equal(downloads, 0, 'no download after the climber closes the sheet');
  assert.equal(await page.textContent('.share-status'), '');
  assert.deepEqual(errors, []);
  await context.close();
}

async function noShareButtonWithoutClimbs(browser) {
  const { context, page, errors, s } = await open(browser, { share: 'files' });
  await page.route(`${ORIGIN}/web/identify`, (route) => route.fulfill({
    contentType: 'application/json',
    body: JSON.stringify({ status: 'no_match', request_id: 'r2', climbs: [] }),
  }));
  await page.setInputFiles('#camera', await greyPhoto(page, 400, 300));
  await page.waitForFunction(() => /No match/.test(document.getElementById('status').textContent));
  assert.equal(await page.locator('.share-open').count(), 0);
  assert.equal(await page.locator('.sent-toggle').count(), 0);
  assert.deepEqual(errors, []);
  void s;
  await context.close();
}

async function historyCanShareToo(browser) {
  const { context, page, errors, s } = await open(browser, { share: 'files' });
  await identifyWithPhoto(page, s);
  const id = await page.evaluate(async () => (await store.all('history'))[0].id);
  await page.goto(`${ORIGIN}/history#${encodeURIComponent(id)}`);
  await page.waitForSelector('#detail:not([hidden]) .share-open');
  await page.click('.share-open');
  await page.waitForFunction(() => window.__shared.length === 1);
  const img = await sharedImage(page);
  assert.equal(img.width, 1600);
  assert.ok(close(img.line1, [0xf9, 0x73, 0x16], 60), `${img.line1}`);
  assert.deepEqual(errors, []);
  await context.close();
}

// ---- Sends ----

async function sendsAreMarkedListedAndRemoved(browser) {
  const { context, page, errors, s } = await open(browser);
  await identifyWithPhoto(page, s);
  await page.waitForSelector('#climbs .sent-toggle');
  const toggles = page.locator('#climbs .sent-toggle');
  assert.equal(await toggles.count(), 3, 'one per climb, line or not');
  assert.equal(await toggles.nth(0).getAttribute('aria-pressed'), 'false');
  await toggles.nth(0).click();
  await page.waitForFunction(() => document.querySelector('#climbs .sent-toggle').getAttribute('aria-pressed') === 'true');
  assert.equal(await toggles.nth(0).textContent(), 'Sent ✓');
  // Tapping the toggle doesn't also select the line.
  assert.equal(await page.locator('#climbs li.selected').count(), 0);
  await toggles.nth(1).click();
  await page.waitForFunction(() => document.querySelectorAll('#climbs .sent-toggle[aria-pressed=true]').length === 2);

  await page.goto(`${ORIGIN}/sends`);
  await page.waitForSelector('#sends li');
  assert.equal(await page.textContent('#count'), '2 climbs sent.');
  const rows = await page.$$eval('#sends li', (lis) => lis.map((li) => ({
    title: li.querySelector('strong').textContent,
    sub: li.querySelector('span.muted').textContent,
    href: li.querySelector('a.mp-badge').href,
    link: li.querySelector('a.mp-badge').textContent,
    label: li.querySelector('a.mp-badge').getAttribute('aria-label'),
  })));
  // Newest first. A climb with a Mountain Project page links to it; one without searches.
  assert.equal(rows[0].title, 'Upper Diagonal 5.8');
  assert.equal(rows[0].href, 'https://www.mountainproject.com/search?q=Upper%20Diagonal%20Balanced%20Rock');
  assert.equal(rows[1].title, 'Easy Street 5.6');
  assert.equal(rows[1].href, MP_URL);
  // The same "MP" badge as Field Mode, labelled for screen readers.
  assert.equal(rows[1].link, 'MP');
  assert.equal(rows[1].label, 'Easy Street on Mountain Project');
  assert.equal(rows[0].label, 'Search Mountain Project for Upper Diagonal');
  assert.match(rows[1].sub, /^05: Balanced Rock · sent \d/);

  // Still there after a reload, and the history shows them as sent.
  await page.reload();
  await page.waitForSelector('#sends li');
  assert.equal(await page.locator('#sends li').count(), 2);
  await page.getByRole('button', { name: 'Remove Upper Diagonal from sends' }).click();
  await page.waitForFunction(() => document.querySelectorAll('#sends li').length === 1);
  assert.equal(await page.textContent('#count'), '1 climb sent.');

  const id = await page.evaluate(async () => (await store.all('history'))[0].id);
  await page.goto(`${ORIGIN}/history#${encodeURIComponent(id)}`);
  await page.waitForSelector('#detail:not([hidden]) .sent-toggle');
  const pressed = await page.$$eval('#climbs .sent-toggle', (bs) => bs.map((b) => b.getAttribute('aria-pressed')));
  assert.deepEqual(pressed, ['true', 'false', 'false']);
  // Unmarking from an answer takes it off the list.
  await page.locator('#climbs .sent-toggle').nth(0).click();
  await page.waitForFunction(() => document.querySelector('#climbs .sent-toggle').getAttribute('aria-pressed') === 'false');
  await page.goto(`${ORIGIN}/sends`);
  await page.waitForSelector('#empty:not([hidden])');
  assert.equal(await page.isHidden('#count'), true);
  // The list never left the phone.
  assert.deepEqual(s.writes, ['POST /web/identify']);
  assert.deepEqual(errors, []);
  await context.close();
}

async function aHistoryFromBeforeSendsStillOpens(browser) {
  // A phone that last ran the version-2 database (waiting + history) upgrades
  // to version 3 without losing its history.
  const { context, page, errors } = await open(browser, { url: '/sends' });
  // The page opens its database after it shows who is signed in; let that land
  // first, or there's nothing yet to close (a race CI's slower runners lose).
  await page.waitForFunction(() => store.db !== null);
  await page.evaluate(async () => {
    store.db.close();
    store.db = null;
    await new Promise((ok, fail) => { const r = indexedDB.deleteDatabase('climbid-identify'); r.onsuccess = ok; r.onerror = fail; });
    await new Promise((ok, fail) => {
      const r = indexedDB.open('climbid-identify', 2);
      r.onupgradeneeded = () => {
        r.result.createObjectStore('waiting', { keyPath: 'id' });
        r.result.createObjectStore('history', { keyPath: 'id' }).put({ id: 'old', at: 1, resp: { status: 'no_match', climbs: [] } });
      };
      r.onsuccess = () => { r.result.close(); ok(); };
      r.onerror = fail;
    });
  });
  await page.reload();
  await page.waitForSelector('#empty:not([hidden])');
  const kept = await page.evaluate(async () => ({ v: store.db.version, history: (await store.all('history')).map((e) => e.id), sends: (await store.all('sends')).length }));
  assert.deepEqual(kept, { v: 3, history: ['old'], sends: 0 });
  assert.deepEqual(errors, []);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const t of [
      framesAreJudgedLikeRock,
      autoShootTakesThePhotoOnceSteadyOnRock,
      autoShootWaitsForRockAndStillness,
      shutterShootsNowAndCancelSendsNothing,
      noCameraMeansNoButtonAndDeniedSaysWhy,
      shareSendsTheImageWithLinesAndMark,
      shareFallsBackToADownload,
      closingTheShareSheetDoesNothingMore,
      noShareButtonWithoutClimbs,
      historyCanShareToo,
      sendsAreMarkedListedAndRemoved,
      aHistoryFromBeforeSendsStillOpens,
    ]) {
      await t(browser);
      console.log(`ok - ${t.name}`);
    }
  } finally {
    await browser.close();
  }
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
