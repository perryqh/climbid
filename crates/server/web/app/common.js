// Shared by every page: who is signed in, and calls back to this server.
"use strict";

/**
 * Said when the phone won't keep a photo. Safari's Private Browsing (and some
 * other private tabs) refuses to store photos in IndexedDB, while text saves fine.
 */
const CANT_SAVE_PHOTOS = "This phone wouldn't save the photo. Private tabs can't save photos, so open ClimbID in a normal tab to keep them.";

const climbid = {
  /** The signed-in user ({email, role, editor}), or null. role: super_admin, crag_admin or regular. */
  async me() {
    try {
      const r = await fetch("/web/me", { credentials: "same-origin" });
      this.who = r.ok ? await r.json() : null;
    } catch (_) {
      this.who = null; // no signal and nothing kept from an earlier visit
    }
    if (this.who) this.menu(this.who);
    return this.who;
  },

  /**
   * How many reports and suggested lines wait for a crag admin: fetched once
   * per page, shared by the menu's dot and the home page's Reports tile.
   * Rejects with no signal.
   */
  waiting() {
    this._waiting = this._waiting || Promise.all([
      this.call("/web/reports"),
      this.call("/web/suggestions"),
    ]).then(([{ reports }, { suggestions }]) => reports.length + suggestions.length);
    return this._waiting;
  },

  /**
   * The header's menu (☰) for whoever is signed in: the same places on every
   * page, plus Crag tools for crag admins and People, Health and Kept photos for
   * super admins. The server still checks every page; this only hides links a role
   * can't open. A dot on the button when Reports has something waiting.
   */
  menu(me) {
    const bar = document.querySelector("header.bar");
    if (!bar) return;
    bar.querySelector(".menu-button")?.remove();
    document.getElementById("menu")?.remove();
    const super_ = me.role === "super_admin";
    const link = (href, icon, label) => {
      const here = href === location.pathname;
      return `<a href="${href}"${here ? ' aria-current="page"' : ""}><svg class="i" viewBox="0 0 24 24" aria-hidden="true">${MENU_ICONS[icon]}</svg><span>${label}</span></a>`;
    };
    const dialog = document.createElement("dialog");
    dialog.id = "menu";
    dialog.className = "menu";
    dialog.setAttribute("aria-label", "Menu");
    dialog.innerHTML = `
      <div class="menu-who"><strong class="menu-email"></strong><span>${MENU_ROLE_NAMES[me.role] || ""}</span></div>
      <nav>
        ${link("/app", "home", "Home")}
        ${link("/history", "history", "History")}
        ${link("/sends", "sends", "Sends")}
        ${link("/coverage", "coverage", "Where Identify works")}
        ${me.role === "regular" ? link("/help-out", "draw", "Help map your crag") : ""}
        ${me.editor ? `<h2>Crag tools</h2>
        ${link("/capture", "capture", "Add photos")}
        ${link("/desk/", "draw", "Draw lines")}
        ${link("/reports", "reports", "Reports")}` : ""}
        ${super_ ? `<h2>Super admin</h2>
        ${link("/admin", "people", "People")}
        ${link("/health", "health", "Health")}
        ${link("/kept", "kept", "Kept photos")}` : ""}
        <hr>
        ${link("/app#account", "account", "Account and sign out")}
      </nav>`;
    dialog.querySelector(".menu-email").textContent = me.email;
    const button = document.createElement("button");
    button.type = "button";
    button.className = "menu-button";
    button.setAttribute("aria-label", "Menu");
    button.setAttribute("aria-haspopup", "dialog");
    button.setAttribute("aria-controls", "menu");
    button.innerHTML = `<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 7h16M4 12h16M4 17h16"/></svg><span class="menu-dot" hidden></span>`;
    button.addEventListener("click", () => dialog.showModal());
    // A tap outside the panel lands on the dialog itself (its backdrop): close.
    dialog.addEventListener("click", (ev) => { if (ev.target === dialog) dialog.close(); });
    // A link to this same page (Account on the home page) only scrolls: close too.
    dialog.addEventListener("click", (ev) => { if (ev.target.closest("a")) dialog.close(); });
    bar.classList.add("has-menu");
    bar.append(button);
    document.body.append(dialog);
    if (me.editor) {
      this.waiting().then((n) => {
        if (!n) return;
        button.querySelector(".menu-dot").hidden = false;
        button.setAttribute("aria-label", `Menu, ${n} waiting in Reports`);
        const badge = document.createElement("span");
        badge.className = "badge";
        badge.textContent = n > 99 ? "99+" : String(n);
        dialog.querySelector('a[href="/reports"]').append(badge);
      }).catch(() => { /* no signal: no dot, the menu still works */ });
    }
  },

  /** Who /web/me last said is signed in, or null. */
  who: null,

  /** Sends to this server; the session cookie and Origin go with it. */
  async call(path, opts = {}) {
    const r = await fetch(path, { credentials: "same-origin", ...opts });
    let body = null;
    try { body = await r.json(); } catch (_) { /* empty body */ }
    if (!r.ok) {
      const msg = body && body.error ? body.error.message : `HTTP ${r.status}`;
      const e = new Error(msg);
      e.status = r.status;
      e.code = body && body.error ? body.error.code : null;
      e.body = body;
      e.retryAfter = Number(r.headers.get("Retry-After")) || 0;
      throw e;
    }
    return body;
  },

  /** The server's /web/config, fetched once per page. */
  config() {
    this._config = this._config || this.call("/web/config");
    return this._config;
  },

  /**
   * "Email me a sign-in link", when the server can send email: shows the
   * .email-only parts and sends the form. `invite`: the code of the invite link
   * this page came from, so a new address can join with it.
   */
  async emailSignIn(invite = null) {
    const form = document.getElementById("email-form");
    const sent = document.getElementById("email-sent");
    let on = false;
    try { on = (await this.config()).email_sign_in; } catch (_) { /* no signal: Google only */ }
    if (!form || !on) return;
    for (const el of document.querySelectorAll(".email-only")) el.hidden = false;
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const input = form.querySelector("input[type=email]");
      const email = input.value.trim();
      const button = form.querySelector("button");
      sent.classList.remove("error");
      button.disabled = true;
      try {
        await this.call("/web/email-link", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(invite ? { email, invite } : { email }),
        });
        // The same answer whether or not the address is invited: see email_link.rs.
        sent.textContent = `If ${email} can use ClimbID, a sign-in link is on its way. Open it on any device within 15 minutes.`;
        form.hidden = true;
        document.getElementById("email-again").hidden = false;
      } catch (e) {
        sent.textContent = e.status === 400 ? "That doesn't look like an email address."
          : e.status === 503 ? "Too many tries from here. Wait a few minutes and try again."
          : `Couldn't send the link: ${e.message}`;
        sent.classList.add("error");
      } finally {
        button.disabled = false;
      }
      sent.hidden = false;
    });
    document.getElementById("email-again").addEventListener("click", () => {
      form.hidden = false;
      sent.hidden = true;
      document.getElementById("email-again").hidden = true;
      form.querySelector("input").focus();
    });
  },

  /**
   * After a sign-in from someone not invited yet: keeps their waiting-list token
   * for the crag admin request page, and shows #waitlisted in place of `hide`.
   */
  showWaitlisted(body, hide = []) {
    try {
      sessionStorage.setItem("climbid.waitlist", JSON.stringify({ token: body.waitlist_token, email: body.email }));
    } catch (_) { /* private mode: the request page will ask them to sign in again */ }
    for (const el of hide) if (el) el.hidden = true;
    const box = document.getElementById("waitlisted");
    box.querySelector(".waitlisted-email").textContent = body.email;
    box.hidden = false;
  },

  /** On pages that need sign-in: sends strangers to the sign-in page. */
  async requireSignIn({ editor = false, superAdmin = false } = {}) {
    const me = await this.me();
    if (!me || (editor && !me.editor) || (superAdmin && me.role !== "super_admin")) {
      location.href = "/app";
      return null;
    }
    const who = document.getElementById("who");
    if (who) who.textContent = me.email;
    return me;
  },

  /**
   * Google's "Sign in with Google" button, drawn into #google-button. `text` is
   * Google's wording ("signin_with" or "signup_with"). As wide as the sign-in
   * card, inside Google's 200-400px range, so it lines up with any option below.
   */
  async googleButton(onCredential, text = "signin_with") {
    const { google_client_id } = await this.config();
    // Google's script loads async; wait for it.
    while (!(window.google && google.accounts && google.accounts.id)) {
      await new Promise((r) => setTimeout(r, 100));
    }
    const slot = document.getElementById("google-button");
    const width = Math.round(Math.max(200, Math.min(400, slot.clientWidth || 320)));
    google.accounts.id.initialize({ client_id: google_client_id, callback: onCredential });
    google.accounts.id.renderButton(slot, {
      type: "standard", theme: "outline", size: "large", shape: "rectangular",
      text, logo_alignment: "left", width,
    });
  },
};

