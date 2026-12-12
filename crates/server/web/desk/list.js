// climbid-engine desk: the photo list, by place and wall.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---------- photo list ----------
//
// Photos are listed by place, then sector, then wall: the first three areas of
// their area path. With a pack built from one crag (climbid-data's areas/*.toml)
// the place is the crag (Devil's Lake), the sector one part of it (East Bluff
// 04 - East Rampart) and the wall a formation in that (05: Pedestal Buttress).
// Newest first inside each wall. One place shows at a time,
// picked at the top of the list and remembered on this device. Photos with no
// area yet are always listed, last, under Unsorted, since each needs a wall. Each face (key photo and its angles) sits inside the
// wall of its key photo. Search looks through every place, and "To do only"
// keeps just the photos with something left to draw, check or fix.

const PLACE_KEY = 'climbid-desk-place';
const TODO_KEY = 'climbid-desk-todo-only';
const SECTOR_OPEN_KEY = 'climbid-desk-sectors-open';
const ALL_PLACES = '*';
const UNSORTED = '-';
// Above this many photos on screen, sectors start closed (except the open photo's).
const OPEN_ALL_UP_TO = 40;

let placePick = localGet(PLACE_KEY) || '';
let todoOnly = localGet(TODO_KEY) === '1';
let listSearch = '';
// Sectors the editor closed or opened by hand, by group key: true open, false closed.
const sectorOpen = new Map(Object.entries(readJson(localGet(SECTOR_OPEN_KEY)) || {}));

function readJson(text) { try { return text ? JSON.parse(text) : null; } catch { return null; } }

/** The photo's area path, top first: [{uuid, name}]. Older servers send only `area`. */
function areaPath(p) {
  if (Array.isArray(p.area_path) && p.area_path.length) return p.area_path;
  return p.area ? [p.area] : [];
}

/** Where a photo is listed: its place (top area), its sector (the area below
 * that) and its wall (the area below the sector). */
function placeOf(p) {
  const path = areaPath(p);
  return path.length ? path[0] : null;
}
/** The key of a photo's place, for the picker; Unsorted for none. */
function placeKey(p) {
  const pl = placeOf(p);
  return pl ? pl.uuid || pl.name : UNSORTED;
}
function sectorOf(p) {
  const path = areaPath(p);
  return path.length > 1 ? path[1] : null;
}
function wallOf(p) {
  const path = areaPath(p);
  return path.length > 2 ? path[2] : null;
}

/** Whether a photo still needs work: no lines yet, starts to draw, refused by the checks, or lines to check on an angle. */
function needsWork(p) {
  if (p.status === 'none' || p.status === 'invalid' || p.starts) return true;
  return faces.some((f) => f.angles.some((a) => a.photo === p.id && (a.carried.length || a.to_draw.length)));
}

/** Words a photo can be found by: its name, file, places, note and faces. */
function searchText(p) {
  const words = [photoName(p), p.rel, p.note || '', ...areaPath(p).map((a) => a.name)];
  for (const f of faces) {
    if (f.key_photo === p.id || f.angles.some((a) => a.photo === p.id)) words.push(faceName(f));
  }
  return words.join(' ').toLowerCase();
}

/** Every place with photos, by name, each with its counts. Unsorted photos are in none. */
function placeList() {
  const byUuid = new Map();
  for (const p of photos) {
    const key = placeKey(p);
    if (key === UNSORTED) continue;
    if (!byUuid.has(key)) byUuid.set(key, { key, name: placeOf(p).name, photos: 0, todo: 0 });
    const e = byUuid.get(key);
    e.photos++;
    if (needsWork(p)) e.todo++;
  }
  return [...byUuid.values()].sort((a, b) => a.name.localeCompare(b.name));
}

/** The place being shown: the one picked, if it still has photos, else the first. */
function shownPlace(places) {
  if (placePick === ALL_PLACES || places.some((p) => p.key === placePick)) return placePick;
  return places.length ? places[0].key : ALL_PLACES;
}

/** Shows the open photo's place, so the photo is on the list. */
function showPlaceOf(p) {
  const key = placeKey(p);
  if (key !== UNSORTED && placePick !== ALL_PLACES && placePick !== key) {
    placePick = key;
    localSet(PLACE_KEY, key);
  }
}

/** The first photo the list shows, for opening when the desk starts. */
function firstListed() {
  const shown = shownPlace(placeList());
  return photos.find((p) => shown === ALL_PLACES || placeKey(p) === shown) || photos[0];
}

function countText(n, todo) {
  const s = `${n} photo${n === 1 ? '' : 's'}`;
  return todo ? `${s} · ${todo} to do` : s;
}

