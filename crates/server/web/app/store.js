// What the phone keeps for the climber, in IndexedDB: photos waiting for signal,
// the history of walls they identified (photo, lines and climbs), so a past
// answer opens with no signal, and the climbs they marked as sent. Nothing here
// leaves the phone except a waiting photo, sent for identification once there's
// signal.
"use strict";

/** Most identifies kept in the history; the oldest go first. About 0.5 MB each. */
const HISTORY_MAX = 60;
/** How often to retry the waiting photos while a page is open. */
const RETRY_MS = 30000;

const store = {
  db: null,
  /** The id of the last answer History couldn't keep (a private tab), or null. */
  notKept: null,

  async open() {
    if (this.db) return this.db;
    try {
      this.db = await new Promise((ok, fail) => {
        // Version 1 had only "waiting"; version 2 adds "history", version 3 "sends".
        const r = indexedDB.open("climbid-identify", 3);
        r.onupgradeneeded = () => {
          const db = r.result;
          if (!db.objectStoreNames.contains("waiting")) db.createObjectStore("waiting", { keyPath: "id" });
          if (!db.objectStoreNames.contains("history")) db.createObjectStore("history", { keyPath: "id" });
          if (!db.objectStoreNames.contains("sends")) db.createObjectStore("sends", { keyPath: "climb_uuid" });
        };
        r.onsuccess = () => {
          // Another tab is deleting it (sign-out): let go so that can finish.
          r.result.onversionchange = () => { r.result.close(); this.db = null; };
          ok(r.result);
        };
        r.onerror = () => fail(r.error);
        r.onblocked = () => fail(new Error("blocked"));
      });
    } catch (_) {
      this.db = null; // private mode: nothing is kept
    }
    return this.db;
  },

  tx(name, mode, fn) {
    return new Promise((ok, fail) => {
      const t = this.db.transaction(name, mode);
      const r = fn(t.objectStore(name));
      t.oncomplete = () => ok(r && r.result);
      t.onerror = () => fail(t.error);
      t.onabort = () => fail(t.error);
    });
  },

  async put(name, item) { if (await this.open()) await this.tx(name, "readwrite", (s) => s.put(item)); },
  async remove(name, id) { if (await this.open()) await this.tx(name, "readwrite", (s) => s.delete(id)); },
  async get(name, id) { return (await this.open()) ? this.tx(name, "readonly", (s) => s.get(id)) : undefined; },
  async count(name) { return (await this.open()) ? this.tx(name, "readonly", (s) => s.count()) : 0; },
  async all(name) {
    if (!(await this.open())) return [];
    return (await this.tx(name, "readonly", (s) => s.getAll())).sort((a, b) => a.at - b.at);
  },

  /** Saves an answer to the history, then trims it to HISTORY_MAX. */
  async remember(item, resp) {
    if (!(await this.open())) return;
    const entry = {
      id: item.id, at: item.at, blob: item.blob, resp,
      lat: item.lat, lng: item.lng, accuracy_m: item.accuracy_m, heading_deg: item.heading_deg,
      fromLibrary: !!item.fromLibrary, pretend: !!item.pretend,
    };
    try {
      await this.put("history", entry);
    } catch (_) {
      // Full: drop the oldest few and try once more.
      for (const old of (await this.all("history")).slice(0, 5)) await this.remove("history", old.id);
      try { await this.put("history", entry); } catch (_) { this.notKept = item.id; return; }
    }
    const all = await this.all("history");
    for (const old of all.slice(0, Math.max(0, all.length - HISTORY_MAX))) await this.remove("history", old.id);
  },
};

/**
 * The climbs the climber marked as sent: a plain personal list on this phone,
 * one entry per climb, linked to Mountain Project (where ticks, ratings and
 * comments live). Not sent to the server and not shown to anyone else.
 */
