"use strict";

// The page an emailed sign-in link opens: /signin#<token>. The token stays in
// the URL fragment, out of the server's logs, and is spent only by the POST
// below, so a mail scanner that fetches the link doesn't use it up.

const token = location.hash.slice(1).trim().toLowerCase();

function failed(title, message) {
  // The token is spent or useless now; don't leave it in history.
  history.replaceState(null, "", "/signin");
  document.getElementById("title").textContent = title;
  document.getElementById("sub").textContent = "Sign-in links work once, for 15 minutes.";
  const err = document.getElementById("signin-error");
  err.textContent = message.charAt(0).toUpperCase() + message.slice(1) + (/[.!?]$/.test(message) ? "" : ".");
  err.hidden = false;
  document.getElementById("again").hidden = false;
}

(async () => {
  if (!/^[0-9a-f]{64}$/.test(token)) {
    failed("This sign-in link is incomplete", "part of the link seems to be missing; open it again from the email, or ask for a new one");
    return;
  }
  try {
    await climbid.call("/web/session/email", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token }),
    });
    location.replace("/app");
  } catch (e) {
    if (e.body && e.body.waitlisted) {
      history.replaceState(null, "", "/signin");
      document.getElementById("title").textContent = "Thanks for confirming";
      document.getElementById("sub").textContent = "Your email is confirmed.";
      climbid.showWaitlisted(e.body);
      return;
    }
    failed("That link didn't work", e.status === 403 ? e.message : `couldn't sign in: ${e.message}`);
  }
})();
