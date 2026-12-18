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

// Features read on the phone (issue 151): `phone`, in phone.js.

// "Look closer" (contract 2.4): after a miss, these parts of the full-resolution
// photo, as x, y, w, h fractions, are read on the phone and asked about again.
// A wall far away fills few pixels once the photo is shrunk to MAX_EDGE; each
// crop shows it about 1.8x larger, and without most of the rock in front.
// Top first: a far wall usually sits above whatever is in front of it.
const CLOSER_CROPS = [[0, 0, 0.55, 0.55], [0.45, 0, 0.55, 0.55], [0, 0.45, 0.55, 0.55], [0.45, 0.45, 0.55, 0.55]];
// Only a photo at least this long on its long side is worth a closer look: a
// crop of a smaller one has no more detail than the photo at MAX_EDGE.
const CLOSER_MIN_EDGE = 2400;

/** One crop of `bmp` (an ImageBitmap), at most MAX_EDGE on its long side, as ImageData. */
function cropImage(bmp, [x, y, w, h]) {
  const sx = Math.round(x * bmp.width), sy = Math.round(y * bmp.height);
  const sw = Math.round(w * bmp.width), sh = Math.round(h * bmp.height);
  const scale = Math.min(1, MAX_EDGE / Math.max(sw, sh));
  const canvas = document.createElement("canvas");
  canvas.width = Math.round(sw * scale);
  canvas.height = Math.round(sh * scale);
  const ctx = canvas.getContext("2d");
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bmp, sx, sy, sw, sh, 0, 0, canvas.width, canvas.height);
  return ctx.getImageData(0, 0, canvas.width, canvas.height);
}

/**
 * Looks closer at a photo that matched nothing: reads CLOSER_CROPS of the
 * original `file` on the phone and asks about them, the crags on this phone
 * first, then (with signal) the server. Resolves the answer, or null when
 * there's nothing to look closer with (no module, a small photo, a read that
 * failed, no answer).
 */
async function lookCloser(item, file, noSignal) {
  if (!file || !phone.ready) return null;
  const toServer = !noSignal && climbid.who && climbid.who.phone_features;
  const onPhone = typeof offline !== "undefined" && offline.loaded;
  if (!toServer && !onPhone) return null;
  let bmp;
  try {
    bmp = await createImageBitmap(file);
  } catch (_) {
    return null;
  }
  const crops = [];
  try {
    if (Math.max(bmp.width, bmp.height) < CLOSER_MIN_EDGE) return null;
    document.getElementById("status").textContent = "No match yet. Looking closer at the photo…";
    for (const rect of CLOSER_CROPS) {
      const f = await phone.extract(cropImage(bmp, rect));
      if (!f) return null;
      crops.push({ bytes: f.bytes, rect });
    }
  } finally {
    bmp.close();
  }
  const local = onPhone ? await offline.answerCrops(crops, item, noSignal) : null;
  if (local && (local.status === "match" || !toServer)) return local;
  if (!toServer) return null;
  try {
    return await climbid.call("/web/identify", { method: "POST", body: cropsForm(item, crops) });
  } catch (_) {
    return null; // the answer to the photo as taken stands
  }
}

/** The form for a closer look: each crop's features with where it lies. */
function cropsForm(item, crops) {
  const form = new FormData();
  for (const c of crops) {
    form.append("crop", new Blob([c.bytes], { type: "application/octet-stream" }), "crop.xfd");
    form.append("crop_rect", c.rect.join(","));
  }
  if (item.photo_sha256) form.append("photo_sha256", item.photo_sha256);
  for (const k of ["lat", "lng", "accuracy_m", "heading_deg"]) {
    if (item[k] != null) form.append(k, String(item[k]));
  }
  return form;
}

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

