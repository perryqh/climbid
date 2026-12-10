// Offer a new view of a wall as a reference photo.
//
// When Identify matched a photo only just (the answer says `new_view`: the
// photo shows the wall from an angle, or in a light, the reference photos
// barely cover), the answer offers to send it as a reference photo, with the
// lines Identify drew on it. It goes in as a suggestion: a crag admin reviews
// it, or, from a crag admin on their own crags, it's used straight away.
//
// Privacy: nothing leaves the phone until the climber taps "Send as a
// reference photo", ticks the box that says the photo is kept, and taps Send.
// The server refuses a suggestion without consent=true as well.
"use strict";

/** Rounds a fraction to 5 places, inside the photo. */
function refRound(v) { return Math.min(1, Math.max(0, Math.round(v * 1e5) / 1e5)); }

function refDistToSegment(p, a, b) {
  const dx = b[0] - a[0], dy = b[1] - a[1], len = dx * dx + dy * dy;
  const t = len ? Math.max(0, Math.min(1, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len)) : 0;
  return Math.hypot(p[0] - a[0] - t * dx, p[1] - a[1] - t * dy);
}

/**
 * Fewer points, same shape: Ramer-Douglas-Peucker between the `fixed` indexes,
 * which are always kept. Returns the kept indexes, in order.
 */
function refSimplify(pts, eps, fixed) {
  const keep = new Set(fixed);
  const f = [...keep].sort((x, y) => x - y);
  const stack = [];
  for (let i = 0; i + 1 < f.length; i++) stack.push([f[i], f[i + 1]]);
  while (stack.length) {
    const [a, b] = stack.pop();
    let best = -1, bestD = eps;
    for (let i = a + 1; i < b; i++) {
      const d = refDistToSegment(pts[i], pts[a], pts[b]);
      if (d > bestD) { best = i; bestD = d; }
    }
    if (best >= 0) { keep.add(best); stack.push([a, best], [best, b]); }
  }
  return [...keep].sort((x, y) => x - y);
}

/**
 * An identify answer's drawn lines as the lines a suggestion carries: the same
 * conversion the /suggest/ editor makes when it opens a photo (desk.js
 * linesFromAnswer), so a crag admin reviews the same lines either way. Points
 * where a line goes from seen to hidden or back are kept; a kept stretch is
 * hidden when most of what it stands for was dashed.
 */
function answerLines(resp) {
  const out = [];
  for (const c of resp.climbs || []) {
    if (!c.line || c.line.points.length < 2) continue;
    const pts = c.line.points.map(([x, y]) => [refRound(x), refRound(y)]);
    const dashed = c.line.dashed || [];
    const fixed = [0, pts.length - 1];
    for (let i = 1; i < pts.length - 1; i++) if (!!dashed[i] !== !!dashed[i - 1]) fixed.push(i);
    const keep = refSimplify(pts, 0.004, fixed);
    const line = { climb_uuid: c.climb_uuid, climb_name: c.name, points: keep.map((i) => pts[i]), start: "ground", end: "top" };
    const hidden = [];
    for (let k = 0; k + 1 < keep.length; k++) {
      let n = 0;
      for (let i = keep[k]; i < keep[k + 1]; i++) if (dashed[i]) n++;
      if (n * 2 > keep[k + 1] - keep[k]) {
        const last = hidden[hidden.length - 1];
        if (last && last[1] === k) last[1] = k + 1; else hidden.push([k, k + 1]);
      }
    }
    if (hidden.length) line.hidden = hidden;
    out.push(line);
  }
  return out;
}

/** A random id for this photo's suggestion; the same one on every retry. */
function refRandomId() {
  const b = new Uint8Array(12);
  crypto.getRandomValues(b);
  return [...b].map((x) => "abcdefghijklmnopqrstuvwxyz0123456789"[x % 36]).join("");
}

/** Saves what happened to the offer on the phone's copy of the answer, if it has one. */
async function refRemember(entry, changes) {
  Object.assign(entry, changes);
  try {
    const kept = await store.get("history", entry.id);
    if (kept) await store.put("history", Object.assign(kept, changes));
  } catch (_) { /* private mode: nothing kept */ }
}

/** Whether to offer `entry` (a history entry, or one shaped like it) as a reference photo. */
function shouldOfferReference(entry) {
  const resp = entry.resp;
  return !!(resp && resp.status === "match" && resp.new_view === true && entry.blob
    && !entry.suggested && !entry.declinedReference && answerLines(resp).length);
}

