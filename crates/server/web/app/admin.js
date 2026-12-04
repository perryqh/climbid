"use strict";

// The people page: super admins only. The server checks the role on every call;
// this page just doesn't show itself to anyone else.

const ROLES = [
  ["super_admin", "Super admin"],
  ["crag_admin", "Crag admin"],
  ["regular", "Regular"],
];

function showError(msg) {
  const el = document.getElementById("error");
  el.textContent = msg || "";
  el.hidden = !msg;
}

function ago(unix) {
  if (!unix) return "never signed in";
  const days = Math.floor((Date.now() / 1000 - unix) / 86400);
  return days <= 0 ? "used today" : days === 1 ? "used yesterday" : `used ${days} days ago`;
}

const path = (email) => `/web/admin/users/${encodeURIComponent(email)}`;
const ALL = "*";

// Areas a crag admin can be given: [{uuid, name, path}], from the pack.
let areas = [];
const areaByPath = new Map();
const areaName = (uuid) => (areas.find((a) => a.uuid === uuid) || {}).path || uuid;

async function loadAreas() {
  try {
    areas = await climbid.call("/web/admin/areas");
  } catch (_) {
    areas = [];
  }
  areaByPath.clear();
  const list = document.getElementById("area-list");
  list.replaceChildren(...areas.map((a) => {
    areaByPath.set(a.path, a.uuid);
    return new Option(a.path, a.path);
  }));
}

async function setCrags(email, list) {
  showError("");
  try {
    await climbid.call(`${path(email)}/crags`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ areas: list }),
    });
  } catch (e) {
    showError(e.message);
  }
  await load();
}

// A crag admin's crags: a chip for each (tap × to take it away), a box to add
// one, and "All crags".
function crags(u) {
  const box = document.createElement("div");
  box.className = "crags";
  const all = u.areas.includes(ALL);
  const label = document.createElement("span");
  label.className = "muted";
  label.textContent = all ? "Crags: all" : u.areas.length ? "Crags:" : "Crags: none yet, so they can't change anything";
  box.append(label);
  if (!all) {
    for (const uuid of u.areas) {
      const chip = document.createElement("button");
      chip.className = "chip";
      chip.title = "Take this crag away";
      chip.textContent = `${areaName(uuid)} ×`;
      chip.addEventListener("click", () => setCrags(u.email, u.areas.filter((a) => a !== uuid)));
      box.append(chip);
    }
    const add = document.createElement("input");
    add.type = "search";
    add.setAttribute("list", "area-list");
    add.placeholder = areas.length ? "Add a crag or wall" : "No pack on the server";
    add.disabled = !areas.length;
    add.setAttribute("aria-label", `Add a crag for ${u.email}`);
    add.addEventListener("change", () => {
      const uuid = areaByPath.get(add.value);
      if (!uuid) { showError(add.value ? `No area called ${add.value}` : ""); return; }
      setCrags(u.email, [...u.areas, uuid]);
    });
    box.append(add);
  }
  const allLabel = document.createElement("label");
  const tick = document.createElement("input");
  tick.type = "checkbox";
  tick.checked = all;
  tick.addEventListener("change", () => setCrags(u.email, tick.checked ? [ALL] : []));
  allLabel.append(tick, " All crags");
  box.append(allLabel);
  return box;
}

async function setRole(email, role) {
  showError("");
  try {
    await climbid.call(path(email), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ role }),
    });
  } catch (e) {
    showError(e.message);
  }
  await load();
}

async function remove(email) {
  if (!confirm(`Remove ${email}? They are signed out everywhere and can't sign in again until invited.`)) return;
  showError("");
  try {
    await climbid.call(path(email), { method: "DELETE" });
  } catch (e) {
    showError(e.message);
  }
  await load();
}

