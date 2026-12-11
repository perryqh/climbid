"use strict";

// Long side of the photo we upload, in pixels. The matcher works at this size
// (WORK_SIZE in its features code) and scales anything bigger down to it, so a
// bigger upload only costs signal. A test keeps the two equal.
const MAX_EDGE = 1600;
// JPEG quality of that copy. On the 2026-12-02 field photos, 0.75 and 0.85 gave
// the same answers as the originals, at about a tenth of the bytes.
const QUALITY = 0.8;
// The server's limit for one photo (MAX_PHOTO_BYTES).
const MAX_ORIGINAL = 15 * 1024 * 1024;
// Mean brightness (0 to 255) below which a photo is too dark to match.
const TOO_DARK = 35;

/**
 * The photo upright (browsers apply EXIF orientation), at most MAX_EDGE on its
 * long side: {blob}, a JPEG, and with `pixels`, also {image}, its ImageData,
 * for reading features on the phone.
 */
async function shrink(file, pixels) {
  const bmp = await createImageBitmap(file);
  const scale = Math.min(1, MAX_EDGE / Math.max(bmp.width, bmp.height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.round(bmp.width * scale);
  canvas.height = Math.round(bmp.height * scale);
  const ctx = canvas.getContext("2d");
  // The default ("low") aliases a 4000 px photo badly on the way down to 1600.
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bmp, 0, 0, canvas.width, canvas.height);
  bmp.close();
  const image = pixels ? ctx.getImageData(0, 0, canvas.width, canvas.height) : null;
  const blob = await new Promise((ok, fail) => canvas.toBlob((b) => (b ? ok(b) : fail(new Error("toBlob"))), "image/jpeg", QUALITY));
  return { blob, image };
}

// ---- Features read on the phone (issue 151) ----
//
// For whoever /web/me says (phone_features), the page reads the photo's
// features itself with the same extraction the server runs, built for the
// browser, and uploads those (about 300 KB) instead of the photo. The photo
// stays on the phone unless the climber chooses to keep it, report it or
// share it. Anything that goes wrong sends the photo, as before: no module
// (it didn't load, or this browser has no WebAssembly SIMD), a photo taken
// before the module is ready, a slow phone, or the server refusing features.

// Longest a photo's features may take. Past this the photo goes instead, and
// this visit stops trying: a phone that slow is better off sending photos.
const EXTRACT_BUDGET_MS = 3000;
// A tiny module that only validates where WebAssembly SIMD is supported
// (tract needs it), from wasm-feature-detect.
const SIMD_TEST = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11]);

const phone = {
  worker: null,
  loading: null,
  ready: false,
  /** Why it's off for the rest of this visit, once it is, and the error if any: shown nowhere, read by tests. */
  off: null,
  error: null,
  calls: new Map(),
  seq: 0,

  /** Whether this account, in this browser, reads features on the phone. */
  wanted() {
    const w = climbid.who;
    if (!w || !w.phone_features || !w.extract_js || !w.extract_wasm || this.off) return false;
    let simd = false;
    try { simd = typeof Worker !== "undefined" && typeof WebAssembly === "object" && WebAssembly.validate(SIMD_TEST); } catch (_) { /* no WebAssembly */ }
    if (!simd) { this.off = "no_simd"; return false; }
    return true;
  },

  call(op, data, transfer) {
    return new Promise((ok, fail) => {
      const id = ++this.seq;
      this.calls.set(id, { ok, fail });
      this.worker.postMessage({ id, op, ...data }, transfer || []);
    });
  },

  /** Starts the worker and loads the module, once. Resolves whether it's ready. */
  load() {
    if (!this.wanted()) return Promise.resolve(false);
    if (!this.loading) {
      this.worker = new Worker("/web/extract-worker.js");
      this.worker.onmessage = (e) => {
        const c = this.calls.get(e.data.id);
        if (!c) return;
        this.calls.delete(e.data.id);
        if (e.data.ok) c.ok(e.data); else c.fail(new Error(e.data.error));
      };
      this.worker.onerror = () => this.stop("worker_failed");
      const w = climbid.who;
      this.loading = this.call("load", { js: w.extract_js, wasm: w.extract_wasm })
        .then(() => { this.ready = true; return true; }, (e) => { this.error = e.message; this.stop("load_failed"); return false; });
    }
    return this.loading;
  },

  /** Loads the module and readies the network for upright and sideways photos. */
  warm() {
    this.load().then((ok) => {
      if (!ok) return;
      for (const [width, height] of [[1200, 1600], [1600, 1200]]) this.call("warm", { width, height }).catch(() => {});
    });
  },

  /** Turns it off for this visit, ending the worker and anything it was doing. */
  stop(reason) {
    this.off = this.off || reason;
    if (this.worker) this.worker.terminate();
    this.worker = null;
    this.ready = false;
    for (const c of this.calls.values()) c.fail(new Error(reason));
    this.calls.clear();
  },

  /**
   * The features of `image` (ImageData) as XFD1 bytes, with how long they took:
   * {bytes, ms}. Null to send the photo instead.
   */
  async extract(image) {
    if (!this.wanted()) return null;
    if (!this.ready) { this.load(); return null; } // not this photo: it would wait for the download
    const started = performance.now();
    let timer;
    const late = new Promise((_, fail) => { timer = setTimeout(() => fail(new Error("slow")), EXTRACT_BUDGET_MS); });
    try {
      const msg = { width: image.width, height: image.height, pixels: image.data.buffer };
      const r = await Promise.race([this.call("extract", msg, [image.data.buffer]), late]);
      return { bytes: new Uint8Array(r.features), ms: Math.round(performance.now() - started) };
    } catch (e) {
      if (e.message === "slow" || !this.worker) this.stop("slow");
      return null; // one photo it couldn't read: the photo goes, and the next one tries again
    } finally {
      clearTimeout(timer);
    }
  },
};

