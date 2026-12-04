"use strict";

// The reports page: crag admins and super admins. The server checks the role on
// every call; this page just sends anyone else home.

const WHAT = {
  wrong_wall: "Wrong wall",
  wrong_lines: "Lines in the wrong place",
  missing_climbs: "Climbs missing or misnamed",
  other: "Something else",
};
const STATUS = { match: "matched", no_match: "no match", no_coverage: "no coverage" };

function showError(msg) {
  const el = document.getElementById("error");
  el.textContent = msg || "";
  el.hidden = !msg;
}

function el(tag, props = {}, ...kids) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids);
  return e;
}

async function setResolved(id, resolved) {
  showError("");
  try {
    await climbid.call(`/web/reports/${encodeURIComponent(id)}`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ resolved }),
    });
  } catch (e) {
    showError(e.message);
  }
  await load();
}

function row(r) {
  const li = el("li", { className: r.resolved_unix ? "resolved" : "" });
  const when = new Date(r.created_unix * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
  li.append(el("strong", { textContent: WHAT[r.what] || r.what }));
  li.append(el("span", { className: "muted", textContent: ` · ${when} · ${r.reporter}` }));
  const wall = r.area_name || r.area_uuid || "no wall";
  const climbs = r.climbs.map((c) => c.name || c.climb_uuid).join(", ");
  li.append(el("p", { textContent: `Answer: ${STATUS[r.status] || r.status}, ${wall}${climbs ? ` (${climbs})` : ""}` }));
  if (r.note) li.append(el("blockquote", { textContent: r.note }));
  const meta = [`request ${r.request_id}`];
  if (r.lat != null) {
    const acc = r.accuracy_m != null ? ` ±${Math.round(r.accuracy_m)} m` : "";
    meta.push(`at ${r.lat.toFixed(5)}, ${r.lng.toFixed(5)}${acc}`);
  }
  li.append(el("p", { className: "muted", textContent: meta.join(" · ") }));
  if (r.lat != null) {
    li.append(el("a", {
      href: `https://www.openstreetmap.org/?mlat=${r.lat}&mlon=${r.lng}#map=19/${r.lat}/${r.lng}`,
      target: "_blank", rel: "noopener noreferrer", textContent: "Map",
    }), " ");
  }
  if (r.has_photo) {
    const img = el("img", { alt: "The climber's photo", loading: "lazy", src: `/web/reports/${encodeURIComponent(r.id)}/photo` });
    li.append(el("div", { className: "report-photo" }, img));
  }
  if (r.resolved_unix) {
    li.append(el("p", { className: "muted", textContent: `Resolved by ${r.resolved_by || "someone"}` }));
  }
  const b = el("button", { type: "button", className: "button", textContent: r.resolved_unix ? "Open again" : "Mark resolved" });
  b.addEventListener("click", () => setResolved(r.id, !r.resolved_unix));
  li.append(b);
  return li;
}

async function load() {
  const all = document.getElementById("show-all").checked;
  try {
    const { reports } = await climbid.call(`/web/reports${all ? "?all=true" : ""}`);
    document.getElementById("reports").replaceChildren(...reports.map(row));
    document.getElementById("empty").hidden = reports.length > 0;
  } catch (e) {
    showError(e.message);
  }
}

(async () => {
  if (!(await climbid.requireSignIn({ editor: true }))) return;
  document.getElementById("show-all").addEventListener("change", load);
  await load();
})();
