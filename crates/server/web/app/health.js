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
  } catch (e) {
    const box = document.getElementById("error");
    box.textContent = `Couldn't load health: ${e.message}`;
    box.hidden = false;
  }
}

main();