const sends = {
  /** Every send, newest first. */
  async all() {
    return (await store.all("sends")).reverse();
  },

  /** The climb_uuids marked as sent, as a Set. */
  async ids() {
    return new Set((await store.all("sends")).map((s) => s.climb_uuid));
  },

  /** Marks climb `c` (from an identify answer `resp`) as sent today. */
  async mark(c, resp) {
    await store.put("sends", {
      climb_uuid: c.climb_uuid,
      name: c.name,
      grade: c.grade || null,
      mountain_project_url: c.mountain_project_url || null,
      area_name: resp.area_name || null,
      area_uuid: resp.area_uuid || null,
      at: Date.now(),
    });
  },

  async unmark(climbUuid) {
    await store.remove("sends", climbUuid);
  },
};

/**
 * A "Sent it" toggle on each climb of an answer already drawn into `list` by
 * drawAnswer. Does nothing where the browser keeps no data (private mode).
 */
async function addSendToggles(resp, list) {
  if (!(await store.open())) return;
  const sent = await sends.ids();
  const items = list.querySelectorAll(":scope > li");
  resp.climbs.forEach((c, i) => {
    const li = items[i];
    if (!li || !c.climb_uuid) return;
    const b = document.createElement("button");
    b.type = "button";
    b.className = "sent-toggle";
    const paint = (on) => {
      b.setAttribute("aria-pressed", String(on));
      b.textContent = on ? "Sent ✓" : "Mark sent";
      b.title = on ? "In your sends. Tap to take it off." : "Add to your sends on this phone";
    };
    paint(sent.has(c.climb_uuid));
    b.addEventListener("click", async (e) => {
      e.stopPropagation(); // don't also select the line
      const on = b.getAttribute("aria-pressed") !== "true";
      b.disabled = true;
      try {
        if (on) await sends.mark(c, resp);
        else await sends.unmark(c.climb_uuid);
        paint(on);
      } finally {
        b.disabled = false;
      }
    });
    // Before the Mountain Project link, which takes a row of its own.
    const mp = li.querySelector("a.mp");
    if (mp) mp.before(b);
    else li.append(b);
  });
}

/** Answers the service worker keeps for offline use that belong to whoever is signed in. */
const PRIVATE_CACHED = ["/web/me", "/desk/api/climbs/all", "/suggest/api/climbs/all", "/web/coverage"];

/**
 * Forgets everything this phone keeps for the signed-in climber: the identify
 * history (photos with their location), photos waiting for signal, the sends
 * list, and the kept copies of who is signed in. Run on sign-out and after "Delete my data",
 * so the next person on a shared phone sees none of it and sends none of it.
 */
async function clearLocalData() {
  clearTimeout(waitingQueue.timer);
  // Downloaded crags (offline.js): the next person may not be allowed them.
  if (typeof offline !== "undefined") await offline.clear();
  else {
    try {
      await new Promise((ok) => {
        const r = indexedDB.deleteDatabase("climbid-offline");
        r.onsuccess = r.onerror = r.onblocked = () => ok();
      });
    } catch (_) { /* nothing was kept */ }
  }
  if (store.db) { store.db.close(); store.db = null; }
  try {
    await new Promise((ok) => {
      const r = indexedDB.deleteDatabase("climbid-identify");
      // Blocked: another tab still has it open; it closes on versionchange.
      r.onsuccess = r.onerror = r.onblocked = () => ok();
    });
  } catch (_) { /* no IndexedDB here: nothing was kept */ }
  try {
    for (const name of await caches.keys()) {
      const c = await caches.open(name);
      for (const p of PRIVATE_CACHED) await c.delete(p);
    }
  } catch (_) { /* no Cache Storage (plain http): nothing was kept */ }
}

/** The form the identify endpoint takes, from a kept request. */
function identifyForm(item) {
  const form = new FormData();
  if (item.features) {
    // Read on the phone: the photo stays here (identify.js, phone).
    form.append("features", item.features, "features.xfd");
    if (item.photo_sha256) form.append("photo_sha256", item.photo_sha256);
  } else {
    form.append("photo", item.blob, "photo.jpg");
  }
  for (const k of ["lat", "lng", "accuracy_m", "heading_deg"]) {
    if (item[k] != null) form.append(k, String(item[k]));
  }
  return form;
}

