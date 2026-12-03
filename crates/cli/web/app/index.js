"use strict";

async function show() {
  const me = await climbid.me();
  document.getElementById("signed-in").hidden = !me;
  document.getElementById("signed-out").hidden = !!me;
  document.getElementById("who").textContent = me ? me.email : "";
  document.querySelectorAll(".editor-only").forEach((el) => { el.hidden = !(me && me.editor); });
  if (!me) await googleButton();
}

async function googleButton() {
  const { google_client_id } = await climbid.call("/web/config");
  // Google's script loads async; wait for it.
  while (!(window.google && google.accounts && google.accounts.id)) {
    await new Promise((r) => setTimeout(r, 100));
  }
  google.accounts.id.initialize({ client_id: google_client_id, callback: onCredential });
  google.accounts.id.renderButton(document.getElementById("google-button"), { theme: "outline", size: "large" });
}

async function onCredential(resp) {
  const err = document.getElementById("sign-in-error");
  err.hidden = true;
  try {
    await climbid.call("/web/session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id_token: resp.credential }),
    });
    await show();
  } catch (e) {
    err.textContent = e.status === 403 ? "That account isn't invited yet." : `Couldn't sign in: ${e.message}`;
    err.hidden = false;
  }
}

document.getElementById("sign-out").addEventListener("click", async () => {
  await climbid.call("/web/session", { method: "DELETE" });
  if (window.google && google.accounts) google.accounts.id.disableAutoSelect();
  await show();
});

show();