/** The place picker, search box and "To do only" box at the top of the list. Built once. */
function photoFilters() {
  let box = $('photo-filters');
  if (box) return box;
  box = document.createElement('div');
  box.id = 'photo-filters';
  box.innerHTML = `<label class="place">Place <select id="photo-place"></select></label>
    <input id="photo-search" type="search" placeholder="Search photos, walls, notes" autocomplete="off">
    <label class="todo"><input id="photo-todo" type="checkbox"> To do only</label>`;
  box.querySelector('#photo-place').onchange = (e) => {
    placePick = e.target.value;
    localSet(PLACE_KEY, placePick);
    renderPhotoList();
  };
  box.querySelector('#photo-search').oninput = (e) => { listSearch = e.target.value.trim().toLowerCase(); renderPhotoList(); };
  const todo = box.querySelector('#photo-todo');
  todo.checked = todoOnly;
  todo.onchange = () => { todoOnly = todo.checked; localSet(TODO_KEY, todoOnly ? '1' : '0'); renderPhotoList(); };
  return box;
}

function renderPhotoList() {
  const nav = $('photos');
  const filters = photoFilters();
  const places = placeList();
  const shown = shownPlace(places);
  const select = filters.querySelector('#photo-place');
  const total = photos.length;
  const totalTodo = photos.filter(needsWork).length;
  select.replaceChildren(...[
    { key: ALL_PLACES, name: 'All places', photos: total, todo: totalTodo }, ...places,
  ].map((p) => {
    const o = document.createElement('option');
    o.value = p.key;
    // Short, to fit the narrow list: "Devil's Lake (9 · 4 to do)".
    o.textContent = `${p.name} (${p.todo ? `${p.photos} · ${p.todo} to do` : p.photos})`;
    return o;
  }));
  select.value = shown;
  // One place (or none) needs no picker.
  filters.querySelector('.place').hidden = places.length < 2;

  // The photos on screen: in the shown place or unsorted (search looks
  // everywhere), matching the search and the to-do box.
  const searching = listSearch !== '';
  const visible = new Set(photos.filter((p) =>
    (searching || shown === ALL_PLACES || [shown, UNSORTED].includes(placeKey(p)))
    && (!searching || searchText(p).includes(listSearch))
    && (!todoOnly || needsWork(p))).map((p) => p.id));
  const withPlace = searching || shown === ALL_PLACES;

  // Sectors, by name, each holding its walls; faces go in their key photo's wall.
  const groups = new Map();
  const groupOf = (p) => {
    const pl = placeOf(p), sec = sectorOf(p);
    const key = `${placeKey(p)}/${sec ? sec.uuid || sec.name : ''}`;
    if (!groups.has(key)) {
      let label = pl ? (sec ? sec.name : pl.name) : 'Unsorted: needs a wall';
      if (withPlace && pl && sec) label = `${pl.name} › ${sec.name}`;
      groups.set(key, { key, label, items: [], photos: 0, todo: 0, current: false });
    }
    return groups.get(key);
  };
  const wallName = (p) => wallOf(p)?.name || '';
  const count = (g, p) => { g.photos++; if (needsWork(p)) g.todo++; if (cur && cur.id === p.id) g.current = true; };
  const byId = new Map(photos.map((p) => [p.id, p]));
  const inFace = new Set();
  for (const f of faces) {
    const key = byId.get(f.key_photo);
    if (!key) continue;
    inFace.add(key.id);
    for (const a of f.angles) inFace.add(a.photo);
    const angles = f.angles.filter((a) => byId.has(a.photo) && visible.has(a.photo));
    if (!visible.has(key.id) && !angles.length) continue;
    const g = groupOf(key);
    g.items.push({ wall: wallName(key), el: faceGroup(f, key, angles, byId) });
    for (const p of [key, ...angles.map((a) => byId.get(a.photo))]) if (visible.has(p.id)) count(g, p);
  }
  for (const p of photos) {
    if (inFace.has(p.id) || !visible.has(p.id)) continue;
    const g = groupOf(p);
    g.items.push({ wall: wallName(p), el: photoButton(p) });
    count(g, p);
  }

  const list = [...groups.values()].sort((a, b) => (a.key.startsWith(UNSORTED + '/')) - (b.key.startsWith(UNSORTED + '/')) || a.label.localeCompare(b.label, undefined, { numeric: true }));
  const onScreen = list.reduce((n, g) => n + g.photos, 0);
  // The filters stay put (and keep focus while typing); everything below them is rebuilt.
  if (nav.firstChild !== filters) nav.prepend(filters);
  while (nav.lastChild !== filters) nav.lastChild.remove();
  for (const g of list) {
    const d = document.createElement('details');
    d.className = 'sector-group';
    d.dataset.key = g.key;
    // Searching or filtering opens every sector with a match; else the editor's own choice, else open while the list is short.
    d.open = searching || todoOnly || g.current || (sectorOpen.has(g.key) ? sectorOpen.get(g.key) : onScreen <= OPEN_ALL_UP_TO);
    const sum = document.createElement('summary');
    sum.innerHTML = '<span class="sector-name"></span> <span class="sector-count"></span>';
    sum.firstChild.textContent = g.label;
    sum.lastChild.textContent = countText(g.photos, g.todo);
    if (g.todo) sum.lastChild.classList.add('todo');
    d.appendChild(sum);
    // Photos on the sector itself first, then each wall's under its name. The
    // sort is stable, so each wall keeps newest first.
    const items = [...g.items].sort((a, b) => a.wall.localeCompare(b.wall, undefined, { numeric: true }));
    let wall = '';
    for (const it of items) {
      if (it.wall && it.wall !== wall) {
        const h = document.createElement('div');
        h.className = 'wall-head';
        h.textContent = it.wall;
        d.appendChild(h);
      }
      wall = it.wall;
      d.appendChild(it.el);
    }
    // Kept as the click happens, not on the toggle event that follows it, so a
    // rebuild of the list in between (a save, a photo opening) keeps the choice.
    sum.onclick = () => {
      if (searching || todoOnly) return;
      sectorOpen.set(g.key, !d.open);
      localSet(SECTOR_OPEN_KEY, JSON.stringify(Object.fromEntries(sectorOpen)));
    };
    nav.appendChild(d);
  }
  if (!list.length && photos.length) {
    const p = document.createElement('p');
    p.className = 'list-empty';
    p.textContent = searching ? 'No photos match.' : todoOnly ? 'Nothing left to do here.' : 'No photos here.';
    nav.appendChild(p);
  }
  if (trash.length) nav.appendChild(trashList());
}

