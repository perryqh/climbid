// climbid-engine desk: drawing.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---------- drawing ----------

function el(name, attrs, parent) {
  const n = document.createElementNS(SVG, name);
  for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
  if (parent) parent.appendChild(n);
  return n;
}

function render() {
  const svg = $('overlay');
  svg.replaceChildren();
  if (!cur) return;
  const u = 1 / view.s;  // one screen pixel in image px

  if (pieceMode && pieces) drawPieces(svg, u);
  const mask = cur.sidecar.rock_mask;
  if (mask && mask.length) {
    const pts = mask.map(toPx).map((p) => p.join(',')).join(' ');
    el(mask.length > 2 ? 'polygon' : 'polyline', { points: pts, fill: maskMode ? 'rgba(255,255,255,.12)' : 'none',
      stroke: '#fff', 'stroke-width': 1.5 * u, 'stroke-dasharray': `${6 * u} ${4 * u}`, opacity: maskMode ? 1 : 0.5 }, svg);
    if (maskMode) mask.forEach((p, k) => {
      const [x, y] = toPx(p);
      el('circle', { cx: x, cy: y, r: (k === sel.mask ? 6 : 4) * u, fill: '#fff', stroke: '#000', 'stroke-width': u }, svg);
    });
  }

  lines().forEach((l, li) => {
    const color = COLORS[li % COLORS.length], selected = li === sel.line;
    const pts = l.points.map(toPx), hidden = hiddenSet(l);
    const guess = isGuess(l);
    const g = el('g', { opacity: sel.line >= 0 && !selected ? 0.75 : 1, class: guess ? 'guess' : '' }, svg);
    for (let i = 0; i < pts.length - 1; i++) {
      const [a, b] = [pts[i], pts[i + 1]];
      // A guess is dotted all along, so it can't pass for a checked line.
      const dash = guess ? { 'stroke-dasharray': `${2 * u} ${7 * u}` }
        : hidden.has(i) ? { 'stroke-dasharray': `${8 * u} ${6 * u}` } : {};
      el('line', { x1: a[0], y1: a[1], x2: b[0], y2: b[1], stroke: 'rgba(255,255,255,.9)', 'stroke-width': (selected ? 8 : 6) * u, 'stroke-linecap': 'round', ...dash }, g);
      el('line', { x1: a[0], y1: a[1], x2: b[0], y2: b[1], stroke: color, 'stroke-width': (selected ? 4 : 3) * u, 'stroke-linecap': 'round', ...dash }, g);
    }
    pts.forEach(([x, y], k) => {
      if (selected || k === 0) {
        const big = selected && k === sel.point;
        el('circle', { cx: x, cy: y, r: (big ? 7 : selected ? 5 : 3) * u, fill: big ? '#fff' : color, stroke: '#000', 'stroke-width': u }, g);
      }
    });
    for (const m of l.markers || []) {
      const [x, y] = toPx(m.at);
      el('rect', { x: x - 7 * u, y: y - 7 * u, width: 14 * u, height: 14 * u, rx: 3 * u, fill: '#000', stroke: color, 'stroke-width': 1.5 * u }, g);
      const t = el('text', { x, y: y + 4 * u, 'text-anchor': 'middle', 'font-size': 11 * u, 'font-weight': 700, fill: '#fff' }, g);
      t.textContent = MARKER_LETTER[m.kind];
    }
    if (pts.length) {
      const [x, y] = pts[0];
      el('circle', { cx: x, cy: y + 18 * u, r: 10 * u, fill: color, stroke: '#fff', 'stroke-width': 2 * u }, g);
      const t = el('text', { x, y: y + 22 * u, 'text-anchor': 'middle', 'font-size': 12 * u, 'font-weight': 700, fill: '#000' }, g);
      t.textContent = String(li + 1);
    }
  });
  // While naming by order, each unnamed line shows the name it would get.
  for (const [li, c] of orderPairs()) {
    const [x, y] = toPx(lines()[li].points[0]);
    const t = el('text', { x, y: y + 44 * u, 'text-anchor': 'middle', 'font-size': 13 * u, 'font-weight': 700,
      fill: '#fff', stroke: '#000', 'stroke-width': 3 * u, 'paint-order': 'stroke', class: 'order-preview' }, svg);
    t.textContent = c ? c.name : '?';
  }
  $('mode').textContent = pieceMode ? 'Rock pieces' : maskMode ? 'Rock mask' : sel.line >= 0 ? `Drawing ${lines()[sel.line].climb_name}` : '';
  $('mask-mode').classList.toggle('on', maskMode);
  renderTools();
  renderNext();
}