const MENU_ROLE_NAMES = { super_admin: "Super admin", crag_admin: "Crag admin", regular: "" };

/** The menu's icons: the same drawings as the home page's rows and tiles. */
const MENU_ICONS = {
  home: '<path d="M3 11 12 4l9 7"/><path d="M5 10v10h14V10"/>',
  history: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  sends: '<path d="m5 12 4 4 10-10"/>',
  coverage: '<circle cx="7" cy="8" r="2.5"/><circle cx="16" cy="6" r="2"/><circle cx="14" cy="16" r="3"/><path d="M3 21h18"/>',
  capture: '<path d="M4 8h3l2-3h5"/><path d="M21 12v7a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V9a1 1 0 0 1 1-1"/><circle cx="12" cy="14" r="3.4"/><path d="M19 3v6M16 6h6"/>',
  draw: '<path d="M4 20c3-1 4-4 6-6s5-3 6-6"/><path d="m15 4 5 5-9 9H6v-5z"/>',
  reports: '<path d="M5 21V4"/><path d="M5 4h11l-2 4 2 4H5"/>',
  people: '<circle cx="9" cy="8" r="3.5"/><path d="M3 20c0-3.3 2.7-6 6-6s6 2.7 6 6"/><path d="M16 4.5a3.5 3.5 0 0 1 0 7M18 14c2 .7 3.5 2.9 3.5 6"/>',
  health: '<path d="M3 12h4l2-5 4 10 2-5h6"/>',
  kept: '<rect x="3" y="5" width="18" height="14" rx="2"/><path d="m3 16 5-5 4 4 3-3 6 6"/><circle cx="16" cy="9" r="1.5"/>',
  account: '<circle cx="12" cy="8" r="4"/><path d="M4 21c0-4.4 3.6-8 8-8s8 3.6 8 8"/>',
};

// Installed or not, the service worker keeps the pages for when there's no signal.
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => { /* still works online */ });
}

// A staging copy says so in the header and the tab title, so it's never taken
// for the real ClimbID (its installed app looks the same otherwise).
document.addEventListener("DOMContentLoaded", async () => {
  let staging = false;
  try { staging = !!(await climbid.config()).staging; } catch (_) { return; }
  if (!staging) return;
  document.documentElement.classList.add("staging");
  if (!document.title.startsWith("Staging")) document.title = `Staging · ${document.title}`;
  const brand = document.querySelector("header .brand");
  if (brand && !brand.querySelector(".staging-badge")) {
    brand.append(Object.assign(document.createElement("span"), { className: "badge staging-badge", textContent: "Staging" }));
  }
});
