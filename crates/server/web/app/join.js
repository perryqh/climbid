"use strict";

// The page an invite link opens: /join#<code>. The code stays in the URL
// fragment, so it never reaches the server's logs; it goes only with the
// sign-in, and the server adds the account if the link still works.

const code = location.hash.slice(1).trim().toLowerCase();

function only(id) {
  for (const s of ["join", "already", "broken"]) document.getElementById(s).hidden = s !== id;
}

async function googleButton() {
  const { google_client_id } = await climbid.call("/web/config");
  // Google's script loads async; wait for it.
  while (!(window.google && google.accounts && google.accounts.id)) {
    await new Promise((r) => setTimeout(r, 100));
  }
  google.accounts.id.initialize({ client_id: google_client_id, callback: onCredential });
  google.accounts.id.renderButton(document.getElementById("google-button"), { theme: "outline", size: "large", text: "signup_with" });
}

async function onCredential(resp) {
  const err = document.getElementById("join-error");
  err.hidden = true;
  try {
    await climbid.call("/web/session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id_token: resp.credential, invite: code }),
    });
    // Signed in: the code isn't needed any more, so don't leave it in history.
    location.replace("/app");
  } catch (e) {
    const msg = e.status === 403 ? e.message : `Couldn't sign in: ${e.message}`;
    err.textContent = msg.charAt(0).toUpperCase() + msg.slice(1) + (/[.!?]$/.test(msg) ? "" : ".");
    err.hidden = false;
  }
}

(async () => {
  if (!/^[0-9a-f]{32}$/.test(code)) { only("broken"); return; }
  const me = await climbid.me();
  if (me) {
    document.getElementById("who").textContent = me.email;
    only("already");
    return;
  }
  only("join");
  await googleButton();
})();
