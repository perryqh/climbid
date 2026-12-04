"use strict";

async function show() {
  const me = await climbid.me();
  document.getElementById("signed-in").hidden = !me;
  document.getElementById("signed-out").hidden = !!me;
  document.getElementById("who").textContent = me ? me.email : "";
  document.querySelectorAll(".editor-only").forEach((el) => { el.hidden = !(me && me.editor); });
  document.querySelectorAll(".super-admin-only").forEach((el) => { el.hidden = !(me && me.role === "super_admin"); });
  if (!me) { await googleButton(); return; }
  // Photos that waited for signal get identified from here too.
  waitingQueue.onChange = (n) => {
    document.getElementById("history-sub").textContent = n
      ? `${n} photo${n === 1 ? "" : "s"} waiting for signal. Answers show up here.`
      : "Walls you identified, kept on this phone.";
  };
  if (!queueStarted) { queueStarted = true; waitingQueue.start(); }
}

let queueStarted = false;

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
    err.textContent = e.status === 403 ? "That account isn't invited yet. Ask a friend who uses ClimbID for an invite link." : `Couldn't sign in: ${e.message}`;
    err.hidden = false;
  }
}

async function signOut(path) {
  await climbid.call(path, { method: "DELETE" });
  if (window.google && google.accounts) google.accounts.id.disableAutoSelect();
  await show();
}

document.getElementById("sign-out").addEventListener("click", () => signOut("/web/session"));
document.getElementById("sign-out-everywhere").addEventListener("click", () => {
  if (confirm("Sign out of ClimbID on every device, including the app?")) {
    signOut("/web/session?everywhere=true");
  }
});

show();
