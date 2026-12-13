// The service worker: lets the installed app open with no signal.
//
// Network first for everything it handles, so a fix shows up as soon as there
// is signal; after a few seconds without an answer, or with none, the last copy
// kept here is used. Only the paths below are touched: the API, the desk and
// uploads always go straight to the server.
"use strict";

const CACHE = "climbid-shell-v20";

// Pages and the files they load, fetched when the worker installs.
const SHELL = [
  "/app",
  "/identify",
  "/history",
  "/sends",
  "/capture",
  "/web/app.css",
  "/web/common.js",
  "/web/index.js",
  "/web/identify.js",
  "/web/history.js",
  "/web/store.js",
  "/web/lines.js",
  "/web/lines-glue.js",
  "/web/lines.wasm",
  "/web/reference.js",
  "/web/sends.js",
  "/web/share.js",
  "/web/autoshoot.js",
  "/web/phone.js",
  "/web/offline.js",
  "/web/photo-check.js",
  "/web/capture.js",
  "/web/sensors.js",
  "/web/pretend.js",
  "/web/extract-worker.js",
  "/manifest.webmanifest",
  "/web/icon-192.png",
  "/web/icon-512.png",
];

// The page for adding or fixing lines after Identify, and its files: served
// only to someone signed in (signed out, the page redirects to sign-in), so
// they're fetched at install without following redirects and kept only when
// they come back whole. Opened with no signal, the page still lets a climber
// draw on the photo Identify kept.
const SIGNED_IN = [
  "/suggest/",
  "/suggest/desk/state.js",
  "/suggest/desk/server.js",
  "/suggest/desk/carry.js",
  "/suggest/desk/save.js",
  "/suggest/desk/edit.js",
  "/suggest/desk/pointer.js",
  "/suggest/desk/walk.js",
  "/suggest/desk/pieces.js",
  "/suggest/desk/draw.js",
  "/suggest/desk/list.js",
  "/suggest/desk/walls.js",
  "/suggest/desk/faces.js",
  "/suggest/desk/checks.js",
  "/suggest/desk/main.js",
  "/suggest/desk.css",
];

// Answers worth keeping for offline use, but only for the signed-in browser
// that fetched them: who is signed in, the climb list the capture and suggest
// pages search, and coverage (what's left to draw on the walls near you).
const DATA = ["/web/me", "/desk/api/climbs/all", "/suggest/api/climbs/all", "/web/coverage"];

// The extraction module (/web/extract/<version>/...), kept in a cache of its own
// named for its version: about 17 MB, so it's fetched once, used from here
// after that, and only replaced when a new version is asked for. The server
// sends it with a new URL whenever it changes, so a kept copy is never stale.
const EXTRACT_PREFIX = "/web/extract/";
const EXTRACT_CACHE = "climbid-extract-";

// How long to wait for the network before using the kept copy (2 bars is slow).
const WAIT_MS = 4000;

self.addEventListener("install", (e) => {
  e.waitUntil(
    caches.open(CACHE)
      .then((c) => Promise.all([
        ...SHELL.map((p) => c.add(p).catch(() => {})), // one miss must not stop the rest
        ...SIGNED_IN.map((p) => keepSignedIn(c, p)),
      ]))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys()
      // The module's cache stays: a new shell doesn't mean a new module.
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE && !k.startsWith(EXTRACT_CACHE)).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (e) => {
  const req = e.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname.startsWith(EXTRACT_PREFIX)) {
    e.respondWith(extractFile(req, url.pathname));
    return;
  }
  if (!SHELL.includes(url.pathname) && !SIGNED_IN.includes(url.pathname) && !DATA.includes(url.pathname)) return;
  e.respondWith(networkFirst(req, url.pathname));
});

/** Keeps `path` if it comes back whole: a redirect (signed out) isn't kept. */
async function keepSignedIn(cache, path) {
  try {
    const res = await fetch(path, { credentials: "same-origin", redirect: "manual" });
    if (res.ok && !res.redirected) await cache.put(path, res);
  } catch (_) { /* no signal: kept on the next visit instead */ }
}

async function networkFirst(req, path) {
  const cache = await caches.open(CACHE);
  const key = path; // ignore query strings: one copy per page
  const fresh = fetch(req).then(async (res) => {
    // A redirect followed to another page is never kept as this one.
    if (res.ok && !res.redirected) {
      await cache.put(key, res.clone());
    } else if (res.status === 401 || res.status === 403) {
      await cache.delete(key); // signed out: don't pretend otherwise later
    }
    return res;
  });
  const kept = await cache.match(key);
  if (!kept) return fresh;
  const timeout = new Promise((ok) => setTimeout(() => ok(null), WAIT_MS));
  // A server error is no better than no signal: use the kept copy then too.
  const usable = fresh.then((res) => (res.status >= 500 ? null : res), () => null);
  const first = await Promise.race([usable, timeout]);
  if (first) return first;
  fresh.catch(() => {}); // still updates the copy if it lands later
  return kept;
}

