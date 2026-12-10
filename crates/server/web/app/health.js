"use strict";

// The health page: super admins only. The server checks the role; this page
// sends anyone else home.

function el(tag, props = {}, ...kids) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids);
  return e;
}

function pct(r) {
  return r == null ? "–" : `${Math.round(r * 100)}%`;
}

/** A time bucket's upper bound, as "≤ 1.5 s". */
function msText(ms) {
  if (ms == null) return "–";
  if (ms < 1000) return `≤ ${ms} ms`;
  if (ms >= 60000) return `≤ ${ms / 60000} min`;
  return `≤ ${ms / 1000} s`;
}

function ago(s) {
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d) return `${d} d ${h} h`;
  if (h) return `${h} h ${m} min`;
  return `${m} min`;
}

function live(l, now) {
  const parts = [`Up ${ago(l.uptime_s)}`, `${l.references} reference photo${l.references === 1 ? "" : "s"} with lines`];
  if (l.desk_photos != null) parts.push(`${l.desk_photos} on the desk`);
  parts.push(`${l.slots_free} identify slot${l.slots_free === 1 ? "" : "s"} free`);
  if (l.memory_mb != null) parts.push(`${l.memory_mb} MB memory`);
  // Which build is running: the commit, and how long ago it was built.
  if (l.commit) {
    const built = l.built_unix ? `, built ${ago(Math.max(0, now - l.built_unix))} ago` : "";
    parts.push(`build ${l.commit.slice(0, 12)}${built}`);
  }
  return parts.join(" · ");
}

// Rows of the windows table: label, and how to show one window's value.
const ROWS = [
  ["Asked", (w) => String(w.requests)],
  ["Answered", (w) => String(w.answered)],
  ["Match", (w) => pct(w.match_rate)],
  ["No match", (w) => pct(w.no_match_rate)],
  ["No photos near", (w) => pct(w.no_coverage_rate)],
  ["Busy", (w) => (w.busy + w.limited ? `${pct(w.busy_rate)} (${w.busy + w.limited})` : pct(w.busy_rate))],
  ["Refused", (w) => String(w.refused)],
  ["Errors", (w) => String(w.failed)],
  ["p50 time", (w) => msText(w.p50_ms)],
  ["p95 time", (w) => msText(w.p95_ms)],
];

function windows(data) {
  const body = document.querySelector("#windows tbody");
  body.replaceChildren(...ROWS.map(([label, f]) => {
    const tr = el("tr", {}, el("th", { scope: "row", textContent: label }));
    for (const w of [data.last_hour, data.last_day, data.last_week]) {
      const td = el("td", { textContent: f(w) });
      // Any error, or more than 1 in 20 turned away busy, stands out.
      if ((label === "Errors" && w.failed) || (label === "Busy" && w.busy_rate > 0.05)) td.className = "warn";
      tr.append(td);
    }
    return tr;
  }));
}

function times(data) {
  const list = document.getElementById("times");
  const total = data.week_ms.reduce((a, b) => a + b, 0);
  document.getElementById("no-times").hidden = total > 0;
  list.hidden = total === 0;
  if (!total) return list.replaceChildren();
  // Only the span of buckets that hold something.
  const first = data.week_ms.findIndex((n) => n > 0);
  const last = data.week_ms.length - 1 - data.week_ms.slice().reverse().findIndex((n) => n > 0);
  const max = Math.max(...data.week_ms);
  const rows = [];
  for (let i = first; i <= last; i++) {
    const n = data.week_ms[i];
    const bar = el("span", { className: "bar-fill" });
    bar.style.width = `${(n / max) * 100}%`;
    rows.push(el("li", { title: `${n} identif${n === 1 ? "y" : "ies"} ${msText(data.ms_bounds[i])}` },
      el("span", { className: "bar-label", textContent: msText(data.ms_bounds[i]) }),
      el("span", { className: "bar-track" }, bar),
      el("span", { className: "bar-value", textContent: String(n) })));
  }
  list.replaceChildren(...rows);
}

function days(data) {
  const fmt = new Intl.DateTimeFormat([], { month: "short", day: "numeric", timeZone: "UTC" });
  const body = document.querySelector("#days tbody");
  body.replaceChildren(...data.days.slice().reverse().map((d) => el("tr", { className: d.requests ? "" : "quiet" },
    el("th", { scope: "row", textContent: fmt.format(new Date(d.day_unix * 1000)) }),
    el("td", { textContent: String(d.requests) }),
    el("td", { textContent: pct(d.match_rate) }),
    el("td", { textContent: pct(d.no_match_rate) }),
    el("td", { textContent: pct(d.no_coverage_rate) }),
    el("td", { textContent: pct(d.busy_rate) }),
    el("td", { textContent: msText(d.p95_ms) }))));
}

function reports(data) {
  const sec = document.getElementById("reports-section");
  if (!data.reports) { sec.hidden = true; return; }
  const { weeks, walls } = data.reports;
  const fmt = new Intl.DateTimeFormat([], { month: "short", day: "numeric" });
  const head = el("tr", {}, el("th", { scope: "col", textContent: "Wall" }),
    ...weeks.map((w) => el("th", { scope: "col", textContent: fmt.format(new Date(w * 1000)) })),
    el("th", { scope: "col", textContent: "Total" }));
  document.querySelector("#reports thead").replaceChildren(head);
  document.querySelector("#reports tbody").replaceChildren(...walls.map((w) => el("tr", {},
    el("th", { scope: "row", textContent: w.name || w.area_uuid }),
    ...w.weeks.map((n) => el("td", { textContent: n ? String(n) : "·", className: n ? "hot" : "" })),
    el("td", { textContent: String(w.total) }))));
  document.getElementById("reports").hidden = walls.length === 0;
  document.getElementById("no-reports").hidden = walls.length > 0;
}

