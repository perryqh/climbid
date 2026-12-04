"use strict";

// Asking to be a crag admin: from the waiting list (with the token the sign-in
// answer gave, kept in sessionStorage), or as a signed-in regular user.

let token = null;
let waitingEmail = null;
try {
  const w = JSON.parse(sessionStorage.getItem("climbid.waitlist") || "null");
  if (w && /^[0-9a-f]{64}$/.test(w.token)) { token = w.token; waitingEmail = w.email; }
} catch (_) { /* nothing kept */ }

const headers = (extra = {}) => (token ? { ...extra, "X-Waitlist-Token": token } : extra);
const picked = new Map(); // uuid -> path
const byPath = new Map(); // path -> uuid

function say(id, text) {
  const el = document.getElementById(id);
  el.textContent = text;
  el.hidden = !text;
}

function drawPicked() {
  const box = document.getElementById("picked");
  box.replaceChildren(...[...picked].map(([uuid, p]) => {
    const chip = document.createElement("button");
    chip.type = "button";
    chip.className = "chip picked";
    chip.title = "Take this crag off";
    chip.textContent = `${p} ×`;
    chip.addEventListener("click", () => { picked.delete(uuid); drawPicked(); });
    return chip;
  }));
}

async function loadCrags() {
  let crags = [];
  try { crags = await climbid.call("/web/crag-choices", { headers: headers() }); } catch (_) { /* type them in the note */ }
  const list = document.getElementById("crag-list");
  list.replaceChildren(...crags.map((a) => { byPath.set(a.path, a.uuid); return new Option(a.path, a.path); }));
  const search = document.getElementById("crag-search");
  const pick = () => {
    const uuid = byPath.get(search.value);
    if (uuid) { picked.set(uuid, search.value); search.value = ""; drawPicked(); }
  };
  search.addEventListener("change", pick);
  search.addEventListener("input", pick);
}

async function send(ev) {
  ev.preventDefault();
  say("ask-error", "");
  const note = document.getElementById("note").value.trim();
  if (!picked.size && !note) { say("ask-error", "Pick a crag, or say which ones in the note."); return; }
  const button = document.querySelector("#ask button[type=submit]");
  button.disabled = true;
  try {
    await climbid.call("/web/crag-admin-request", {
      method: "POST",
      headers: headers({ "Content-Type": "application/json" }),
      body: JSON.stringify({ crags: [...picked.keys()], note }),
    });
    document.getElementById("ask").hidden = true;
    say("done", waitingEmail
      ? `Thanks! We'll email ${waitingEmail} when you're in.`
      : "Thanks! A super admin will look at it soon.");
  } catch (e) {
    say("ask-error", e.status === 403
      ? "This page has expired. Sign in again to ask."
      : e.message.charAt(0).toUpperCase() + e.message.slice(1) + ".");
  } finally {
    button.disabled = false;
  }
}

(async () => {
  const me = await climbid.me();
  if (me) {
    token = null; // signed in: the session says who's asking
    waitingEmail = null;
    document.getElementById("who").textContent = me.email;
    if (me.editor) { say("nope", "You're already a crag admin. Thanks for helping!"); return; }
  } else if (!token) {
    say("nope", "Sign in first, then ask from the ClimbID home page.");
    return;
  }
  document.getElementById("ask").hidden = false;
  document.getElementById("ask").addEventListener("submit", send);
  await loadCrags();
})();