/**
 * Cache first for the module's files, since a version never changes. Once a
 * version is kept, older versions' caches go.
 */
async function extractFile(req, path) {
  const version = path.slice(EXTRACT_PREFIX.length).split("/")[0];
  const name = EXTRACT_CACHE + version;
  const cache = await caches.open(name);
  const kept = await cache.match(path);
  if (kept) return kept;
  const res = await fetch(req);
  if (res.ok) {
    await cache.put(path, res.clone());
    const old = (await caches.keys()).filter((k) => k.startsWith(EXTRACT_CACHE) && k !== name);
    await Promise.all(old.map((k) => caches.delete(k)));
  }
  return res;
}

// ---- Capture photos, uploaded in the background ----
// (Everything above this line handles GETs only; the server's tests check it.)
//
// The capture page keeps photos waiting for signal in IndexedDB and, where the
// browser has Background Sync (Chrome on Android), asks for a "sync". The
// browser then wakes this worker when there's signal, even after the page is
// closed, and tries again a few times with growing gaps if an upload fails.
// The page uploads too while it's open; the server takes the same photo id
// twice safely, so the two never clash. Photos are only read from IndexedDB
// and sent: nothing is cached.

const CAPTURE_SYNC = "climbid-capture";
const CAPTURE_POST = "/web/captures";
// Same deadline as the page: a base, plus the photo's size at 25 KB/s.
const UPLOAD_BASE_MS = 30000;
const UPLOAD_BYTES_PER_MS = 25;

self.addEventListener("sync", (e) => {
  if (e.tag === CAPTURE_SYNC) e.waitUntil(uploadCaptures());
});

function openCaptureQueue() {
  return new Promise((ok, fail) => {
    const r = indexedDB.open("climbid-capture", 1);
    r.onupgradeneeded = () => r.result.createObjectStore("queue", { keyPath: "id" });
    r.onsuccess = () => ok(r.result);
    r.onerror = () => fail(r.error);
  });
}

function queueTx(db, mode, fn) {
  return new Promise((ok, fail) => {
    const t = db.transaction("queue", mode);
    const r = fn(t.objectStore("queue"));
    t.oncomplete = () => ok(r && r.result);
    t.onerror = () => fail(t.error);
  });
}

/** The same form the capture page sends (capture.js form()). */
function captureForm(item) {
  const f = new FormData();
  for (const k of ["client_id", "captured_at_millis", "lat", "lng", "accuracy_m", "fix_age_ms", "heading_deg", "pitch_deg", "roll_deg", "shot_type", "pretend", "face_key", "face_name"]) {
    if (item[k] != null) f.append(k, String(item[k]));
  }
  f.append("targets", JSON.stringify(item.targets));
  f.append("photo", item.blob, `${item.id}.jpg`);
  return f;
}

async function tellPages(msg) {
  for (const c of await self.clients.matchAll({ type: "window" })) c.postMessage(msg);
}

/**
 * Sends every waiting photo, oldest first. Rejects when one has to wait (no
 * signal, a stall, signed out, the server busy or full), so the browser tries
 * the sync again later.
 */
async function uploadCaptures() {
  const db = await openCaptureQueue();
  try {
    for (;;) {
      const items = await queueTx(db, "readonly", (s) => s.getAll());
      const item = items.filter((i) => !i.error).sort((a, b) => a.captured_at_millis - b.captured_at_millis)[0];
      if (!item) return;
      const ctl = new AbortController();
      const timer = setTimeout(() => ctl.abort(), UPLOAD_BASE_MS + Math.ceil((item.blob ? item.blob.size : 0) / UPLOAD_BYTES_PER_MS));
      let res;
      try {
        res = await fetch(CAPTURE_POST, { method: "POST", body: captureForm(item), credentials: "same-origin", signal: ctl.signal });
      } finally {
        clearTimeout(timer);
      }
      let body = null;
      try { body = await res.json(); } catch (_) { /* empty body */ }
      if (res.ok) {
        await queueTx(db, "readwrite", (s) => s.delete(item.id));
        await tellPages({ capture: "saved", id: item.id, saved: body && body.id });
        continue;
      }
      // Refused for good (bad photo, not your crag...): keep it, marked, as the page does.
      if (res.status >= 400 && res.status < 500 && ![401, 408, 429].includes(res.status)) {
        item.error = body && body.error ? body.error.message : `HTTP ${res.status}`;
        await queueTx(db, "readwrite", (s) => s.put(item));
        await tellPages({ capture: "refused", id: item.id });
        continue;
      }
      throw new Error(`capture upload: HTTP ${res.status}`);
    }
  } finally {
    db.close();
  }
}
