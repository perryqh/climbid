// The service worker: lets the installed app open with no signal.
//
// Network first for everything it handles, so a fix shows up as soon as there
// is signal; after a few seconds without an answer, or with none, the last copy
// kept here is used. Only the paths below are touched: the API, the desk and
// uploads always go straight to the server.
"use strict";

const CACHE = "climbid-shell-v4";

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
  "/web/reference.js",
  "/web/sends.js",
  "/web/share.js",
  "/web/autoshoot.js",
  "/web/capture.js",
  "/web/sensors.js",
  "/manifest.webmanifest",
  "/web/icon-192.png",
  "/web/icon-512.png",
];

// Answers worth keeping for offline use, but only for the signed-in browser
// that fetched them: who is signed in, and the climbs the capture page tags.
const DATA = ["/web/me", "/desk/api/climbs/all"];

// How long to wait for the network before using the kept copy (2 bars is slow).
const WAIT_MS = 4000;

self.addEventListener("install", (e) => {
  e.waitUntil(
    caches.open(CACHE)
      .then((c) => Promise.all(SHELL.map((p) => c.add(p).catch(() => {})))) // one miss must not stop the rest
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (e) => {
  const req = e.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  if (!SHELL.includes(url.pathname) && !DATA.includes(url.pathname)) return;
  e.respondWith(networkFirst(req, url.pathname));
});

async function networkFirst(req, path) {
  const cache = await caches.open(CACHE);
  const key = path; // ignore query strings: one copy per page
  const fresh = fetch(req).then(async (res) => {
    if (res.ok) {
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
