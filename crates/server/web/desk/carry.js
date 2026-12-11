// climbid-engine desk: carrying lines by matching spots.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---- Carrying lines by matching spots, when the matcher can't pair two photos ----

// The server's limits (lines::carry::MIN_PICKS and MAX_PICKS; desk_carry.cjs
// checks they match the module's).
const MIN_PICKS = 4, MAX_PICKS = 12;
let carry = null;  // { from, picks: [{from, to}], waiting: [x, y] | null }

function openCarry(from) {
  if (!cur || SUGGEST) return;
  if (dirty) { hint('Save or discard this photo\'s changes first, then carry lines onto it.'); return; }
  const here = currentRow();
  const sources = photos.filter((p) => p.id !== cur.id && p.status !== 'none')
    .sort((a, b) => (b.area?.uuid === here?.area?.uuid) - (a.area?.uuid === here?.area?.uuid));
  if (!sources.length) { hint('No other photo has lines to carry yet.'); return; }
  const sel = $('carry-from');
  sel.replaceChildren(...sources.map((p) => {
    const o = document.createElement('option');
    o.value = p.id; o.textContent = photoName(p);
    return o;
  }));
  $('carry-dst').querySelector('img').src = `api/photos/${encodeURIComponent(cur.id)}/image`;
  const first = typeof from === 'string' && sources.some((p) => p.id === from) ? from : sources[0].id;
  sel.value = first;
  setCarrySource(first);
  $('carry').hidden = false;
}

function setCarrySource(id) {
  if (carry && carry.rust) carry.rust.free();
  carry = { from: id, picks: [], waiting: null, rust: null, srcLines: [] };
  $('carry-from').value = id;
  $('carry-src').querySelector('img').src = `api/photos/${encodeURIComponent(id)}/image`;
  renderCarry();
  loadCarryPreview(id);
}

/**
 * Loads the source photo's lines and the server's carry code (lines.js, issue
 * 184), so the dialog shows the lines on the left and, once the spots are
 * enough, where they'll land on the right, or why the spots won't do.
 */
async function loadCarryPreview(id) {
  if (typeof climbidLines === 'undefined' || !cur) return;
  const a = await api('GET', `api/photos/${encodeURIComponent(id)}/annotation`);
  if (!carry || carry.from !== id || a.status !== 200 || !a.json?.sidecar) return;
  const src = a.json.sidecar;
  const lines = (src.lines || []).filter((l) => l.points.length >= 2);
  let rust;
  try {
    rust = await climbidLines.carryPicks([src.photo.width, src.photo.height], [cur.sidecar.photo.width, cur.sidecar.photo.height], lines);
  } catch (_) {
    return;
  }
  if (!carry || carry.from !== id) { rust.free(); return; }
  carry.rust = rust;
  carry.srcLines = lines;
  renderCarry();
}

function closeCarry() {
  $('carry').hidden = true;
  if (carry && carry.rust) carry.rust.free();
  carry = null;
}

/** Draws `lines` (photo fractions) over a pick-wrap, dashed where `dashed`. */
function carryOverlay(wrap, lines, cls) {
  let svg = wrap.querySelector('svg.' + cls);
  if (!svg) {
    svg = el('svg', { class: cls, viewBox: '0 0 1 1', preserveAspectRatio: 'none' });
    wrap.appendChild(svg);
  }
  svg.replaceChildren();
  lines.forEach((l, i) => {
    if (!l) return;
    el('polyline', { points: l.points.map((q) => q.join(',')).join(' '), stroke: COLORS[i % COLORS.length],
      'vector-effect': 'non-scaling-stroke' }, svg);
  });
}

/** Where a tap landed on a picture, as fractions of it. */
function pickAt(e, img) {
  const r = img.getBoundingClientRect();
  return [Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)), Math.min(1, Math.max(0, (e.clientY - r.top) / r.height))];
}

