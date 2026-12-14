"use strict";

// The coverage page: which walls Identify can answer at. Anyone signed in.
//
// The identify page links here as /coverage#near=<lat>,<lng> after a "no
// reference photos here" answer. The fragment never reaches the server: the
// distances below are worked out in this browser, by the server's own Rust
// (lines.js, issue 181).

const STATUS_TEXT = { lines: "Lines: Identify works", photos: "Photos, no lines yet", none: "Nothing yet" };
// Past this, the nearest covered wall is too far to be the one in the photo.
const NEAR_CRAG_M = 3000;
// How far from the photo a crag still gets a "you were here" mark on its plot
// (further, and the mark would squash the crag's walls into a corner).
const MARK_M = 1000;
// Close enough that the climber was probably at that wall.
const AT_WALL_M = 400;

function el(tag, props = {}, ...kids) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids);
  return e;
}

function svgEl(tag, attrs = {}) {
  const e = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  return e;
}

/** Where the photo was taken, from #near=lat,lng; null when absent or malformed. */
function nearFromHash(hash) {
  const m = /^#near=(-?\d+(?:\.\d+)?),(-?\d+(?:\.\d+)?)$/.exec(hash || "");
  if (!m) return null;
  const lat = Number(m[1]);
  const lng = Number(m[2]);
  if (!(Math.abs(lat) <= 90 && Math.abs(lng) <= 180)) return null;
  return { lat, lng };
}

/** Great-circle metres between two {lat, lng}. Only once the module has loaded (main). */
function metres(a, b) {
  return climbidLines.metres(a, b);
}

function distanceText(m) {
  return m < 995 ? `${Math.round(m / 10) * 10} m` : `${(m / 1000).toFixed(1)} km`;
}

const hasPlace = (w) => w.lat != null && w.lng != null;

function wallSub(w, near) {
  const parts = [];
  if (w.status === "lines") {
    parts.push(`Lines for ${w.climbs_with_lines} of ${w.climbs} climb${w.climbs === 1 ? "" : "s"}`);
    if (w.photos) parts.push(`${w.photos} photo${w.photos === 1 ? "" : "s"}`);
  } else if (w.status === "photos") {
    parts.push(`${w.photos} photo${w.photos === 1 ? "" : "s"}, no lines yet`);
  } else {
    parts.push("No photos yet");
  }
  if (near && hasPlace(w)) parts.push(`${distanceText(metres(near, w))} away`);
  return parts.join(" · ");
}

function wallRow(w, near) {
  const li = el("li", { className: `wall ${w.status}`, id: `wall-${w.uuid}` });
  li.dataset.uuid = w.uuid;
  const head = el("div", { className: "wall-head" },
    el("span", { className: `dot ${w.status}`, title: STATUS_TEXT[w.status] }),
    el("div", {},
      el("strong", { textContent: w.name }),
      el("span", { className: "muted", textContent: wallSub(w, near) })));
  li.append(head);
  // Read out the status too, so it isn't colour alone.
  head.querySelector(".dot").setAttribute("aria-label", STATUS_TEXT[w.status]);
  head.querySelector(".dot").setAttribute("role", "img");
  if (w.missing) {
    const n = w.missing.length;
    if (n) {
      const list = el("ul", { className: "missing" }, ...w.missing.map((c) => {
        const li = el("li", { textContent: c.grade ? `${c.name} ${c.grade}` : c.name });
        if (c.photo) li.append(" · ", el("a", { href: deskLink(c.photo, c.uuid, c.name), textContent: "Draw" }));
        return li;
      }));
      li.append(el("details", {},
        el("summary", { textContent: `Climbs without lines (${n})` }), list));
    }
    const links = el("p", { className: "wall-links" });
    links.append(el("a", { href: "/capture", textContent: "Add photos" }));
    if (w.photos) links.append(" · ", el("a", { href: "/desk/", textContent: "Draw lines" }));
    li.append(links);
  }
  if (w.mountain_project_url) {
    const mp = el("a", { className: "mp-badge", href: w.mountain_project_url, target: "_blank", rel: "noopener noreferrer", textContent: "MP", title: `${w.name} on Mountain Project` });
    mp.setAttribute("aria-label", mp.title);
    li.append(mp);
  }
  return li;
}

/** The desk, open on `photo` with `climb` picked, ready to draw. */
function deskLink(photo, climb, name) {
  return `/desk/?${new URLSearchParams({ photo, climb, name })}`;
}

const WHY_TEXT = { start: "start tapped at the crag", tagged: "tagged on a photo", wall: "photo of its wall" };

/**
 * The help-draw queue (crag admins): climbs with no line that already have a
 * photo to draw them on, best first. Regular users get a way to ask to help.
 */