// What the server's `retake` codes mean for the next photo (contract 2.6.0).
// The framing codes (step_*, turn_*, aim_*) come with a "not sure" answer,
// so they start "Nearly recognised"; aim_lower can also mean sky at the top.
const RETAKE = {
  more_rock: "There isn't much rock in that photo. Fill the frame with the wall, with as little sky and trees as you can.",
  blurry: "The photo looks blurry, so the rock's detail is faint. Hold still, tap the wall to focus, and try again.",
  step_back: "Nearly recognised. Step back to get more of the wall in, and shoot it straight on.",
  step_closer: "Nearly recognised, but the wall looks small in the photo. Walk closer, or zoom in, so it fills more of the frame.",
  turn_left: "Nearly recognised. The wall carries on to the left of your photo: turn a little left and try again.",
  turn_right: "Nearly recognised. The wall carries on to the right of your photo: turn a little right and try again.",
  aim_higher: "Nearly recognised. The wall carries on above your photo: aim a little higher and try again.",
  aim_lower: "Aim a little lower and try again: the top of your photo has little or no rock in it, so more of the wall fits in the frame.",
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
  let note = typeof offlineNote === "function" ? offlineNote(resp) : "";
  if (store.notKept === item.id) note += ` Not kept in History: ${CANT_SAVE_PHOTOS}`;
  if (matched) {
    const n = resp.climbs.length;
    const rest = `${n} climb${n === 1 ? "" : "s"}${secs ? ` · ${secs} s` : ""}. Tap one to pick it out.${when}${note}`;
    if (resp.area_name) {
      const wall = document.createElement("strong");
      wall.className = "answer-wall";
      wall.textContent = resp.area_name;
      status.replaceChildren(wall, rest);
    } else {
      status.textContent = rest;
    }
  } else {
    status.textContent = (MESSAGES[resp.status] || resp.status) + when + note;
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
  // No wall found: offer a closer look at the photo by a vision model, first.
  const coach = coachOffer(entry);
  if (coach) slot.prepend(coach);
  bringAnswerIntoView();
}

/**
 * Lets the answer fill the screen: on Home the hero shrinks to one row of
 * buttons (Take another, Library), and the page scrolls to it, so the wall and
 * its lines are what the climber sees first.
 */
function bringAnswerIntoView() {
  const hero = document.querySelector(".hero");
  if (hero) hero.classList.add("compact");
  const top = hero || document.getElementById("status");
  const smooth = !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  top.scrollIntoView({ block: "start", behavior: smooth ? "smooth" : "auto" });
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

/**
 * When Identify found no wall and the server coaches photos (`coach_left`),
 * "Ask what went wrong" sends the same photo once to a vision model, which
 * says what to change. Nothing goes up until the climber taps it; the server
 * doesn't keep the photo or the advice. Null when there's no offer: a match,
 * an answer made on the phone, or coaching off.
 */
function coachOffer(entry) {
  const resp = entry.resp;
  const left = resp.coach_left;
  if (left == null || resp.status === "match" || !entry.blob) return null;
  const box = document.createElement("div");
  box.className = "field offer coach-offer";
  const what = document.createElement("p");
  what.className = "muted";
  const send = document.createElement("button");
  send.type = "button";
  send.className = "button coach-send";
  send.textContent = "Ask what went wrong";
  const status = document.createElement("p");
  status.className = "coach-status";
  status.setAttribute("role", "status");
  if (left <= 0) {
    what.textContent = "Photo coaching is used up for now. Try again tomorrow.";
    box.append(what);
    return box;
  }
  what.textContent = `Sends this photo to Anthropic's Claude to look at, for advice on your next one. ClimbID doesn't keep it. ${left} left today.`;
  box.append(send, what, status);
  send.addEventListener("click", async () => {
    send.disabled = true;
    status.textContent = "Looking at your photo…";
    const form = new FormData();
    form.append("request_id", resp.request_id);
    form.append("photo", entry.blob, "photo.jpg");
    let r;
    try {
      r = await climbid.call("/web/identify/coach", { method: "POST", body: form });
    } catch (e) {
      if (e.status === 410) {
        send.remove();
        what.remove();
        status.textContent = "Too late to ask about this one. Identify the photo again, then ask.";
        return;
      }
      if (e.status === 429 || (e.status === 503 && e.code === "resting")) {
        send.remove();
        what.remove();
        status.textContent = e.status === 429
          ? "You've used today's photo coaching. Try again tomorrow."
          : "Photo coaching is resting until next month.";
        return;
      }
      send.disabled = false;
      status.textContent = e.status
        ? `Couldn't ask: ${e.message}`
        : "No signal. Try again when you have a bar.";
      return;
    }
    send.remove();
    what.textContent = `${r.left_today} left today.`;
    status.textContent = r.advice;
    status.classList.add("coach-advice");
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
    // Built as elements, not markup: the CSP refuses style="" attributes, so
    // each dot's delay is set through its style property instead.
    const make = (tag, attrs) => {
      const e = document.createElementNS("http://www.w3.org/2000/svg", tag);
      for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
      return e;
    };
    svg.replaceChildren();
    for (let i = 0; i < 28; i++) {
      // Near the line, mostly: that's where the rock (and the texture) is.
      const near = i % 3 !== 0;
      const x = near ? x0 + rnd(-0.22, 0.22) * W : rnd(0.05, 0.95) * W;
      const y = rnd(0.1, 0.92) * H;
      const dot = make("circle", { cx: x.toFixed(0), cy: y.toFixed(0), r: 7 });
      dot.style.animationDelay = `${(i * 0.11).toFixed(2)}s`;
      svg.append(dot);
    }
    svg.append(
      make("path", { class: "route halo", d, pathLength: 100 }),
      make("path", { class: "route", d, pathLength: 100 }),
    );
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

/**
 * Sends `item` and shows the answer. Returns the sendIdentify result's kind.
 * `file`: the original photo, for a closer look after a miss.
 */
async function send(item, file) {
  const status = document.getElementById("status");
  let bytes = null; // the features read here, if any
  const where = item.fromLibrary && item.lat != null ? ", with the photo's own location" : "";
  const started = performance.now();
  scan.start(item.blob);
  if (item.image) {
    status.textContent = "Reading the rock on your phone…";
    const image = item.image;
    delete item.image;
    const f = await phone.extract(image);
    if (f) {
      bytes = f.bytes;
      item.extract_ms = f.ms;
      // Uploaded only for accounts the server takes features from.
      if (climbid.who.phone_features) {
        item.features = new Blob([f.bytes], { type: "application/octet-stream" });
        item.photo_sha256 = await sha256Hex(item.blob);
      }
    }
  }
  // A downloaded crag covers where the photo was taken: answer here, and upload
  // nothing when it's a match. Short of one, the server is asked as before: it
  // also tries walls far from the fix, which may not be downloaded.
  let local = typeof offline === "undefined" ? null : await offline.answer(bytes, item, false);
  if (local && local.status === "match") {
    scan.stop();
    await store.remember(item, local);
    show(item, local, ((performance.now() - started) / 1000).toFixed(1), false);
    return "done";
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
  if (r.kind === "offline" && typeof offline !== "undefined") {
    // No signal: answer from the crags on this phone, if any. Anything short
    // of a match still waits for the server, which may know more walls.
    local = local || await offline.answer(bytes, item, true);
    if (local && local.status !== "match") {
      const closer = await lookCloser(item, file, true);
      if (closer && closer.status === "match") local = closer;
    }
    if (local) {
      await store.remember(item, local);
      show(item, local, ((performance.now() - started) / 1000).toFixed(1), light != null && light < TOO_DARK);
      return local.status === "match" ? "done" : "offline_answered";
    }
  }
  if (r.kind === "done" && r.resp.status !== "match") {
    const closer = await lookCloser(item, file, false);
    if (closer && closer.status === "match") {
      await store.remember(item, closer);
      r.resp = closer;
    }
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
  const r = await send(item, file);
  if (r !== "offline" && r !== "offline_answered") return;
  const status = document.getElementById("status");
  if (!(await store.open())) {
    if (r === "offline") status.textContent = "No signal. Move for a bar and try again.";
    return;
  }
  try {
    await waitingQueue.add(item);
  } catch (_) {
    // A private tab: nothing waits for signal, so say so instead of "saved".
    if (r === "offline_answered") status.textContent += ` The server can't look at it later: ${CANT_SAVE_PHOTOS}`;
    else status.textContent = `No signal. ${CANT_SAVE_PHOTOS} Or move for a bar and try again.`;
    return;
  }
  if (r === "offline_answered") status.textContent += " The server will also look at it when signal is back.";
  else status.textContent = "No signal. The photo is saved and will be identified when signal is back.";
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
  // Crags downloaded for offline identify, into the module (offline.js).
  if (typeof offline !== "undefined") offline.load();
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
