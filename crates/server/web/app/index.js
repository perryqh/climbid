"use strict";

async function showHome() {
  const me = await climbid.me();
  document.getElementById("deleted").hidden = !(new URLSearchParams(location.search).has("deleted") && !me);
  document.getElementById("signed-in").hidden = !me;
  document.getElementById("signed-out").hidden = !!me;
  document.getElementById("who").textContent = me ? me.email : "";
  document.querySelectorAll(".editor-only").forEach((el) => { el.hidden = !(me && me.editor); });
  document.querySelectorAll(".regular-only").forEach((el) => { el.hidden = !(me && me.role === "regular"); });
  document.querySelectorAll(".super-admin-only").forEach((el) => { el.hidden = !(me && me.role === "super_admin"); });
  if (!me) { climbid.emailSignIn(); await googleButton(); return; }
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

function googleButton() {
  return climbid.googleButton(onCredential, "signin_with");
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
    if (e.body && e.body.waitlisted) {
      climbid.showWaitlisted(e.body, [document.querySelector("#signed-out .auth-options"), document.querySelector("#signed-out .auth-note")]);
      return;
    }
    err.textContent = e.status === 403 ? "That account isn't invited yet. Ask a friend who uses ClimbID for an invite link." : `Couldn't sign in: ${e.message}`;
    err.hidden = false;
  }
}

/** What signing out on this phone will delete, to say before it goes. */
async function waitingWarning() {
  let n = 0;
  try { n = await store.count("waiting"); } catch (_) { /* nothing kept */ }
  return n ? `\n\n${n} photo${n === 1 ? "" : "s"} waiting for signal will be deleted from this phone.` : "";
}

async function signOut(path) {
  await climbid.call(path, { method: "DELETE" });
  // The next person on this phone sees none of this, and sends none of it.
  await clearLocalData();
  if (window.google && google.accounts) google.accounts.id.disableAutoSelect();
  location.reload(); // start clean: no answer or waiting photos left on screen
}

document.getElementById("sign-out").addEventListener("click", async () => {
  const warn = await waitingWarning();
  if (!warn || confirm(`Sign out?${warn}`)) signOut("/web/session");
});
document.getElementById("sign-out-everywhere").addEventListener("click", async () => {
  if (confirm(`Sign out of ClimbID on every device?${await waitingWarning()}`)) {
    signOut("/web/session?everywhere=true");
  }
});

/** "Delete my data": everything the server keeps for this account, then this phone's copy. */
document.getElementById("delete-data").addEventListener("click", async () => {
  const sure = confirm(
    "Delete your data from ClimbID?\n\n"
    + "This deletes suggestions waiting for review and their photos, the photos you shared with reports, "
    + "and your name and notes on reports. It signs you out on every device and clears this phone's history. "
    + "Lines a crag admin already approved, and reference photos you added, stay without your name. You can still sign in again later.",
  );
  if (!sure) return;
  const status = document.getElementById("delete-status");
  status.hidden = false;
  status.textContent = "Deleting…";
  try {
    await climbid.call("/web/me", { method: "DELETE" });
  } catch (e) {
    status.textContent = e.status ? `Couldn't delete: ${e.message}` : "No signal. Nothing was deleted; try again with a bar.";
    return;
  }
  await clearLocalData();
  if (window.google && google.accounts) google.accounts.id.disableAutoSelect();
  location.replace("/app?deleted=1");
});

showHome();
