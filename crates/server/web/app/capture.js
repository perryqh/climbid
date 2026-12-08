"use strict";

// Reference photos keep their full size, up to the server's limit (MAX_PHOTO_BYTES).
const MAX_ORIGINAL = 15 * 1024 * 1024;
const MAX_EDGE = 4096;
const RETRY_MS = 30000;

// ---- This browser's id, part of every capture's id so retries are safe ----

function clientId() {
  const fresh = () => Array.from(crypto.getRandomValues(new Uint8Array(12)), (b) => (b % 36).toString(36)).join("");
  try {
    let id = localStorage.getItem("climbid.clientId");
    if (!/^[a-z0-9]{8,32}$/.test(id || "")) { id = fresh(); localStorage.setItem("climbid.clientId", id); }
    return id;
  } catch (_) {
    return fresh(); // private mode: still unique enough for this page
  }
}

// ---- The queue: IndexedDB, or memory when that's not available ----

const queue = {
  db: null,
  mem: new Map(),
  async open() {
    try {
      this.db = await new Promise((ok, fail) => {
        const r = indexedDB.open("climbid-capture", 1);
        r.onupgradeneeded = () => r.result.createObjectStore("queue", { keyPath: "id" });
        r.onsuccess = () => ok(r.result);
        r.onerror = () => fail(r.error);
      });
    } catch (_) {
      this.db = null;
    }
  },
  tx(mode, fn) {
    return new Promise((ok, fail) => {
      const t = this.db.transaction("queue", mode);
      const r = fn(t.objectStore("queue"));
      t.oncomplete = () => ok(r && r.result);
      t.onerror = () => fail(t.error);
    });
  },
  async put(item) { if (this.db) await this.tx("readwrite", (s) => s.put(item)); else this.mem.set(item.id, item); },
  async remove(id) { if (this.db) await this.tx("readwrite", (s) => s.delete(id)); else this.mem.delete(id); },
  async all() {
    const items = this.db ? await this.tx("readonly", (s) => s.getAll()) : [...this.mem.values()];
    return items.sort((a, b) => a.captured_at_millis - b.captured_at_millis);
  },
};

// ---- Climbs on the wall: kept between photos, like the app's Edit Mode ----

const chosen = new Map(); // uuid -> name

function renderChosen() {
  const box = document.getElementById("chosen");
  box.replaceChildren();
  for (const [uuid, name] of chosen) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chip";
    b.textContent = `${name} ×`;
    b.addEventListener("click", () => { chosen.delete(uuid); renderChosen(); });
    box.append(b);
  }
  renderNear();
}

// Every climb and area, fetched once a visit and kept by the service worker, so
// search and nearby walls work with no signal and don't wait on 2 bars.
let allClimbs = [];
let areas = new Map(); // uuid -> {uuid, name, parent_uuid, lat, lng}
async function loadClimbs() {
  try {
    const all = await climbid.call("/desk/api/climbs/all");
    allClimbs = all.climbs;
    areas = new Map(all.areas.map((a) => [a.uuid, a]));
  } catch (_) {
    allClimbs = [];
  }
  renderNear();
}

// ---- Walls near the phone: tap one to see its climbs, like the app's tag sheet ----

const NEAR_M = 150;
const NEAR_MAX = 6;

function metres(a, b) {
  const r = Math.PI / 180;
  const x = (b.lng - a.lng) * r * Math.cos(((a.lat + b.lat) / 2) * r);
  const y = (b.lat - a.lat) * r;
  return Math.sqrt(x * x + y * y) * 6371000;
}

/** Where an area is: its own point, or its nearest ancestor's. */
function placeOf(uuid) {
  for (let a = areas.get(uuid), n = 0; a && n < 20; a = areas.get(a.parent_uuid), n++) {
    if (a.lat != null && a.lng != null) return a;
  }
  return null;
}

/** The walls (areas holding climbs) closest to `fix`, nearest first. */
function wallsNear(fix) {
  const reach = Math.max(NEAR_M, 2 * fix.accuracy_m);
  const seen = new Map();
  for (const c of allClimbs) {
    if (!c.area_uuid || seen.has(c.area_uuid)) continue;
    const at = placeOf(c.area_uuid);
    if (at) seen.set(c.area_uuid, metres(fix, at));
  }
  return [...seen].filter(([, d]) => d <= reach).sort((a, b) => a[1] - b[1]).slice(0, NEAR_MAX)
    .map(([uuid, d]) => ({ area: areas.get(uuid), d }));
}