/**
 * Sends one request. Resolves {kind: "done", resp}, {kind: "refused", error}
 * (a retry won't help, or not yet: busy) or {kind: "offline"} (no answer at all).
 * A done answer is saved to the history.
 */
async function sendIdentify(item) {
  try {
    const resp = await climbid.call("/web/identify", { method: "POST", body: identifyForm(item) });
    await store.remember(item, resp);
    return { kind: "done", resp };
  } catch (e) {
    // Features the server won't take (turned off since, or a module it
    // doesn't agree with): the photo goes instead, once.
    if (item.features && [400, 403, 413].includes(e.status)) {
      delete item.features;
      delete item.photo_sha256;
      item.features_refused = e.status;
      return sendIdentify(item);
    }
    if (e.status) return { kind: "refused", error: e };
    return { kind: "offline" };
  }
}

const waitingQueue = {
  timer: null,
  busy: false,
  /** Called after each photo that was waiting gets its answer: (item, resp). */
  onDone: null,
  /** Called whenever the number waiting may have changed: (count). */
  onChange: null,

  async add(item) {
    // Tagged with who took it, so it's only ever sent as them.
    item.account = climbid.who ? climbid.who.email : null;
    await store.put("waiting", item);
    await this.changed();
    this.later();
  },

  later() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.flush(), RETRY_MS);
  },

  async changed() {
    if (this.onChange) this.onChange((await store.all("waiting")).length);
  },

  /** Sends the photos that waited for signal, oldest first. */
  async flush() {
    if (this.busy || !(await store.open())) return;
    this.busy = true;
    clearTimeout(this.timer);
    try {
      const me = climbid.who ? climbid.who.email : null;
      for (const item of await store.all("waiting")) {
        // Someone else's photo on a shared phone: never sent from this account.
        if (item.account && item.account !== me) continue;
        const r = await sendIdentify(item);
        if (r.kind === "offline") { this.later(); break; }
        if (r.kind === "refused" && r.error.status === 503) { this.later(); break; } // busy: keep it
        if (r.kind === "refused" && r.error.status === 401) break; // signed out: keep it for after sign-in
        await store.remove("waiting", item.id);
        if (r.kind === "done" && this.onDone) this.onDone(item, r.resp);
      }
    } finally {
      this.busy = false;
      await this.changed();
    }
  },

  /** Retries now and whenever signal comes back, while this page is open. */
  start() {
    window.addEventListener("online", () => this.flush());
    document.addEventListener("visibilitychange", () => { if (!document.hidden) this.flush(); });
    return this.flush();
  },
};

// ---- Showing an answer: the photo with its lines, and the climbs under it ----

// LINE_COLORS: lines.js, which every page that draws an answer loads.

function svgEl(name, attrs) {
  const el = document.createElementNS("http://www.w3.org/2000/svg", name);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}

/**
 * A small "MP" badge linking to the climb on Mountain Project: its page when
 * known, else a search. The same badge as Field Mode's (capture.js mpLink);
 * the label says where it goes, since the badge text alone doesn't.
 */
function mountainProjectLink(c, areaName) {
  const a = document.createElement("a");
  a.className = "mp-badge";
  a.target = "_blank";
  a.rel = "noopener noreferrer";
  a.textContent = "MP";
  if (c.mountain_project_url && /^https:\/\/www\.mountainproject\.com\/route\/\d+$/.test(c.mountain_project_url)) {
    a.href = c.mountain_project_url;
    a.title = `${c.name} on Mountain Project`;
  } else {
    // Pack names number the walls ("05: Pedestal Buttress"); Mountain Project's don't.
    const wall = (areaName || "").replace(/^\s*\d+[.:]\s*/, "");
    const q = [c.name, wall].filter(Boolean).join(" ");
    a.href = `https://www.mountainproject.com/search?q=${encodeURIComponent(q)}`;
    a.title = `Search Mountain Project for ${c.name}`;
  }
  a.setAttribute("aria-label", a.title);
  a.addEventListener("click", (e) => e.stopPropagation()); // don't also select the line
  return a;
}