function row(u, me) {
  const li = document.createElement("li");
  const who = document.createElement("div");
  who.className = "person";
  const email = document.createElement("strong");
  email.textContent = u.email + (u.email === me ? " (you)" : "");
  const seen = document.createElement("span");
  seen.className = "muted";
  seen.textContent = ago(u.last_used_unix);
  who.append(email, seen);

  const select = document.createElement("select");
  select.setAttribute("aria-label", `Role for ${u.email}`);
  for (const [value, label] of ROLES) {
    const o = new Option(label, value, false, value === u.role);
    select.append(o);
  }
  select.addEventListener("change", () => {
    if (u.email === me && select.value !== "super_admin" &&
        !confirm("Give up super admin? You won't be able to come back to this page.")) {
      select.value = u.role;
      return;
    }
    setRole(u.email, select.value);
  });

  const del = document.createElement("button");
  del.className = "link";
  del.textContent = "Remove";
  del.addEventListener("click", () => remove(u.email));

  li.append(who, select, del);
  if (u.role === "crag_admin") li.append(crags(u));
  return li;
}

async function load() {
  let data;
  try {
    data = await climbid.call("/web/admin/users");
  } catch (e) {
    if (e.status === 401 || e.status === 403) { location.href = "/app"; return; }
    showError(e.message);
    return;
  }
  const list = document.getElementById("people");
  list.replaceChildren(...data.users.map((u) => row(u, data.me)));
  await Promise.all([loadLinks(), loadWaiting()]);
}

// ---- Waiting list and crag admin requests ----

const VIA = { google: "with Google", email: "by email", app: "from the app" };

function when(unix) {
  const days = Math.floor((Date.now() / 1000 - unix) / 86400);
  return days <= 0 ? "today" : days === 1 ? "yesterday" : `${days} days ago`;
}

function waitingRow(w, names) {
  const li = document.createElement("li");
  const who = document.createElement("div");
  who.className = "person";
  const name = document.createElement("strong");
  name.textContent = w.name ? `${w.name} · ${w.email}` : w.email;
  const sub = document.createElement("span");
  sub.className = "muted";
  sub.textContent = w.role
    ? `${ROLE_NAMES[w.role] || w.role} already`
    : `Tried ${w.tries} time${w.tries === 1 ? "" : "s"} ${VIA[w.via] || ""}, last ${when(w.last_unix)}`;
  who.append(name, sub);
  if (w.request) {
    const ask = document.createElement("span");
    ask.className = "ask-line";
    const crags = w.request.crags.map((c) => names[c] || c);
    ask.textContent = `Wants to be a crag admin${crags.length ? `: ${crags.join(", ")}` : ""} (asked ${when(w.request.unix)})`;
    who.append(ask);
    if (w.request.note) {
      const note = document.createElement("blockquote");
      note.textContent = w.request.note;
      who.append(note);
    }
  }
  const actions = document.createElement("div");
  actions.className = "actions";
  const act = (label, cls, fn) => {
    const b = document.createElement("button");
    b.className = cls;
    b.textContent = label;
    b.addEventListener("click", async () => {
      showError("");
      b.disabled = true;
      try { await fn(); } catch (e) { showError(e.message); }
      await load();
    });
    actions.append(b);
  };
  const approve = (role) => climbid.call(`/web/admin/waitlist/${encodeURIComponent(w.email)}/approve`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ role }),
  });
  if (w.request && w.request.crags.length) act("Make crag admin", "button primary", () => approve("crag_admin"));
  if (!w.role) act("Invite", w.request && w.request.crags.length ? "button" : "button primary", () => approve("regular"));
  act(w.role ? "Dismiss request" : "Dismiss", "link", () =>
    climbid.call(`/web/admin/waitlist/${encodeURIComponent(w.email)}`, { method: "DELETE" }));
  li.append(who, actions);
  return li;
}

async function loadWaiting() {
  let data;
  try {
    data = await climbid.call("/web/admin/waitlist");
  } catch (e) {
    if (e.status !== 404) showError(e.message); // 404: a server without the list yet
    return;
  }
  document.getElementById("waiting-section").hidden = data.waiting.length === 0;
  document.getElementById("waiting-count").textContent = String(data.waiting.length);
  document.getElementById("waiting").replaceChildren(...data.waiting.map((w) => waitingRow(w, data.crag_names)));
}

// ---- Invite links ----

