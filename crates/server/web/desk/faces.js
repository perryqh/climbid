// climbid-engine desk: faces: the key photo and its angles.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---- Faces: draw the key photo once, carry its lines to the angles ----

/** A face's name, else its key photo's. */
function faceName(f) {
  if (f.name) return f.name;
  const key = photos.find((p) => p.id === f.key_photo);
  return key ? photoName(key) : f.key_photo;
}

/** What's left on an angle, in words: "2 to check · 1 to draw", or "all checked". */
function angleSummary(a) {
  const parts = [];
  if (a.carried.length) parts.push(`${a.carried.length} to check`);
  if (a.to_draw.length) parts.push(`${a.to_draw.length} to draw`);
  if (!parts.length) return a.pinned.length ? `all checked · ${a.pinned.length} fixed here` : 'all checked';
  return parts.join(' · ');
}

/** The open photo's place in faces: the face it is the key of, and the faces it is an angle of. */
function faceRoles(id) {
  return {
    key: faces.find((f) => f.key_photo === id) || null,
    angles: faces.flatMap((f) => f.angles.filter((a) => a.photo === id).map((a) => ({ face: f, angle: a }))),
  };
}

async function faceCall(method, url, body) {
  const r = await api(method, url, body ? JSON.stringify(body) : undefined);
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(face)', message: failText(r) }]);
    return null;
  }
  return r.json;
}

/**
 * Carrying runs on the server in the background: look again in a few seconds.
 * The open photo reopens with its new lines if it's the one being carried onto
 * and has no unsaved changes.
 */
function refreshFacesSoon(reopen) {
  for (const ms of [2500, 8000]) {
    setTimeout(async () => {
      await loadPhotos();
      renderFaceProps();
      if (reopen && cur && cur.id === reopen && !dirty && !saving) openPhoto(reopen);
    }, ms);
  }
}

async function makeKey() {
  if (!cur) return;
  const f = await faceCall('POST', 'api/faces', { key_photo: cur.id });
  if (!f) return;
  hint('This is now a key photo. Draw its lines here; add other photos of this face as angles and they get the lines.');
  await loadPhotos();
  renderFaceProps();
}

async function addToFace() {
  if (!cur) return;
  const face = $('face-add').value;
  if (!face) return;
  const replace = $('face-replace').checked;
  const id = cur.id;
  const f = await faceCall('POST', `api/faces/${encodeURIComponent(face)}/angles`, { photo: id, replace_drawn: replace });
  if (!f) return;
  hint(`Added to ${faceName(f)}. Its key photo's lines are being carried onto this photo.`);
  await loadPhotos();
  renderFaceProps();
  refreshFacesSoon(id);
}

function renderFaceProps() {
  const box = $('face-props');
  if (!box) return;
  box.hidden = !cur || SUGGEST;
  if (box.hidden) return;
  const { key, angles } = faceRoles(cur.id);
  const roles = $('face-roles');
  roles.replaceChildren();
  if (key) roles.appendChild(keyBlock(key));
  for (const { face, angle } of angles) roles.appendChild(angleBlock(face, angle));
  $('face-make-key').hidden = !!key;
  const open = faces.filter((f) => f.key_photo !== cur.id && !f.angles.some((a) => a.photo === cur.id));
  const sel = $('face-add');
  const was = sel.value;
  sel.replaceChildren(...open.map((f) => new Option(faceName(f), f.id)));
  if (open.some((f) => f.id === was)) sel.value = was;
  $('face-add-row').hidden = !open.length;
  // Only a photo with lines of its own has anything for the key's lines to replace.
  $('face-replace-label').hidden = !lines().some((l) => isDrawnLine(l));
}

function faceButton(text, onclick, cls) {
  const b = document.createElement('button');
  b.type = 'button';
  b.textContent = text;
  if (cls) b.className = cls;
  b.onclick = onclick;
  return b;
}

function keyBlock(f) {
  const div = document.createElement('div');
  div.className = 'face-block';
  const p = document.createElement('p');
  const todo = f.angles.filter((a) => a.carried.length || a.to_draw.length).length;
  p.textContent = `Key photo of ${faceName(f)}. Lines drawn here are carried to its ${f.angles.length} angle${f.angles.length === 1 ? '' : 's'}`
    + (todo ? `; ${todo} need${todo === 1 ? 's' : ''} a look.` : '.');
  div.appendChild(p);
  const name = document.createElement('input');
  name.type = 'text'; name.maxLength = 80; name.placeholder = 'Face name, e.g. Gill\'s Nose east face';
  name.value = f.name; name.id = 'face-name';
  name.onchange = async () => {
    if (await faceCall('PUT', `api/faces/${encodeURIComponent(f.id)}`, { name: name.value })) { await loadPhotos(); renderFaceProps(); }
  };
  const label = document.createElement('label');
  label.append('Face name ', name);
  div.appendChild(label);
  const row = document.createElement('div');
  row.className = 'row';
  row.append(
    faceButton('Carry to angles again', async () => {
      if (dirty) { hint('Save this photo first: the angles get its saved lines.'); return; }
      if (await faceCall('POST', `api/faces/${encodeURIComponent(f.id)}/recarry`, {})) {
        hint('Carrying the lines to the angles again.');
        refreshFacesSoon(null);
      }
    }),
    faceButton('Delete face', async () => {
      if (!confirm(`Delete the face ${faceName(f)}? Its photos and lines stay.`)) return;
      if (await faceCall('DELETE', `api/faces/${encodeURIComponent(f.id)}`)) { await loadPhotos(); renderFaceProps(); }
    }, 'link danger'),
  );
  div.appendChild(row);
  return div;
}

