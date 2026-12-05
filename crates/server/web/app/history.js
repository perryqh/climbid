"use strict";

// The history page: every answer kept on this phone, newest first. Works with no
// signal; the service worker keeps the page and IndexedDB keeps the answers.

let urls = [];
function objectUrl(blob) {
  const u = URL.createObjectURL(blob);
  urls.push(u);
  return u;
}
function freeUrls() {
  urls.forEach((u) => URL.revokeObjectURL(u));
  urls = [];
}

async function renderList() {
  freeUrls();
  const list = document.getElementById("history");
  const entries = (await store.all("history")).reverse();
  list.replaceChildren();
  for (const e of entries) {
    const li = document.createElement("li");
    const img = document.createElement("img");
    img.alt = "";
    img.loading = "lazy";
    img.src = objectUrl(e.blob);
    const text = document.createElement("div");
    const title = document.createElement("strong");
    title.textContent = answerTitle(e.resp);
    const sub = document.createElement("span");
    sub.className = "muted";
    const names = e.resp.climbs.slice(0, 3).map((c) => c.name).join(", ");
    sub.textContent = whenText(e.at) + (names ? ` · ${names}${e.resp.climbs.length > 3 ? "…" : ""}` : "");
    text.append(title, sub);
    li.append(img, text);
    li.addEventListener("click", () => { location.hash = e.id; });
    list.append(li);
  }
  document.getElementById("empty").hidden = entries.length > 0;
  document.getElementById("clear").hidden = entries.length === 0;
}

async function renderDetail(id) {
  const e = await store.get("history", id);
  if (!e) { location.hash = ""; return; }
  freeUrls();
  document.getElementById("detail-title").textContent = answerTitle(e.resp);
  document.getElementById("detail-when").textContent =
    new Date(e.at).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
  document.getElementById("shot").src = objectUrl(e.blob);
  drawAnswer(e.resp, document.getElementById("lines"), document.getElementById("climbs"));
  addSendToggles(e.resp, document.getElementById("climbs"));
  const slot = document.getElementById("report-slot");
  const offer = typeof referenceOffer === "function" ? referenceOffer(e) : null;
  slot.replaceChildren(...(offer ? [offer] : []));
  if (e.resp.climbs.length) slot.append(shareButton(e));
  slot.append(linesButton(e));
  if (e.resp.status !== "no_coverage") slot.append(reportButton(e, slot));
  else slot.append(coverageLink(e));
  document.getElementById("forget").onclick = async () => {
    await store.remove("history", e.id);
    location.hash = "";
  };
}

async function route() {
  const id = decodeURIComponent(location.hash.slice(1));
  document.getElementById("detail").hidden = !id;
  document.getElementById("list-view").hidden = !!id;
  if (id) await renderDetail(id);
  else await renderList();
  window.scrollTo(0, 0);
}

function renderWaiting(n) {
  const line = document.getElementById("waiting");
  line.hidden = n === 0;
  line.textContent = `${n} photo${n === 1 ? "" : "s"} waiting for signal. ${n === 1 ? "It shows" : "They show"} up here once identified.`;
}

(async () => {
  if (!(await climbid.requireSignIn())) return;
  if (!(await store.open())) {
    document.getElementById("empty").textContent = "This browser isn't keeping data (private mode?), so there's no history.";
    document.getElementById("empty").hidden = false;
    return;
  }
  document.getElementById("back").addEventListener("click", () => { location.hash = ""; });
  document.getElementById("clear").addEventListener("click", async () => {
    if (!confirm("Delete every wall in your history from this phone?")) return;
    for (const e of await store.all("history")) await store.remove("history", e.id);
    await renderList();
  });
  window.addEventListener("hashchange", route);
  waitingQueue.onChange = renderWaiting;
  waitingQueue.onDone = () => { if (!location.hash) renderList(); };
  await route();
  await waitingQueue.start();
})();
