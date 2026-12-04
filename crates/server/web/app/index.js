"use strict";

async function showHome() {
  const me = await climbid.me();
  document.getElementById("signed-in").hidden = !me;
  document.getElementById("signed-out").hidden = !!me;
  document.getElementById("who").textContent = me ? me.email : "";
  document.querySelectorAll(".editor-only").forEach((el) => { el.hidden = !(me && me.editor); });
  document.querySelectorAll(".super-admin-only").forEach((el) => { el.hidden = !(me && me.role === "super_admin"); });
  if (!me) { await googleButton(); return; }
  if (me.editor) reportsBadge();
  // Identify works right here, and photos that waited for signal get sent from here too.
  await startIdentify({ onWaiting: historyLine });
}

/** The line under History: photos waiting for signal, else how many walls are kept. */
async function historyLine(waiting) {
  const sub = document.getElementById("history-sub");
  if (waiting) {
    sub.textContent = `${waiting} photo${waiting === 1 ? "" : "s"} waiting for signal. Answers show up here.`;
    return;
  }
  let kept = 0;
  try { kept = await store.count("history"); } catch (_) { /* nothing kept */ }
  sub.textContent = kept
    ? `${kept} wall${kept === 1 ? "" : "s"} identified, kept on this phone.`
    : "Walls you identify are kept on this phone.";
}

/** How many reports and suggested lines wait for a crag admin, on the Reports tile. */
async function reportsBadge() {
  const badge = document.getElementById("reports-badge");
  try {
    const [{ reports }, { suggestions }] = await Promise.all([
      climbid.call("/web/reports"),
      climbid.call("/web/suggestions"),
    ]);
    const n = reports.length + suggestions.length;
    badge.textContent = n > 99 ? "99+" : String(n);
    badge.hidden = n === 0;
  } catch (_) {
    badge.hidden = true; // no signal: no count, the tile still works
  }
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
    await showHome();
  } catch (e) {
    err.textContent = e.status === 403 ? "That account isn't invited yet. Ask a friend who uses ClimbID for an invite link." : `Couldn't sign in: ${e.message}`;
    err.hidden = false;
  }
}

async function signOut(path) {
  await climbid.call(path, { method: "DELETE" });
  if (window.google && google.accounts) google.accounts.id.disableAutoSelect();
  await showHome();
}

document.getElementById("sign-out").addEventListener("click", () => signOut("/web/session"));
document.getElementById("sign-out-everywhere").addEventListener("click", () => {
  if (confirm("Sign out of ClimbID on every device, including the app?")) {
    signOut("/web/session?everywhere=true");
  }
});

showHome();