function angleBlock(f, a) {
  const div = document.createElement('div');
  div.className = 'face-block';
  const p = document.createElement('p');
  p.textContent = `Angle of ${faceName(f)}: its lines come from the key photo. ${angleSummary(a)}.`
    + (a.pinned.length ? ` Lines fixed here stay as they are.` : '');
  div.appendChild(p);
  if (a.to_draw.length) {
    const names = new Map(f.key_climbs.map((k) => [k.climb_uuid, k.climb_name]));
    const h = document.createElement('p');
    h.className = 'muted';
    h.textContent = "Couldn't be carried here. Draw by hand:";
    div.appendChild(h);
    const row = document.createElement('div');
    row.className = 'row face-draw';
    for (const uuid of a.to_draw) {
      const name = names.get(uuid) || uuid;
      row.appendChild(faceButton(name, () => pickClimb(findListedClimb(uuid) || { uuid, name })));
    }
    div.appendChild(row);
  }
  const row = document.createElement('div');
  row.className = 'row';
  row.append(faceButton('Open key photo', () => openPhoto(f.key_photo)));
  if (a.to_draw.length) row.append(faceButton('Carry by spots…', () => openCarry(f.key_photo)));
  row.append(faceButton('Take out of this face', async () => {
    if (await faceCall('DELETE', `api/faces/${encodeURIComponent(f.id)}/angles/${encodeURIComponent(a.photo)}`)) {
      await loadPhotos(); renderFaceProps();
    }
  }, 'link'));
  div.appendChild(row);
  return div;
}

/**
 * When a photo was taken, in this device's time zone: "Today 1:42 PM",
 * "Yesterday 9:05 AM", "Tue, Dec 1, 4:10 PM", with the year when it isn't this
 * year's. Empty when the time is missing or unreadable.
 */
function photoWhen(iso, now = new Date()) {
  const t = iso ? new Date(iso) : null;
  if (!t || Number.isNaN(t.getTime())) return '';
  const time = t.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
  const day = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const daysAgo = Math.round((day(now) - day(t)) / 86_400_000);
  if (daysAgo === 0) return `Today ${time}`;
  if (daysAgo === 1) return `Yesterday ${time}`;
  const date = t.toLocaleDateString(undefined, {
    weekday: 'short', month: 'short', day: 'numeric',
    ...(t.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }),
  });
  return `${date}, ${time}`;
}

/** Deleted photos, each with a Restore button, under the photo list. */
function trashList() {
  const d = document.createElement('details');
  d.id = 'trash';
  d.open = sessionStorageGet('trash-open') === '1';
  d.ontoggle = () => sessionStorageSet('trash-open', d.open ? '1' : '0');
  const sum = document.createElement('summary');
  sum.textContent = `Deleted photos (${trash.length})`;
  d.appendChild(sum);
  for (const t of trash) {
    const item = document.createElement('div');
    item.className = 'trashed';
    const name = document.createElement('span');
    name.textContent = photoName(t);
    const meta = document.createElement('span');
    meta.className = 'meta';
    meta.textContent = `${t.lines} line${t.lines === 1 ? '' : 's'} · deleted ${t.deleted_at.slice(0, 10)}${t.deleted_by ? ' by ' + t.deleted_by : ''}`;
    const b = document.createElement('button');
    b.textContent = 'Restore';
    b.onclick = () => restorePhoto(t.id);
    item.append(name, meta, b);
    d.appendChild(item);
  }
  return d;
}

/** A line's saved state as a small label: saved, unsaved, needs points, or refused. */
const STATE_TEXT = { saved: 'saved', unsaved: 'unsaved', unfinished: 'not saved: no points yet', refused: 'not saved', unnamed: 'not saved: needs a name' };
function stateEl(l) {
  const s = document.createElement('span');
  const st = lineState(l);
  s.className = `state ${st}`;
  s.textContent = st === 'refused' ? `not saved: ${lastErrors.get(l.climb_uuid)}` : STATE_TEXT[st];
  return s;
}

