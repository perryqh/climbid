// climbid-engine desk: wiring, suggest mode and start-up.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---------- wiring ----------

function wire() {
  const stage = $('stage');
  stage.addEventListener('pointerdown', onDown);
  stage.addEventListener('pointermove', onMove);
  stage.addEventListener('pointerup', onUp);
  stage.addEventListener('pointercancel', onUp);
  stage.addEventListener('contextmenu', (e) => e.preventDefault());
  stage.addEventListener('wheel', (e) => {
    e.preventDefault();
    const [sx, sy] = stagePoint(e);
    zoomAt(sx, sy, Math.exp(-e.deltaY * 0.0015));
  }, { passive: false });
  window.addEventListener('keydown', onKey);
  window.addEventListener('keyup', (e) => { if (e.key === ' ') { spaceDown = false; stage.classList.remove('panning'); } });
  // The stage changes size on rotation, and when the layout changes with it.
  new ResizeObserver(() => cur && fit()).observe(stage);
  $('photos-toggle').onclick = () => document.body.classList.toggle('photos-open');
  $('tool-done').onclick = finishLine;
  $('tool-delete').onclick = deleteSelected;
  $('tool-follow').onclick = () => setFollow(!follow);
  $('next-skip').onclick = skipNext;
  $('next-stop').onclick = stopWalk;
  $('walk').onclick = skipNext;
  $('next-order').onclick = openOrder;
  $('unnamed-new').onclick = offerUnnamed;
  $('name-order').onclick = openOrder;
  $('order-left').onclick = () => shiftOrder(-1);
  $('order-right').onclick = () => shiftOrder(1);
  $('order-apply').onclick = applyOrder;
  $('order-cancel').onclick = closeOrder;
  $('order-source').onchange = (e) => { if (order) { order.source = e.target.value; order.offset = 0; renderOrder(); render(); } };
  for (const b of $('tools').querySelectorAll('[data-tool]')) {
    b.onclick = () => setTool(tool === b.dataset.tool ? null : b.dataset.tool);
  }
  // Unsaved changes are kept on this device, so leaving only needs a warning if they couldn't be.
  window.addEventListener('beforeunload', (e) => { if (dirty && (draftFailed || SUGGEST)) e.preventDefault(); });

  $('save').onclick = save;
  $('save-all').onclick = saveAll;
  $('discard').onclick = discardChanges;
  $('save-status').onclick = () => $('issues').scrollIntoView({ behavior: 'smooth', block: 'center' });
  $('photo-label').onchange = renamePhoto;
  $('photo-label').onkeydown = (e) => {
    if (e.key === 'Enter') { e.preventDefault(); e.target.blur(); }
    if (e.key === 'Escape') { e.target.value = currentRow()?.name || ''; e.target.blur(); }
  };
  $('delete-photo').onclick = deletePhoto;
  $('carry-open').onclick = () => openCarry();
  $('face-make-key').onclick = makeKey;
  $('face-add-go').onclick = addToFace;
  $('carry-from').onchange = (e) => setCarrySource(e.target.value);
  $('carry-src').querySelector('img').onclick = (e) => tapCarry('src', e);
  $('carry-dst').querySelector('img').onclick = (e) => tapCarry('dst', e);
  $('carry-undo').onclick = undoCarry;
  $('carry-cancel').onclick = closeCarry;
  $('carry-go').onclick = goCarry;
  $('photo-note').onchange = saveNote;
  $('photo-note').onkeydown = (e) => {
    if (e.key === 'Escape') { e.target.value = currentRow()?.note || ''; e.target.blur(); }
  };
  $('photo-voice-delete').onclick = deleteVoice;
  wireWallPicker();
  $('undo').onclick = () => undo(true);
  $('redo').onclick = () => undo(false);
  $('fit').onclick = fit;
  $('help-toggle').onclick = () => { $('help').hidden = !$('help').hidden; };
  $('mask-mode').onclick = toggleMask;
  $('pieces-mode').onclick = () => (pieceMode ? leavePieces() : enterPieces());
  $('pieces-use').onclick = usePieces;
  $('pieces-cancel').onclick = leavePieces;
  $('mask-clear').onclick = () => cur && edit(() => { delete cur.sidecar.rock_mask; sel.mask = -1; });
  $('role-test').onchange = (e) => cur && edit(() => { cur.sidecar.photo.role = e.target.checked ? 'test' : 'reference'; });
  $('start').onchange = (e) => edit(() => { lines()[sel.line].start = e.target.value; });
  $('end').onchange = (e) => edit(() => { lines()[sel.line].end = e.target.value; });
  $('mark-as').onchange = (e) => {
    const l = lines()[sel.line];
    edit(() => setPin(l, e.target.value === 'pin'));
    hint(isPinLine(l) ? pinHint(l.climb_name, l) : `${l.climb_name} is a line now. Tap or click up it, then Done (Enter).`);
  };
  $('approximate').onchange = (e) => edit(() => {
    const l = lines()[sel.line];
    if (e.target.checked) l.approximate = true; else delete l.approximate;
  });
  $('check-line').onclick = () => { if (sel.line >= 0) setCheck(lines()[sel.line], true); };
  $('uncheck-line').onclick = () => { if (sel.line >= 0) setCheck(lines()[sel.line], false); };
  $('note').onchange = (e) => edit(() => {
    const l = lines()[sel.line];
    if (e.target.value.trim()) l.note = e.target.value.trim(); else delete l.note;
  });
  $('delete-line').onclick = () => {
    if (sel.line < 0) return;
    edit(() => { lines().splice(sel.line, 1); sel = { line: -1, point: -1, mask: -1 }; });
  };
  $('local-add').onclick = () => {
    const name = $('local-name').value.trim();
    const slug = name.toLowerCase().normalize('NFKD').replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
    if (!slug) return;
    pickClimb({ uuid: `local:${slug}`, name });
    $('local-name').value = '';
  };
  $('history').addEventListener('toggle', loadHistory);
  $('gold').addEventListener('toggle', loadGold);
  $('aliases').addEventListener('toggle', loadAliases);
  let findTimer = null;
  $('find-climb').oninput = (e) => {
    clearTimeout(findTimer);
    findTimer = setTimeout(() => findClimbs(e.target.value.trim()), 150);
  };
  let searchTimer = null;
  $('search').oninput = (e) => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(async () => {
      const q = e.target.value.trim();
      const res = !q ? [] : suggestCatalog ? suggestCatalog.search(q, 30) : (await api('GET', `api/climbs?q=${encodeURIComponent(q)}`)).json || [];
      $('search-results').replaceChildren(...res.map(climbItem));
    }, 150);
  };
}