// ---- Climb data: installing a newer climbid-data pack ----

const PACK_DATE = new Intl.DateTimeFormat([], { year: "numeric", month: "short", day: "numeric" });

function packDate(v) {
  if (v == null) return "";
  const d = typeof v === "number" ? new Date(v * 1000) : new Date(v);
  return Number.isNaN(d.getTime()) ? "" : PACK_DATE.format(d);
}

function plural(n, one, many = `${one}s`) {
  return `${n} ${n === 1 ? one : many}`;
}

/** "+3 added, 1 removed, 2 changed" for one kind, or "no change". */
function packCounts(c, kind) {
  const parts = [];
  if (c.added) parts.push(`${c.added} added`);
  if (c.removed) parts.push(`${c.removed} removed`);
  if (c.changed) parts.push(`${c.changed} changed`);
  return `${kind}: ${c.after}${parts.length ? ` (${parts.join(", ")})` : ", no change"}`;
}

function packError(e) {
  const box = document.getElementById("pack-error");
  box.textContent = e ? e.message : "";
  box.hidden = !e;
}

async function packStatus() {
  const s = await climbid.call("/web/admin/pack");
  document.getElementById("pack-section").hidden = false;
  const counts = `${plural(s.climbs, "climb")} in ${plural(s.areas, "area")}`;
  let what;
  if (s.installed) {
    what = `Release ${s.installed.tag}, installed ${packDate(s.installed.installed_at)} by ${s.installed.installed_by}.`;
  } else if (s.file) {
    what = `A pack copied onto the server by hand (SHA-256 ${s.file.sha256.slice(0, 8)}).`;
  } else {
    what = "No pack yet: the desk only knows climbs tagged at capture.";
  }
  document.getElementById("pack-now").textContent = s.file ? `${what} ${counts}.` : what;
  return s;
}

/** Shows a dry run's comparison, with Install (and the extra step a drop needs). */
function packOffer(box, release, diff) {
  const d = diff;
  box.append(
    el("p", { textContent: packCounts(d.climbs, "Climbs") }),
    el("p", { textContent: packCounts(d.areas, "Areas") }),
  );
  const install = el("button", { type: "button", className: "button primary", textContent: `Install ${release.tag}` });
  install.id = "pack-install";
  if (d.in_use_total) {
    box.append(el("p", {
      className: "in-use",
      textContent: `This pack drops ${plural(d.in_use_total, "climb or area", "climbs or areas")} that desk photos still use:`,
    }));
    box.append(el("ul", {}, ...d.in_use.map((u) => el("li", {
      textContent: `${u.name} (${u.kind}) on ${plural(u.photo_count, "photo")}`,
    }))));
    if (d.in_use_total > d.in_use.length) box.append(el("p", { className: "muted", textContent: `and ${d.in_use_total - d.in_use.length} more.` }));
    const tick = el("input", { type: "checkbox", id: "pack-force" });
    box.append(el("label", {}, tick, el("span", { textContent: "Install anyway. Those photos keep their lines, but the desk marks those ids as not in the pack until they're fixed." })));
    install.disabled = true;
    tick.addEventListener("change", () => { install.disabled = !tick.checked; });
  }
  install.addEventListener("click", async () => {
    packError(null);
    install.disabled = true;
    install.textContent = "Installing…";
    try {
      const out = await climbid.call("/web/admin/pack/install", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ tag: release.tag, force: d.in_use_total > 0 }),
      });
      box.replaceChildren(el("p", { textContent: `Installed ${out.release.tag}. Every page uses it from now on.` }));
      await packStatus();
    } catch (e) {
      packError(e);
      install.disabled = false;
      install.textContent = `Install ${release.tag}`;
    }
  });
  box.append(el("div", { className: "pack-actions" }, install));
}

async function packCheck() {
  const btn = document.getElementById("pack-check");
  const box = document.getElementById("pack-result");
  packError(null);
  box.hidden = true;
  box.replaceChildren();
  btn.disabled = true;
  btn.textContent = "Checking…";
  try {
    const c = await climbid.call("/web/admin/pack/check", { method: "POST" });
    box.hidden = false;
    if (!c.latest) {
      box.append(el("p", { textContent: "No releases of this pack yet." }));
      return;
    }
    const r = c.latest;
    const when = packDate(r.published_at);
    if (c.up_to_date) {
      box.append(el("p", { textContent: `Up to date: ${r.tag}${when ? `, published ${when}` : ""}.` }));
      return;
    }
    box.append(el("p", { textContent: `${r.tag} is available${when ? `, published ${when}` : ""}. Comparing it with the pack in use…` }));
    btn.textContent = "Comparing…";
    const dry = await climbid.call("/web/admin/pack/install", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ tag: r.tag, dry_run: true }),
    });
    box.firstChild.textContent = `${r.tag} is available${when ? `, published ${when}` : ""}.`;
    packOffer(box, r, dry.diff);
  } catch (e) {
    packError(e);
  } finally {
    btn.disabled = false;
    btn.textContent = "Check for update";
  }
}

async function packCard() {
  try {
    await packStatus();
  } catch (_) {
    // Not set up on this server (404): no card.
    return;
  }
  document.getElementById("pack-check").addEventListener("click", packCheck);
}

async function main() {
  const me = await climbid.requireSignIn({ superAdmin: true });
  if (!me) return;
  try {
    const data = await climbid.call("/web/health");
    document.getElementById("live").textContent = live(data.live, data.now_unix);
    windows(data);
    times(data);
    days(data);
    reports(data);
    packCard();
  } catch (e) {
    const box = document.getElementById("error");
    box.textContent = `Couldn't load health: ${e.message}`;
    box.hidden = false;
  }
}

main();