function tapCarry(side, e) {
  if (!carry) return;
  const at = pickAt(e, e.currentTarget);
  if (side === 'src') {
    if (carry.picks.length >= MAX_PICKS) { carryStatus(`That's ${MAX_PICKS} spots, the most there can be.`, true); return; }
    carry.waiting = at;  // tapping again moves it
  } else if (!carry.waiting) {
    carryStatus('Tap the spot on the left photo first, then the same spot here.', true);
    return;
  } else {
    carry.picks.push({ from: carry.waiting, to: at });
    carry.waiting = null;
  }
  renderCarry();
}

function undoCarry() {
  if (!carry) return;
  if (carry.waiting) carry.waiting = null; else carry.picks.pop();
  renderCarry();
}

function carryStatus(text, bad) {
  const s = $('carry-status');
  s.textContent = text; s.className = bad ? 'bad' : '';
}

function renderCarry() {
  if (!carry) return;
  for (const [side, key] of [['carry-src', 'from'], ['carry-dst', 'to']]) {
    const wrap = $(side);
    wrap.querySelectorAll('.spot').forEach((x) => x.remove());
    const spots = carry.picks.map((p) => p[key]);
    if (key === 'from' && carry.waiting) spots.push(carry.waiting);
    spots.forEach((p, i) => {
      const d = document.createElement('span');
      d.className = 'spot' + (key === 'from' && carry.waiting && i === spots.length - 1 ? ' waiting' : '');
      d.style.left = `${p[0] * 100}%`; d.style.top = `${p[1] * 100}%`;
      d.textContent = String(i + 1);
      wrap.appendChild(d);
    });
  }
  const n = carry.picks.length;
  $('carry-go').disabled = n < MIN_PICKS || !!carry.waiting;
  $('carry-undo').disabled = !n && !carry.waiting;
  // Where the lines will land, worked out here by the server's own code.
  const preview = carry.rust && n >= MIN_PICKS && !carry.waiting ? carry.rust.run(carry.picks) : null;
  carryOverlay($('carry-src'), carry.srcLines, 'carry-lines');
  carryOverlay($('carry-dst'), preview && preview.lines ? preview.lines : [], 'carry-preview');
  if (carry.waiting) carryStatus(`Now tap spot ${n + 1} on this photo.`);
  else if (n < MIN_PICKS) carryStatus(`${n} of ${MIN_PICKS} spots. Tap spot ${n + 1} on the left photo.`);
  else if (preview && preview.refused) {
    $('carry-go').disabled = true;
    carryStatus(`These spots won't carry: ${preview.refused}. Undo a spot and try again.`, true);
  } else if (preview) {
    const placed = preview.lines.filter(Boolean).length, all = preview.lines.length;
    carryStatus(`${n} spots. ${placed} of ${all} line${all === 1 ? '' : 's'} land on this photo (shown on the right). Add more for a better fit, or carry the lines.`);
  } else carryStatus(`${n} spots. Add more for a better fit, or carry the lines.`);
}

async function goCarry() {
  if (!carry || !cur) return;
  const id = cur.id, from = carry.from;
  $('carry-go').disabled = true;
  carryStatus('Carrying…');
  const r = await api('POST', `api/photos/${encodeURIComponent(id)}/carry`, JSON.stringify({ from, picks: carry.picks }));
  if (!carry || !cur || cur.id !== id) return;
  if (r.status !== 200) {
    carryStatus(`Not carried: ${r.json?.error || failText(r)}`, true);
    renderCarryButtons();
    return;
  }
  const { carried = [], unplaced = [], skipped = [] } = r.json || {};
  const more = [];
  if (unplaced.length) more.push(`${unplaced.length} would land off this photo`);
  if (skipped.length) more.push(`${skipped.length} ${skipped.length === 1 ? 'is' : 'are'} on this photo already`);
  const tail = more.length ? ` (${more.join('; ')})` : '';
  if (!carried.length) {
    carryStatus(`No lines carried${tail}.`, true);
    renderCarryButtons();
    return;
  }
  closeCarry();
  await openPhoto(id);
  hint(`Carried ${carried.length} line${carried.length === 1 ? '' : 's'} as guesses${tail}. Check each one: move it, or tap Looks right.`);
}