// ---------- suggest mode ----------

let suggestEntry = null;   // the identify history entry: { id, at, blob, resp, lat, lng, ... }
// The climb catalogue in the browser (lines.js, the server's own Rust code):
// search and the climbs near the photo answer from it, with no signal once the
// list has been fetched (the service worker keeps it). Null when it won't load
// or the server has no climb data; then the page asks the server.
let suggestCatalog = null;

async function loadSuggestCatalog() {
  if (typeof climbidLines === 'undefined') return null;
  try {
    const r = await api('GET', 'api/climbs/all');
    if (r.status !== 200 || !r.json) return null;
    const c = await climbidLines.catalog(r.json);
    if (c.size) return c;
    c.free();
  } catch { /* no module or a bad list: ask the server */ }
  return null;
}

/** The climbs to offer for the photo: from the catalogue here, else the server. */
async function suggestClimbs(resp, entry) {
  const area = resp.area_uuid || '';
  const on = (resp.climbs || []).map((c) => c.climb_uuid);
  const gps = entry.lat != null ? { lat: entry.lat, lng: entry.lng } : null;
  if (suggestCatalog) return suggestCatalog.near(area, gps, on);
  const q = new URLSearchParams({ area, on: on.join(',') });
  if (gps) { q.set('lat', gps.lat); q.set('lng', gps.lng); }
  const c = await api('GET', `api/near?${q}`);
  return c.status === 200 && c.json ? c.json : { tagged: [], areas: [] };
}
let suggestStart = new Map(); // climb uuid -> shape of Identify's line when the page opened

/** What makes a line's position: its points and hidden stretches. */
function lineShape(l) { return JSON.stringify([l.points, l.hidden || [], l.shape || 'line', !!l.approximate]); }

/** Climbs the climber drew or moved; Identify's untouched guesses aren't among them. */
function editedClimbs() {
  return lines()
    .filter((l) => isDrawnLine(l) && !isUnnamed(l) && suggestStart.get(l.climb_uuid) !== lineShape(l))
    .map((l) => l.climb_uuid);
}
let suggestMe = null;      // { email, role, editor }

/** The identify history entry `id`, from the identify pages' IndexedDB. */
function historyEntry(id) {
  return new Promise((ok) => {
    let r;
    try { r = indexedDB.open('climbid-identify'); } catch { ok(null); return; }
    r.onerror = () => ok(null);
    r.onsuccess = () => {
      const db = r.result;
      if (!db.objectStoreNames.contains('history')) { ok(null); return; }
      const g = db.transaction('history', 'readonly').objectStore('history').get(id);
      g.onsuccess = () => ok(g.result || null);
      g.onerror = () => ok(null);
    };
  });
}

