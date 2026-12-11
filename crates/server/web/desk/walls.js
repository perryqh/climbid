// ---- Wall picker: the photo's wall, found by any part of its name or place ----
//
// A crag can have hundreds of walls, and their full paths ("Devil's Lake ›
// Devil's Lake Bouldering › East Bluff › …") are too long for a browser's own
// suggestion list, which cuts them off before the part that tells them apart.
// So the box shows the wall's name, and a list under it shows each match by
// name first, with where it is underneath. Every word typed must appear
// somewhere in the path; names that start with what's typed come first. An
// empty box lists the current wall's neighbours. Clearing the box goes back to
// the wall worked out for the photo.

/** Most walls listed at once: type more to narrow it. */
const WALLS_SHOWN = 40;
/** The listed walls, and the one the arrow keys are on (-1: none). */
let wallList = [];
let wallActive = -1;
/** Set while a pick leaves the box, so leaving it doesn't commit the pick a second time. */
let wallPicking = false;

/** The wall the open photo is in, as an entry of areaChoices, or null. */
function currentWall() {
  const row = currentRow();
  return row?.area ? areaChoices.find((x) => x.uuid === row.area.uuid) || null : null;
}

/** What the box shows for a photo's wall: its name. */
function wallName(row) {
  if (!row?.area) return '';
  return areaChoices.find((x) => x.uuid === row.area.uuid)?.name || row.area.name;
}

/** A wall's parents, outermost first. */
function wallParents(x) {
  return x.path.split(' › ').slice(0, -1);
}

/** Where a wall is, short enough for one line: its two nearest parents. */
function wallPlace(x) {
  const p = wallParents(x);
  return p.length > 2 ? `… › ${p.slice(-2).join(' › ')}` : p.join(' › ');
}

/** The walls that match `q`, best first, at most WALLS_SHOWN. */
function wallMatches(q) {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return wallNeighbours();
  const all = words.join(' ');
  const rank = (x) => {
    const n = x.name.toLowerCase();
    if (n === all) return 0;
    if (n.startsWith(all)) return 1;
    return words.every((w) => n.includes(w)) ? 2 : 3;
  };
  return areaChoices
    .filter((x) => { const p = x.path.toLowerCase(); return words.every((w) => p.includes(w)); })
    .sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name))
    .slice(0, WALLS_SHOWN);
}

/** For an empty box: the current wall's parent and its walls, else the first walls. */
function wallNeighbours() {
  const here = currentWall();
  if (here) {
    const parent = wallParents(here).join(' › ');
    const near = areaChoices.filter((x) => x.path === parent || wallParents(x).join(' › ') === parent);
    if (near.length) return near.slice(0, WALLS_SHOWN);
  }
  return areaChoices.slice(0, WALLS_SHOWN);
}

function renderWallList() {
  const input = $('photo-area');
  const ul = $('wall-list');
  ul.replaceChildren();
  wallList.forEach((x, i) => {
    const li = document.createElement('li');
    li.setAttribute('role', 'option');
    li.id = `wall-${i}`;
    li.setAttribute('aria-selected', String(i === wallActive));
    if (i === wallActive) li.className = 'active';
    if (x.uuid === currentWall()?.uuid) li.classList.add('current');
    const b = document.createElement('b');
    b.textContent = x.name;
    const s = document.createElement('small');
    s.textContent = wallPlace(x);
    li.title = x.path;
    li.append(b, s);
    // Keep the box focused, so the list isn't closed by the blur before the tap lands.
    li.addEventListener('pointerdown', (e) => e.preventDefault());
    li.addEventListener('click', () => chooseWall(x));
    ul.append(li);
  });
  if (!wallList.length) {
    const li = document.createElement('li');
    li.className = 'none';
    li.textContent = areaChoices.length ? 'No wall matches that in your crags.' : 'No walls in your crags.';
    ul.append(li);
  }
  ul.hidden = false;
  input.setAttribute('aria-expanded', 'true');
  if (wallActive >= 0) input.setAttribute('aria-activedescendant', `wall-${wallActive}`);
  else input.removeAttribute('aria-activedescendant');
  ul.querySelector('.active')?.scrollIntoView({ block: 'nearest' });
}

function openWallList() {
  if (!cur || $('photo-area').disabled) return;
  const q = $('photo-area').value;
  wallList = wallMatches(q === wallName(currentRow()) ? '' : q);
  wallActive = -1;
  renderWallList();
}

function closeWallList() {
  $('wall-list').hidden = true;
  $('photo-area').setAttribute('aria-expanded', 'false');
  $('photo-area').removeAttribute('aria-activedescendant');
  wallList = [];
  wallActive = -1;
}

/** Puts the photo in wall `x` (an areaChoices entry). */
function chooseWall(x) {
  closeWallList();
  $('photo-area').value = x.name;
  wallPicking = true;
  $('photo-area').blur();
  wallPicking = false;
  setArea(x);
}

/**
 * When the box is left: an empty box clears the wall, the current name changes
 * nothing, a name that's one wall's exactly picks it, and anything else is put
 * back with a hint.
 */
function commitWall() {
  if (!cur || wallPicking) return;
  const input = $('photo-area');
  const text = input.value.trim();
  closeWallList();
  const row = currentRow();
  if (text === wallName(row) || text === (currentWall()?.path ?? '')) { input.value = wallName(row); return; }
  if (!text) { setArea(null); return; }
  const t = text.toLowerCase();
  const exact = areaChoices.filter((x) => x.name.toLowerCase() === t || x.path.toLowerCase() === t);
  if (exact.length === 1) { input.value = exact[0].name; setArea(exact[0]); return; }
  hint(exact.length ? `${exact.length} walls are called ${text}: pick one from the list.` : `No wall called ${text} in your crags.`);
  input.value = wallName(row);
}

function wireWallPicker() {
  const input = $('photo-area');
  input.addEventListener('focus', openWallList);
  input.addEventListener('input', () => {
    wallList = wallMatches(input.value);
    // What's typed picks out the best match for Enter; an empty box, Enter clears the wall.
    wallActive = wallList.length && input.value.trim() ? 0 : -1;
    renderWallList();
  });
  input.addEventListener('blur', commitWall);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if ($('wall-list').hidden) { openWallList(); return; }
      if (!wallList.length) return;
      const step = e.key === 'ArrowDown' ? 1 : -1;
      wallActive = (wallActive + step + wallList.length) % wallList.length;
      renderWallList();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (wallActive >= 0 && wallList[wallActive]) chooseWall(wallList[wallActive]);
      else input.blur(); // commitWall decides
    } else if (e.key === 'Escape') {
      // A search box clears itself on Escape; here Escape puts the wall back.
      e.preventDefault();
      input.value = wallName(currentRow());
      input.blur();
    }
  });
}
