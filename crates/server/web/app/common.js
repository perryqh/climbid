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
};

// Installed or not, the service worker keeps the pages for when there's no signal.
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => { /* still works online */ });
}