function saveHistoryEntry(entry) {
  try {
    const r = indexedDB.open('climbid-identify');
    r.onsuccess = () => {
      try { r.result.transaction('history', 'readwrite').objectStore('history').put(entry); } catch { /* best effort */ }
    };
  } catch { /* private mode */ }
}

function suggestDone(text) {
  const p = $('suggest-done');
  p.textContent = text;
  p.hidden = !text;
}

/**
 * On the web app (the desk at /desk/), a link back to the signed-in home page,
 * like the ClimbID link on the app's other pages. The local `desk` command
 * serves the desk at / with no home page, so it gets none. Leaving keeps the
 * open photo's unsaved changes as a draft on this device; if the browser won't
 * keep drafts, the beforeunload check asks first.
 */
function addHomeLink() {
  if (!location.pathname.startsWith('/desk/')) return;
  const home = document.createElement('a');
  home.className = 'back';
  home.id = 'home';
  home.href = '/app';
  home.textContent = '‹ ClimbID';
  home.title = 'Back to the ClimbID home page';
  $('photos-toggle').before(home);
}

async function startSuggest() {
  for (const h of document.querySelectorAll('aside h3')) {
    if (h.textContent === 'Tagged on this photo') h.textContent = 'On this wall';
  }
  const header = document.querySelector('header strong');
  header.textContent = 'Add or fix lines';
  // Climbers' words, not the desk's: no "unnamed" or data-source names.
  $('unnamed-new').textContent = 'Draw a line, name it later';
  document.querySelector('#local-climb summary').textContent = "A climb that isn't listed";
  $('local-add').textContent = 'Add this climb';
  const back = document.createElement('a');
  back.className = 'back';
  back.href = '/identify';
  back.textContent = '‹ Identify';
  header.before(back);
  try {
    const r = await fetch('/web/me', { credentials: 'same-origin' });
    suggestMe = r.ok ? await r.json() : null;
  } catch { suggestMe = null; }
  if (!suggestMe) { location.href = '/app'; return; }
  $('save').textContent = suggestMe.editor ? 'Save' : 'Send for review';
  $('save').title = suggestMe.editor ? 'Save: Identify uses the lines straight away' : 'Send to a crag admin for review';
  const id = new URLSearchParams(location.search).get('h');
  suggestEntry = id ? await historyEntry(id) : null;
  if (!suggestEntry || !suggestEntry.blob || !suggestEntry.resp) {
    hint('That photo is no longer on this phone. Identify it again, then tap Add or fix lines.');
    $('save').disabled = true;
    return;
  }
  const resp = suggestEntry.resp;
  suggestCatalog = await loadSuggestCatalog();
  climbs = await suggestClimbs(resp, suggestEntry);
  // Identify's lines as editable ones, by the same Rust code the server uses
  // (lines.js). If the module won't load, the climber can still draw from scratch.
  let start = [], noModule = false;
  try { start = await climbidLines.answerLines(resp); } catch { noModule = true; }
  const img = $('img');
  img.onload = () => {
    const W = img.naturalWidth, H = img.naturalHeight;
    cur = {
      id: suggestEntry.id,
      saved: false,
      sidecar: {
        schema: 'climbid-engine/topo@1',
        photo: { id: 'suggestion', width: W, height: H, role: 'reference' },
        lines: [],
        updated_at: '',
      },
    };
    cur.sidecar.lines = start;
    // Identify's guesses as they started, to tell which lines the climber changed.
    suggestStart = new Map(cur.sidecar.lines.map((l) => [l.climb_uuid, lineShape(l)]));
    sel = { line: -1, point: -1, mask: -1 };
    undoStack = []; redoStack = []; setDirty(false);
    img.width = W; img.height = H;
    const svg = $('overlay');
    svg.setAttribute('width', W); svg.setAttribute('height', H); svg.setAttribute('viewBox', `0 0 ${W} ${H}`);
    $('area-name').textContent = climbs.area_name ? `near ${climbs.area_name}` : '';
    fit(); render(); renderClimbs(); renderSide();
    showIssues([]);
    hint(cur.sidecar.lines.length
      ? 'These are the lines Identify drew. Drag points to fix them, or pick a climb to add one.'
      : noModule
        ? "Couldn't load Identify's lines (no signal?). Pick a climb on the right and tap up its line, or reload to try again."
        : 'Pick a climb on the right, then tap up its line from the start.');
  };
  img.src = URL.createObjectURL(suggestEntry.blob);
}

