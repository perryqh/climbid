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
      t.onabort = () => fail(t.error);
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
// search and nearby walls work with no signal and don't wait on 2 bars. The
// searching and listing is the server's own Rust code (lines.js, issue 181).
let catalog = null;
async function loadClimbs() {
  try {
    const all = await climbid.call("/desk/api/climbs/all");
    const next = await climbidLines.catalog(all);
    if (catalog) catalog.free();
    catalog = next.size ? next : null;
  } catch (_) {
    catalog = null;
  }
  renderNear();
  // A search typed while the list loaded said "not loaded yet": answer it now.
  const q = document.getElementById("search");
  if (q && q.value) search(q.value);
}

// ---- What's left to draw on each wall: from the coverage answer ----
//
// Per climb: "no line" (nothing drawn; with a photo it was tapped or tagged on
// it's a desk job, else it needs a photo), "check" (a boulder problem with only
// a hollow "roughly here" pin: confirm its start while standing there), or
// done (a drawn line or a solid pin). The service worker keeps the last answer
// (sw.js DATA), so the list works with no signal too, as of the last load.

/** Coverage's walls the viewer can edit, by uuid: {missing: Map(uuid -> why), rough: Set, urls}. */
function todoFrom(data) {
  const walls = new Map();
  for (const w of data.walls || []) {
    if (!w.missing) continue; // not theirs to edit: nothing to say
    walls.set(w.uuid, {
      missing: new Map(w.missing.map((c) => [c.uuid, c.why || null])),
      rough: new Set(w.rough || []),
      urls: w.climb_urls || {},
    });
  }
  return walls;
}

/** One climb's state on `wall` (a todoFrom entry): "photo", "draw", "check" or "done". */
function climbTodo(wall, uuid) {
  if (wall.missing.has(uuid)) {
    const why = wall.missing.get(uuid);
    return why === "start" || why === "tagged" ? "draw" : "photo";
  }
  return wall.rough.has(uuid) ? "check" : "done";
}

/** Climbs still to do on `wall`: no line yet, or a start to check. */
function todoCount(wall) {
  return wall.missing.size + wall.rough.size;
}

const TODO_TEXT = { photo: "needs a photo", draw: "on a photo, draw at the desk", check: "rough pin, check the start", done: "done" };

let todo = null; // Map from todoFrom; null until coverage loads
async function loadTodo() {
  try {
    const data = await climbid.call("/web/coverage");
    if (data.has_pack) todo = todoFrom(data);
  } catch (_) {
    // No signal and nothing kept: the walls list without counts.
  }
  nearKey = "";
  renderNear();
}

function span(className, text) {
  const s = document.createElement("span");
  s.className = className;
  s.textContent = text;
  return s;
}

/** A small link to the climb on Mountain Project: its page when the pack knows it, else a search. */
function mpLink(url, name, wallName) {
  const a = document.createElement("a");
  a.className = "mp-badge";
  a.target = "_blank";
  a.rel = "noopener noreferrer";
  a.textContent = "MP";
  if (url && /^https:\/\/www\.mountainproject\.com\/route\/\d+$/.test(url)) {
    a.href = url;
    a.title = `${name} on Mountain Project`;
  } else {
    // Pack names number the walls ("05: Pedestal Buttress"); Mountain Project's don't.
    const wall = (wallName || "").replace(/^\s*\d+[.:]\s*/, "");
    a.href = `https://www.mountainproject.com/search?q=${encodeURIComponent([name, wall].filter(Boolean).join(" "))}`;
    a.title = `Search Mountain Project for ${name}`;
  }
  a.setAttribute("aria-label", a.title);
  a.addEventListener("click", (e) => e.stopPropagation()); // opens the page, doesn't tag the climb
  return a;
}

// ---- Walls near the phone: tap one to see its climbs, like the app's tag sheet ----

const NEAR_M = 150;
const NEAR_MAX = 6;

/** The walls (areas holding climbs) closest to `fix`, nearest first. */
function wallsNear(fix) {
  return catalog.wallsNear(fix, Math.max(NEAR_M, 2 * fix.accuracy_m), NEAR_MAX);
}

// The wall tapped open here, {uuid, name}: the photo is filed under it on the
// desk. With none, the server guesses from tagged climbs, then the nearest
// wall's pin, and at the foot of a crag that can be a boulder a few metres off.
let openWall = null;
let nearKey = "";
function renderNear() {
  const box = document.getElementById("near");
  const fix = sensors.fix;
  if (!fix || !catalog) {
    box.textContent = !catalog ? "" : "Waiting for a location…";
    nearKey = "";
    return;
  }
  const walls = wallsNear(fix);
  // Redraw only when the list or the open wall changes, not on every GPS tick.
  const key = walls.map((w) => w.uuid).join() + "|" + openWall?.uuid + "|" + [...chosen.keys()].join() + "|" + (todo !== null);
  if (key === nearKey) return;
  nearKey = key;
  box.replaceChildren();
  if (!walls.length) { box.textContent = `No walls within ${Math.round(Math.max(NEAR_M, 2 * fix.accuracy_m))} m. Search below.`; return; }
  for (const w of walls) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chip" + (openWall?.uuid === w.uuid ? " open" : "");
    const left = todo && todo.get(w.uuid);
    const n = left ? todoCount(left) : null;
    b.textContent = `${w.name} · ${Math.round(w.distance_m)} m` + (n === null ? "" : n ? ` · ${n} to do` : " · all done");
    if (n) b.classList.add("has-todo");
    b.addEventListener("click", () => {
      openWall = openWall?.uuid === w.uuid ? null : { uuid: w.uuid, name: w.name };
      renderNear();
    });
    box.append(b);
  }
  if (!openWall) return;
  const list = document.createElement("ul");
  list.className = "matches";
  const left = todo && todo.get(openWall.uuid);
  for (const c of catalog.climbsIn(openWall.uuid)) {
    const li = document.createElement("li");
    const on = chosen.has(c.uuid);
    li.className = "climb-row";
    li.append(span("climb-name", (on ? "✓ " : "") + (c.grade ? `${c.name} · ${c.grade}` : c.name)));
    if (left) {
      const state = climbTodo(left, c.uuid);
      li.dataset.todo = state;
      li.append(span(`todo ${state}`, TODO_TEXT[state]));
    }
    li.append(mpLink(left && left.urls[c.uuid], c.name, openWall.name));
    li.addEventListener("click", () => {
      if (on) chosen.delete(c.uuid); else chosen.set(c.uuid, c.name);
      renderChosen();
    });
    list.append(li);
  }
  box.append(list);
}