/** A face as a group: its key photo, then its angles with what's left to check or draw. */
function faceGroup(f, key, angles, byId) {
  const g = document.createElement('div');
  g.className = 'face-group';
  const head = document.createElement('div');
  head.className = 'face-head';
  head.textContent = `Face: ${faceName(f)}`;
  g.appendChild(head);
  const kb = photoButton(key);
  kb.classList.add('face-key');
  kb.appendChild(faceTag(`key photo · ${f.key_climbs.length} line${f.key_climbs.length === 1 ? '' : 's'}`));
  g.appendChild(kb);
  for (const a of angles) {
    const b = photoButton(byId.get(a.photo));
    b.classList.add('face-angle');
    const t = faceTag(angleSummary(a));
    if (a.carried.length || a.to_draw.length) t.classList.add('todo');
    b.appendChild(t);
    g.appendChild(b);
  }
  return g;
}

function faceTag(text) {
  const t = document.createElement('span');
  t.className = 'face-status';
  t.textContent = text;
  return t;
}

/** "no lines", "3 lines", or "1 line, 2 starts" with starts tapped at the crag still to draw. */
function listLines(p) {
  if (p.status === 'none') return 'no lines';
  const n = (k, one) => `${k} ${one}${k === 1 ? '' : 's'}`;
  return p.starts ? `${n(p.lines, 'line')}, ${n(p.starts, 'start')} to draw` : n(p.lines, 'line');
}

/** One photo's row on the photo list. */
function photoButton(p) {
  const b = document.createElement('button');
  b.className = 'photo' + (cur && cur.id === p.id ? ' current' : '');
  const name = photoName(p);
  const unsaved = cur && cur.id === p.id ? dirty : hasDraft(p.id);
  const st = photoSave.get(p.id);
  // Where a save got to, unless the photo has changed again since it saved.
  const mark = st && !(st === 'saved' && unsaved) ? st : null;
  b.innerHTML = `<span></span><span class="save-mark"></span><span class="meta"><span class="status-${p.status}">${listLines(p)}</span><span class="when"></span>${unsaved && mark !== 'queued' && mark !== 'saving' ? ' · <span class="unsaved">unsaved changes</span>' : ''}</span>`;
  b.firstChild.textContent = name;
  if (mark) { b.children[1].textContent = ' ' + SAVE_MARK[mark]; b.children[1].className = `save-mark ${mark}`; }
  if (unsaved) b.classList.add('has-unsaved');
  const when = photoWhen(p.captured_at);
  if (when) {
    const w = b.querySelector('.when');
    w.textContent = ' · ' + when;
    w.title = new Date(p.captured_at).toLocaleString();
  }
  if (p.note || p.voice) {
    const n = document.createElement('span');
    n.className = 'note';
    n.textContent = (p.voice ? '🎙 ' : '') + (p.note || 'voice note');
    n.title = p.note || '';
    b.appendChild(n);
  }
  // A small picture, so photos of one wall (which share its name) tell apart.
  const thumb = document.createElement('img');
  thumb.className = 'thumb';
  thumb.alt = '';
  thumb.loading = 'lazy';
  thumb.decoding = 'async';
  thumb.src = `api/photos/${encodeURIComponent(p.id)}/thumb`;
  thumb.onerror = () => { thumb.style.visibility = 'hidden'; };
  b.appendChild(thumb);
  b.onclick = () => openPhoto(p.id);
  return b;
}
