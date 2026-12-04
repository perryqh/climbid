"use strict";

// Upload about 2 MP: plenty for matching, and quick on two bars of signal.
const MAX_EDGE = 2048;
// The server's limit for one photo (MAX_PHOTO_BYTES).
const MAX_ORIGINAL = 15 * 1024 * 1024;
const COLORS = ["#f97316", "#22d3ee", "#a3e635", "#f472b6", "#facc15", "#818cf8", "#34d399", "#fb7185"];

async function shrink(file) {
  const bmp = await createImageBitmap(file); // upright: browsers apply EXIF orientation
  const scale = Math.min(1, MAX_EDGE / Math.max(bmp.width, bmp.height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.round(bmp.width * scale);
  canvas.height = Math.round(bmp.height * scale);
  canvas.getContext("2d").drawImage(bmp, 0, 0, canvas.width, canvas.height);
  bmp.close();
  return new Promise((ok) => canvas.toBlob(ok, "image/jpeg", 0.88));
}

function svgEl(name, attrs) {
  const el = document.createElementNS("http://www.w3.org/2000/svg", name);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}

function draw(resp) {
  const svg = document.getElementById("lines");
  const list = document.getElementById("climbs");
  svg.replaceChildren();
  list.replaceChildren();
  resp.climbs.forEach((c, i) => {
    const color = COLORS[i % COLORS.length];
    const li = document.createElement("li");
    const sw = document.createElement("span");
    sw.className = "swatch";
    sw.style.background = color;
    const name = document.createElement("span");
    name.textContent = c.name;
    const tag = document.createElement("span");
    tag.className = "tag";
    tag.textContent = c.tier === "legend_only" ? "on this wall" : c.tier === "dashed" ? "approximate line" : "";
    li.append(sw, name, tag);
    list.append(li);
    if (!c.line) return;
    const pts = c.line.points.map(([x, y]) => `${x},${y}`).join(" ");
    const dash = c.tier === "dashed" ? { "stroke-dasharray": "8 6" } : {};
    const halo = svgEl("polyline", { points: pts, class: "halo" });
    const line = svgEl("polyline", { points: pts, stroke: color, ...dash });
    svg.append(halo, line);
    const select = () => {
      list.querySelectorAll("li").forEach((x) => x.classList.remove("selected"));
      svg.querySelectorAll("polyline").forEach((x) => x.classList.remove("selected"));
      li.classList.add("selected");
      line.classList.add("selected");
      svg.append(halo, line); // on top
    };
    li.addEventListener("click", select);
    line.addEventListener("click", select);
  });
}

const MESSAGES = {
  no_match: "No match. Try again from where you're standing, with more of the wall in frame.",
  no_coverage: "No reference photos near here yet.",
};

// A photo from the library was taken somewhere else, maybe days ago, so where the
// phone is now says nothing about it. Send the original JPEG, which keeps its own
// EXIF location for the server to use, and none of ours. Re-encoding would drop it.
async function prepare(file, fromLibrary) {
  if (fromLibrary && file.type === "image/jpeg" && file.size <= MAX_ORIGINAL) return file;
  return shrink(file);
}

// ---- Photos waiting for signal: kept on the phone, identified when it's back ----

const RETRY_MS = 30000;
const waiting = {
  db: null,
  async open() {
    try {
      this.db = await new Promise((ok, fail) => {
        const r = indexedDB.open("climbid-identify", 1);
        r.onupgradeneeded = () => r.result.createObjectStore("waiting", { keyPath: "id" });
        r.onsuccess = () => ok(r.result);
        r.onerror = () => fail(r.error);
      });
    } catch (_) {
      this.db = null; // private mode: nothing is kept, the photo stays on screen to retry
    }
  },
  tx(mode, fn) {
    return new Promise((ok, fail) => {
      const t = this.db.transaction("waiting", mode);
      const r = fn(t.objectStore("waiting"));
      t.oncomplete = () => ok(r && r.result);
      t.onerror = () => fail(t.error);
    });
  },
  async put(item) { if (this.db) await this.tx("readwrite", (s) => s.put(item)); },
  async remove(id) { if (this.db) await this.tx("readwrite", (s) => s.delete(id)); },
  async all() {
    if (!this.db) return [];
    return (await this.tx("readonly", (s) => s.getAll())).sort((a, b) => a.at - b.at);
  },
};

/** One identify request, everything it needs taken when the photo was taken. */
async function request(file, fromLibrary) {
  const blob = await prepare(file, fromLibrary);
  const { fix, heading } = sensors;
  const item = { id: `${Date.now()}_${Math.random().toString(36).slice(2, 8)}`, at: Date.now(), blob, fromLibrary };
  if (!fromLibrary && fix) Object.assign(item, { lat: fix.lat, lng: fix.lng, accuracy_m: fix.accuracy_m });
  if (!fromLibrary && heading != null) item.heading_deg = heading;
  return item;
}

function formOf(item) {
  const form = new FormData();
  form.append("photo", item.blob, "photo.jpg");
  for (const k of ["lat", "lng", "accuracy_m", "heading_deg"]) {
    if (item[k] != null) form.append(k, String(item[k]));
  }
  return form;
}

function show(item, resp, secs) {
  const status = document.getElementById("status");
  const result = document.getElementById("result");
  document.getElementById("shot").src = URL.createObjectURL(item.blob);
  draw(resp);
  result.hidden = resp.climbs.length === 0;
  const when = Date.now() - item.at > 60000
    ? ` (photo from ${new Date(item.at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })})`
    : "";
  status.textContent = (resp.status === "match"
    ? `${resp.climbs.length} climb${resp.climbs.length === 1 ? "" : "s"} · ${secs} s. Tap one to highlight it.`
    : (MESSAGES[resp.status] || resp.status) + (resp.suggestions.length ? ` It might be one of ${resp.suggestions.length} nearby walls.` : "")) + when;
}

/** Sends `item`. Returns "done", "refused" (a retry won't help) or "offline". */
async function send(item) {
  const status = document.getElementById("status");
  const where = item.fromLibrary ? ", with the photo's own location" : "";
  status.textContent = `Identifying (${Math.round(item.blob.size / 1024)} KB${where})…`;
  const started = performance.now();
  try {
    const resp = await climbid.call("/web/identify", { method: "POST", body: formOf(item) });
    show(item, resp, ((performance.now() - started) / 1000).toFixed(1));
    return "done";
  } catch (e) {
    if (e.status === 503) { status.textContent = `The server is busy; try again in ${e.retryAfter || 5} s.`; return "refused"; }
    if (e.status) { status.textContent = `Couldn't identify: ${e.message}`; return "refused"; }
    return "offline"; // no answer at all: no signal
  }
}

let retryTimer = null;
let flushing = false;

/** Sends the photos that waited for signal, oldest first; the last answer stays on screen. */
async function flush() {
  if (flushing) return;
  flushing = true;
  clearTimeout(retryTimer);
  try {
    for (const item of await waiting.all()) {
      const r = await send(item);
      if (r === "offline") { retryTimer = setTimeout(flush, RETRY_MS); break; }
      await waiting.remove(item.id);
    }
  } finally {
    flushing = false;
    await renderWaiting();
  }
}

async function renderWaiting() {
  const n = (await waiting.all()).length;
  const line = document.getElementById("waiting");
  line.hidden = n === 0;
  line.textContent = `${n} photo${n === 1 ? "" : "s"} waiting for signal. ${n === 1 ? "It" : "They"} will be identified when it's back, while this page is open.`;
}

async function identify(file, fromLibrary) {
  document.getElementById("result").hidden = true;
  document.getElementById("status").textContent = "Preparing photo…";
  const item = await request(file, fromLibrary);
  const r = await send(item);
  if (r !== "offline") return;
  const status = document.getElementById("status");
  if (!waiting.db) { status.textContent = "No signal. Move for a bar and try again."; return; }
  await waiting.put(item);
  status.textContent = "No signal. The photo is saved and will be identified when signal is back.";
  await renderWaiting();
  retryTimer = setTimeout(flush, RETRY_MS);
}

(async () => {
  if (!(await climbid.requireSignIn())) return;
  await waiting.open();
  const fixLine = document.getElementById("fix");
  sensors.watch((text) => { fixLine.textContent = text; });
  document.querySelector("label[for=camera]").addEventListener("click", () => sensors.askCompass());
  for (const id of ["camera", "library"]) {
    document.getElementById(id).addEventListener("change", (e) => {
      const f = e.target.files[0];
      if (f) identify(f, id === "library");
      e.target.value = "";
    });
  }
  window.addEventListener("online", flush);
  await renderWaiting();
  flush();
})();