function search(q) {
  const list = document.getElementById("matches");
  list.replaceChildren();
  if (q.trim().length < 2) return;
  const climbs = catalog ? catalog.search(q, 8) : [];
  if (!climbs.length) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = catalog ? "No climbs match." : "Climb list not loaded yet. Open this page once with signal.";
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

/**
 * The record the queue keeps and the form the server reads (see capture.rs).
 * `library`: a photo chosen from the phone's library, {gps, takenAt}: it goes
 * with its own EXIF location (or none) and time, and none of this phone's
 * readings, which say where the phone is now, not where the photo was taken.
 */
function record(blob, now, library = null) {
  const fix = library ? (library.gps && { ...library.gps, accuracy_m: null, at: null }) : sensors.fix;
  const { heading, pitch, roll } = library ? {} : sensors.atShot(now);
  const at = library && library.takenAt ? library.takenAt : now;
  const shot = document.querySelector("input[name=shot]:checked");
  const client_id = clientId();
  return {
    id: `web_${at}_${client_id}`,
    blob,
    client_id,
    captured_at_millis: at,
    lat: fix ? fix.lat : null,
    lng: fix ? fix.lng : null,
    accuracy_m: fix ? fix.accuracy_m : null,
    fix_age_ms: fix && fix.at != null ? Math.max(0, now - fix.at) : null,
    heading_deg: heading ?? null,
    pitch_deg: pitch ?? null,
    roll_deg: roll ?? null,
    shot_type: shot ? shot.value : null,
    // Taken with "Pretend I'm at…": only a staging server takes it (pretend.js).
    pretend: fix && fix.pretend ? 1 : null,
    targets: targets(),
    // Field Mode faces (docs/faces.md): the key photo's id, its own for the key.
    ...faceFields(`web_${at}_${client_id}`, shot ? shot.value : null),
    error: null,
  };
}

/** The climbs tagged and the wall tapped open, as the server reads them. */
function targets() {
  const out = [...chosen].map(([uuid, name]) => ({ uuid, type: "climb", name }));
  if (openWall) out.push({ uuid: openWall.uuid, type: "area", name: openWall.name });
  return out;
}

/**
 * When a library photo was taken: its EXIF time (`exif`, from exifFacts), else
 * the file's time (a phone's camera roll keeps it), skipping either when it's
 * implausible (before 2020, or later than now), else now.
 */
function takenAt(file, now, exif = null) {
  const ok = (t) => Number.isFinite(t) && t >= Date.UTC(2020, 0, 1) && t <= now;
  if (ok(exif)) return exif;
  return ok(file.lastModified) ? file.lastModified : now;
}

function form(item) {
  const f = new FormData();
  for (const k of ["client_id", "captured_at_millis", "lat", "lng", "accuracy_m", "fix_age_ms", "heading_deg", "pitch_deg", "roll_deg", "shot_type", "pretend", "face_key", "face_name"]) {
    if (item[k] != null) f.append(k, String(item[k]));
  }
  f.append("targets", JSON.stringify(item.targets));
  f.append("photo", item.blob, `${item.id}.jpg`);
  return f;
}

// ---- Notes: a few words or a voice clip about a photo, for the desk ----
//
// Typed with the keyboard (its mic dictates, where the phone offers it) or
// recorded as a clip, which needs no signal. Kept in their own IndexedDB
// database, so the photo queue (and the service worker that uploads it) never
// sees them, and sent to the desk once their photo is on the server. Optional:
// nothing here ever holds up the next photo.

const NOTE_MAX_CHARS = 1000; // the server's MAX_NOTE_CHARS
const VOICE_MAX_MS = 60000;
const NOTE_DEADLINE_MS = 30000;
const VOICE_BYTES_PER_MS = 25; // 25 KB/s, as for photos

const notesDb = {
  db: null,
  mem: new Map(),
  async open() {
    try {
      this.db = await new Promise((ok, fail) => {
        const r = indexedDB.open("climbid-capture-notes", 1);
        r.onupgradeneeded = () => r.result.createObjectStore("notes", { keyPath: "photo_id" });
        r.onsuccess = () => ok(r.result);
        r.onerror = () => fail(r.error);
      });
    } catch (_) {
      this.db = null;
    }
  },
  tx(mode, fn) {
    return new Promise((ok, fail) => {
      const t = this.db.transaction("notes", mode);
      const r = fn(t.objectStore("notes"));
      t.oncomplete = () => ok(r && r.result);
      t.onerror = () => fail(t.error);
    });
  },
  async get(id) { return this.db ? this.tx("readonly", (s) => s.get(id)) : this.mem.get(id); },
  async put(n) { if (this.db) await this.tx("readwrite", (s) => s.put(n)); else this.mem.set(n.photo_id, n); },
  async remove(id) { if (this.db) await this.tx("readwrite", (s) => s.delete(id)); else this.mem.delete(id); },
  async all() { return this.db ? this.tx("readonly", (s) => s.getAll()) : [...this.mem.values()]; },
};

// What each photo's note looks like this visit, by photo id:
// {text, voice (Blob or null), voice_ms, waiting (not on the server yet), error}.
const notes = new Map();
let editingNote = null; // photo id whose note box is open: the list isn't redrawn under it
let recording = null; // {id, rec, started, timer, button}

async function loadNotes() {
  for (const n of await notesDb.all()) {
    notes.set(n.photo_id, { text: n.text || "", voice: n.voice || null, voice_ms: n.voice_ms || 0, waiting: true, error: n.error || null });
  }
}

/** Changes a photo's note (`text`) and/or clip (`voice`, null to drop it) and queues it. */
async function setNote(id, change) {
  const old = (await notesDb.get(id)) || { photo_id: id, text: "", voice: null, voice_type: null, voice_ms: 0, text_changed: false, voice_changed: false };
  const shown = notes.get(id) || { text: "", voice: null, voice_ms: 0 };
  const n = { ...old, error: null, updated_at: Date.now() };
  if ("text" in change) { n.text = change.text.slice(0, NOTE_MAX_CHARS); n.text_changed = true; }
  else if (!old.text_changed) n.text = shown.text;
  if ("voice" in change) {
    n.voice = change.voice; n.voice_type = change.voice ? change.voice.type : null;
    n.voice_ms = change.voice_ms || 0; n.voice_changed = true;
  } else if (!old.voice_changed) { n.voice = shown.voice; n.voice_ms = shown.voice_ms; }
  await notesDb.put(n);
  notes.set(id, { text: n.text, voice: n.voice, voice_ms: n.voice_ms, waiting: true, error: null });
  await render();
  flushNotes();
}

/** Sends one change to the desk's API; rejects like climbid.call does. */
async function noteCall(method, path, body, type, deadline) {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), deadline);
  try {
    const r = await fetch(path, { method, body, credentials: "same-origin", signal: ctl.signal, headers: type ? { "content-type": type } : {} });
    let out = null;
    try { out = await r.json(); } catch (_) { /* empty body */ }
    if (!r.ok) {
      const e = new Error((out && (out.error && out.error.message || out.error)) || `HTTP ${r.status}`);
      e.status = r.status;
      throw e;
    }
    return out;
  } finally {
    clearTimeout(timer);
  }
}

