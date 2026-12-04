// Shared by every page: who is signed in, and calls back to this server.
"use strict";

const climbid = {
  /** The signed-in user ({email, role, editor}), or null. role: super_admin, crag_admin or regular. */
  async me() {
    try {
      const r = await fetch("/web/me", { credentials: "same-origin" });
      return r.ok ? r.json() : null;
    } catch (_) {
      return null; // no signal and nothing kept from an earlier visit
    }
  },

  /** Sends to this server; the session cookie and Origin go with it. */
  async call(path, opts = {}) {
    const r = await fetch(path, { credentials: "same-origin", ...opts });
    let body = null;
    try { body = await r.json(); } catch (_) { /* empty body */ }
    if (!r.ok) {
      const msg = body && body.error ? body.error.message : `HTTP ${r.status}`;
      const e = new Error(msg);
      e.status = r.status;
      e.retryAfter = Number(r.headers.get("Retry-After")) || 0;
      throw e;
    }
    return body;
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
    const { google_client_id } = await this.call("/web/config");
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

// Installed or not, the service worker keeps the pages for when there's no signal.
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => { /* still works online */ });
}