function climbItem(c) {
  const li = document.createElement('li');
  const line = cur && lines().find((l) => l.climb_uuid === c.uuid);
  li.className = line ? 'drawn' : '';
  const name = document.createElement('span');
  name.textContent = (line ? '✓ ' : '') + c.name;
  const grade = document.createElement('span');
  grade.className = 'grade'; grade.textContent = c.grade || '';
  li.append(name);
  if (line && !SUGGEST) li.appendChild(stateEl(line));
  li.append(grade);
  li.onclick = () => pickClimb(c);
  return li;
}

function sessionStorageGet(k) { try { return sessionStorage.getItem(k); } catch { return null; } }
function sessionStorageSet(k, v) { try { sessionStorage.setItem(k, v); } catch { /* private mode */ } }

function renderClimbs() {
  $('tagged').replaceChildren(...climbs.tagged.map(climbItem));
  // One collapsible group per formation; a photo often spans several of them.
  let open = {};
  try { open = JSON.parse(sessionStorageGet('open-areas') || '{}') || {}; } catch { open = {}; }
  $('areas').replaceChildren(...climbs.areas.map((g, i) => {
    const d = document.createElement('details');
    // Open by default: the photo's own formation, ones in use, and the nearest neighbour.
    d.open = g.uuid in open ? open[g.uuid] : (g.reason !== 'nearby' || i < 2);
    d.ontoggle = () => {
      open[g.uuid] = d.open;
      sessionStorageSet('open-areas', JSON.stringify(open));
    };
    const sum = document.createElement('summary');
    const far = g.distance_m != null ? ` · ${Math.round(g.distance_m)} m` : '';
    const why = g.reason === 'photo' ? ' · this photo' : g.reason === 'used' ? ' · in use' : '';
    sum.textContent = `${g.name} (${g.climbs.length})${why}${far}`;
    const ul = document.createElement('ul');
    ul.className = 'climbs';
    ul.replaceChildren(...g.climbs.map(climbItem));
    d.append(sum, ul);
    return d;
  }));
}

function renderSide() {
  if (!cur) return;
  const ol = $('lines');
  ol.replaceChildren();
  lines().forEach((l, li) => {
    const item = document.createElement('li');
    item.className = li === sel.line ? 'selected' : '';
    const sw = document.createElement('span');
    sw.className = 'swatch'; sw.style.background = COLORS[li % COLORS.length];
    const name = document.createElement('span'); name.textContent = l.climb_name + ' ';
    const count = document.createElement('span'); count.className = 'count';
    const shape = isPinLine(l)
      ? `${l.approximate ? 'rough pin' : 'pin'}${l.points.length === 2 ? ' + top-out' : ''}`
      : l.points.length === 1 ? 'start only' : `${l.points.length} pts`;
    count.textContent = `${shape}${l.markers?.length ? `, ${l.markers.length} markers` : ''}`;
    item.append(sw, name, count);
    if (!SUGGEST) item.appendChild(stateEl(l));
    const o = origins.get(l.climb_uuid);
    if (o) item.appendChild(originEl(o));
    if (isGuess(l)) {
      const ok = document.createElement('button');
      ok.className = 'confirm-guess'; ok.type = 'button'; ok.textContent = 'Looks right';
      ok.title = 'This guess is right as it is';
      ok.onclick = (e) => { e.stopPropagation(); confirmGuesses([l.climb_uuid]); };
      item.appendChild(ok);
    }
    item.onclick = () => { sel = { line: li, point: -1, mask: -1 }; maskMode = false; render(); renderSide(); };
    ol.appendChild(item);
  });
  const nUnnamed = unnamedLines().length;
  $('name-order').hidden = !nUnnamed;
  $('name-order').textContent = `Name by order (${nUnnamed})`;
  if (order && !nUnnamed) order = null;
  renderOrder();
  const guesses = lines().filter(isGuess);
  const all = $('confirm-guesses');
  all.hidden = guesses.length < 2;
  all.textContent = `All ${guesses.length} guesses look right`;
  all.onclick = () => confirmGuesses(guesses.map((l) => l.climb_uuid));
  const gone = SUGGEST ? 0 : removedLines();
  $('lines-removed').hidden = !gone;
  $('lines-removed').textContent = gone ? `${gone} saved line${gone === 1 ? '' : 's'} deleted here, not saved yet` : '';
  const props = $('line-props');
  props.hidden = sel.line < 0;
  if (sel.line >= 0) {
    const l = lines()[sel.line];
    $('start').value = l.start || 'ground'; $('end').value = l.end || 'top'; $('note').value = l.note || '';
    const pin = isPinLine(l);
    $('mark-as').value = pin ? 'pin' : 'line';
    $('approximate').checked = !!l.approximate;
    $('approximate-row').hidden = !pin;
    $('end-row').hidden = pin;
    renderCheck(l);
  }
  renderClimbs();
}