/**
 * Draws `resp`'s lines on `svg` and lists its climbs in `list`. Each climb has a
 * number, on a badge at the start of its line and beside its name, so the photo
 * and the list match without telling colours apart. Tapping a climb (or its
 * line) picks it and dims the others; tapping it again shows them all.
 */
function drawAnswer(resp, svg, list) {
  svg.replaceChildren();
  list.replaceChildren();
  const wrap = svg.parentElement;
  wrap.querySelectorAll(".line-badge").forEach((b) => b.remove());
  svg.classList.remove("picked");
  const rows = [];
  const unpick = () => {
    svg.classList.remove("picked");
    for (const r of rows) r.parts.forEach((el) => el.classList.remove("selected"));
  };
  resp.climbs.forEach((c, i) => {
    const color = LINE_COLORS[i % LINE_COLORS.length];
    const n = String(i + 1);
    const li = document.createElement("li");
    const sw = document.createElement("span");
    sw.className = "swatch";
    sw.style.background = color;
    sw.textContent = n;
    sw.setAttribute("aria-hidden", "true");
    const text = document.createElement("span");
    text.className = "climb";
    const name = document.createElement("span");
    name.textContent = c.name;
    text.append(name);
    if (c.grade) {
      const g = document.createElement("span");
      g.className = "grade";
      g.textContent = ` ${c.grade}`;
      text.append(g);
    }
    const pin = isPin(c);
    const tag = document.createElement("span");
    tag.className = "tag";
    tag.textContent = climbTags(c).join(" · ");
    if (pin && c.line.approximate) sw.classList.add("approx");
    li.append(sw, text, tag, mountainProjectLink(c, resp.area_name));
    list.append(li);
    const row = { parts: [li] };
    rows.push(row);
    const select = () => {
      const again = li.classList.contains("selected");
      unpick();
      if (again) return;
      svg.classList.add("picked");
      row.parts.forEach((el) => el.classList.add("selected"));
      if (row.halo) svg.append(row.halo, row.line); // on top
    };
    li.addEventListener("click", select);
    if (!c.line) return;
    const pts = (pin ? pinArrow(c.line.points, resp.image) : [c.line.points])
      .map((part) => part.map(([x, y]) => `${x},${y}`).join(" "));
    const dash = c.tier === "dashed" ? { "stroke-dasharray": "8 6" } : {};
    // A pin with no top-out is its badge alone; with one, a short arrow up to it.
    if (pts.length) {
      row.halo = svgEl("polyline", { points: pts.join(" "), class: "halo" });
      row.line = svgEl("polyline", { points: pts.join(" "), stroke: color, ...dash });
      svg.append(row.halo, row.line);
    }
    // The badge sits where the climb starts (its first point), kept inside the photo.
    const [x, y] = c.line.points[0];
    const badge = document.createElement("span");
    badge.className = "line-badge";
    badge.textContent = n;
    badge.style.background = color;
    // An approximate pin is hollow: the problem goes about here.
    if (pin && c.line.approximate) {
      badge.classList.add("approx");
      badge.style.borderColor = color;
    }
    badge.style.left = `${Math.min(Math.max(x, 0.04), 0.96) * 100}%`;
    badge.style.top = `${Math.min(Math.max(y, 0.04), 0.96) * 100}%`;
    badge.setAttribute("aria-hidden", "true");
    wrap.append(badge);
    row.parts.push(...[row.halo, row.line].filter(Boolean), badge);
    if (row.line) row.line.addEventListener("click", select);
    badge.addEventListener("click", select);
  });
  alsoOnBoulder(resp, list);
}

/** A boulder problem marked with a pin rather than a route line (contract 2.5). */
function isPin(c) {
  return !!c.line && c.line.shape === "pin";
}

/** The words under a climb's name: how sure its line is, and how a problem starts. */
function climbTags(c) {
  const tags = [];
  if (c.tier === "legend_only") tags.push("on this wall");
  else if (isPin(c) && c.line.approximate) tags.push("about here, start not confirmed");
  else if (c.tier === "dashed") tags.push(isPin(c) ? "approximate spot" : "approximate line");
  if (c.sit_start) tags.push("sit start");
  return tags;
}