/** The suggestion form for `entry`, with Identify's lines on it as guesses. */
function referenceForm(entry, lines) {
  const resp = entry.resp;
  const form = new FormData();
  // Only ever set here, after the box is ticked.
  form.append("consent", "true");
  form.append("reason", "new_view");
  form.append("client_id", entry.suggestId);
  form.append("captured_at_millis", String(entry.at));
  form.append("request_id", resp.request_id);
  form.append("answer", resp.status);
  if (resp.area_uuid) form.append("area_uuid", resp.area_uuid);
  for (const k of ["lat", "lng", "accuracy_m", "heading_deg"]) if (entry[k] != null) form.append(k, String(entry[k]));
  if (entry.pretend) form.append("pretend", "1"); // the real server turns these away
  form.append("lines", JSON.stringify(lines));
  // None drawn by the climber: these stay Identify's guesses and never
  // overwrite the lines on other reference photos.
  form.append("edited", "");
  form.append("photo", entry.blob, "photo.jpg");
  return form;
}

/**
 * The offer, or null when there's nothing to offer. `entry` is the answer's
 * history entry (photo, answer, location). Goes in the answer's action slot.
 */
function referenceOffer(entry) {
  if (!shouldOfferReference(entry)) return null;
  const editor = !!(climbid.who && climbid.who.editor);
  const box = document.createElement("div");
  box.className = "field offer new-view";

  const head = document.createElement("p");
  const strong = document.createElement("strong");
  strong.textContent = "A new angle on this wall. ";
  head.append(strong, "ClimbID only just recognised it: your photo shows the wall from an angle, or in a light, that its reference photos barely cover. As a reference photo it would help Identify recognise this wall for everyone.");
  const offer = document.createElement("button");
  offer.type = "button";
  offer.className = "button offer-open";
  offer.textContent = "Send as a reference photo";
  const no = document.createElement("button");
  no.type = "button";
  no.className = "link offer-no";
  no.textContent = "No thanks";
  const actions = document.createElement("div");
  actions.className = "offer-actions";
  actions.append(offer, no);

  // The consent step: hidden until the climber asks to send.
  const consent = document.createElement("div");
  consent.className = "offer-consent";
  consent.hidden = true;
  const what = document.createElement("p");
  what.textContent = "Sending keeps your photo on ClimbID, with the lines Identify drew on it. It becomes a reference photo: crag admins see it, and Identify uses it to recognise this wall for everyone.";
  const review = document.createElement("p");
  review.className = "muted";
  review.textContent = editor
    ? "On your own crags it's used straight away. Elsewhere a crag admin reviews it first."
    : "A crag admin reviews it first. If they turn it down, the photo is deleted.";
  const label = document.createElement("label");
  label.className = "choice";
  const tick = document.createElement("input");
  tick.type = "checkbox";
  tick.className = "offer-tick";
  label.append(tick, " Keep my photo on ClimbID as a reference photo.");
  const send = document.createElement("button");
  send.type = "button";
  send.className = "button primary offer-send";
  send.textContent = editor ? "Save" : "Send for review";
  send.disabled = true;
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "link offer-cancel";
  cancel.textContent = "Cancel";
  consent.append(what, review, label, send, cancel);

  const status = document.createElement("p");
  status.className = "muted offer-status";
  status.setAttribute("role", "status");

  box.append(head, actions, consent, status);

  offer.addEventListener("click", () => {
    actions.hidden = true;
    tick.checked = false;
    send.disabled = true;
    consent.hidden = false;
  });
  no.addEventListener("click", async () => {
    box.remove();
    await refRemember(entry, { declinedReference: true });
  });
  cancel.addEventListener("click", () => {
    consent.hidden = true;
    tick.checked = false;
    send.disabled = true;
    actions.hidden = false;
    status.textContent = "";
  });
  tick.addEventListener("change", () => { send.disabled = !tick.checked; });
  send.addEventListener("click", async () => {
    // Checked again here: nothing is sent without the tick.
    if (!tick.checked) return;
    if (!entry.suggestId) await refRemember(entry, { suggestId: refRandomId() });
    send.disabled = true;
    status.textContent = "Sending…";
    let r;
    try {
      r = await climbid.call("/web/suggestions", { method: "POST", body: referenceForm(entry, answerLines(entry.resp)) });
    } catch (e) {
      send.disabled = !tick.checked;
      status.textContent = e.status
        ? `Couldn't send: ${e.message}`
        : "No signal. Try again when you have a bar; the photo is still only on this phone.";
      return;
    }
    await refRemember(entry, { suggested: r.state });
    consent.hidden = true;
    status.textContent = r.state === "applied"
      ? "Saved. Identify uses your photo as a reference now."
      : "Sent. A crag admin will review it; once approved, Identify uses it.";
  });
  return box;
}