function climbsOn(areaUuid) {
  return allClimbs.filter((c) => c.area_uuid === areaUuid).sort((a, b) =>
    (a.left_right_index ?? 1e9) - (b.left_right_index ?? 1e9) || a.name.localeCompare(b.name));
}

let openWall = null;
let nearKey = "";
function renderNear() {
  const box = document.getElementById("near");
  const fix = sensors.fix;
  if (!fix || !allClimbs.length) {
    box.textContent = !allClimbs.length ? "" : "Waiting for a location…";
    nearKey = "";
    return;
  }
  const walls = wallsNear(fix);
  // Redraw only when the list or the open wall changes, not on every GPS tick.
  const key = walls.map((w) => w.area.uuid).join() + "|" + openWall + "|" + [...chosen.keys()].join();
  if (key === nearKey) return;
  nearKey = key;
  box.replaceChildren();
  if (!walls.length) { box.textContent = `No walls within ${Math.round(Math.max(NEAR_M, 2 * fix.accuracy_m))} m. Search below.`; return; }
  for (const { area, d } of walls) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chip" + (openWall === area.uuid ? " open" : "");
    b.textContent = `${area.name} · ${Math.round(d)} m`;
    b.addEventListener("click", () => { openWall = openWall === area.uuid ? null : area.uuid; renderNear(); });
    box.append(b);
  }
  if (!openWall) return;
  const list = document.createElement("ul");
  list.className = "matches";
  for (const c of climbsOn(openWall)) {
    const li = document.createElement("li");
    const on = chosen.has(c.uuid);
    li.textContent = (on ? "✓ " : "") + (c.grade ? `${c.name} · ${c.grade}` : c.name);
    li.addEventListener("click", () => {
      if (on) chosen.delete(c.uuid); else chosen.set(c.uuid, c.name);
      renderChosen();
    });
    list.append(li);
  }
  box.append(list);
}

/** Climbs whose name contains `q`, ignoring case, like the server's search. */
function findClimbs(q) {
  const needle = q.trim().toLowerCase();
  return allClimbs.filter((c) => c.name.toLowerCase().includes(needle));
}

function search(q) {
  const list = document.getElementById("matches");
  list.replaceChildren();
  if (q.trim().length < 2) return;
  const climbs = findClimbs(q);
  if (!climbs.length) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = allClimbs.length ? "No climbs match." : "Climb list not loaded yet. Open this page once with signal.";
    list.append(li);
    return;
  }
  for (const c of climbs.slice(0, 8)) {
    const li = document.createElement("li");
    li.textContent = c.grade ? `${c.name} · ${c.grade}` : c.name;
    li.addEventListener("click", () => {
      chosen.set(c.uuid, c.name);
      renderChosen();
      document.getElementById("search").value = "";
      list.replaceChildren();
    });
    list.append(li);
  }
}

// ---- Taking a photo ----

