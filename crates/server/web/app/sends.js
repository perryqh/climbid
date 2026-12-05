"use strict";

// The sends page: the climbs marked as sent on this phone, newest first, each
// linked to Mountain Project. Works with no signal: the service worker keeps
// the page and IndexedDB keeps the list.

async function renderSends() {
  const list = document.getElementById("sends");
  const all = await sends.all();
  list.replaceChildren();
  for (const s of all) {
    const li = document.createElement("li");
    const text = document.createElement("div");
    const title = document.createElement("strong");
    title.textContent = s.name;
    if (s.grade) {
      const g = document.createElement("span");
      g.className = "grade";
      g.textContent = ` ${s.grade}`;
      title.append(g);
    }
    const sub = document.createElement("span");
    sub.className = "muted";
    sub.textContent = [s.area_name, `sent ${whenText(s.at)}`].filter(Boolean).join(" · ");
    text.append(title, sub, mountainProjectLink(s, s.area_name));
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "link";
    remove.textContent = "Remove";
    remove.setAttribute("aria-label", `Remove ${s.name} from sends`);
    remove.addEventListener("click", async () => {
      await sends.unmark(s.climb_uuid);
      await renderSends();
    });
    li.append(text, remove);
    list.append(li);
  }
  const count = document.getElementById("count");
  count.hidden = all.length === 0;
  count.textContent = `${all.length} climb${all.length === 1 ? "" : "s"} sent.`;
  document.getElementById("empty").hidden = all.length > 0;
}

(async () => {
  if (!(await climbid.requireSignIn())) return;
  if (!(await store.open())) {
    const empty = document.getElementById("empty");
    empty.textContent = "This browser isn't keeping data (private mode?), so there's no list of sends.";
    empty.hidden = false;
    return;
  }
  await renderSends();
})();