/** SHA-256 of `blob` as hex: what a later "keep this photo" will be checked against. */
async function sha256Hex(blob) {
  const d = new Uint8Array(await crypto.subtle.digest("SHA-256", await blob.arrayBuffer()));
  return Array.from(d, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** Mean brightness of the photo, from a 32 x 32 copy. Null if it can't be read. */
async function brightness(blob) {
  try {
    const bmp = await createImageBitmap(blob, { resizeWidth: 32, resizeHeight: 32 });
    const c = document.createElement("canvas");
    c.width = c.height = 32;
    const ctx = c.getContext("2d");
    ctx.drawImage(bmp, 0, 0);
    bmp.close();
    const d = ctx.getImageData(0, 0, 32, 32).data;
    let sum = 0;
    for (let i = 0; i < d.length; i += 4) sum += 0.2126 * d[i] + 0.7152 * d[i + 1] + 0.0722 * d[i + 2];
    return sum / (d.length / 4);
  } catch (_) {
    return null;
  }
}

// What the server's `retake` codes mean for the next photo.
const RETAKE = {
  more_rock: "There isn't much rock in that photo. Fill the frame with the wall, with as little sky and trees as you can.",
  step_back: "Nearly recognised. Step back to get more of the wall in, and shoot it straight on.",
  no_location: "The photo had no location. Allow location for ClimbID and take the photo here, or pick a photo that has its location.",
  poor_location: "Your location is rough, and there are no reference photos near it. Wait a few seconds for a better fix, then try again.",
  different_angle: "Try again from another spot, with something distinctive in frame: a roof, a big crack, a corner or the top of the wall.",
};

const MESSAGES = {
  no_match: "No match.",
  no_coverage: "No reference photos near here yet.",
};

/**
 * The photo to send, at most MAX_EDGE on its long side. If the browser can't
 * shrink it, or the original is already smaller, the original goes (when the
 * server would take it).
 */
async function prepare(file) {
  let small = null;
  try {
    small = await shrink(file, phone.wanted());
  } catch (_) {
    // An image the browser can't decode; the server will say what's wrong with it.
  }
  const image = small ? small.image : null;
  const original = file.type === "image/jpeg" && file.size <= MAX_ORIGINAL;
  if (small && !(original && file.size <= small.blob.size)) return { blob: small.blob, image };
  return { blob: file, image };
}

/**
 * One identify request, everything it needs taken when the photo was taken.
 *
 * A photo from the library was taken somewhere else, maybe days ago, so where the
 * phone is now says nothing about it: it goes with its own EXIF location, read
 * here because the smaller copy loses its EXIF, and none of ours.
 */
async function request(file, fromLibrary) {
  const [{ blob, image }, own] = await Promise.all([prepare(file), fromLibrary ? exifGps(file) : null]);
  const { fix, heading } = sensors;
  const item = { id: `${Date.now()}_${Math.random().toString(36).slice(2, 8)}`, at: Date.now(), blob, fromLibrary };
  // Read on the phone in send(), then dropped: never stored.
  if (image) item.image = image;
  if (fromLibrary && own) Object.assign(item, { lat: own.lat, lng: own.lng });
  if (!fromLibrary && fix) Object.assign(item, { lat: fix.lat, lng: fix.lng, accuracy_m: fix.accuracy_m });
  // Kept with the answer, so a suggestion or report from it says so (pretend.js).
  if (!fromLibrary && fix && fix.pretend) item.pretend = true;
  if (!fromLibrary && heading != null) item.heading_deg = heading;
  return item;
}

function clearAnswer() {
  document.getElementById("result").hidden = true;
  document.getElementById("hint").hidden = true;
  document.getElementById("suggestions").hidden = true;
  document.getElementById("report-slot").replaceChildren();
}

/** Shows an answer. `dark`: the photo's brightness was under TOO_DARK. */
function show(item, resp, secs, dark) {
  const status = document.getElementById("status");
  const result = document.getElementById("result");
  const hint = document.getElementById("hint");
  const sugg = document.getElementById("suggestions");
  clearAnswer();
  const shot = document.getElementById("shot");
  if (shot.src) URL.revokeObjectURL(shot.src);
  shot.src = URL.createObjectURL(item.blob);
  drawAnswer(resp, document.getElementById("lines"), document.getElementById("climbs"));
  addSendToggles(resp, document.getElementById("climbs"));
  const matched = resp.status === "match";
  result.hidden = resp.climbs.length === 0;
  const when = Date.now() - item.at > 60000 ? ` (photo from ${whenText(item.at)})` : "";
  if (matched) {
    const n = resp.climbs.length;
    const wall = resp.area_name ? `${resp.area_name}: ` : "";
    status.textContent = `${wall}${n} climb${n === 1 ? "" : "s"}${secs ? ` · ${secs} s` : ""}. Tap one to highlight it.${when}`;
  } else {
    status.textContent = (MESSAGES[resp.status] || resp.status) + when;
    const text = dark ? "The photo is very dark. Try again with more light on the wall, or face away from the sun." : RETAKE[resp.retake];
    if (text) { hint.textContent = text; hint.hidden = false; }
    const named = (resp.suggestions || []).filter((s) => s.name);
    if (resp.suggestions && resp.suggestions.length) {
      sugg.replaceChildren();
      const head = document.createElement("li");
      head.className = "muted";
      head.textContent = named.length ? "Not sure. It might be one of these:" : `Not sure. It might be one of ${resp.suggestions.length} nearby walls.`;
      sugg.append(head);
      for (const s of named) {
        const li = document.createElement("li");
        li.textContent = s.name;
        sugg.append(li);
      }
      sugg.hidden = false;
    }
  }
  // Anyone can draw or fix the lines on their photo, whatever the answer.
  const slot = document.getElementById("report-slot");
  const entry = { ...item, resp };
  // A photo matched only just (a new angle or new light): offer it as a reference photo.
  // (reference.js; a page kept offline from before it existed has none.)
  const offer = typeof referenceOffer === "function" ? referenceOffer(entry) : null;
  if (offer) slot.append(offer);
  // The photo with its lines as one image to send, drawn here on the phone.
  if (resp.climbs.length) slot.append(shareButton(entry));
  slot.append(linesButton(entry));
  // Flag a wrong answer. A no-coverage answer has nothing to be wrong about.
  if (resp.status !== "no_coverage") slot.append(reportButton(entry, slot));
  else slot.append(coverageLink(entry));
  // No wall found: offer to keep the photo, so an admin can add the wall.
  const keep = keepOffer(entry);
  if (keep) slot.prepend(keep);
}

/**
 * When Identify found no wall, the answer (`keep_later_days`) lets the climber
 * keep the photo on ClimbID, to help add the wall. Off unless they tick the box
 * and tap Keep: the server threw its copy away with the answer, so only then
 * does the same photo go up again. Null when there's no offer.
 */
function keepOffer(entry) {
  const resp = entry.resp;
  const days = resp.keep_later_days;
  if (!days || resp.status === "match" || resp.photo_kept || !entry.blob) return null;
  const box = document.createElement("div");
  box.className = "field offer keep-offer";
  const what = document.createElement("p");
  what.textContent = `Your photo can help ClimbID learn this wall. If you keep it, ClimbID's admins can see it and use it to add the wall. It's deleted after ${days} days.`;
  const label = document.createElement("label");
  label.className = "choice";
  const tick = document.createElement("input");
  tick.type = "checkbox";
  tick.className = "keep-tick";
  label.append(tick, " Keep this photo to help improve ClimbID");
  const send = document.createElement("button");
  send.type = "button";
  send.className = "button keep-send";
  send.textContent = "Keep photo";
  send.disabled = true;
  const status = document.createElement("p");
  status.className = "muted keep-status";
  status.setAttribute("role", "status");
  box.append(what, label, send, status);
  tick.addEventListener("change", () => { send.disabled = !tick.checked; });
  send.addEventListener("click", async () => {
    // Checked again here: nothing goes up without the tick.
    if (!tick.checked) return;
    send.disabled = true;
    status.textContent = "Sending…";
    const form = new FormData();
    form.append("request_id", resp.request_id);
    for (const k of ["lat", "lng", "accuracy_m", "heading_deg"]) if (entry[k] != null) form.append(k, String(entry[k]));
    form.append("photo", entry.blob, "photo.jpg");
    let r;
    try {
      r = await climbid.call("/web/identify/keep", { method: "POST", body: form });
    } catch (e) {
      if (e.status === 410) {
        label.remove();
        send.remove();
        status.textContent = "It's too late to keep this one. Identify the photo again, then keep it.";
        return;
      }
      send.disabled = !tick.checked;
      status.textContent = e.status
        ? `Couldn't keep it: ${e.message}`
        : "No signal. Try again when you have a bar; the photo is still only on this phone.";
      return;
    }
    label.remove();
    send.remove();
    what.remove();
    status.textContent = `Thanks. Your photo is kept for ${r.keep_days} days to help add this wall.`;
  });
  return box;
}

// What the scan's caption says, and from how many seconds into the wait.
const SCAN_STEPS = [
  [0, "Sending your photo…"],
  [1.5, "Reading the rock…"],
  [4, "Looking for the wall…"],
  [8, "Tracing the climbs…"],
  [15, "Still working. Two bars can take a while…"],
];

/**
 * While a photo is being identified: the photo itself, a terracotta beam
 * sweeping over it, the points the matcher might find popping up, and a route
 * line drawing itself up the wall. Built once, on first use, under #status.
 */
const scan = {
  el: null,
  timers: [],
  url: null,

  build() {
    const fig = document.createElement("figure");
    fig.id = "scan";
    fig.className = "scan";
    fig.hidden = true;
    fig.innerHTML = `<div class="scan-photo"><img alt=""><svg class="scan-marks" aria-hidden="true"></svg><div class="scan-beam"></div></div>
<figcaption><svg class="scan-pin" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 22s-7-6.4-7-11.5a7 7 0 0 1 14 0C19 15.6 12 22 12 22z"/><path class="peak" d="M8.5 13 11 8l1.5 1.6L14 7l2 6z"/></svg><span class="scan-step"></span></figcaption>`;
    document.getElementById("status").after(fig);
    this.el = fig;
    const img = fig.querySelector("img");
    img.addEventListener("load", () => this.mark(img.naturalWidth, img.naturalHeight));
    img.addEventListener("error", () => { fig.classList.add("no-photo"); this.mark(4, 3); });
    return fig;
  },

  /** Points and a route line, in a viewBox shaped like the photo so circles stay round. */
  mark(w, h) {
    const W = 1000;
    const H = Math.round((W * h) / w) || 750;
    const svg = this.el.querySelector(".scan-marks");
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const rnd = (a, b) => a + Math.random() * (b - a);
    // A climb: from the base up and a little sideways, wandering as lines do.
    const x0 = rnd(0.3, 0.7) * W;
    const pts = [];
    for (let i = 0; i <= 6; i++) {
      const t = i / 6;
      pts.push([x0 + Math.sin(t * 5 + x0) * W * 0.05 + t * rnd(-0.08, 0.08) * W, H * (0.92 - 0.8 * t)]);
    }
    const d = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(0)} ${y.toFixed(0)}`).join(" ");
    let dots = "";
    for (let i = 0; i < 28; i++) {
      // Near the line, mostly: that's where the rock (and the texture) is.
      const near = i % 3 !== 0;
      const x = near ? x0 + rnd(-0.22, 0.22) * W : rnd(0.05, 0.95) * W;
      const y = rnd(0.1, 0.92) * H;
      dots += `<circle cx="${x.toFixed(0)}" cy="${y.toFixed(0)}" r="7" style="animation-delay:${(i * 0.11).toFixed(2)}s"/>`;
    }
    svg.innerHTML = `${dots}<path class="route halo" d="${d}" pathLength="100"/><path class="route" d="${d}" pathLength="100"/>`;
  },

  start(blob) {
    const fig = this.el || this.build();
    this.stop();
    fig.classList.remove("no-photo");
    this.url = URL.createObjectURL(blob);
    fig.querySelector("img").src = this.url;
    const step = fig.querySelector(".scan-step");
    for (const [at, text] of SCAN_STEPS) {
      this.timers.push(setTimeout(() => { step.textContent = text; }, at * 1000));
    }
    step.textContent = SCAN_STEPS[0][1];
    fig.hidden = false;
    // On a phone it opens below the photo buttons: bring it into view.
    fig.scrollIntoView({ block: "nearest", behavior: "smooth" });
  },

  stop() {
    for (const t of this.timers) clearTimeout(t);
    this.timers = [];
    if (!this.el) return;
    this.el.hidden = true;
    if (this.url) URL.revokeObjectURL(this.url);
    this.url = null;
  },
};

/** Sends `item` and shows the answer. Returns the sendIdentify result's kind. */
async function send(item) {
  const status = document.getElementById("status");
  const where = item.fromLibrary && item.lat != null ? ", with the photo's own location" : "";
  const started = performance.now();
  scan.start(item.blob);
  if (item.image) {
    status.textContent = "Reading the rock on your phone…";
    const image = item.image;
    delete item.image;
    const f = await phone.extract(image);
    if (f) {
      item.features = new Blob([f.bytes], { type: "application/octet-stream" });
      item.photo_sha256 = await sha256Hex(item.blob);
      item.extract_ms = f.ms;
    }
  }
  status.textContent = item.features
    ? `Identifying (${Math.round(item.features.size / 1024)} KB of features, read on your phone in ${(item.extract_ms / 1000).toFixed(1)} s${where})…`
    : `Identifying (${Math.round(item.blob.size / 1024)} KB${where})…`;
  let r, light;
  try {
    [r, light] = await Promise.all([sendIdentify(item), brightness(item.blob)]);
  } finally {
    scan.stop();
  }
  if (r.kind === "done") {
    show(item, r.resp, ((performance.now() - started) / 1000).toFixed(1), light != null && light < TOO_DARK);
  } else if (r.kind === "refused") {
    status.textContent = r.error.status === 503
      ? `The server is busy; try again in ${r.error.retryAfter || 5} s.`
      : `Couldn't identify: ${r.error.message}`;
  }
  return r.kind;
}

function renderWaiting(n) {
  const line = document.getElementById("waiting");
  line.hidden = n === 0;
  line.textContent = `${n} photo${n === 1 ? "" : "s"} waiting for signal. ${n === 1 ? "It" : "They"} will be identified when it's back, while ClimbID is open. Answers go to History.`;
}

async function identify(file, fromLibrary) {
  clearAnswer();
  document.getElementById("status").textContent = "Preparing photo…";
  const item = await request(file, fromLibrary);
  const r = await send(item);
  if (r !== "offline") return;
  const status = document.getElementById("status");
  if (!(await store.open())) { status.textContent = "No signal. Move for a bar and try again."; return; }
  await waitingQueue.add(item);
  status.textContent = "No signal. The photo is saved and will be identified when signal is back.";
}

let identifyStarted = false;

/**
 * Sets up the photo buttons, the location line and the waiting photos on this
 * page. The identify page calls it once someone is signed in; so does the home
 * page, which has the same buttons. Runs once per page load.
 */
async function startIdentify({ onWaiting } = {}) {
  if (identifyStarted) return;
  identifyStarted = true;
  const fixLine = document.getElementById("fix");
  const pretendAt = typeof pretend === "undefined" ? null : await pretend.setup(climbid.who, "identify");
  sensors.watch((text) => { fixLine.textContent = text; }, pretendAt);
  document.querySelector("label[for=camera]").addEventListener("click", () => { sensors.askCompass(); phone.warm(); });
  // Ready by the time the first photo is taken, usually: cached after the first visit.
  phone.warm();
  // Auto-shoot: a live view that takes the photo once the phone is steady on rock.
  const auto = document.getElementById("autoshoot");
  if (auto && autoshoot.available()) {
    auto.hidden = false;
    auto.addEventListener("click", () => {
      sensors.askCompass();
      phone.warm();
      clearAnswer();
      autoshoot.open({
        onShot: (file) => identify(file, false),
        onFail: (text) => { document.getElementById("status").textContent = text; },
      });
    });
  }
  for (const id of ["camera", "library"]) {
    document.getElementById(id).addEventListener("change", (e) => {
      const f = e.target.files[0];
      if (f) identify(f, id === "library");
      e.target.value = "";
    });
  }
  waitingQueue.onChange = (n) => {
    renderWaiting(n);
    if (onWaiting) onWaiting(n);
  };
  // A photo that waited shows its answer here; the newest one stays on screen.
  waitingQueue.onDone = (item, resp) => show(item, resp, null, false);
  await waitingQueue.start();
}

if (document.body.dataset.page === "identify") {
  (async () => {
    if (await climbid.requireSignIn()) await startIdentify();
  })();
}