/**
 * A pin's arrow from its start up to its top-out, as polylines in photo
 * fractions: the shaft and a head. The head is worked out in pixels, so it
 * keeps its shape on a photo that isn't square. None without a top-out.
 */
function pinArrow(points, image) {
  if (!points || points.length < 2) return [];
  const [a, b] = points;
  const r = image && image.width ? image.height / image.width : 1;
  const dx = b[0] - a[0], dy = (b[1] - a[1]) * r;
  const len = Math.hypot(dx, dy);
  if (!len) return [];
  const size = Math.min(0.04, len / 2), ux = dx / len, uy = dy / len;
  const side = (s) => [b[0] - size * (ux * 0.87 - s * uy * 0.5), b[1] - size * (uy * 0.87 + s * ux * 0.5) / r];
  return [[a, b], [side(1), b, side(-1)]];
}

/** "Also on this boulder": the boulder's problems the answer doesn't mark. */
function alsoOnBoulder(resp, list) {
  const wrap = list.parentElement;
  if (!wrap) return;
  wrap.querySelectorAll(".also-on-boulder").forEach((el) => el.remove());
  const rest = resp.also_on_boulder || [];
  if (!rest.length) return;
  const box = document.createElement("section");
  box.className = "also-on-boulder";
  const h = document.createElement("h3");
  h.textContent = "Also on this boulder";
  const note = document.createElement("p");
  note.className = "muted";
  note.textContent = "Not marked on the photo yet.";
  const ul = document.createElement("ul");
  ul.className = "climbs";
  for (const p of rest) {
    const li = document.createElement("li");
    const text = document.createElement("span");
    text.className = "climb";
    const name = document.createElement("span");
    name.textContent = p.name;
    text.append(name);
    if (p.grade) {
      const g = document.createElement("span");
      g.className = "grade";
      g.textContent = ` ${p.grade}`;
      text.append(g);
    }
    li.append(text, mountainProjectLink(p, resp.area_name));
    ul.append(li);
  }
  box.append(h, note, ul);
  list.after(box);
}

/** "4:05 PM" today, else "Sat 4:05 PM", else "Nov 28". */
function whenText(at) {
  const d = new Date(at);
  const now = new Date();
  const time = d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  if (d.toDateString() === now.toDateString()) return time;
  if (now - d < 6 * 86400000) return `${d.toLocaleDateString([], { weekday: "short" })} ${time}`;
  return d.toLocaleDateString([], { month: "short", day: "numeric" });
}

/** One line naming what an answer found. */
function answerTitle(resp) {
  if (resp.status === "match") {
    const n = resp.climbs.length + (resp.also_on_boulder || []).length;
    const climbs = `${n} climb${n === 1 ? "" : "s"}`;
    return resp.area_name ? `${resp.area_name} · ${climbs}` : climbs;
  }
  return resp.status === "no_coverage" ? "No reference photos here yet" : "No match";
}

// ---- "This is wrong" ----

const REPORT_CHOICES = [
  ["wrong_wall", "Wrong wall"],
  ["wrong_lines", "Lines in the wrong place"],
  ["missing_climbs", "Climbs missing or misnamed"],
  ["other", "Something else"],
];

/**
 * A small form under an answer for flagging it. Sends the answer's details and,
 * only if the climber ticks the box, the photo. `entry` is a history entry.
 */