function askConsent() {
  if (!cur || !suggestEntry) return;
  if (!lines().some((l) => isDrawnLine(l) && !isUnnamed(l))) { hint('Draw and name at least one line first.'); return; }
  $('consent-review').hidden = !!suggestMe?.editor;
  $('consent-send').textContent = suggestMe?.editor ? 'Save' : 'Send for review';
  $('consent-tick').checked = false;
  $('licence-tick').checked = false;
  $('consent-send').disabled = true;
  $('consent').hidden = false;
}

function randomId() {
  const b = new Uint8Array(12);
  crypto.getRandomValues(b);
  return [...b].map((x) => 'abcdefghijklmnopqrstuvwxyz0123456789'[x % 36]).join('');
}

async function sendSuggestion() {
  $('consent').hidden = true;
  const e = suggestEntry, resp = e.resp;
  // The same id on every retry of this photo, so a resend changes nothing.
  if (!e.suggestId) { e.suggestId = randomId(); saveHistoryEntry(e); }
  const form = new FormData();
  form.append('consent', 'true');
  // The licence the climber ticked for the lines they drew (the server's LICENCE_VERSION).
  form.append('licence', LICENCE_VERSION);
  form.append('client_id', e.suggestId);
  form.append('captured_at_millis', String(e.at));
  form.append('request_id', resp.request_id);
  form.append('answer', resp.status);
  if (resp.area_uuid) form.append('area_uuid', resp.area_uuid);
  for (const k of ['lat', 'lng', 'accuracy_m', 'heading_deg']) if (e[k] != null) form.append(k, String(e[k]));
  form.append('lines', JSON.stringify(lines().filter((l) => isDrawnLine(l) && !isUnnamed(l))));
  // Only these become the lines that count; the rest stay Identify's guesses.
  form.append('edited', editedClimbs().join(','));
  // How the climber drew them (snapped onto another line, say); the server
  // keeps only claims for lines on the photo.
  const how = methodsHeader(cur.id, { lines: lines() })['x-line-methods'];
  if (how) form.append('methods', how);
  form.append('photo', e.blob, 'photo.jpg');
  $('save').disabled = true;
  hint('Sending…');
  let r, json = null;
  try {
    r = await fetch('/web/suggestions', { method: 'POST', body: form, credentials: 'same-origin' });
    json = await r.json().catch(() => null);
  } catch {
    $('save').disabled = false;
    hint('No signal. Your lines are still here; try again when you have a bar.');
    return;
  }
  $('save').disabled = false;
  if (r.ok) {
    setDirty(false);
    e.suggested = json.state;
    saveHistoryEntry(e);
    showIssues(json.issues || [], true);
    hint('');
    suggestDone(json.state === 'applied'
      ? 'Saved. Identify uses these lines now.'
      : 'Sent. A crag admin will review your lines; once approved, Identify uses them.');
    return;
  }
  hint('');
  if (json && json.issues) { showIssues(json.issues); return; }
  const msg = json && json.error ? (json.error.message || json.error) : `HTTP ${r.status}`;
  showIssues([{ level: 'error', at: '(send)', message: msg }]);
}

wire();
loadChecker();
if (SUGGEST) {
  // Both boxes: keeping the photo, and the licence for the lines.
  const ticked = () => $('consent-tick').checked && $('licence-tick').checked;
  $('consent-tick').onchange = () => { $('consent-send').disabled = !ticked(); };
  $('licence-tick').onchange = () => { $('consent-send').disabled = !ticked(); };
  $('consent-cancel').onclick = () => { $('consent').hidden = true; };
  $('consent-send').onclick = () => { if (ticked()) sendSuggestion(); };
  startSuggest();
} else {
  addHomeLink();
  // ?photo=<id> opens that photo (the Reports page links here). With
  // &climb=<uuid>&name=<name> (the coverage page's help-draw queue), that
  // climb is picked too, ready to draw.
  const params = new URLSearchParams(location.search);
  const want = params.get('photo');
  loadPhotos().then(async () => {
    const first = photos.find((p) => p.id === want) || firstListed();
    if (!first) return;
    await openPhoto(first.id);
    const climb = params.get('climb');
    if (climb && cur && cur.id === want) pickClimb(findListedClimb(climb) || { uuid: climb, name: params.get('name') || climb });
  });
  // Photos uploaded from Capture while the desk sat in another tab show up when
  // it's looked at again. The open photo and its edits are left alone.
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') loadPhotos();
  });
}
