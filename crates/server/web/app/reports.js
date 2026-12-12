"use strict";

// The reports page: crag admins and super admins. The server checks the role on
// every call; this page just sends anyone else home.

const WHAT = {
  wrong_wall: "Wrong wall",
  wrong_lines: "Lines in the wrong place",
  missing_climbs: "Climbs missing or misnamed",
  other: "Something else",
  line_set_aside: "Old line set aside",
  line_kept: "Old line kept, couldn't be redrawn",
};
// Filed by ClimbID itself when a corrected line couldn't follow onto another photo.
const FROM_CLIMBID = new Set(["line_set_aside", "line_kept"]);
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
  const auto = FROM_CLIMBID.has(r.what);
  if (!auto) li.append(el("p", { textContent: `Answer: ${STATUS[r.status] || r.status}, ${wall}${climbs ? ` (${climbs})` : ""}` }));
  if (r.note) li.append(el("blockquote", { textContent: r.note }));
  if (auto) {
    li.append(el("a", { href: `/desk/?photo=${encodeURIComponent(r.request_id)}`, textContent: "Open that photo on the desk" }), " ");
  }
  const meta = [auto ? `photo ${r.request_id}` : `request ${r.request_id}`];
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

// ---- Suggested lines ----

const ANSWER = { match: "after a match", no_match: "after no match", no_coverage: "where there were no reference photos" };

async function decide(id, what) {
  showError("");
  try {
    await climbid.call(`/web/suggestions/${encodeURIComponent(id)}/${what}`, { method: "POST" });
  } catch (e) {
    showError(e.message);
  }
  await loadSuggestions();
}

function suggestionRow(s) {
  const li = el("li", { className: `suggestion${s.state === "pending" ? "" : " resolved"}` });
  const when = new Date(s.created_unix * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
  const n = s.lines.length;
  li.append(el("strong", { textContent: `${n} line${n === 1 ? "" : "s"}${s.area_name ? ` near ${s.area_name}` : ""}` }));
  li.append(el("span", { className: "muted", textContent: ` · ${when} · ${s.suggester}` }));
  li.append(el("p", { className: "muted", textContent: `Drawn ${ANSWER[s.answer] || s.answer} · request ${s.request_id}` }));
  // Identify matched this photo only just, and the climber offered it as a reference photo.
  if (s.reason === "new_view") {
    li.append(el("p", { className: "new-view-note", textContent: "A new angle: Identify only just recognised this photo, so it would help as a reference photo. Its lines are Identify's own." }));
  }
  if (s.state === "pending") {
    const img = el("img", { alt: "The climber's photo", loading: "lazy", src: `/web/suggestions/${encodeURIComponent(s.id)}/photo` });
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", "0 0 1 1");
    svg.setAttribute("preserveAspectRatio", "none");
    // drawAnswer (store.js) draws an identify answer; these lines are the same shape.
    const list = el("ol", { className: "climbs" });
    const wrap = el("div", { className: "photo-wrap" }, img, svg); // before drawAnswer: its badges go in here
    drawAnswer({
      area_name: s.area_name,
      climbs: s.lines.map((l) => {
        const dashed = l.points.slice(1).map(() => false);
        for (const [a, b] of l.hidden || []) for (let i = a; i < b; i++) dashed[i] = true;
        // Lines the climber left as Identify drew them are guesses: shown dashed,
        // kept on the photo, but not redrawn on other photos.
        const guess = s.edited && !s.edited.includes(l.climb_uuid);
        return {
          climb_uuid: l.climb_uuid,
          name: guess ? `${l.climb_name} (Identify's guess, not changed)` : l.climb_name,
          tier: guess ? "dashed" : "solid",
          line: { points: l.points, dashed },
        };
      }),
    }, svg, list);
    if (s.edited) {
      const n = s.edited.length;
      li.append(el("p", { className: "muted", textContent: n
        ? `The climber drew or changed ${n} line${n === 1 ? "" : "s"}. Approving redraws only ${n === 1 ? "that climb" : "those climbs"} on other photos.`
        : "The climber didn't change any line. Approving adds the photo as a reference, but redraws nothing on other photos." }));
    }
    li.append(wrap, list);
    const ok = el("button", { type: "button", className: "button primary", textContent: "Approve" });
    ok.addEventListener("click", () => decide(s.id, "approve"));
    const no = el("button", { type: "button", className: "button", textContent: "Reject and delete photo" });
    no.addEventListener("click", () => {
      if (confirm("Reject these lines? The climber's photo is deleted.")) decide(s.id, "reject");
    });
    li.append(el("div", { className: "actions" }, ok, no));
  } else if (s.state === "applying") {
    li.append(el("p", { className: "muted", textContent: `Being approved by ${s.decided_by || "someone"} right now` }));
  } else {
    const verb = s.state === "approved" ? "Approved" : "Rejected";
    const extra = s.state === "approved" ? `, reference photo ${s.id}` : ", photo deleted";
    li.append(el("p", { className: "muted", textContent: `${verb} by ${s.decided_by || "someone"}${extra}` }));
  }
  return li;
}

async function loadSuggestions() {
  const all = document.getElementById("show-decided").checked;
  try {
    const { suggestions } = await climbid.call(`/web/suggestions${all ? "?all=true" : ""}`);
    document.getElementById("suggestions").replaceChildren(...suggestions.map(suggestionRow));
    document.getElementById("no-suggestions").hidden = suggestions.length > 0;
  } catch (e) {
    // A server without suggestions turned on answers 404: say nothing.
    if (e.status !== 404) showError(e.message);
    document.getElementById("no-suggestions").hidden = false;
  }
}

/** The daily summary email: shown only when this server sends them. */
async function loadDigest() {
  try {
    const d = await climbid.call("/web/digest");
    const box = document.getElementById("digest");
    box.checked = d.daily;
    document.getElementById("digest-box").hidden = !d.available;
    box.addEventListener("change", async () => {
      showError("");
      try {
        const r = await climbid.call("/web/digest", {
          method: "PUT",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ daily: box.checked }),
        });
        box.checked = r.daily;
      } catch (e) {
        box.checked = !box.checked;
        showError(e.message);
      }
    });
  } catch (_) {
    // An older server, or none: no box.
  }
}

(async () => {
  if (!(await climbid.requireSignIn({ editor: true }))) return;
  loadDigest();
  document.getElementById("show-all").addEventListener("change", load);
  document.getElementById("show-decided").addEventListener("change", loadSuggestions);
  await Promise.all([loadSuggestions(), load()]);
})();