function renderCarryButtons() {
  if (carry) $('carry-go').disabled = carry.picks.length < MIN_PICKS || !!carry.waiting;
}

function originEl(o) {
  const s = document.createElement('small');
  s.className = `origin ${o.status}`;
  s.textContent = originText(o) + (o.check && o.check.current ? ` · checked at the crag ${o.check.checked_on}` : '');
  return s;
}

/** Climbs with lines on photos in the editor's crags, matching the finder's text. */
async function findClimbs(q) {
  const res = q ? (await api('GET', `api/lines?q=${encodeURIComponent(q)}`)).json || [] : [];
  $('find-results').replaceChildren(...res.map((c) => {
    const li = document.createElement('li');
    const name = document.createElement('span'); name.textContent = c.name;
    const n = document.createElement('span'); n.className = 'grade';
    n.textContent = `${c.photos} photo${c.photos === 1 ? '' : 's'}`;
    li.append(name, n);
    li.onclick = () => showClimbLines(c);
    return li;
  }));
  if (!q) $('find-detail').hidden = true;
}

let findShown = null; // the climb shown in the finder

/** Every photo with a line for the climb, newest first, each with where its line came from. */
async function showClimbLines(c) {
  findShown = c;
  const r = await api('GET', `api/lines/${encodeURIComponent(c.uuid)}`);
  if (findShown !== c) return;
  $('find-name').textContent = c.name;
  const photosOut = r.status === 200 ? r.json.photos : [];
  $('find-photos').replaceChildren(...photosOut.map((o) => {
    const li = document.createElement('li');
    li.className = cur && cur.id === o.photo_id ? 'current' : '';
    const name = document.createElement('span'); name.textContent = o.photo_name;
    li.append(name, originEl(o));
    li.onclick = () => openPhoto(o.photo_id);
    return li;
  }));
  $('find-detail').hidden = false;
}

/** Local climbs still drawn on photos, each with the OpenBeta climbs of the same name it may now be. */
async function loadAliases() {
  if (!$('aliases').open) return;
  const r = await api('GET', 'api/aliases');
  if (r.status !== 200 || !r.json) { $('alias-status').textContent = `Couldn't load: ${failText(r)}`; return; }
  const items = r.json.local.map((c) => {
    const li = document.createElement('li');
    const name = document.createElement('span');
    name.textContent = `${c.name} (${c.photos} photo${c.photos === 1 ? '' : 's'})`;
    li.append(name);
    if (!c.candidates.length) {
      const none = document.createElement('small'); none.textContent = ' · no OpenBeta climb of that name yet';
      li.append(none);
    }
    for (const k of c.candidates) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'alias-link';
      b.textContent = `Same as ${k.name}${k.area_name ? `, ${k.area_name}` : ''}${k.grade ? ` (${k.grade})` : ''}`;
      b.onclick = () => linkAlias(c, k);
      li.append(' ', b);
    }
    return li;
  });
  const done = r.json.aliases.map((a) => {
    const li = document.createElement('li');
    li.className = 'muted';
    li.textContent = `${a.local_uuid} → ${a.climb_uuid}`;
    return li;
  });
  $('alias-list').replaceChildren(...items, ...done);
  if (!items.length && !done.length) $('alias-status').textContent = 'No local climbs on your photos.';
}

