// TEMPORARY diagnostic: can this engine keep a Blob in IndexedDB, in an
// ephemeral context and in a persistent one?
'use strict';
const os = require('node:os');
const fs = require('node:fs');
const path = require('node:path');
const playwright = require('playwright');
const NAME = process.env.CLIMBID_BROWSER || 'chromium';

async function probe(context, label) {
  await context.route('https://climbid.test/**', (r) => r.fulfill({ contentType: 'text/html', body: '<!doctype html><title>p</title>' }));
  const page = await context.newPage();
  await page.goto('https://climbid.test/p');
  const out = await page.evaluate(async () => {
    const db = await new Promise((ok, fail) => {
      const r = indexedDB.open('probe', 1);
      r.onupgradeneeded = () => r.result.createObjectStore('s', { keyPath: 'id' });
      r.onsuccess = () => ok(r.result);
      r.onerror = () => fail(r.error);
    });
    const put = (v) => new Promise((ok) => {
      try {
        const t = db.transaction('s', 'readwrite');
        t.objectStore('s').put(v);
        t.oncomplete = () => ok('ok');
        t.onerror = () => ok('error: ' + (t.error && t.error.message));
        t.onabort = () => ok('abort: ' + (t.error && t.error.message));
      } catch (e) { ok('throw: ' + e.message); }
    });
    return {
      buffer: await put({ id: 1, v: new Uint8Array([1, 2, 3]).buffer }),
      blob: await put({ id: 2, v: new Blob(['abc']) }),
      file: await put({ id: 3, v: new File(['abc'], 'a.jpg', { type: 'image/jpeg' }) }),
    };
  });
  console.log(`${NAME} ${label}: ${JSON.stringify(out)}`);
}

(async () => {
  const b = await playwright[NAME].launch();
  const c = await b.newContext({ ignoreHTTPSErrors: true });
  await probe(c, 'ephemeral');
  await b.close();
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'probe-'));
  const pc = await playwright[NAME].launchPersistentContext(dir, { ignoreHTTPSErrors: true });
  await probe(pc, 'persistent');
  await pc.close();
})().catch((e) => { console.error(e); process.exit(1); });
