"use strict";

// Kept photos: super admins only. The server checks the role; this page sends
// anyone else home. Photos are ones a climber chose to keep, most often after
// Identify found no wall (consent "keep_after_answer").

function el(tag, props = {}, ...kids) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids);
  return e;
}

const KEPT_STATUS = {
  match: "Identify matched it",
  no_match: "Identify found no wall",
  no_coverage: "No reference photos near it",
};

const KEPT_CONSENT = {
  keep_after_answer: "kept after the answer",
  "keep_photo=true": "kept when sent",
};

/** One kept photo as a list row. */
function keptRow(p, days) {
  const li = el("li", { className: "kept" });
  const when = p.received_unix ? new Date(p.received_unix * 1000) : null;
  const meta = [];
  if (when) meta.push(when.toLocaleString());
  meta.push(KEPT_STATUS[p.status] || p.status || "");
  if (p.consent) meta.push(KEPT_CONSENT[p.consent] || p.consent);
  if (when) {
    const left = Math.ceil(days - (Date.now() / 1000 - p.received_unix) / 86400);
    meta.push(left > 0 ? `deleted in ${left} day${left === 1 ? "" : "s"}` : "deleted soon");
  }
  li.append(el("p", { textContent: meta.filter(Boolean).join(" · ") }));
  const gps = Array.isArray(p.gps) && p.gps.length === 2 ? p.gps : null;
  const where = el("p", { className: "muted" });
  if (gps) {
    const acc = p.accuracy_m != null ? ` (±${Math.round(p.accuracy_m)} m)` : "";
    where.append(el("a", { href: `/coverage#near=${gps[0].toFixed(5)},${gps[1].toFixed(5)}`, textContent: `${gps[0].toFixed(5)}, ${gps[1].toFixed(5)}` }), acc);
  } else {
    where.textContent = "No location.";
  }
  if (p.suggestions && p.suggestions.length) where.append(` · Might be one of ${p.suggestions.length} nearby wall${p.suggestions.length === 1 ? "" : "s"}.`);
  li.append(where);
  const img = el("img", { alt: "A kept photo", loading: "lazy", src: `/web/kept/${encodeURIComponent(p.id)}/photo` });
  li.append(el("div", { className: "report-photo" }, img));
  const del = el("button", { type: "button", className: "link kept-delete", textContent: "Delete now" });
  const status = el("span", { className: "muted" });
  del.addEventListener("click", async () => {
    del.disabled = true;
    try {
      await climbid.call(`/web/kept/${encodeURIComponent(p.id)}`, { method: "DELETE" });
      li.remove();
      document.getElementById("none").hidden = document.querySelectorAll("#photos li").length > 0;
    } catch (e) {
      del.disabled = false;
      status.textContent = ` Couldn't delete: ${e.message}`;
    }
  });
  li.append(el("p", {}, del, status));
  return li;
}

async function main() {
  const me = await climbid.requireSignIn({ superAdmin: true });
  if (!me) return;
  try {
    const data = await climbid.call("/web/kept");
    document.getElementById("days").textContent = String(data.keep_days);
    document.getElementById("photos").replaceChildren(...data.photos.map((p) => keptRow(p, data.keep_days)));
    document.getElementById("none").hidden = data.photos.length > 0;
    document.getElementById("more").hidden = !data.more;
  } catch (e) {
    const box = document.getElementById("error");
    box.textContent = `Couldn't load kept photos: ${e.message}`;
    box.hidden = false;
  }
}

main();