async function linkAlias(local, climb) {
  if (!confirm(`Move every ${local.name} line on this crag to OpenBeta's ${climb.name}?`)) return;
  $('alias-status').textContent = 'Moving lines…';
  const r = await api('PUT', `api/aliases/${encodeURIComponent(local.local_uuid)}`, JSON.stringify({ climb_uuid: climb.climb_uuid }));
  if (r.status !== 200) { $('alias-status').textContent = `Not linked: ${failText(r)}`; return; }
  const both = r.json.both.length ? ` ${r.json.both.length} photo${r.json.both.length === 1 ? '' : 's'} already had ${climb.name} and kept both lines.` : '';
  $('alias-status').textContent = `Linked: lines moved on ${r.json.moved.length} photo${r.json.moved.length === 1 ? '' : 's'}.${both}`;
  // The open photo may be one that moved.
  if (cur && r.json.moved.includes(cur.id) && !dirty) await openPhoto(cur.id);
  await loadAliases();
}

/** The gold test set by formation, listed when its panel is open; short ones first. */
async function loadGold() {
  if (!$('gold').open) return;
  const r = await api('GET', 'api/gold');
  if (r.status !== 200 || !r.json) {
    const li = document.createElement('li'); li.textContent = `Couldn't load: ${failText(r)}`;
    $('gold-list').replaceChildren(li);
    return;
  }
  const per = r.json.per_area;
  $('gold-per-area').textContent = per;
  $('gold-list').replaceChildren(...r.json.areas.map((a) => {
    const li = document.createElement('li');
    li.className = a.gold_photos >= per ? 'gold-ok' : 'gold-short';
    const name = document.createElement('span'); name.textContent = a.area_name || 'No area yet';
    const n = document.createElement('small');
    const lines = a.gold_lines ? `, ${a.gold_lines} line${a.gold_lines === 1 ? '' : 's'}` : '';
    const not = a.not_gold_lines ? ` (${a.not_gold_lines} carried or guessed, not counted)` : '';
    n.textContent = ` ${a.gold_photos} of ${per} gold${lines}${not} · ${a.references} reference${a.references === 1 ? '' : 's'}`;
    li.append(name, n);
    return li;
  }));
}

/** Earlier versions of this photo's lines, listed when the panel is open. */
async function loadHistory() {
  const box = $('history');
  if (SUGGEST || !cur || !box.open) return;
  const id = cur.id;
  const r = await api('GET', `api/photos/${encodeURIComponent(id)}/history`);
  if (!cur || cur.id !== id) return;
  const versions = r.status === 200 && Array.isArray(r.json?.versions) ? r.json.versions : [];
  $('history-more').hidden = !(r.status === 200 && r.json.more);
  if (!versions.length) {
    const li = document.createElement('li');
    li.className = 'muted';
    li.textContent = r.status === 200 ? 'No earlier versions yet.' : 'Earlier versions could not be loaded.';
    $('history-list').replaceChildren(li);
    return;
  }
  $('history-list').replaceChildren(...versions.map(historyItem));
}

function historyItem(v) {
  const li = document.createElement('li');
  const when = document.createElement('span'); when.className = 'when';
  const d = new Date(v.saved_at);
  when.textContent = isNaN(d) ? v.saved_at : d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  const drawn = v.lines.filter((l) => l.points.length >= 2);
  const what = document.createElement('small');
  const names = drawn.map((l) => l.climb_name).join(', ');
  what.textContent = drawn.length
    ? `${drawn.length} line${drawn.length === 1 ? '' : 's'}: ${names}`
    : 'No lines';
  const use = document.createElement('button');
  use.type = 'button'; use.textContent = 'Use these lines';
  use.onclick = () => useVersion(v);
  li.append(when, use, what);
  return li;
}

/** Puts an earlier version's lines (and rock mask) on screen as an unsaved edit. */
function useVersion(v) {
  if (!cur) return;
  edit(() => {
    cur.sidecar.lines = JSON.parse(JSON.stringify(v.lines));
    if (v.rock_mask) cur.sidecar.rock_mask = JSON.parse(JSON.stringify(v.rock_mask));
    else delete cur.sidecar.rock_mask;
    sel = { line: -1, point: -1, mask: -1 };
  });
  hint('Earlier lines put back. Save to restore them, or Undo.');
}
