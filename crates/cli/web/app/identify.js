"use strict";

// Upload about 2 MP: plenty for matching, and quick on two bars of signal.
const MAX_EDGE = 2048;
// The server's limit for one photo (MAX_PHOTO_BYTES).
const MAX_ORIGINAL = 15 * 1024 * 1024;
const COLORS = ["#f97316", "#22d3ee", "#a3e635", "#f472b6", "#facc15", "#818cf8", "#34d399", "#fb7185"];

let fix = null;      // {lat, lng, accuracy_m}
let heading = null;  // degrees from north, or null

function watchLocation() {
  const el = document.getElementById("fix");
  if (!("geolocation" in navigator)) { el.textContent = "Location: not available in this browser."; return; }
  navigator.geolocation.watchPosition(
    (p) => {
      fix = { lat: p.coords.latitude, lng: p.coords.longitude, accuracy_m: p.coords.accuracy };
      el.textContent = `Location: ±${Math.round(p.coords.accuracy)} m` + (heading == null ? "" : ` · facing ${Math.round(heading)}°`);
    },
    (e) => { el.textContent = `Location: ${e.message}. Identify still works, more slowly.`; },
    { enableHighAccuracy: true, maximumAge: 10000, timeout: 30000 },
  );
}

function onOrientation(e) {
  if (typeof e.webkitCompassHeading === "number") heading = e.webkitCompassHeading;   // iPhone
  else if (e.absolute && typeof e.alpha === "number") heading = (360 - e.alpha) % 360; // Android
}

async function askCompass() {
  // iPhone asks once, and only from a tap.
  if (typeof DeviceOrientationEvent !== "undefined" && typeof DeviceOrientationEvent.requestPermission === "function") {
    try { if ((await DeviceOrientationEvent.requestPermission()) !== "granted") return; } catch (_) { return; }
    window.addEventListener("deviceorientation", onOrientation);
  } else {
    window.addEventListener("deviceorientationabsolute", onOrientation);
  }
}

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

async function identify(file, fromLibrary) {
  const status = document.getElementById("status");
  const result = document.getElementById("result");
  result.hidden = true;
  status.textContent = "Preparing photo…";
  const blob = await prepare(file, fromLibrary);
  const form = new FormData();
  form.append("photo", blob, "photo.jpg");
  if (!fromLibrary && fix) {
    form.append("lat", String(fix.lat));
    form.append("lng", String(fix.lng));
    form.append("accuracy_m", String(fix.accuracy_m));
  }
  if (!fromLibrary && heading != null) form.append("heading_deg", String(heading));
  const where = fromLibrary ? ", with the photo's own location" : "";
  status.textContent = `Identifying (${Math.round(blob.size / 1024)} KB${where})…`;
  const started = performance.now();
  try {
    const resp = await climbid.call("/web/identify", { method: "POST", body: form });
    const secs = ((performance.now() - started) / 1000).toFixed(1);
    document.getElementById("shot").src = URL.createObjectURL(blob);
    draw(resp);
    result.hidden = resp.climbs.length === 0;
    status.textContent = resp.status === "match"
      ? `${resp.climbs.length} climb${resp.climbs.length === 1 ? "" : "s"} · ${secs} s. Tap one to highlight it.`
      : (MESSAGES[resp.status] || resp.status) + (resp.suggestions.length ? ` It might be one of ${resp.suggestions.length} nearby walls.` : "");
  } catch (e) {
    status.textContent = e.status === 503 ? `The server is busy; try again in ${e.retryAfter || 5} s.` : `Couldn't identify: ${e.message}`;
  }
}

(async () => {
  if (!(await climbid.requireSignIn())) return;
  watchLocation();
  document.querySelector("label[for=camera]").addEventListener("click", askCompass);
  for (const id of ["camera", "library"]) {
    document.getElementById(id).addEventListener("change", (e) => {
      const f = e.target.files[0];
      if (f) identify(f, id === "library");
      e.target.value = "";
    });
  }
})();
