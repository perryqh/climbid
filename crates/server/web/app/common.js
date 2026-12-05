// Shared by every page: who is signed in, and calls back to this server.
"use strict";

const climbid = {
  /** The signed-in user ({email, role, editor}), or null. role: super_admin, crag_admin or regular. */
  async me() {
    try {
      const r = await fetch("/web/me", { credentials: "same-origin" });
      this.who = r.ok ? await r.json() : null;
    } catch (_) {
      this.who = null; // no signal and nothing kept from an earlier visit
    }
    return this.who;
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

// Installed or not, the service worker keeps the pages for when there's no signal.
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => { /* still works online */ });
}