function reportForm(entry) {
  const box = document.createElement("form");
  box.className = "field report";
  const legend = document.createElement("p");
  legend.className = "muted";
  legend.textContent = "What's wrong? Crag admins see this and fix the reference photos.";
  box.append(legend);
  REPORT_CHOICES.forEach(([value, label], i) => {
    const l = document.createElement("label");
    l.className = "choice";
    const r = document.createElement("input");
    r.type = "radio";
    r.name = "what";
    r.value = value;
    r.checked = i === 0;
    l.append(r, ` ${label}`);
    box.append(l);
  });
  const note = document.createElement("textarea");
  note.name = "note";
  note.maxLength = 1000;
  note.rows = 2;
  note.placeholder = "Optional: what is it really? (e.g. \"this is the Pedestal\")";
  const share = document.createElement("label");
  share.className = "choice";
  const tick = document.createElement("input");
  tick.type = "checkbox";
  tick.name = "share_photo";
  share.append(tick, " Also send my photo. It's kept to improve ClimbID. Without this, only the match details and your location are sent.");
  const send = document.createElement("button");
  send.type = "submit";
  send.className = "button primary";
  send.textContent = "Send report";
  const status = document.createElement("p");
  status.className = "muted";
  status.setAttribute("role", "status");
  box.append(note, share, send, status);
  box.addEventListener("submit", async (e) => {
    e.preventDefault();
    const resp = entry.resp;
    const form = new FormData();
    form.append("request_id", resp.request_id);
    form.append("status", resp.status);
    form.append("what", box.querySelector("input[name=what]:checked").value);
    form.append("note", note.value);
    if (resp.area_uuid) form.append("area_uuid", resp.area_uuid);
    form.append("climbs", resp.climbs.map((c) => c.climb_uuid).join(","));
    for (const k of ["lat", "lng", "accuracy_m"]) if (entry[k] != null) form.append(k, String(entry[k]));
    if (entry.pretend) form.append("pretend", "1"); // the real server turns these away
    if (tick.checked && entry.blob) {
      form.append("share_photo", "true");
      form.append("photo", entry.blob, "photo.jpg");
    }
    send.disabled = true;
    status.textContent = "Sending…";
    try {
      const out = await climbid.call("/web/reports", { method: "POST", body: form });
      entry.reported = true;
      await store.put("history", entry).catch(() => {});
      box.replaceChildren(Object.assign(document.createElement("p"), {
        className: "muted",
        textContent: `Thanks, report sent${out.photo_kept ? " with your photo" : ""}.`,
      }));
    } catch (err) {
      send.disabled = false;
      status.textContent = err.status ? `Couldn't send: ${err.message}` : "No signal. Try again from History when you have a bar.";
    }
  });
  return box;
}

/** A "This is wrong" button that opens the form once, inside `slot`. */
function reportButton(entry, slot) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = "link report-open";
  b.textContent = entry.reported ? "Reported. Send another report" : "This is wrong";
  b.addEventListener("click", () => {
    b.hidden = true;
    slot.append(reportForm(entry));
  });
  return b;
}

// ---- Coverage ----

/**
 * After a "no reference photos here" answer: a link to the coverage page, with
 * where the photo was taken in the fragment (it never reaches the server) so the
 * page can say how far the nearest covered wall is.
 */
function coverageLink(entry) {
  const a = document.createElement("a");
  a.className = "button lines-open coverage-link";
  a.textContent = "See where Identify works";
  const near = entry.lat != null && entry.lng != null ? `#near=${entry.lat.toFixed(5)},${entry.lng.toFixed(5)}` : "";
  a.href = `/coverage${near}`;
  return a;
}

// ---- Add or fix lines ----

/**
 * An "Add or fix lines" link for any answer, match or not: opens the photo in
 * the one-photo editor at /suggest/. The photo stays on the phone until the
 * climber says yes to keeping it there. `entry` is a history entry.
 */
function linesButton(entry) {
  const a = document.createElement("a");
  a.className = "button lines-open";
  a.href = `/suggest/?h=${encodeURIComponent(entry.id)}`;
  a.textContent = entry.suggested === "pending" ? "Lines sent for review. Edit again"
    : entry.suggested === "applied" ? "Lines saved. Edit again"
    : entry.resp.status === "match" ? "Fix or add lines" : "Add lines";
  a.addEventListener("click", async (e) => {
    // The editor reads the photo from the history; without one it can't open.
    if (!(await store.get("history", entry.id))) {
      e.preventDefault();
      a.replaceWith(Object.assign(document.createElement("p"), {
        className: "muted",
        textContent: "This browser isn't keeping photos (private mode?), so lines can't be added here.",
      }));
    }
  });
  return a;
}