/** The buttons over the photo do what keys do, for a tablet with no keyboard. */
function renderTools() {
  const bar = $('tools');
  bar.hidden = maskMode || sel.line < 0;
  $('tool-delete').disabled = sel.point < 0;
  for (const b of bar.querySelectorAll('[data-tool]')) b.classList.toggle('on', b.dataset.tool === tool);
  const f = $('tool-follow');
  f.hidden = SUGGEST;
  f.classList.toggle('on', follow);
  f.setAttribute('aria-pressed', String(follow));
  // Short labels: on a phone a longer one pushes the tools onto a third row over the photo.
  f.textContent = following ? 'Follow…' : 'Follow';
}

function renderPhotoProps() {
  const row = currentRow();
  $('photo-props').hidden = !cur;
  $('photo-name').textContent = row ? (row.name ? `${row.name} (${cur.id})` : cur.id) : '';
  const input = $('photo-label');
  if (document.activeElement !== input) input.value = row?.name || '';
  input.placeholder = row ? (row.area ? row.area.name : row.rel) : '';
  const area = $('photo-area');
  if (document.activeElement !== area) area.value = areaPath(row);
  area.disabled = !areaChoices.length;
  $('photo-area-from').textContent = row?.area
    ? (AREA_FROM[row.area_from] || '') + (row.area_from === 'desk' ? '. Clear it to go back to the one worked out.' : '')
    : 'No wall yet: only super admins see it until it has one.';
  $('photo-uploader').textContent = uploaderText(row);
  renderNote(row);
  renderFaceProps();
}

/** Who uploaded the photo, or that nobody recorded it (older photos, field imports, deleted data). */
function uploaderText(row) {
  if (!row) return '';
  return row.uploaded_by ? `Uploaded by ${row.uploaded_by}` : 'Uploader not recorded';
}

/** The photo's note and voice clip in the side panel. */
function renderNote(row) {
  const note = $('photo-note');
  if (document.activeElement !== note) note.value = row?.note || '';
  $('photo-voice').hidden = !row?.voice;
  const audio = $('photo-voice-audio');
  const src = row?.voice ? `api/photos/${encodeURIComponent(row.id)}/voice?at=${encodeURIComponent(row.voice.recorded_at)}` : '';
  if (audio.getAttribute('src') !== src) { if (src) audio.src = src; else audio.removeAttribute('src'); }
}

async function saveNote() {
  if (!cur) return;
  const input = $('photo-note'), id = cur.id;
  const row = photos.find((p) => p.id === id);
  if (input.value.trim() === (row?.note || '')) return;
  const r = await api('PUT', `api/photos/${encodeURIComponent(id)}/note`, JSON.stringify({ note: input.value }));
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(note)', message: r.json?.error || `HTTP ${r.status}` }]);
    return;
  }
  if (row) row.note = r.json.note;
  renderPhotoList(); renderPhotoProps();
  hint(r.json.note ? 'Note saved.' : 'Note cleared.');
}

async function deleteVoice() {
  if (!cur) return;
  const id = cur.id;
  if (!confirm('Remove this voice clip? The typed note stays.')) return;
  const r = await api('DELETE', `api/photos/${encodeURIComponent(id)}/voice`);
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(voice)', message: r.json?.error || `HTTP ${r.status}` }]);
    return;
  }
  const row = photos.find((p) => p.id === id);
  if (row) row.voice = null;
  renderPhotoList(); renderPhotoProps();
  hint('Voice clip removed.');
}

function areaPath(row) {
  return row?.area ? (areaChoices.find((x) => x.uuid === row.area.uuid)?.path || row.area.name) : '';
}

async function setArea() {
  if (!cur) return;
  const input = $('photo-area'), id = cur.id;
  const text = input.value.trim();
  if (text === areaPath(currentRow())) return;
  const choice = areaChoices.find((x) => x.path === text);
  if (text && !choice) { hint(`No wall called ${text} in your crags.`); renderPhotoProps(); return; }
  const r = await api('PUT', `api/photos/${encodeURIComponent(id)}/area`, JSON.stringify({ area_uuid: choice ? choice.uuid : null }));
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(wall)', message: r.json?.error || `HTTP ${r.status}` }]);
    renderPhotoProps();
    return;
  }
  const row = photos.find((p) => p.id === id);
  if (row) { row.area = r.json.area; row.area_from = r.json.area_from; }
  input.blur();
  // The formation lists follow the wall.
  const c = await api('GET', `api/photos/${encodeURIComponent(id)}/climbs`);
  if (c.status === 200 && cur && cur.id === id) {
    climbs = c.json;
    $('area-name').textContent = climbs.area_name ? `in ${climbs.area_name}` : '';
    renderClimbs();
  }
  renderPhotoList(); renderPhotoProps();
  hint(r.json.area ? `Wall set to ${r.json.area.name}.` : 'Wall cleared.');
}