function renderHelp(data) {
  const box = document.getElementById("help-draw");
  box.replaceChildren();
  if (!data.help_draw) {
    const ask = document.getElementById("help-ask");
    ask.replaceChildren("Know a crag well? ", el("a", { href: "/help-out", textContent: "Ask to help draw lines" }), ".");
    ask.hidden = false;
    return;
  }
  box.append(el("h2", { textContent: "Help draw these" }));
  const q = data.help_draw;
  if (!q.length) {
    box.append(el("p", { className: "muted", textContent: "Every climb with a photo has its line. The walls below still need photos." }));
    box.hidden = false;
    return;
  }
  box.append(el("p", { className: "muted", textContent: "Climbs with no line yet that already have a photo. Each opens the desk on that photo with the climb picked." }));
  box.append(el("ol", { className: "help-list" }, ...q.map((h) => el("li", {},
    el("a", { href: deskLink(h.photo, h.climb_uuid, h.name), textContent: h.grade ? `${h.name} ${h.grade}` : h.name }),
    el("span", { className: "muted", textContent: ` · ${h.wall} · ${WHY_TEXT[h.why] || h.why}` })))));
  box.hidden = false;
}

function pick(uuid) {
  for (const x of document.querySelectorAll(".wall.picked, .plot .picked")) x.classList.remove("picked");
  const row = document.getElementById(`wall-${uuid}`);
  if (row) {
    row.classList.add("picked");
    row.scrollIntoView({ block: "nearest", behavior: "smooth" });
  }
  const mark = document.querySelector(`.plot [data-uuid="${CSS.escape(uuid)}"]`);
  if (mark) mark.classList.add("picked");
}

/**
 * The crag's walls as dots on a plain plot: north up, no basemap. `you`: where
 * the photo was taken, when it's near this crag.
 */
function plot(walls, cragName, you) {
  const placed = walls.filter(hasPlace);
  if (!placed.length) return null;
  const pts = placed.map((w) => ({ lat: w.lat, lng: w.lng }));
  if (you) pts.push(you);
  const lats = pts.map((p) => p.lat);
  const lngs = pts.map((p) => p.lng);
  const midLat = (Math.min(...lats) + Math.max(...lats)) / 2;
  const k = Math.cos(midLat * Math.PI / 180);
  const x0 = Math.min(...lngs) * k;
  const y0 = Math.max(...lats);
  // At least ~50 m across, so one wall alone still gets a sensible plot.
  const spanX = Math.max(Math.max(...lngs) * k - x0, 0.0005);
  const spanY = Math.max(y0 - Math.min(...lats), 0.0005);
  const W = 320;
  const PAD = 18;
  const MAX_H = 320;
  const sc = Math.min((W - 2 * PAD) / spanX, (MAX_H - 2 * PAD) / spanY);
  // From the real north-south span, so a lone wall gets a short plot.
  const H = Math.round(Math.min(MAX_H, Math.max(140, (y0 - Math.min(...lats)) * sc + 2 * PAD)));
  const offX = (W - (Math.max(...lngs) * k - x0) * sc) / 2;
  const offY = (H - (y0 - Math.min(...lats)) * sc) / 2;
  const at = (p) => [offX + (p.lng * k - x0) * sc, offY + (y0 - p.lat) * sc];

  const svg = svgEl("svg", { viewBox: `0 0 ${W} ${H}`, class: "plot", role: "img", "aria-label": `Walls at ${cragName}, north up` });
  svg.append(svgEl("rect", { x: 0.5, y: 0.5, width: W - 1, height: H - 1, rx: 10, class: "plot-bg" }));
  // Uncovered walls underneath, covered ones on top.
  const order = { none: 0, photos: 1, lines: 2 };
  for (const w of placed.slice().sort((a, b) => order[a.status] - order[b.status])) {
    const [x, y] = at(w);
    const g = svgEl("g", { class: `mark ${w.status}`, "data-uuid": w.uuid, tabindex: "0" });
    const title = svgEl("title");
    title.textContent = `${w.name}: ${STATUS_TEXT[w.status]}`;
    g.append(title);
    g.append(svgEl("circle", { cx: x, cy: y, r: 16, class: "hit" }));
    g.append(svgEl("circle", { cx: x, cy: y, r: w.status === "none" ? 4.5 : 7, class: "mark-dot" }));
    g.addEventListener("click", () => pick(w.uuid));
    g.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); pick(w.uuid); } });
    svg.append(g);
  }
  if (you) {
    const [x, y] = at(you);
    const g = svgEl("g", { class: "you" });
    const title = svgEl("title");
    title.textContent = "Where you took the photo";
    g.append(title);
    g.append(svgEl("path", { d: `M${x - 7} ${y - 7}L${x + 7} ${y + 7}M${x + 7} ${y - 7}L${x - 7} ${y + 7}` }));
    svg.append(g);
  }
  return svg;
}