const ROLE_NAMES = Object.fromEntries(ROLES);
const STATUS = { expired: "Expired", used_up: "Used up", turned_off: "Turned off" };

function day(unix) {
  return new Date(unix * 1000).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function linkSummary(l) {
  const uses = l.max_uses ? `${l.uses} of ${l.max_uses} used` : `${l.uses} used`;
  if (l.status !== "active") return `${STATUS[l.status]} · ${uses}`;
  const left = l.expires_unix ? Math.ceil((l.expires_unix - Date.now() / 1000) / 86400) : null;
  const ends = left === null ? "never expires" : left <= 1 ? "expires within a day" : `expires in ${left} days`;
  return `${uses} · ${ends}`;
}

function linkRow(l) {
  const li = document.createElement("li");
  if (l.status !== "active") li.className = "off";
  const who = document.createElement("div");
  who.className = "person";
  const name = document.createElement("strong");
  name.textContent = `${l.note || `Link #${l.id}`} · ${ROLE_NAMES[l.role] || l.role}`;
  const sub = document.createElement("span");
  sub.className = "muted";
  sub.textContent = `${linkSummary(l)} · made ${day(l.created_unix)}`;
  who.append(name, sub);
  if (l.joined.length) {
    const joined = document.createElement("span");
    joined.className = "muted joined";
    joined.textContent = "Joined: " + l.joined.map((j) => j.email).join(", ");
    who.append(joined);
  }
  li.append(who);
  if (l.status === "active") {
    const off = document.createElement("button");
    off.className = "link";
    off.textContent = "Turn off";
    off.addEventListener("click", async () => {
      if (!confirm("Turn this link off? Nobody else can join with it. People who already joined stay.")) return;
      showError("");
      try {
        await climbid.call(`/web/admin/invites/${l.id}`, { method: "DELETE" });
      } catch (e) {
        showError(e.message);
      }
      await loadLinks();
    });
    li.append(off);
  }
  return li;
}

async function loadLinks() {
  try {
    const data = await climbid.call("/web/admin/invites");
    document.getElementById("links").replaceChildren(...data.invites.map(linkRow));
  } catch (e) {
    showError(e.message);
  }
}

const numberOrNull = (v) => (v === "" ? null : Number(v));

document.getElementById("new-link").addEventListener("submit", async (e) => {
  e.preventDefault();
  showError("");
  try {
    const made = await climbid.call("/web/admin/invites", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        role: document.getElementById("link-role").value,
        note: document.getElementById("link-note").value.trim() || null,
        expires_in_days: numberOrNull(document.getElementById("link-days").value),
        max_uses: numberOrNull(document.getElementById("link-uses").value),
      }),
    });
    document.getElementById("link-url").value = `${location.origin}/join#${made.code}`;
    document.getElementById("link-made").hidden = false;
    document.getElementById("link-share").hidden = !navigator.share;
    document.getElementById("link-note").value = "";
  } catch (err) {
    showError(err.message);
  }
  await loadLinks();
});

document.getElementById("link-copy").addEventListener("click", async () => {
  const input = document.getElementById("link-url");
  const button = document.getElementById("link-copy");
  try {
    await navigator.clipboard.writeText(input.value);
  } catch (_) {
    input.select(); // no clipboard access: leave it selected to copy by hand
    return;
  }
  button.textContent = "Copied";
  setTimeout(() => { button.textContent = "Copy"; }, 2000);
});

document.getElementById("link-share").addEventListener("click", () => {
  const url = document.getElementById("link-url").value;
  navigator.share({ title: "Join me on ClimbID", text: "Photograph a climbing wall and see its climbs.", url })
    .catch(() => { /* closed the share sheet */ });
});

document.getElementById("invite").addEventListener("submit", async (e) => {
  e.preventDefault();
  const input = document.getElementById("new-email");
  const email = input.value.trim();
  if (!email) return;
  await setRole(email, document.getElementById("new-role").value);
  if (document.getElementById("error").hidden) input.value = "";
});

(async () => {
  const me = await climbid.requireSignIn({ superAdmin: true });
  if (!me) return;
  await loadAreas();
  await load();
})();