async function renamePhoto() {
  if (!cur) return;
  const input = $('photo-label'), id = cur.id;
  const r = await api('PUT', `api/photos/${encodeURIComponent(id)}/name`, JSON.stringify({ name: input.value }));
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(rename)', message: r.json?.error || `HTTP ${r.status}` }]);
    return;
  }
  const row = photos.find((p) => p.id === id);
  if (row) row.name = r.json.name;
  input.blur();
  renderPhotoList(); renderPhotoProps();
  hint(r.json.name ? `Named ${r.json.name}.` : 'Name cleared.');
}

async function deletePhoto() {
  if (!cur) return;
  const row = currentRow(), id = cur.id;
  const what = row ? photoName(row) : id;
  const lineNote = row && row.lines ? ` and its ${row.lines} line${row.lines === 1 ? '' : 's'}` : '';
  const unsaved = dirty ? '\n\nUnsaved changes to it will be lost.' : '';
  if (!confirm(`Delete ${what}${lineNote}?\n\nIt leaves the desk and Identify stops matching it. You can restore it from Deleted photos.${unsaved}`)) return;
  const r = await api('DELETE', `api/photos/${encodeURIComponent(id)}`);
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(delete)', message: r.json?.error || `HTTP ${r.status}` }]);
    return;
  }
  const at = photos.findIndex((p) => p.id === id);
  clearDraft(id); setDirty(false); closePhoto();
  await loadPhotos();
  hint(`Deleted ${what}. Restore it from Deleted photos.`);
  const next = photos[Math.min(Math.max(at, 0), photos.length - 1)];
  if (next) openPhoto(next.id);
}

async function restorePhoto(id) {
  const r = await api('POST', `api/trash/${encodeURIComponent(id)}/restore`);
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(restore)', message: r.json?.error || `HTTP ${r.status}` }]);
    return;
  }
  await loadPhotos();
  if (!dirty) openPhoto(id);
}

/** No photo open: an empty stage and side panel. */
function closePhoto() {
  cur = null; sel = { line: -1, point: -1, mask: -1 }; undoStack = []; redoStack = [];
  next = null; walkSkipped = new Set(); order = null;
  $('next-bar').hidden = true;
  $('order').hidden = true;
  $('img').removeAttribute('src');
  $('overlay').replaceChildren();
  $('lines').replaceChildren();
  $('lines-removed').hidden = true;
  $('save-mark').hidden = true;
  $('line-props').hidden = true;
  $('tools').hidden = true;
  $('area-name').textContent = '';
  for (const id of ['tagged', 'areas', 'issues']) $(id).replaceChildren();
  renderPhotoProps();
}

/** "no lines", "3 lines", or "1 line, 2 starts" with starts tapped at the crag still to draw. */
function listLines(p) {
  if (p.status === 'none') return 'no lines';
  const n = (k, one) => `${k} ${one}${k === 1 ? '' : 's'}`;
  return p.starts ? `${n(p.lines, 'line')}, ${n(p.starts, 'start')} to draw` : n(p.lines, 'line');
}

function renderPhotoList() {
  const nav = $('photos');
  nav.replaceChildren();
  // Each face as a group: its key photo, then its angles with what's left to
  // check or draw. A photo in two faces is listed under both. The rest follow.
  const byId = new Map(photos.map((p) => [p.id, p]));
  const grouped = new Set();
  for (const f of faces) {
    const key = byId.get(f.key_photo);
    if (!key) continue;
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
    grouped.add(key.id);
    for (const a of f.angles) {
      const p = byId.get(a.photo);
      if (!p) continue;
      const b = photoButton(p);
      b.classList.add('face-angle');
      const t = faceTag(angleSummary(a));
      if (a.carried.length || a.to_draw.length) t.classList.add('todo');
      b.appendChild(t);
      g.appendChild(b);
      grouped.add(p.id);
    }
    nav.appendChild(g);
  }
  for (const p of photos) if (!grouped.has(p.id)) nav.appendChild(photoButton(p));
  if (trash.length) nav.appendChild(trashList());
}

function faceTag(text) {
  const t = document.createElement('span');
  t.className = 'face-status';
  t.textContent = text;
  return t;
}

/** One photo's row on the photo list. */
function photoButton(p) {
  {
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
    b.onclick = () => openPhoto(p.id);
    return b;
  }
}