/** What the page says about where the photo was taken. */
function nearText(walls, near) {
  const covered = walls.filter((w) => w.status === "lines" && hasPlace(w))
    .map((w) => ({ w, d: metres(near, w) }))
    .sort((a, b) => a.d - b.d);
  const best = covered[0];
  if (!best || best.d > NEAR_CRAG_M) {
    return "No wall with lines within 3 km of where you took the photo, so Identify can't answer there yet.";
  }
  if (best.d <= AT_WALL_M) {
    return `${best.w.name} has lines and is ${distanceText(best.d)} from where you took the photo. If that's the wall, try again from closer, straight on.`;
  }
  return `The nearest wall with lines is ${best.w.name}, ${distanceText(best.d)} from where you took the photo. Identify can't answer where you were yet.`;
}

function render(data, near) {
  const box = document.getElementById("crags");
  box.replaceChildren();
  renderHelp(data);
  const { walls, totals } = data;
  document.getElementById("empty").hidden = walls.length > 0;
  const t = [];
  if (totals.lines) t.push(`${totals.lines} wall${totals.lines === 1 ? "" : "s"} with lines`);
  if (totals.photos) t.push(`${totals.photos} with photos only`);
  if (totals.none) t.push(`${totals.none} with nothing yet`);
  document.getElementById("totals").textContent = t.join(", ");
  if (data.unplaced) {
    const u = document.getElementById("unplaced");
    u.textContent = `${data.unplaced} photo${data.unplaced === 1 ? " has" : "s have"} no wall yet. Set one on the desk.`;
    u.hidden = false;
  }
  if (data.more) {
    const m = document.getElementById("more");
    m.textContent = `${data.more} more walls not shown.`;
    m.hidden = false;
  }
  if (near) {
    const n = document.getElementById("near");
    n.textContent = nearText(walls, near);
    n.hidden = false;
  }

  // One section per crag. With a location, nearest crag first; else the most covered.
  const crags = new Map();
  for (const w of walls) {
    if (!crags.has(w.crag_uuid)) crags.set(w.crag_uuid, { uuid: w.crag_uuid, name: w.crag, walls: [] });
    crags.get(w.crag_uuid).walls.push(w);
  }
  const list = [...crags.values()];
  for (const c of list) {
    c.covered = c.walls.filter((w) => w.status === "lines").length;
    const ds = near ? c.walls.filter(hasPlace).map((w) => metres(near, w)) : [];
    c.distance = ds.length ? Math.min(...ds) : Infinity;
  }
  list.sort((a, b) => (near ? a.distance - b.distance : 0) || b.covered - a.covered || a.name.localeCompare(b.name));
  for (const c of list) {
    const sec = el("section", { className: "crag" });
    sec.dataset.uuid = c.uuid;
    sec.append(el("h2", { textContent: c.name }));
    sec.append(el("p", { className: "muted", textContent: `${c.covered} of ${c.walls.length} wall${c.walls.length === 1 ? "" : "s"} with lines` }));
    const you = near && c.distance <= MARK_M ? near : null;
    const p = plot(c.walls, c.name, you);
    if (p) sec.append(p, el("p", { className: "muted plot-note", textContent: "North is up. Tap a dot to find its wall." }));
    const ul = el("ul", { className: "walls" });
    const rows = c.walls.slice();
    if (near) rows.sort((a, b) => (hasPlace(a) ? metres(near, a) : Infinity) - (hasPlace(b) ? metres(near, b) : Infinity));
    for (const w of rows) ul.append(wallRow(w, you));
    sec.append(ul);
    box.append(sec);
  }
}

async function main() {
  const me = await climbid.requireSignIn();
  if (!me) return;
  let near = nearFromHash(location.hash);
  // Distances need the route-line module; without it the page still lists walls.
  if (near) {
    try {
      await climbidLines.load();
    } catch (_) {
      near = null;
    }
  }
  // Crags to download for offline identify (offline.js); works with no signal too.
  if (typeof renderOfflineCrags === "function") renderOfflineCrags(document.getElementById("offline"));
  try {
    const data = await climbid.call("/web/coverage");
    if (!data.has_pack) {
      const e = document.getElementById("error");
      e.textContent = "This server has no climb data, so it can't name walls.";
      e.hidden = false;
      return;
    }
    render(data, near);
  } catch (e) {
    const box = document.getElementById("error");
    box.textContent = navigator.onLine === false ? "No signal. Coverage needs the server." : `Couldn't load coverage: ${e.message}`;
    box.hidden = false;
  }
}

main();
