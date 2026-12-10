// "Pretend I'm at…": try Identify and Field Mode from home.
//
// Identify only compares a photo with reference photos near where the phone
// is, and Field Mode files a reference photo where it was taken, so from home
// neither works as it does at the crag. This picks a wall and has sensors.js
// report that wall's position instead of the phone's (see sensors.watch).
// The choice is kept on this phone until "Stop".
//
// Who may use it: on a staging copy (/web/config says staging), anyone who can
// edit, on Identify and Field Mode. On the real server, super admins only, and
// on Identify only. Anything that keeps a pretend location (a Field Mode photo,
// a suggested reference photo, a report) carries `pretend=1`, and the real
// server refuses it, so test photos can't join the real data.
"use strict";

const pretend = {
  KEY: "climbid-pretend",

  /** The wall pretended at, {uuid, name, lat, lng}, or null. */
  saved() {
    try {
      const w = JSON.parse(localStorage.getItem(this.KEY));
      return w && Number.isFinite(w.lat) && Number.isFinite(w.lng) && typeof w.name === "string" ? w : null;
    } catch (_) {
      return null;
    }
  },

  /** Keeps `wall` (or forgets it, with null). */
  save(wall) {
    if (wall) localStorage.setItem(this.KEY, JSON.stringify(wall));
    else localStorage.removeItem(this.KEY);
  },

  /** Whether `me` may pretend on `page` ("identify" or "capture"). */
  allowed(me, page, staging) {
    if (!me || !me.editor) return false;
    if (staging) return page === "identify" || page === "capture";
    return page === "identify" && me.role === "super_admin";
  },

  /**
   * The walls (areas climbs sit on directly) that have a position, by name,
   * from /desk/api/climbs/all. `crag` is the wall's parent area's name.
   */
  walls(all) {
    const byId = new Map(all.areas.map((a) => [a.uuid, a]));
    const holding = new Set(all.climbs.map((c) => c.area_uuid).filter(Boolean));
    return all.areas
      .filter((a) => holding.has(a.uuid) && Number.isFinite(a.lat) && Number.isFinite(a.lng))
      .map((a) => {
        const parent = a.parent_uuid ? byId.get(a.parent_uuid) : null;
        return { uuid: a.uuid, name: a.name, crag: parent ? parent.name : "", lat: a.lat, lng: a.lng };
      })
      .sort((x, y) => x.name.localeCompare(y.name) || x.crag.localeCompare(y.crag));
  },

  /** Walls whose name or crag holds every word of `query`, at most `max`. */
  match(walls, query, max = 12) {
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    if (!words.length) return [];
    return walls
      .filter((w) => { const t = `${w.name} ${w.crag}`.toLowerCase(); return words.every((q) => t.includes(q)); })
      .slice(0, max);
  },

  /**
   * Puts the switch after `#fix` when `me` may use it on `page`, and returns
   * the wall to pretend at on this page, or null (the phone's own location).
   */
  async setup(me, page) {
    let staging = false;
    try { staging = !!(await climbid.config()).staging; } catch (_) { /* no signal: the real server's rules */ }
    if (!this.allowed(me, page, staging)) return null;
    const at = this.saved();
    const fix = document.getElementById("fix");
    if (!fix) return at;
    const box = document.createElement("div");
    box.className = "pretend";
    box.id = "pretend";
    fix.after(box);
    if (at) this.renderOn(box, at, page, staging);
    else this.renderOff(box);
    return at;
  },

  renderOn(box, at, page, staging) {
    box.classList.add("on");
    const p = document.createElement("p");
    p.setAttribute("role", "status");
    const where = at.crag ? `${at.name} (${at.crag})` : at.name;
    const what = page === "capture"
      ? "Photos are filed as if taken there."
      : staging ? "Photos are identified as if taken there."
        : "Photos are identified as if taken there. Suggestions and reports are turned away while this is on.";
    p.append("Pretending you're at ", Object.assign(document.createElement("strong"), { textContent: where }), `. ${what} `);
    const stop = Object.assign(document.createElement("button"), { type: "button", className: "button", textContent: "Stop pretending" });
    stop.addEventListener("click", () => { this.save(null); location.reload(); });
    box.replaceChildren(p, stop);
  },

  renderOff(box) {
    const open = Object.assign(document.createElement("button"), { type: "button", className: "link", textContent: "Pretend I'm at a wall…" });
    open.addEventListener("click", () => this.openPicker(box));
    box.replaceChildren(open);
  },

  async openPicker(box) {
    const search = Object.assign(document.createElement("input"), { type: "search", placeholder: "Wall name", autocomplete: "off" });
    search.setAttribute("aria-label", "Wall to pretend you're at");
    const list = Object.assign(document.createElement("ul"), { className: "pretend-walls" });
    const note = Object.assign(document.createElement("p"), { className: "muted", textContent: "Loading walls…" });
    const cancel = Object.assign(document.createElement("button"), { type: "button", className: "link", textContent: "Cancel" });
    cancel.addEventListener("click", () => this.renderOff(box));
    box.replaceChildren(search, note, list, cancel);
    let walls = null;
    const show = () => {
      if (!walls) return; // still loading: shown once they arrive
      const found = this.match(walls, search.value);
      list.replaceChildren(...found.map((w) => {
        const li = document.createElement("li");
        const b = Object.assign(document.createElement("button"), { type: "button", className: "link" });
        b.textContent = w.crag ? `${w.name} · ${w.crag}` : w.name;
        b.addEventListener("click", () => { this.save(w); location.reload(); });
        li.append(b);
        return li;
      }));
      if (search.value.trim() && !found.length) note.textContent = "No wall by that name.";
      else note.textContent = "Type part of a wall's name.";
    };
    search.addEventListener("input", show);
    search.focus();
    try {
      walls = this.walls(await climbid.call("/desk/api/climbs/all"));
    } catch (_) {
      note.textContent = "Couldn't load the walls. Try again with signal.";
      return;
    }
    show(); // whatever was typed while they loaded
  },
};