async function prepare(file) {
  if (file.type === "image/jpeg" && file.size <= MAX_ORIGINAL) return file; // keeps its EXIF
  const bmp = await createImageBitmap(file);
  const scale = Math.min(1, MAX_EDGE / Math.max(bmp.width, bmp.height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.round(bmp.width * scale);
  canvas.height = Math.round(bmp.height * scale);
  canvas.getContext("2d").drawImage(bmp, 0, 0, canvas.width, canvas.height);
  bmp.close();
  return new Promise((ok) => canvas.toBlob(ok, "image/jpeg", 0.92));
}

/** The record the queue keeps and the form the server reads (see capture.rs). */
function record(blob, now) {
  const { fix, heading } = sensors;
  const shot = document.querySelector("input[name=shot]:checked");
  const client_id = clientId();
  return {
    id: `web_${now}_${client_id}`,
    blob,
    client_id,
    captured_at_millis: now,
    lat: fix ? fix.lat : null,
    lng: fix ? fix.lng : null,
    accuracy_m: fix ? fix.accuracy_m : null,
    fix_age_ms: fix ? Math.max(0, now - fix.at) : null,
    heading_deg: heading,
    shot_type: shot ? shot.value : null,
    targets: [...chosen].map(([uuid, name]) => ({ uuid, type: "climb", name })),
    error: null,
  };
}

function form(item) {
  const f = new FormData();
  for (const k of ["client_id", "captured_at_millis", "lat", "lng", "accuracy_m", "fix_age_ms", "heading_deg", "shot_type"]) {
    if (item[k] != null) f.append(k, String(item[k]));
  }
  f.append("targets", JSON.stringify(item.targets));
  f.append("photo", item.blob, `${item.id}.jpg`);
  return f;
}

// ---- Uploading ----

// An upload with no answer for this long is given up and tried again: on 2 bars a
// connection can stall without ever failing, and one stalled photo used to hold
// up the whole queue until the page was reloaded. Generous for a slow link: a
// base, plus the photo's size at 25 KB/s.
const UPLOAD_BASE_MS = 30000;
const UPLOAD_BYTES_PER_MS = 25;

function uploadDeadline(item) {
  return UPLOAD_BASE_MS + Math.ceil((item.blob ? item.blob.size : 0) / UPLOAD_BYTES_PER_MS);
}

/** Sends one photo; rejects with `timedOut` set when it takes too long. */
async function upload(item) {
  const ctl = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => { timedOut = true; ctl.abort(); }, uploadDeadline(item));
  try {
    return await climbid.call("/web/captures", { method: "POST", body: form(item), signal: ctl.signal });
  } catch (e) {
    if (timedOut) { const t = new Error("timed out"); t.timedOut = true; throw t; }
    throw e;
  } finally {
    clearTimeout(timer);
  }
}

/** Why a photo that could not go yet is waiting, in words for the list. */
function waitReason(e) {
  if (e.timedOut) return "the upload stalled on a weak signal";
  if (!e.status) return navigator.onLine === false ? "no signal" : "couldn't reach the server";
  return `the server said: ${e.message}${/^HTTP \d+$/.test(e.message) ? "" : ` (HTTP ${e.status})`}`;
}

function agoText(ms) {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return "just now";
  const m = Math.round(s / 60);
  return m < 60 ? `${m} min ago` : `${Math.floor(m / 60)} h ${m % 60} min ago`;
}

// Where the browser has Background Sync (Chrome on Android), the service worker
// (sw.js) keeps uploading waiting photos after this page is hidden or closed.
const backgroundSync = "serviceWorker" in navigator && "SyncManager" in window;

/** Asks the browser to upload waiting photos in the background; false if it can't. */
async function askBackgroundSync() {
  if (!backgroundSync) return false;
  try {
    const reg = await navigator.serviceWorker.ready;
    await reg.sync.register("climbid-capture");
    return true;
  } catch (_) {
    return false; // refused (no permission, or no worker yet): the page still uploads
  }
}

const saved = []; // ids saved this visit, for the list
const waiting = new Map(); // id -> {reason, at}: the last failed try, this visit
let uploadingId = null;
let signedOut = false;
let flushing = false;
let retryTimer = null;
let retryAt = 0;

async function flush() {
  if (flushing) return;
  flushing = true;
  clearTimeout(retryTimer);
  retryAt = 0;
  signedOut = false;
  try {
    // Look again after each photo, so one taken mid-upload goes in this round.
    for (;;) {
      const item = (await queue.all()).find((i) => !i.error); // refused ones: retrying won't help
      if (!item) break;
      uploadingId = item.id;
      await render();
      try {
        const r = await upload(item);
        await queue.remove(item.id);
        waiting.delete(item.id);
        if (!saved.includes(r.id)) saved.push(r.id);
      } catch (e) {
        if (e.status === 401) { signedOut = true; return; }
        // Refused for good (bad photo, not your crag...). 408 and 429 are "later".
        if (e.status && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429) {
          item.error = e.message;
          await queue.put(item);
          waiting.delete(item.id);
          continue;
        }
        // No signal, a stalled upload, or the server busy or out of room: later.
        waiting.set(item.id, { reason: waitReason(e), at: Date.now() });
        const wait = e.retryAfter ? e.retryAfter * 1000 : RETRY_MS;
        retryAt = Date.now() + wait;
        retryTimer = setTimeout(flush, wait);
        return;
      }
    }
  } finally {
    uploadingId = null;
    flushing = false;
    await render();
  }
}

function renderStatus(pending) {
  const status = document.getElementById("status");
  status.replaceChildren();
  status.className = "";
  if (signedOut) {
    status.className = "error";
    const a = document.createElement("a");
    a.href = "/app";
    a.textContent = "Sign in again";
    status.append("You're signed out, so photos can't upload. ", a, ", then come back here. Your photos are kept on this phone.");
    return;
  }
  if (!pending) return;
  // The browser pauses this page when it's hidden, so uploads only happen while it's on screen.
  const keepOpen = backgroundSync
    ? "If you leave this page, Chrome keeps trying in the background for a while."
    : "Keep this page open on screen until it's done.";
  if (uploadingId) { status.textContent = `Uploading ${pending === 1 ? "1 photo" : `${pending} photos`}… ${keepOpen}`; return; }
  const parts = [`${pending === 1 ? "1 photo" : `${pending} photos`} waiting.`, keepOpen];
  if (retryAt) parts.push(`Trying again in ${Math.max(1, Math.round((retryAt - Date.now()) / 1000))} s.`);
  status.append(parts.join(" "), " ");
  const now = document.createElement("button");
  now.type = "button";
  now.className = "link";
  now.textContent = "Try now";
  now.addEventListener("click", flush);
  status.append(now);
}

async function render() {
  const list = document.getElementById("queue");
  list.replaceChildren();
  const items = await queue.all();
  for (const item of items) {
    const li = document.createElement("li");
    const w = waiting.get(item.id);
    if (item.error) li.textContent = `Not saved: ${item.error}`;
    else if (item.id === uploadingId) li.textContent = "Uploading…";
    else if (w) li.textContent = `Waiting to upload: ${w.reason} (tried ${agoText(Date.now() - w.at)})`;
    else li.textContent = "Waiting to upload";
    if (item.error) li.className = "error";
    const drop = document.createElement("button"); // a test shot or a mistake: drop it before it uploads
    drop.type = "button";
    drop.className = "link";
    drop.textContent = "Remove";
    drop.addEventListener("click", async () => { await queue.remove(item.id); waiting.delete(item.id); await render(); });
    li.append(" ", drop);
    list.append(li);
  }
  for (const id of saved) {
    const li = document.createElement("li");
    li.textContent = `Saved ${id}`;
    list.append(li);
  }
  renderStatus(items.filter((i) => !i.error).length);
}

(async () => {
  const me = await climbid.requireSignIn({ editor: true });
  if (!me) return;
  // A crag admin given some crags can only add photos of walls in them.
  if (me.crags) {
    const el = document.getElementById("my-crags");
    el.textContent = me.crags.length
      ? `Your crags: ${me.crags.map((c) => c.name).join(", ")}. Tag a wall in one of them.`
      : "You have no crags yet, so the server won't take photos from you. Ask a super admin.";
    el.hidden = false;
  }
  await queue.open();
  loadClimbs();
  const fixLine = document.getElementById("fix");
  sensors.watch((text) => { fixLine.textContent = text; renderNear(); });
  document.querySelector("label[for=camera]").addEventListener("click", () => sensors.askCompass());
  document.getElementById("search").addEventListener("input", (e) => search(e.target.value));
  document.getElementById("camera").addEventListener("change", async (e) => {
    const f = e.target.files[0];
    e.target.value = "";
    if (!f) return;
    const now = Date.now();
    document.getElementById("status").textContent = "Saving on this phone…";
    await queue.put(record(await prepare(f), now));
    await render();
    flush();
  });
  // Try again as soon as there's a reason to: signal back, or the page shown
  // again (Android freezes a hidden tab's timers, so the 30 s retry can stall).
  window.addEventListener("online", flush);
  // The service worker saved or refused a photo in the background: show it.
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.addEventListener("message", (e) => {
      const m = e.data || {};
      if (!m.capture) return;
      waiting.delete(m.id);
      if (m.capture === "saved" && m.saved && !saved.includes(m.saved)) saved.push(m.saved);
      if (!flushing) render();
    });
  }
  // Leaving the page (switching apps, locking the phone, closing the tab) with
  // photos waiting hands them to the service worker. Not sooner: on 2 bars the
  // page and the worker sending the same photo at once would halve the speed.
  const handOff = async () => {
    if ((await queue.all()).some((i) => !i.error)) askBackgroundSync();
  };
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") flush(); else handOff();
  });
  window.addEventListener("pagehide", handOff);
  window.addEventListener("pageshow", (e) => { if (e.persisted) flush(); });
  // Keep the countdown and "tried ... ago" current while photos wait.
  setInterval(() => { if (!flushing && waiting.size && document.visibilityState === "visible") render(); }, 5000);
  await render();
  flush();
})();
