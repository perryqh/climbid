// Browser test for dark mode: every page follows the phone's light/dark setting.
// The landing page (which was light only) turns dark with readable text, its How
// it works phone shows the app dark too, and every page tells the browser a
// matching bar colour for each mode. The app pages were already dark-aware;
// their home page is checked here so a change to app.css can't drop it. Files
// are served from disk with Playwright routes, so this needs only crates/server/web.
//
//   node crates/server/web/tests/dark_mode.cjs
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const APP = path.join(__dirname, '..', 'app');
const ORIGIN = 'http://localhost:47812';
const TYPES = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.webp': 'image/webp', '.png': 'image/png' };

function fileFor(p) {
  if (p === '/') return 'landing.html';
  if (p === '/app') return 'index.html';
  if (p.startsWith('/web/')) return p.slice(5);
  return null;
}

async function open(browser, scheme, url) {
  const ctx = await browser.newContext({ colorScheme: scheme, reducedMotion: 'reduce', viewport: { width: 400, height: 860 } });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route(`${ORIGIN}/**`, (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (p === '/web/me') return json({ email: 'friend@example.com', role: 'regular', editor: false });
    if (p === '/web/config') return json({ google_client_id: 'test-client' });
    const f = fileFor(p);
    if (f && fs.existsSync(path.join(APP, f))) {
      return route.fulfill({ contentType: TYPES[path.extname(f)], body: fs.readFileSync(path.join(APP, f)) });
    }
    return route.fulfill({ status: 404, body: '' });
  });
  await page.goto(ORIGIN + url);
  page.errors = errors;
  return page;
}

// WCAG contrast of an element's text against the colour painted behind it
// (the nearest ancestor with an opaque background).
const CONTRAST = `(sel) => {
  const el = document.querySelector(sel);
  if (!el) return null;
  const rgb = (c) => c.match(/[\\d.]+/g).map(Number);
  const lum = ([r, g, b]) => {
    const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; };
    return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
  };
  let bg = null;
  for (let n = el; n; n = n.parentElement) {
    const c = rgb(getComputedStyle(n).backgroundColor);
    if (c.length < 4 || c[3] === 1) { if (!(c.length === 4 && c[3] === 0)) { bg = c.slice(0, 3); break; } }
  }
  if (!bg) bg = [255, 255, 255];
  const fg = rgb(getComputedStyle(el).color).slice(0, 3);
  const [a, b] = [lum(fg), lum(bg)].sort((x, y) => y - x);
  return { ratio: (a + 0.05) / (b + 0.05), bgLum: lum(bg), fgLum: lum(fg) };
}`;

(async () => {
  const browser = await chromium.launch();
  try {
    // The landing page in each mode: the page, the step cards and the demo phone's
    // screen are light or dark with it, and the words on them stay readable
    // (4.5:1; 3:1 for the small bold terracotta labels, as the light page has had).
    for (const scheme of ['light', 'dark']) {
      const page = await open(browser, scheme, '/');
      await page.waitForSelector('.hero h1');
      const dark = scheme === 'dark';
      for (const [sel, min] of [
        ['body', 4.5], ['.hero h1', 4.5], ['.hero .lede', 4.5], ['.kicker', 3], ['.platform-note', 4.5],
        ['.step h3', 4.5], ['.step p', 4.5], ['.step-num', 3], ['.privacy-note', 4.5],
        ['.d-wall', 4.5], ['.d-row', 4.5], ['footer', 4.5], ['.notify p', 4.5],
      ]) {
        const c = await page.evaluate(`(${CONTRAST})(${JSON.stringify(sel)})`);
        assert.ok(c, `${scheme}: ${sel} is on the page`);
        assert.ok(c.ratio >= min, `${scheme}: ${sel} contrast ${c.ratio.toFixed(2)} < ${min}`);
        if (sel !== '.notify p') {
          // The page and its cards follow the mode (the invite card is pine in both).
          assert.equal(c.bgLum < 0.2, dark, `${scheme}: ${sel} sits on a ${dark ? 'dark' : 'light'} background`);
        }
      }
      // The step icons are drawn in a colour that shows on their tile.
      const icon = await page.evaluate(() => getComputedStyle(document.querySelector('.step-icon svg')).stroke);
      assert.equal(icon, dark ? 'rgb(232, 196, 160)' : 'rgb(36, 56, 46)');
      // The browser draws its own parts (scrollbars, form controls) to match.
      assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).colorScheme), 'light dark');
      assert.deepEqual(page.errors, []);
      await page.context().close();
    }

    // The app's home page is dark in dark mode too.
    for (const scheme of ['light', 'dark']) {
      const page = await open(browser, scheme, '/app');
      await page.waitForSelector('main');
      const c = await page.evaluate(`(${CONTRAST})('main h1, main h2, main p')`);
      assert.ok(c && c.ratio >= 4.5, `${scheme} /app: text contrast ${c && c.ratio}`);
      assert.equal(c.bgLum < 0.2, scheme === 'dark', `${scheme} /app background`);
      await page.context().close();
    }

    // Every page names a browser bar colour for light and for dark, so the phone's
    // status bar doesn't stay cream (or pine) against the other mode.
    for (const f of fs.readdirSync(APP).filter((n) => n.endsWith('.html'))) {
      const html = fs.readFileSync(path.join(APP, f), 'utf8');
      const metas = [...html.matchAll(/<meta name="theme-color"[^>]*>/g)].map((m) => m[0]);
      assert.equal(metas.length, 2, `${f}: one theme-color per mode`);
      assert.ok(metas.some((m) => m.includes('media="(prefers-color-scheme: light)"')), `${f}: light theme-color`);
      assert.ok(metas.some((m) => m.includes('media="(prefers-color-scheme: dark)"')), `${f}: dark theme-color`);
      assert.doesNotMatch(html, /<meta name="color-scheme" content="light">/, `${f}: not pinned to light`);
    }
    console.log('dark_mode: ok');
  } finally {
    await browser.close();
  }
})().catch((e) => { console.error(e); process.exit(1); });
