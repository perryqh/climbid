"use strict";

// ---- Offline identify (issue 167) ----
//
// For whoever /web/me says (offline_identify), the Coverage page offers each
// crag ClimbID has reference photos for as a download: its bundle, from
// /web/offline/crags/{uuid}, holds what identify reads from each reference photo
// (features, wall, GPS, lines) and no photos. Bundles are kept here in IndexedDB
// ("climbid-offline"). Identify then loads them into the extraction module's
// worker (phone.js) and, when a downloaded crag covers where the photo was taken,
// answers on the phone with the same matcher the server runs: a match uploads
// nothing. Short of a match it asks the server as before, which also tries
// walls far from the fix. With no signal it answers from whatever crags it
// holds, and anything short of a match also waits for the server.

/** An answer from crags this many days old says so. */
const OFFLINE_STALE_DAYS = 14;

const offline = {
  db: null,
  /** Whether the worker holds every stored bundle (this visit). */
  loaded: null,

  /** Whether this account may download crags, in this browser. */
  allowed() {
    const w = climbid.who;
    return !!(w && w.offline_identify && typeof indexedDB !== "undefined");
  },

  async open() {
    if (this.db) return this.db;
    try {
      this.db = await new Promise((ok, fail) => {
        const r = indexedDB.open("climbid-offline", 1);
        r.onupgradeneeded = () => r.result.createObjectStore("crags", { keyPath: "crag_uuid" });
        r.onsuccess = () => {
          r.result.onversionchange = () => { r.result.close(); this.db = null; };
          ok(r.result);
        };
        r.onerror = () => fail(r.error);
        r.onblocked = () => fail(new Error("blocked"));
      });
    } catch (_) {
      this.db = null; // private mode: nothing can be downloaded
    }
    return this.db;
  },

  tx(mode, fn) {
    return new Promise((ok, fail) => {
      const t = this.db.transaction("crags", mode);
      const r = fn(t.objectStore("crags"));
      t.oncomplete = () => ok(r && r.result);
      t.onerror = () => fail(t.error);
      t.onabort = () => fail(t.error);
    });
  },

  /** The crags downloaded, without their bytes: [{crag_uuid, name, version, built_at, references, bytes_len, at}]. */
  async list() {
    if (!(await this.open())) return [];
    const all = await this.tx("readonly", (s) => s.getAll());
    return all.map(({ bytes, ...rest }) => rest).sort((a, b) => a.name.localeCompare(b.name));
  },

  /**
   * Downloads crag `c` (an entry from /web/offline/crags) and keeps it,
   * replacing an older copy. Resolves the kept entry.
   */
  async download(c) {
    if (!(await this.open())) throw new Error("This browser can't keep downloads (private mode?).");
    const r = await fetch(`/web/offline/crags/${encodeURIComponent(c.crag_uuid)}`, { credentials: "same-origin" });
    if (!r.ok) {
      let msg = `HTTP ${r.status}`;
      try { msg = (await r.json()).error.message; } catch (_) { /* not JSON */ }
      const e = new Error(msg);
      e.status = r.status;
      throw e;
    }
    const bytes = await r.arrayBuffer();
    const version = (r.headers.get("ETag") || "").replace(/"/g, "") || c.version;
    const entry = {
      crag_uuid: c.crag_uuid, name: c.name, version, references: c.references,
      bytes_len: bytes.byteLength, at: Date.now(), bytes,
    };
    await this.tx("readwrite", (s) => s.put(entry));
    // A worker already holding crags takes the new copy now.
    if (this.loaded && typeof phone !== "undefined" && phone.ready) {
      try { await phone.call("offline_add", { bytes: bytes.slice(0) }); } catch (_) { this.loaded = null; }
    }
    const { bytes: _, ...rest } = entry;
    return rest;
  },

  async remove(uuid) {
    if (!(await this.open())) return;
    await this.tx("readwrite", (s) => s.delete(uuid));
    if (this.loaded && typeof phone !== "undefined" && phone.ready) {
      try { await phone.call("offline_remove", { crag: uuid }); } catch (_) { this.loaded = null; }
    }
  },

  /** Forgets every download (sign-out: the next person may not be allowed them). */
  async clear() {
    if (this.db) { this.db.close(); this.db = null; }
    this.loaded = null;
    try {
      await new Promise((ok) => {
        const r = indexedDB.deleteDatabase("climbid-offline");
        r.onsuccess = r.onerror = r.onblocked = () => ok();
      });
    } catch (_) { /* nothing was kept */ }
  },

  /**
   * Loads the module (phone.js) and every downloaded crag into it, once per
   * visit. Resolves how many crags it holds (0: identify goes to the server).
   */
  load() {
    if (!this.allowed() || typeof phone === "undefined") return Promise.resolve(0);
    if (!this.loaded) {
      this.loaded = (async () => {
        if (!(await this.open())) return 0;
        const all = await this.tx("readonly", (s) => s.getAll());
        if (!all.length || !(await phone.load())) return 0;
        let n = 0;
        for (const c of all) {
          try {
            await phone.call("offline_add", { bytes: c.bytes });
            n++;
          } catch (_) {
            // From an older format, or damaged: drop it; Coverage offers it again.
            await this.tx("readwrite", (s) => s.delete(c.crag_uuid));
          }
        }
        return n;
      })().catch(() => 0);
    }
    return this.loaded;
  },

  /**
   * Identifies `features` (XFD1 bytes from phone.extract) on the phone, when
   * that's the thing to do: a downloaded crag covers `item`'s location, or
   * `noSignal` and some crag is held. Resolves the answer, shaped like the
   * server's (with on_phone), or null to ask the server.
   */
  async answer(features, item, noSignal) {
    if (!features || !(await this.load())) return null;
    const at = { lat: item.lat, lng: item.lng, accuracy_m: item.accuracy_m };
    try {
      if (!noSignal) {
        if (at.lat == null || at.lng == null) return null;
        const { covers } = await phone.call("offline_covers", at);
        if (!covers) return null;
      }
      const r = await phone.call("offline_identify", { features: features.slice(0).buffer, ...at });
      return JSON.parse(r.answer);
    } catch (_) {
      return null; // the server, then, as before
    }
  },

  /**
   * Looks closer on the phone (identify.js lookCloser): `crops` are
   * [{bytes, rect}], each crop's features and where it lies. As `answer`, null
   * when the crags held don't cover the fix (with signal) or anything fails.
   */
  async answerCrops(crops, item, noSignal) {
    if (!crops.length || !(await this.load())) return null;
    const at = { lat: item.lat, lng: item.lng, accuracy_m: item.accuracy_m };
    try {
      if (!noSignal) {
        if (at.lat == null || at.lng == null) return null;
        const { covers } = await phone.call("offline_covers", at);
        if (!covers) return null;
      }
      const lengths = crops.map((c) => c.bytes.length);
      const all = new Uint8Array(lengths.reduce((a, b) => a + b, 0));
      let o = 0;
      for (const c of crops) { all.set(c.bytes, o); o += c.bytes.length; }
      const rects = crops.flatMap((c) => c.rect);
      const r = await phone.call("offline_identify_crops", { features: all.buffer, lengths, rects, ...at }, [all.buffer]);
      return JSON.parse(r.answer);
    } catch (_) {
      return null;
    }
  },
};

/** Days since the oldest crag an on-phone answer used was built, or 0. */
function offlineAge(resp) {
  const times = (resp.crags || []).map((c) => Date.parse(c.built_at)).filter((t) => !Number.isNaN(t));
  if (!times.length) return 0;
  return Math.floor((Date.now() - Math.min(...times)) / 86400000);
}

/** What an on-phone answer adds to the status line. */
function offlineNote(resp) {
  if (!resp || !resp.on_phone) return "";
  const age = offlineAge(resp);
  return age >= OFFLINE_STALE_DAYS
    ? ` Answered on your phone from a download ${age} days old: update it on Coverage when you have signal.`
    : " Answered on your phone.";
}

// ---- The Coverage page's "Offline crags" section ----

function offlineSize(bytes) {
  return bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

/**
 * Fills `box` (a section) with every crag this account may download: its size,
 * whether it's downloaded and current, and Download / Update / Remove. Crags
 * downloaded before still show, and can be removed, with no signal.
 */
async function renderOfflineCrags(box) {
  if (!offline.allowed()) { box.hidden = true; return; }
  box.hidden = false;
  box.replaceChildren();
  const h = document.createElement("h2");
  h.textContent = "Offline crags";
  const intro = document.createElement("p");
  intro.className = "muted";
  intro.textContent = "Download a crag on Wi-Fi and Identify works there with no signal. Your photo then stays on your phone. Downloads hold no photos.";
  const status = document.createElement("p");
  status.className = "muted offline-status";
  status.setAttribute("role", "status");
  const list = document.createElement("ul");
  list.className = "offline-crags";
  box.append(h, intro, list, status);

  const have = new Map((await offline.list()).map((c) => [c.crag_uuid, c]));
  let server = null;
  try {
    server = (await climbid.call("/web/offline/crags")).crags;
  } catch (e) {
    status.textContent = e.status ? `Couldn't list crags: ${e.message}` : "No signal: showing what's on this phone.";
  }
  const rows = server ? server.slice() : [];
  for (const c of have.values()) if (!rows.some((r) => r.crag_uuid === c.crag_uuid)) rows.push({ ...c, gone: !!server });
  if (!rows.length) { status.textContent = status.textContent || "No crags to download yet."; return; }

  for (const c of rows) {
    const mine = have.get(c.crag_uuid);
    const li = document.createElement("li");
    li.className = "offline-crag";
    li.dataset.crag = c.crag_uuid;
    const name = document.createElement("strong");
    name.textContent = c.name;
    const what = document.createElement("span");
    what.className = "muted offline-what";
    const parts = [`${c.references} reference photo${c.references === 1 ? "" : "s"}`, offlineSize(c.bytes || c.bytes_len || 0)];
    if (mine && c.gone) parts.push("no longer offered");
    else if (mine && server && mine.version !== c.version) parts.push("update available");
    else if (mine) parts.push(`downloaded ${new Date(mine.at).toLocaleDateString()}`);
    what.textContent = ` · ${parts.join(" · ")}`;
    li.append(name, what, " ");
    const button = (label, cls, fn) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = `link ${cls}`;
      b.textContent = label;
      b.addEventListener("click", async () => {
        for (const x of li.querySelectorAll("button")) x.disabled = true;
        try {
          await fn();
          await renderOfflineCrags(box);
        } catch (e) {
          status.textContent = e.status ? `Couldn't download ${c.name}: ${e.message}` : `Couldn't download ${c.name}: no signal.`;
          for (const x of li.querySelectorAll("button")) x.disabled = false;
        }
      });
      li.append(b, " ");
    };
    if (!c.gone && (!mine || (server && mine.version !== c.version))) {
      button(mine ? "Update" : "Download", mine ? "offline-update" : "offline-download", async () => {
        status.textContent = `Downloading ${c.name}…`;
        await offline.download(c);
        status.textContent = `${c.name} is on your phone.`;
      });
    }
    if (mine) button("Remove", "offline-remove", () => offline.remove(c.crag_uuid));
    list.append(li);
  }
}

// ---- Field Mode: is the wall already covered from here? (issue 168) ----
//
// The crag admin points the phone at a wall and takes a photo just for this
// check; it isn't kept or added. Identify's own answer decides, so "covered"
// means exactly what Identify will do for a climber standing here: a match
// with a wide spread is well covered, a match that only just verified (the
// answer's new_view) is only just covered, a miss with references nearby is
// not covered, and no_coverage means nothing is here yet. A downloaded crag
// answers on the phone (offline.answer); otherwise the server does, through
// the identify route, and keeps nothing.

const coverageCheck = {
  /** The verdict an identify answer gives: "well", "just", "not" or "none". */
  verdict(resp) {
    if (!resp) return null;
    if (resp.status === "match") return resp.new_view ? "just" : "well";
    if (resp.status === "no_coverage") return "none";
    return "not";
  },

  /** Words for a verdict and its answer, to show the admin. */
  words(verdict, resp) {
    const text = {
      well: "Well covered from here. Identify matches this view with room to spare, so another reference photo from here adds little.",
      just: "Only just covered from here. Identify matches this view, but barely: a reference photo from here would help.",
      not: "Not covered from here. There are reference photos nearby, but none matches this view: a reference photo from here is needed.",
      none: "Nothing here yet. No reference photos are near this spot, so photos from here start this wall.",
      no_signal: "No signal, and no downloaded crag covers this spot, so coverage can't be checked here. Download the crag on Coverage first.",
      failed: "Couldn't check coverage just now. Try again in a moment.",
    }[verdict] || "";
    const names = resp && resp.climbs ? resp.climbs.map((c) => c.name).filter(Boolean) : [];
    const lines = names.length ? ` Lines already here: ${names.join(", ")}.` : "";
    const where = resp && resp.area_name ? ` (${resp.area_name})` : "";
    const how = resp && resp.on_phone ? " Checked on your phone." : "";
    return text + (verdict === "well" || verdict === "just" ? where : "") + lines + how;
  },

  /**
   * Checks a photo (a Blob) taken at `at` ({lat, lng, accuracy_m}):
   * {verdict, resp}. Reads its features on the phone when it can.
   */
  async run(blob, at) {
    const bmp = await createImageBitmap(blob);
    const scale = Math.min(1, 1600 / Math.max(bmp.width, bmp.height));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bmp.width * scale));
    canvas.height = Math.max(1, Math.round(bmp.height * scale));
    const ctx = canvas.getContext("2d");
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(bmp, 0, 0, canvas.width, canvas.height);
    bmp.close();
    const small = await new Promise((ok) => canvas.toBlob(ok, "image/jpeg", 0.8));
    let bytes = null;
    if (typeof phone !== "undefined" && phone.wanted()) {
      const f = await phone.extract(ctx.getImageData(0, 0, canvas.width, canvas.height));
      if (f) bytes = f.bytes;
    }
    const local = await offline.answer(bytes, at, false);
    if (local && local.status === "match") return { verdict: this.verdict(local), resp: local };
    const form = new FormData();
    if (bytes && climbid.who && climbid.who.phone_features) form.append("features", new Blob([bytes]), "features.xfd");
    else form.append("photo", small || blob, "photo.jpg");
    for (const k of ["lat", "lng", "accuracy_m"]) if (at[k] != null) form.append(k, String(at[k]));
    try {
      const resp = await climbid.call("/web/identify", { method: "POST", body: form });
      return { verdict: this.verdict(resp), resp };
    } catch (e) {
      if (e.status) return { verdict: "failed", resp: null, error: e.message };
      const held = local || (await offline.answer(bytes, at, true));
      return held ? { verdict: this.verdict(held), resp: held } : { verdict: "no_signal", resp: null };
    }
  },
};

if (typeof module !== "undefined") module.exports = { coverageCheck, offlineAge, offlineNote, offlineSize }; // node unit tests
