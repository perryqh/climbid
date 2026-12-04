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
}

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