let flushingNotes = false;
let notesTimer = null;

/** Sends every waiting note whose photo has reached the server. */
async function flushNotes() {
  if (flushingNotes) return;
  flushingNotes = true;
  clearTimeout(notesTimer);
  try {
    const queued = new Set((await queue.all()).map((i) => i.id));
    for (const n of await notesDb.all()) {
      if (n.error || queued.has(n.photo_id)) continue; // its photo hasn't gone yet
      const at = `/desk/api/photos/${encodeURIComponent(n.photo_id)}`;
      try {
        if (n.text_changed) await noteCall("PUT", `${at}/note`, JSON.stringify({ note: n.text }), "application/json", NOTE_DEADLINE_MS);
        if (n.voice_changed && n.voice) {
          await noteCall("PUT", `${at}/voice?ms=${Math.round(n.voice_ms)}`, n.voice, n.voice_type || n.voice.type, NOTE_DEADLINE_MS + Math.ceil(n.voice.size / VOICE_BYTES_PER_MS));
        } else if (n.voice_changed) {
          await noteCall("DELETE", `${at}/voice`, null, null, NOTE_DEADLINE_MS);
        }
        // Changed again while it went: leave it for the next round.
        const now = await notesDb.get(n.photo_id);
        if (now && now.updated_at === n.updated_at) await notesDb.remove(n.photo_id);
        const shown = notes.get(n.photo_id);
        if (shown && (!now || now.updated_at === n.updated_at)) shown.waiting = false;
      } catch (e) {
        if (e.status === 401) { signedOut = true; break; }
        if (e.status && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429) {
          n.error = e.message; // the photo was refused or removed: retrying won't help
          await notesDb.put(n);
          const shown = notes.get(n.photo_id);
          if (shown) shown.error = e.message;
          continue;
        }
        notesTimer = setTimeout(flushNotes, RETRY_MS);
        break;
      }
    }
  } finally {
    flushingNotes = false;
    await render();
  }
}

function clock(ms) {
  const s = Math.round(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** The recorder's best format here: Opus where it's offered (small), else MP4 (Safari). */
function voiceFormat() {
  for (const t of ["audio/webm;codecs=opus", "audio/ogg;codecs=opus", "audio/mp4", "audio/webm"]) {
    if (window.MediaRecorder && MediaRecorder.isTypeSupported && MediaRecorder.isTypeSupported(t)) return t;
  }
  return "";
}

async function startRecording(id, button) {
  if (recording) { stopRecording(); return; }
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (_) {
    document.getElementById("status").textContent = "The microphone is off for this page. Allow it in the browser's site settings, or type a note.";
    return;
  }
  const type = voiceFormat();
  const rec = new MediaRecorder(stream, { ...(type ? { mimeType: type } : {}), audioBitsPerSecond: 32000 });
  const chunks = [];
  rec.ondataavailable = (e) => { if (e.data && e.data.size) chunks.push(e.data); };
  const r = { id, rec, started: Date.now(), button, timer: null };
  rec.onstop = async () => {
    stream.getTracks().forEach((t) => t.stop());
    clearInterval(r.timer);
    recording = null;
    const ms = Date.now() - r.started;
    const blob = new Blob(chunks, { type: (rec.mimeType || type || "audio/webm").split(";")[0] });
    if (blob.size && ms > 300) await setNote(id, { voice: blob, voice_ms: ms });
    else await render();
  };
  rec.start();
  recording = r;
  const tick = () => {
    const ms = Date.now() - r.started;
    if (recording && recording.button) recording.button.textContent = `■ Stop ${clock(ms)}`;
    if (ms >= VOICE_MAX_MS) stopRecording();
  };
  r.timer = setInterval(tick, 250);
  tick();
}

function stopRecording() {
  if (recording && recording.rec.state !== "inactive") recording.rec.stop();
}

/** The note line and its buttons for one photo. */
function noteControls(id, big) {
  const box = document.createElement("div");
  box.className = "note" + (big ? " big" : "");
  const n = notes.get(id);
  if (editingNote === id) {
    const area = document.createElement("textarea");
    area.maxLength = NOTE_MAX_CHARS;
    area.rows = 2;
    area.placeholder = "Which rock is this? e.g. big roof right of the gully";
    area.value = n ? n.text : "";
    const save = document.createElement("button");
    save.type = "button";
    save.textContent = "Save note";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "link";
    cancel.textContent = "Cancel";
    const close = async (keep) => {
      editingNote = null;
      if (keep && area.value.trim() !== (n ? n.text : "").trim()) await setNote(id, { text: area.value.trim() });
      else await render();
    };
    save.addEventListener("click", () => close(true));
    cancel.addEventListener("click", () => close(false));
    box.append(area, save, " ", cancel);
    setTimeout(() => area.focus(), 0);
    return box;
  }
  if (n && n.text) {
    const q = document.createElement("q");
    q.textContent = n.text;
    box.append(q, " ");
  }
  const write = document.createElement("button");
  write.type = "button";
  write.textContent = n && n.text ? "✎ Edit note" : "✎ Note";
  write.addEventListener("click", () => { editingNote = id; render(true); });
  box.append(write, " ");
  const rec = document.createElement("button");
  rec.type = "button";
  if (recording && recording.id === id) {
    rec.className = "recording";
    rec.textContent = `■ Stop ${clock(Date.now() - recording.started)}`;
    recording.button = rec;
    rec.addEventListener("click", stopRecording);
  } else {
    rec.textContent = n && n.voice ? "🎙 Re-record" : "🎙 Voice";
    rec.disabled = !window.MediaRecorder || !navigator.mediaDevices || (recording && recording.id !== id);
    rec.addEventListener("click", () => startRecording(id, rec));
  }
  box.append(rec);
  if (n && n.voice) {
    const play = document.createElement("button");
    play.type = "button";
    play.textContent = `▶ ${clock(n.voice_ms)}`;
    play.addEventListener("click", () => {
      const a = new Audio(URL.createObjectURL(n.voice));
      a.onended = () => URL.revokeObjectURL(a.src);
      a.play().catch(() => {});
    });
    const drop = document.createElement("button");
    drop.type = "button";
    drop.className = "link";
    drop.textContent = "Delete clip";
    drop.addEventListener("click", () => setNote(id, { voice: null }));
    box.append(" ", play, " ", drop);
  }
  if (n && n.error) {
    const e = document.createElement("small");
    e.className = "error";
    e.textContent = ` Note not saved: ${n.error}`;
    box.append(e);
  } else if (n && (n.text || n.voice || n.waiting)) {
    const s = document.createElement("small");
    s.className = "muted";
    s.textContent = n.waiting ? " Note waiting to upload" : " ✓ Note saved";
    box.append(s);
  }
  return box;
}

// ---- Starts: where each tagged climb starts, tapped right after the photo ----
//
// The photo just taken is shown with "Tap where <climb> starts", one tagged
// climb at a time, left to right where OpenBeta knows the order, while the
// route sign or chalk is in view. Each tap becomes a start-only line on the
// desk (one point; docs/annotation-format.md), which the desk draws up from.
// Kept in their own IndexedDB database, like notes, and sent once their photo
// is on the server. Optional and quick: Skip, Done, or just take the next photo.

const STARTS_DEADLINE_MS = 30000;

const startsDb = {
  db: null,
  mem: new Map(),
  async open() {
    try {
      this.db = await new Promise((ok, fail) => {
        const r = indexedDB.open("climbid-capture-starts", 1);
        r.onupgradeneeded = () => r.result.createObjectStore("starts", { keyPath: "photo_id" });
        r.onsuccess = () => ok(r.result);
        r.onerror = () => fail(r.error);
      });
    } catch (_) {
      this.db = null;
    }
  },
  tx(mode, fn) {
    return new Promise((ok, fail) => {
      const t = this.db.transaction("starts", mode);
      const r = fn(t.objectStore("starts"));
      t.oncomplete = () => ok(r && r.result);
      t.onerror = () => fail(t.error);
    });
  },
  async get(id) { return this.db ? this.tx("readonly", (s) => s.get(id)) : this.mem.get(id); },
  async put(n) { if (this.db) await this.tx("readwrite", (s) => s.put(n)); else this.mem.set(n.photo_id, n); },
  async remove(id) { if (this.db) await this.tx("readwrite", (s) => s.delete(id)); else this.mem.delete(id); },
  async all() { return this.db ? this.tx("readonly", (s) => s.getAll()) : [...this.mem.values()]; },
};

// Each photo's starts this visit, by photo id: {starts: [{climb_uuid, climb_name, at}], waiting, error}.
const starts = new Map();
// The last few photos taken this visit (id -> {url, climbs}), so their starts
// can be tapped again. Only a few: each holds a full-size photo in memory.
const shots = new Map();
const SHOTS_KEPT = 3;

function keepShot(id, blob, climbs) {
  shots.set(id, { url: URL.createObjectURL(blob), climbs });
  for (const old of [...shots.keys()].slice(0, Math.max(0, shots.size - SHOTS_KEPT))) {
    if (tapping && tapping.id === old) continue;
    URL.revokeObjectURL(shots.get(old).url);
    shots.delete(old);
  }
}
// The photo being tapped: {id, climbs: [{uuid, name}], at: Map(uuid -> [x, y]), order: [uuid], i}.
let tapping = null;

async function loadStarts() {
  for (const n of await startsDb.all()) {
    starts.set(n.photo_id, { starts: n.starts || [], waiting: true, error: n.error || null });
  }
}

/**
 * A photo's tagged climbs, left to right where OpenBeta knows the order, else
 * as tagged (the server's order, from the catalogue).
 */
function startOrder(targets) {
  const climbs = targets.filter((t) => t.type === "climb").map((t) => ({ uuid: t.uuid, name: t.name }));
  // With no catalogue (the climb list never loaded), tag order.
  return catalog ? catalog.taggedOrder(climbs).map(({ uuid, name }) => ({ uuid, name })) : climbs;
}

/** Shows photo `id` for tapping its climbs' starts, beginning with the first not tapped yet. */
function openStarts(id) {
  const shot = shots.get(id);
  if (!shot || !shot.climbs.length) return;
  if (tapping) finishStarts();
  const had = starts.get(id);
  const at = new Map((had ? had.starts : []).map((s) => [s.climb_uuid, s.at]));
  tapping = { id, climbs: shot.climbs, at, order: [...at.keys()], i: 0 };
  tapping.i = nextUntapped(0);
  if (tapping.i < 0) tapping.i = 0; // all tapped already: tapping again moves the first
  const img = document.getElementById("starts-img");
  // Brought into view once it has its size, so the whole photo can be tapped.
  img.onload = () => document.getElementById("starts").scrollIntoView({ block: "nearest" });
  img.src = shot.url;
  document.getElementById("starts").hidden = false;
  renderStarts();
}

/** The first climb from `from` on with no start yet; -1 when there's none. */
function nextUntapped(from) {
  for (let k = from; k < tapping.climbs.length; k++) if (!tapping.at.has(tapping.climbs[k].uuid)) return k;
  return -1;
}

function renderStarts() {
  if (!tapping) return;
  const { climbs, at, i } = tapping;
  const ask = document.getElementById("starts-ask");
  ask.textContent = i >= 0 && i < climbs.length
    ? `Tap where ${climbs[i].name} starts (${i + 1} of ${climbs.length})`
    : "All starts tapped. Tap Done.";
  const dots = document.getElementById("starts-dots");
  dots.replaceChildren();
  climbs.forEach((c, k) => {
    const p = at.get(c.uuid);
    if (!p) return;
    const d = document.createElement("span");
    d.className = "start-dot";
    d.style.left = `${p[0] * 100}%`;
    d.style.top = `${p[1] * 100}%`;
    d.textContent = String(k + 1);
    d.title = c.name;
    dots.append(d);
  });
  document.getElementById("starts-undo").disabled = !tapping.order.length;
  document.getElementById("starts-skip").disabled = !(i >= 0 && i < climbs.length);
}

/** A tap on the photo: the asked climb starts there. */
function tapStart(e) {
  if (!tapping || tapping.i < 0 || tapping.i >= tapping.climbs.length) return;
  const r = e.currentTarget.getBoundingClientRect();
  if (!r.width || !r.height) return;
  // Fractions of the photo as shown upright, like every point on the desk.
  const f = (v) => Math.min(1, Math.max(0, Math.round(v * 1e5) / 1e5));
  const pt = [f((e.clientX - r.left) / r.width), f((e.clientY - r.top) / r.height)];
  const c = tapping.climbs[tapping.i];
  tapping.at.set(c.uuid, pt);
  tapping.order = tapping.order.filter((u) => u !== c.uuid).concat(c.uuid);
  const next = nextUntapped(tapping.i + 1);
  tapping.i = next >= 0 ? next : nextUntapped(0);
  if (tapping.i < 0) { finishStarts(); return; } // every climb has its start
  renderStarts();
}

function skipStart() {
  if (!tapping) return;
  // On to the next climb, round to any skipped earlier, then done.
  let k = tapping.i + 1;
  while (k < tapping.climbs.length && tapping.at.has(tapping.climbs[k].uuid)) k++;
  if (k >= tapping.climbs.length) { finishStarts(); return; }
  tapping.i = k;
  renderStarts();
}

function undoStart() {
  if (!tapping || !tapping.order.length) return;
  const u = tapping.order.pop();
  tapping.at.delete(u);
  tapping.i = tapping.climbs.findIndex((c) => c.uuid === u);
  renderStarts();
}

/** Closes the tapping panel and queues what was tapped. */
async function finishStarts() {
  if (!tapping) return;
  const t = tapping;
  tapping = null;
  document.getElementById("starts").hidden = true;
  document.getElementById("starts-img").removeAttribute("src");
  const list = t.climbs.filter((c) => t.at.has(c.uuid)).map((c) => ({ climb_uuid: c.uuid, climb_name: c.name, at: t.at.get(c.uuid) }));
  const before = starts.get(t.id);
  const same = before && JSON.stringify(before.starts) === JSON.stringify(list);
  if (!same && (list.length || before)) {
    await startsDb.put({ photo_id: t.id, starts: list, updated_at: Date.now(), error: null });
    starts.set(t.id, { starts: list, waiting: true, error: null });
  }
  await render();
  flushStarts();
}

let flushingStarts = false;
let startsTimer = null;

/** Sends the starts of every photo that has reached the server. */
async function flushStarts() {
  if (flushingStarts) return;
  flushingStarts = true;
  clearTimeout(startsTimer);
  try {
    const queued = new Set((await queue.all()).map((i) => i.id));
    for (const n of await startsDb.all()) {
      if (n.error || queued.has(n.photo_id)) continue; // its photo hasn't gone yet
      try {
        await noteCall("PUT", `/desk/api/photos/${encodeURIComponent(n.photo_id)}/starts`, JSON.stringify({ starts: n.starts }), "application/json", STARTS_DEADLINE_MS);
        const now = await startsDb.get(n.photo_id);
        if (now && now.updated_at === n.updated_at) await startsDb.remove(n.photo_id);
        const shown = starts.get(n.photo_id);
        if (shown && (!now || now.updated_at === n.updated_at)) shown.waiting = false;
      } catch (e) {
        if (e.status === 401) { signedOut = true; break; }
        if (e.status && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429) {
          n.error = e.message; // refused (photo removed, not your crag...): retrying won't help
          await startsDb.put(n);
          const shown = starts.get(n.photo_id);
          if (shown) shown.error = e.message;
          continue;
        }
        startsTimer = setTimeout(flushStarts, RETRY_MS);
        break;
      }
    }
  } finally {
    flushingStarts = false;
    await render();
  }
}

/** The starts line for a photo: how many were tapped, where they've got to, and a button to tap them. */
function startControls(id) {
  const shot = shots.get(id);
  const n = starts.get(id);
  if (!n && !(shot && shot.climbs.length)) return null;
  const box = document.createElement("div");
  box.className = "start-line";
  const count = n ? n.starts.length : 0;
  if (shot && shot.climbs.length) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "tap-starts";
    b.textContent = count ? `📍 ${count} of ${shot.climbs.length} starts · Redo` : "📍 Tap starts";
    b.addEventListener("click", () => openStarts(id));
    box.append(b);
  } else {
    box.append(`📍 ${count} start${count === 1 ? "" : "s"}`);
  }
  if (n && n.error) {
    const e = document.createElement("small");
    e.className = "error";
    e.textContent = ` Starts not saved: ${n.error}`;
    box.append(e);
  } else if (n && (count || n.waiting)) {
    const s = document.createElement("small");
    s.className = "muted";
    s.textContent = n.waiting ? " Starts waiting to upload" : " ✓ Starts saved";
    box.append(s);
  }
  return box;
}

// ---- Faces: a head-on key photo and its angles (docs/faces.md) ----
//
// "Next photo is the key" marks the next photo as a face's key; every photo
// after it goes up as an angle of that face (form field face_key) until Done.
// The desk carries the key's lines onto the angles. Each angle is checked here
// against the key's features as it's taken, so the admin knows on the spot
// whether its lines will carry or need drawing by hand. The face itself (key
// id and name) is kept across reloads; the key's features only for this visit,
// as they're a few hundred KB.

const FACE_KEY = "climbid-capture-face";
// {armed: true, name} before the key photo; {key, name} after it; null with no face.
let face = null;
// The key's features this visit: a promise of XFD1 bytes or null, settled by
// the key's photo check (keyReady).
let keyFeatures = null;
let keyReady = null;
// Each photo's part in a face this visit, by photo id: "key" or "angle".
const faceRoles = new Map();
// Each angle's check this visit, by photo id: {verdict, outline, starts} or {verdict: "no_check", why}.
const faceChecks = new Map();
let faceCheckUrl = null;

function loadFace() {
  try { face = JSON.parse(localStorage.getItem(FACE_KEY) || "null"); } catch (_) { face = null; }
  if (face && !face.armed && !face.key) face = null;
}

function saveFace() {
  try {
    if (face) localStorage.setItem(FACE_KEY, JSON.stringify(face));
    else localStorage.removeItem(FACE_KEY);
  } catch (_) { /* a private tab: it lasts this visit */ }
}

/** The face fields of a new photo's record: it becomes the key, joins as an angle, or neither. */
function faceFields(id, shotType) {
  // A held-out test photo keeps only hand-drawn lines: never part of a face.
  if (!face || shotType === "test") return { face_key: null, face_name: null, face_role: null };
  if (face.armed) return { face_key: id, face_name: face.name || null, face_role: "key" };
  return { face_key: face.key, face_name: null, face_role: "angle" };
}

/** After a photo is recorded: a key photo turns the armed face on. */
function faceTook(item) {
  document.getElementById("face-check").hidden = true; // until this photo's own check, if it gets one
  if (item.face_role) faceRoles.set(item.id, item.face_role);
  if (item.face_role !== "key") return;
  face = { key: item.id, name: face.name || "" };
  saveFace();
  keyFeatures = null; // filled by its photo check
  renderFace();
}

function renderFace() {
  document.getElementById("face-idle").hidden = !!face;
  document.getElementById("face-armed").hidden = !(face && face.armed);
  document.getElementById("face-active").hidden = !(face && face.key);
  if (face && face.key) {
    const n = [...faceChecks.keys()].length;
    document.getElementById("face-banner").textContent =
      `Adding angles to ${face.name || "this face"}. Take photos from other spots: each is checked against the key.` +
      (n ? ` ${n} angle${n === 1 ? "" : "s"} so far.` : "");
  }
}

function startFace() {
  const name = document.getElementById("face-name").value.trim().slice(0, 80);
  if (document.querySelector("input[name=shot]:checked")?.value === "test") {
    const base = document.querySelector("input[name=shot][value=base]");
    if (base) base.checked = true; // a key photo is a reference, never a test shot
  }
  face = { armed: true, name };
  saveFace();
  renderFace();
}

function endFace() {
  face = null;
  keyFeatures = null;
  saveFace();
  document.getElementById("face-name").value = "";
  document.getElementById("face-check").hidden = true;
  renderFace();
}

/** Words for an angle's check, to show the admin. */
function faceWords(c) {
  const deg = c.view_deg != null ? ` (about ${Math.round(c.view_deg)}° from the key)` : "";
  return {
    will_carry: `Lines will carry${deg}: the desk fills this angle in from the key.`,
    partly: `Lines will partly carry${deg}: some of the key's view is outside this photo, so climbs there need drawing by hand.`,
    same_as_key: "This is almost the key's view: step a few metres to one side for a new angle.",
    different_face: "Lines won't carry: this doesn't match the key. It goes up, and its climbs get drawn by hand on the desk.",
    no_key: "No live check: the key photo was taken before this page was reloaded. The desk shows whether lines carried.",
    no_check: "No live check on this phone. The desk shows whether lines carried.",
  }[c.verdict] || "";
}

/** Checks angle `item` against the face's key; `bytes`: the angle's features, or null. */
async function checkAngle(item, bytes) {
  let c;
  const key = keyFeatures ? await keyFeatures : null;
  if (!keyFeatures) c = { verdict: "no_key" };
  else if (!key || !bytes) c = { verdict: "no_check" };
  else {
    const st = starts.get(item.face_key);
    const taps = st ? st.starts.map((s) => s.at) : [];
    c = (await phone.faceCheck(key, bytes, taps)) || { verdict: "no_check" };
  }
  faceChecks.set(item.id, c);
  if (lastPhotoId === item.id) showFaceCheck(item, c);
  renderFace();
  render();
}

/** The face check panel for the last angle: its words, and where the key's view and starts land on it. */
function showFaceCheck(item, c) {
  const box = document.getElementById("face-check");
  box.hidden = false;
  box.dataset.verdict = c.verdict;
  document.getElementById("face-check-text").textContent = faceWords(c);
  const photo = document.getElementById("face-check-photo");
  const svg = document.getElementById("face-check-svg");
  svg.replaceChildren();
  const outline = c.outline || [];
  photo.hidden = outline.length !== 4;
  if (photo.hidden) return;
  if (faceCheckUrl) URL.revokeObjectURL(faceCheckUrl);
  faceCheckUrl = URL.createObjectURL(item.blob);
  document.getElementById("face-check-img").src = faceCheckUrl;
  const ns = "http://www.w3.org/2000/svg";
  const poly = document.createElementNS(ns, "polygon");
  poly.setAttribute("points", outline.map(([x, y]) => `${x},${y}`).join(" "));
  poly.setAttribute("fill", "rgba(47,125,79,0.12)");
  poly.setAttribute("stroke", "#2f7d4f");
  poly.setAttribute("stroke-width", "0.008");
  poly.setAttribute("vector-effect", "non-scaling-stroke");
  poly.setAttribute("class", "key-outline");
  svg.append(poly);
  for (const p of c.starts || []) {
    if (!p) continue;
    const dot = document.createElementNS(ns, "circle");
    dot.setAttribute("cx", p[0]);
    dot.setAttribute("cy", p[1]);
    dot.setAttribute("r", "0.015");
    dot.setAttribute("fill", "#c24e2f");
    dot.setAttribute("class", "key-start");
    svg.append(dot);
  }
}

/** A photo's face line in the list: key, or angle with its check. Null when it's in no face this visit. */
function faceLine(id) {
  const role = faceRoles.get(id);
  if (!role) return null;
  const el = document.createElement("div");
  el.className = "face-line muted";
  if (role === "key") el.textContent = "🔑 Key photo of this face";
  else {
    const c = faceChecks.get(id);
    el.textContent = c ? `↗ Angle · ${faceWords(c)}` : "↗ Angle · checking against the key…";
    if (c) el.dataset.verdict = c.verdict;
  }
  return el;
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
// Photos whose upload waits while they're checked, or while their warning asks
// the admin to keep or retake them (photo-check.js). In memory only: a photo
// left behind when the page goes is uploaded as usual.
const held = new Set();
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
      // Refused ones: retrying won't help. Held ones wait for their check, or the admin.
      const item = (await queue.all()).find((i) => !i.error && !held.has(i.id));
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
    if (!signedOut) { flushNotes(); flushStarts(); }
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

let lastPhotoId = null; // the newest photo taken this visit: its note buttons sit by the camera button

/** Drops a photo that hasn't uploaded yet, with its note and starts. */
async function dropPhoto(id) {
  await queue.remove(id);
  await notesDb.remove(id);
  notes.delete(id);
  await startsDb.remove(id);
  starts.delete(id);
  if (tapping && tapping.id === id) { tapping = null; document.getElementById("starts").hidden = true; }
  const shot = shots.get(id);
  if (shot) { URL.revokeObjectURL(shot.url); shots.delete(id); }
  waiting.delete(id);
  held.delete(id);
  if (warned && warned.id === id) closeWarning();
  if (lastPhotoId === id) lastPhotoId = null;
  await render();
}

// ---- Checking each photo (issue 164): advice while a retake is still free ----

// The photo whose warning is open: {id, input}, the input it came from, to retake with.
let warned = null;

function closeWarning() {
  warned = null;
  document.getElementById("photo-warning").hidden = true;
}

/** Lets a held photo upload, and opens its starts unless `quiet` (a newer photo is coming). */
function release(id, quiet = false) {
  held.delete(id);
  if (warned && warned.id === id) closeWarning();
  flush();
  if (!quiet) openStarts(id);
}

/**
 * Checks the photo just taken, holding its upload meanwhile. A poor one gets a
 * warning with Retake and Keep it; anything that goes wrong lets it go as is.
 */
async function check(item, input) {
  const status = document.getElementById("status");
  status.textContent = "Checking the photo…";
  let r = null;
  try {
    r = await photoCheck.run(item.blob);
  } catch (_) {
    r = null; // a photo this browser can't decode here: the server will say
  }
  lastCheck = r;
  // The key's features, for checking its angles; an angle's check against them.
  if (item.face_role === "key" && keyReady) { keyReady(r ? r.bytes : null); keyReady = null; }
  if (item.face_role === "angle") checkAngle(item, r ? r.bytes : null);
  if (!held.has(item.id)) return; // removed, or kept by a newer photo, meanwhile
  if (!r || !r.verdict) { release(item.id); return; }
  warned = { id: item.id, input };
  const box = document.getElementById("photo-warning");
  document.getElementById("photo-warning-text").textContent = photoCheck.advice(r.verdict);
  document.getElementById("photo-retake").textContent = input === "library" ? "Choose another" : "Retake";
  box.dataset.verdict = r.verdict;
  box.hidden = false;
  box.scrollIntoView({ block: "nearest", behavior: "smooth" });
  await render();
}
// The last check's numbers: shown nowhere, read by tests.
let lastCheck = null;

/**
 * Checks whether the wall is already covered from where the admin stands, from
 * a photo taken just for that: it isn't kept or added (issue 168).
 */
async function checkCoverage(file) {
  const box = document.getElementById("coverage-result");
  box.hidden = false;
  box.dataset.verdict = "";
  box.textContent = "Checking coverage from here…";
  const fix = sensors.fix;
  const at = fix ? { lat: fix.lat, lng: fix.lng, accuracy_m: fix.accuracy_m } : {};
  let r;
  try {
    r = await coverageCheck.run(file, at);
  } catch (_) {
    r = { verdict: "failed", resp: null };
  }
  box.dataset.verdict = r.verdict;
  box.textContent = coverageCheck.words(r.verdict, r.resp);
  box.scrollIntoView({ block: "nearest", behavior: "smooth" });
}

async function render(opening = false) {
  // Redrawing would close the keyboard under a note being typed.
  if (editingNote && !opening) return;
  // Read the queue before touching the page, so the list is redrawn in one go:
  // never seen empty half way, and two redraws at once can't both add rows.
  const items = await queue.all();
  if (editingNote && !opening) return;
  const last = document.getElementById("last-note");
  last.replaceChildren();
  last.hidden = !lastPhotoId;
  if (lastPhotoId) {
    last.append("Last photo: ", noteControls(lastPhotoId, true));
    const sc = startControls(lastPhotoId);
    if (sc) last.append(sc);
  }
  const list = document.getElementById("queue");
  list.replaceChildren();
  for (const item of items) {
    const li = document.createElement("li");
    const w = waiting.get(item.id);
    if (item.error) li.textContent = `Not saved: ${item.error}`;
    else if (item.id === uploadingId) li.textContent = "Uploading…";
    else if (held.has(item.id)) li.textContent = warned && warned.id === item.id ? "Waiting for you: keep or retake" : "Checking the photo…";
    else if (w) li.textContent = `Waiting to upload: ${w.reason} (tried ${agoText(Date.now() - w.at)})`;
    else li.textContent = "Waiting to upload";
    if (item.error) li.className = "error";
    const drop = document.createElement("button"); // a test shot or a mistake: drop it before it uploads
    drop.type = "button";
    drop.className = "link";
    drop.textContent = "Remove";
    drop.addEventListener("click", () => dropPhoto(item.id));
    li.append(" ", drop);
    const fl = faceLine(item.id);
    if (fl) li.append(fl);
    if (!item.error && item.id !== lastPhotoId) {
      li.append(noteControls(item.id));
      const sc = startControls(item.id);
      if (sc) li.append(sc);
    }
    list.append(li);
  }
  for (const id of saved) {
    const li = document.createElement("li");
    li.textContent = `Saved ${id}`;
    const fl = faceLine(id);
    if (fl) li.append(fl);
    if (id !== lastPhotoId) {
      li.append(noteControls(id));
      const sc = startControls(id);
      if (sc) li.append(sc);
    }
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
  await notesDb.open();
  await loadNotes();
  await startsDb.open();
  await loadStarts();
  document.getElementById("starts-img").addEventListener("click", tapStart);
  document.getElementById("starts-skip").addEventListener("click", skipStart);
  document.getElementById("starts-undo").addEventListener("click", undoStart);
  document.getElementById("starts-done").addEventListener("click", finishStarts);
  loadFace();
  renderFace();
  document.getElementById("face-start").addEventListener("click", startFace);
  document.getElementById("face-cancel").addEventListener("click", endFace);
  document.getElementById("face-done").addEventListener("click", endFace);
  loadClimbs();
  loadTodo();
  const fixLine = document.getElementById("fix");
  const pretendAt = typeof pretend === "undefined" ? null : await pretend.setup(me, "capture");
  sensors.watch((text) => { fixLine.textContent = text; renderNear(); }, pretendAt);
  document.querySelector("label[for=camera]").addEventListener("click", () => sensors.askCompass());
  document.getElementById("search").addEventListener("input", (e) => search(e.target.value));
  const took = async (f, fromLibrary) => {
    const now = Date.now();
    if (warned) release(warned.id, true); // a new photo instead of an answer: the last one is kept
    if (tapping) await finishStarts(); // the next photo: the last one's taps are kept
    document.getElementById("status").textContent = "Saving on this phone…";
    const facts = fromLibrary ? await exifFacts(f) : null;
    const library = facts ? { gps: facts.gps, takenAt: takenAt(f, now, facts.takenAt) } : null;
    const item = record(await prepare(f), now, library);
    faceTook(item);
    if (item.face_role === "key") keyFeatures = new Promise((ok) => { keyReady = ok; });
    held.add(item.id); // before it's queued, so an upload already running can't take it
    try {
      await queue.put(item);
    } catch (_) {
      // A private tab: the photo can't wait here for its upload, so it's gone.
      held.delete(item.id);
      document.getElementById("status").textContent = CANT_SAVE_PHOTOS;
      return;
    }
    lastPhotoId = item.id;
    const climbs = startOrder(item.targets);
    if (climbs.length) keepShot(item.id, item.blob, climbs);
    await render();
    flush();
    await check(item, fromLibrary ? "library" : "camera");
  };
  document.getElementById("photo-keep").addEventListener("click", () => { if (warned) release(warned.id); });
  document.getElementById("photo-retake").addEventListener("click", () => {
    if (!warned) return;
    const { id, input } = warned;
    // Open the camera first, inside the tap: a browser only lets a tap open it.
    document.getElementById(input).click();
    dropPhoto(id);
  });
  // The features are read with the extraction module where it's on: load it now,
  // so the first photo doesn't wait for it.
  phone.warm();
  // Is the wall already covered from here? (offline.js, issue 168)
  if (typeof coverageCheck !== "undefined") {
    if (typeof offline !== "undefined") offline.load();
    document.getElementById("coverage-camera").addEventListener("change", async (e) => {
      const f = e.target.files[0];
      e.target.value = "";
      if (f) await checkCoverage(f);
    });
  }
  for (const id of ["camera", "library"]) {
    document.getElementById(id).addEventListener("change", async (e) => {
      const f = e.target.files[0];
      e.target.value = "";
      if (f) await took(f, id === "library");
    });
  }
  // Try again as soon as there's a reason to: signal back, or the page shown
  // again (Android freezes a hidden tab's timers, so the 30 s retry can stall).
  window.addEventListener("online", flush);
  window.addEventListener("online", loadTodo);
  // The service worker saved or refused a photo in the background: show it.
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.addEventListener("message", (e) => {
      const m = e.data || {};
      if (!m.capture) return;
      waiting.delete(m.id);
      if (m.capture === "saved" && m.saved && !saved.includes(m.saved)) saved.push(m.saved);
      if (!flushing) render();
      if (m.capture === "saved") { flushNotes(); flushStarts(); } // its note and starts can go now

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
  // Every button and photo input listens now (tests wait for this).
  document.body.dataset.ready = "true";
  flush();
})();
