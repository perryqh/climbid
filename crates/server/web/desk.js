// climbid-engine desk: pointer input and overlay drawing only.
// Reading, checking and writing sidecars is done by the Rust server (crates/server/src/desk.rs).
'use strict';

const $ = (id) => document.getElementById(id);
const SVG = 'http://www.w3.org/2000/svg';
const COLORS = ['#ff3b30', '#ffcc00', '#34c759', '#0a84ff', '#bf5af2', '#ff9f0a'];
const SNAP = 0.015;        // fraction of the image diagonal
const HIT_POINT_PX = 10;   // screen pixels
const HIT_SEGMENT_PX = 7;
const TAP_SLOP_PX = 10;    // a finger that moves less than this is a tap, more is a drag
const MARKER_KEYS = { b: 'bolt', a: 'anchor', l: 'belay', p: 'piton', c: 'crux' };
const MARKER_LETTER = { bolt: 'B', anchor: 'A', belay: 'L', piton: 'P', crux: '!' };

let photos = [];
let trash = [];             // deleted photos, newest first
// Faces (docs/faces.md): a key photo drawn by hand and its angles, whose lines
// the server carries from the key. As GET api/faces lists them.
let faces = [];
let cur = null;            // { id, sidecar, saved, version }
let origins = new Map();   // climb uuid -> where this photo's line came from (server's view, as saved)
// How each line was drawn, by photo id then climb uuid, sent with each save so
// the server records it (x-line-methods). In memory only: a line from a draft
// kept over a reload saves as drawn by hand.
const lineMethods = new Map();
let climbs = { tagged: [], areas: [], area_name: null };
let sel = { line: -1, point: -1, mask: -1 };
let maskMode = false;
// Rock pieces: the open photo split into pieces by the nightly model, each
// flagged rock or not. In piece mode a tap flips the piece under it, and the
// rock pieces become the photo's rock mask, outlined in this browser by the
// server's own Rust code (lines.js, issue 183) after every tap.
let pieces = null;         // { id, list: [{ rings, rock }], flags: [bool], rust, preview } or null
let pieceMode = false;
let dirty = false;
let undoStack = [], redoStack = [];
let view = { s: 1, tx: 0, ty: 0 };
let lastPointer = null;    // image px
let spaceDown = false;
let drag = null;           // { kind: 'point'|'mask'|'pan'|'pinch', ... }
const pointers = new Map();
// /suggest/: one photo, the climber's own, from the phone's identify history.
const SUGGEST = document.body.dataset.mode === 'suggest';
// The licence text in index.html, by version (LICENCE_VERSION in crates/store/src/suggestions.rs).
const LICENCE_VERSION = 'lines-v1';
let hitScale = 1;          // fingers need bigger targets than a mouse
let tool = null;           // 'hidden' or a marker kind: what the next tap does
let penDown = false;       // while a pen touches the screen, the palm resting on it is ignored
const FOLLOW_KEY = 'climbid-desk-follow';
// Follow rock: each new segment is routed along the crack or edge between the
// two taps, in the browser when it can (see prepareRock), else by the server.
// Off in suggest mode (no server route there).
let follow = !SUGGEST && localGet(FOLLOW_KEY) === '1';
let following = 0;         // trace requests in flight
const TRACE_TIMEOUT_MS = 8000;

function localGet(k) { try { return localStorage.getItem(k); } catch { return null; } }
function localSet(k, v) { try { localStorage.setItem(k, v); } catch { /* private mode */ } }
// The walk through a photo's climbs: after Done, the next climb with no line is
// offered, left to right; the next tap on the photo starts its line.
let next = null;           // { climb } or { unnamed: true } waiting for its first tap, or null
let walkSkipped = new Set(); // climbs skipped on this photo, so the walk doesn't offer them again
// Lines drawn before they're named (issue 82) carry a desk-only climb id. They
// stay on this device (drafts) and are never sent to the server until named.
const UNNAMED = 'unnamed:';
const isUnnamed = (l) => l.climb_uuid.startsWith(UNNAMED);
let order = null;          // the Name by order panel: { source, offset } while open

// ---------- server ----------

// On two bars a request can hang for minutes. Give up instead, so the desk can
// say so: status 0 means no answer, with `error` 'timeout' or 'network'.
const TIMEOUT_MS = 20000;
const SAVE_TIMEOUT_MS = 45000;

async function api(method, url, body, extra = {}, timeoutMs = TIMEOUT_MS) {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), timeoutMs);
  try {
    const res = await fetch(url, { method, body, signal: ctl.signal, headers: { ...(body ? { 'content-type': 'application/json' } : {}), ...extra } });
    const json = await res.json().catch(() => null);
    return { status: res.status, json };
  } catch {
    return { status: 0, json: null, error: ctl.signal.aborted ? 'timeout' : 'network' };
  } finally {
    clearTimeout(timer);
  }
}

/** Why a request failed, in words a climber at the crag can act on. */
function failText(r) {
  if (r.status === 0) {
    return r.error === 'timeout'
      ? "The server didn't answer in time (weak signal?)."
      : 'No connection to the server.';
  }
  if (r.status === 401) return "You're signed out. Sign in again in another tab, then try again.";
  const e = r.json?.error;
  const msg = typeof e === 'string' ? e : e?.message;
  if (r.status === 403) return msg || "You can't edit this photo.";
  return msg || `Server error (HTTP ${r.status}).`;
}

async function loadPhotos() {
  const [p, t, a, f] = await Promise.all([api('GET', 'api/photos'), api('GET', 'api/trash'), api('GET', 'api/areas'),
    SUGGEST ? Promise.resolve({ status: 0 }) : api('GET', 'api/faces')]);
  if (f.status === 200 && Array.isArray(f.json?.faces)) faces = f.json.faces;
  // A failed reload keeps the list already on screen rather than emptying it.
  if (p.status === 200 && Array.isArray(p.json)) photos = p.json;
  else if (p.status !== 200) hint(`Couldn't refresh the photo list: ${failText(p)}`);
  if (t.status === 200 && Array.isArray(t.json)) trash = t.json;
  if (a.status === 200 && Array.isArray(a.json)) areaChoices = a.json;
  $('desk-areas').replaceChildren(...areaChoices.map((x) => new Option(x.path, x.path)));
  renderPhotoList();
  if (!photos.length && !trash.length) hint('No photos in your crags yet. Add some from Capture, or ask a super admin for more crags.');
}

/** Areas a photo can be put in, [{uuid, name, path}]: only the editor's own crags. */
let areaChoices = [];

/** How the server found a photo's area, in words. */
const AREA_FROM = {
  tagged: 'tagged when taken', climbs: 'from its tagged climbs', lines: 'from the climbs drawn on it',
  gps: 'nearest to where it was taken', desk: 'set here',
};

/** What the desk calls a photo: the name given here, else its area, else its file. */
function photoName(p) { return p.name || (p.area ? p.area.name : p.rel); }
function currentRow() { return cur && photos.find((p) => p.id === cur.id); }

async function openPhoto(id) {
  if (saving) { hint('Wait for the save to finish, then open another photo.'); return; }
  // Unsaved changes stay on this device as a draft, so leaving the photo loses
  // nothing. Only if the draft couldn't be kept is there anything to discard.
  if (dirty && draftFailed && !confirm('Discard unsaved changes to this photo?')) return;
  const left = dirty && cur ? currentRow() : null;
  const a = await api('GET', `api/photos/${encodeURIComponent(id)}/annotation`);
  if (a.status !== 200) {
    const msg = `Couldn't open the photo: ${failText(a)}`;
    showIssues([{ level: 'error', at: '(load)', message: msg }]);
    saveStatus(msg, 'bad');
    return;
  }
  const c = await api('GET', `api/photos/${encodeURIComponent(id)}/climbs`);
  cur = { id, sidecar: a.json.sidecar, saved: a.json.saved, version: a.json.version || null };
  markSaved(a.json.sidecar, a.json.saved);
  const draft = readDraft(id);
  let restored = '';
  if (draft && draft.sidecar) {
    if (canon(draft.sidecar) === cur.base) {
      clearDraft(id);
    } else {
      cur.sidecar = draft.sidecar;
      // Save from the version the draft started from, so a save made since
      // (another device, someone else) is noticed instead of overwritten.
      const since = (draft.version || null) !== cur.version;
      cur.version = draft.version || null;
      restored = `Unsaved changes from ${clock(draft.at)} are back. Tap Save to keep them.`
        + (since ? ' This photo was saved again since then; Save will check.' : '');
    }
  }
  climbs = c.status === 200 && c.json ? c.json : { tagged: [], areas: [] };
  sel = { line: -1, point: -1, mask: -1 };
  lastErrors = new Map();
  undoStack = []; redoStack = []; maskMode = false; tool = null;
  if (pieces && pieces.rust) pieces.rust.free();
  pieces = null; pieceMode = false; renderPieces();
  loadPieces(id);
  next = null; walkSkipped = new Set(); order = null;
  setDirty(changed());
  saveStatus('');
  document.body.classList.remove('photos-open');
  const img = $('img');
  img.onload = () => {
    // The browser shows the photo upright (EXIF applied); its natural size must match the sidecar.
    const { width: W, height: H } = cur.sidecar.photo;
    if (img.naturalWidth !== W || img.naturalHeight !== H) {
      // Kept on the photo, so the checks before Save list it too.
      cur.photoIssue = { level: 'error', at: 'photo', message: `browser shows ${img.naturalWidth}x${img.naturalHeight}, sidecar says ${W}x${H}` };
      showIssues([cur.photoIssue]);
    }
    img.width = W; img.height = H;
    const svg = $('overlay');
    svg.setAttribute('width', W); svg.setAttribute('height', H); svg.setAttribute('viewBox', `0 0 ${W} ${H}`);
    fit(); render();
    prepareRock();
  };
  img.src = `api/photos/${encodeURIComponent(id)}/image`;
  renderPhotoProps();
  $('role-test').checked = cur.sidecar.photo.role === 'test';
  $('area-name').textContent = climbs.area_name ? `in ${climbs.area_name}` : '';
  showIssues(a.json.issues, a.json.saved);
  recheck();
  renderPhotoList(); renderClimbs(); renderSide();
  if (restored) hint(restored);
  else if (left) hint(`Your unsaved changes to ${photoName(left)} are kept on this device. Save all saves them.`);
  else hint('');
  loadOrigins();
  $('history-list').replaceChildren(); $('history-more').hidden = true;
  loadHistory();
}

/** Where each saved line on this photo came from. Not in suggest mode: the photo isn't saved yet. */
async function loadOrigins() {
  origins = new Map();
  if (SUGGEST || !cur) return;
  const id = cur.id;
  const r = await api('GET', `api/photos/${encodeURIComponent(id)}/origins`);
  if (!cur || cur.id !== id || r.status !== 200 || !Array.isArray(r.json)) return;
  origins = new Map(r.json.map((o) => [o.climb_uuid, o]));
  renderSide();
  render(); // guesses are drawn dotted
}

function day(at) {
  const d = new Date(at);
  return isNaN(d) ? '' : d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

/** A line's origin in words, e.g. "Redrawn from East face, Dec 4 · up to date". */
function originText(o) {
  const from = o.from_name || o.from_photo || 'another photo';
  const when = o.at ? `, ${day(o.at)}` : '';
  const who = o.by ? ` by ${o.by}` : '';
  const newest = o.newest_name ? `; newest is on ${o.newest_name}` : '';
  switch (o.status) {
    case 'newest':
      if (o.kind === 'confirmed') return `Newest line · guess confirmed${who}${when}`;
      return o.kind === 'suggested'
        ? `Newest line · fixed after Identify${who}${o.approved_by ? `, approved by ${o.approved_by}` : ''}${when}`
        : `Newest line · drawn here${who}${when}`;
    case 'in_sync': return `Redrawn from ${from}${when} · up to date`;
    case 'behind': return `Redrawn from ${from}${when} · an older line${newest}`;
    case 'own_line': return `Own line · couldn't be redrawn from ${from}${when}${newest}`;
    case 'older': return `Drawn here${who}${when} · older${newest}`;
    case 'guess':
      return o.kind === 'guess'
        ? `Guess from ${from}${o.by ? `, lined up by ${o.by}` : ''}${when}, not checked yet: move it, or tap Looks right`
        : `Identify's guess, not changed${when}${newest}`;
    case 'kept': return `Couldn't be redrawn from ${from}${when}; kept as this photo's only line (flagged)`;
    case 'set_aside': return `Set aside: couldn't be redrawn from ${from}${when}`;
    default: return `Drawn before origins were recorded${newest}`;
  }
}

/** A saved line nobody has checked yet (carried from another photo, or Identify's): drawn dotted. */
function isGuess(l) {
  const o = origins.get(l.climb_uuid);
  return !SUGGEST && !!o && o.status === 'guess' && lineState(l) === 'saved';
}

/** Guessed lines that are right as they are: they count from now on and follow onto the wall's other photos. */
async function confirmGuesses(uuids) {
  if (!cur || !uuids.length) return;
  const id = cur.id;
  const r = await api('POST', `api/photos/${encodeURIComponent(id)}/confirm`, JSON.stringify({ climbs: uuids }));
  if (!cur || cur.id !== id) return;
  if (r.status !== 200) {
    showIssues([{ level: 'error', at: '(confirm)', message: r.json?.error || failText(r) }]);
    return;
  }
  hint(uuids.length === 1 ? 'Guess confirmed.' : `${uuids.length} guesses confirmed.`);
  await loadOrigins();
}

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

// ---------- saving ----------
//
// Save sends the open photo. Unsaved changes on any photo are also kept on this
// device (localStorage) as a draft, so a reload, a dropped signal or opening
// another photo loses nothing; Save all sends every photo's draft.

let saving = false;
let lastErrors = new Map();  // climb uuid -> why the server refused its line, from the last save
let draftFailed = false;     // the browser wouldn't keep a draft (private mode, full)
const DRAFT = 'desk-draft:';
// Photo id -> where its last save got to: 'queued', 'saving', 'saved' or 'failed'.
// Shown beside the photo's name in the list and in the header.
const photoSave = new Map();
const SAVE_MARK = { queued: 'queued to save', saving: 'saving…', saved: '✓ saved', failed: 'not saved' };

function setPhotoSave(id, state) {
  photoSave.set(id, state);
  renderPhotoList();
  renderSaveMark();
}

/** The open photo's save state, beside its name in the header. */
function renderSaveMark() {
  const el = $('save-mark');
  const st = cur && !SUGGEST ? photoSave.get(cur.id) : null;
  // Saved but changed again since: the unsaved mark says so instead.
  const show = !!st && !(st === 'saved' && dirty);
  el.hidden = !show;
  el.className = show ? st : '';
  el.textContent = show ? SAVE_MARK[st] : '';
}

/** JSON with sorted keys, so the same lines compare equal however they were edited. */
function canon(v) {
  if (Array.isArray(v)) return `[${v.map(canon).join(',')}]`;
  if (v && typeof v === 'object') {
    return `{${Object.keys(v).sort().filter((k) => v[k] !== undefined).map((k) => `${JSON.stringify(k)}:${canon(v[k])}`).join(',')}}`;
  }
  return JSON.stringify(v);
}

/** Remembers `sidecar` as what the server has for the open photo. */
function markSaved(sidecar, saved) {
  cur.base = canon(sidecar);
  cur.savedLines = new Map(saved ? sidecar.lines.map((l) => [l.climb_uuid, canon(l)]) : []);
}

/** Whether the open photo differs from what the server has. */
function changed() { return !!cur && canon(cur.sidecar) !== cur.base; }

/**
 * A line's state: 'saved', 'unsaved', 'unfinished' (no points yet, so nothing to
 * save) or 'refused'. One point is a start only, which saves like any line.
 */
function lineState(l) {
  if (isUnnamed(l)) return 'unnamed';
  if (!l.points.length) return 'unfinished';
  if (lastErrors.has(l.climb_uuid)) return 'refused';
  return cur.savedLines && cur.savedLines.get(l.climb_uuid) === canon(l) ? 'saved' : 'unsaved';
}

/** Saved lines no longer on screen: deleting them is an unsaved change too. */
function removedLines() {
  if (!cur || !cur.savedLines) return 0;
  const here = new Set(lines().map((l) => l.climb_uuid));
  return [...cur.savedLines.keys()].filter((u) => !here.has(u)).length;
}

function readDraft(id) {
  try { return JSON.parse(localStorage.getItem(DRAFT + id) || 'null'); } catch { return null; }
}
function writeDraft(id, draft) {
  if (SUGGEST) return;
  try { localStorage.setItem(DRAFT + id, JSON.stringify(draft)); draftFailed = false; } catch { draftFailed = true; }
}
function clearDraft(id) { try { localStorage.removeItem(DRAFT + id); } catch { /* private mode */ } }
function hasDraft(id) { try { return localStorage.getItem(DRAFT + id) !== null; } catch { return false; } }

/** Photos in the list with unsaved changes: drafts on this device, and the open photo. */
function unsavedPhotos() {
  return photos.filter((p) => (cur && cur.id === p.id ? dirty : hasDraft(p.id)));
}

/** After any change to the open photo: update the unsaved marks and keep a draft. */
function touched() {
  if (!cur) return;
  const d = changed();
  if (!SUGGEST) {
    if (d) writeDraft(cur.id, { sidecar: cur.sidecar, version: cur.version, at: Date.now() });
    else clearDraft(cur.id);
  }
  setDirty(d);
}

function clock(ms) {
  const d = new Date(ms || Date.now());
  return d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
}

/** The save result, in the header where it can't be missed. kind: 'ok', 'bad', 'busy' or ''. */
function saveStatus(text, kind = '') {
  const s = $('save-status');
  s.textContent = text;
  s.className = kind;
  s.hidden = !text;
}

/**
 * What a save sends: lines with at least one point (one alone is a start only:
 * where the climb starts, drawn upward later), without repeated points (a
 * double tap on a phone puts two in one spot, which the server refuses). Lines
 * with no points yet stay on screen, unsaved, instead of blocking the rest.
 */
function toSave(sidecar) {
  const body = JSON.parse(JSON.stringify(sidecar));
  const held = [];
  body.lines = body.lines.filter((l) => {
    const same = (a, b) => a[0] === b[0] && a[1] === b[1];
    if (l.points.some((pt, i) => i > 0 && same(pt, l.points[i - 1]))) {
      const keep = l.points.map((pt, i) => i === 0 || !same(pt, l.points[i - 1]));
      const idx = keep.map((k, i) => (k ? i : -1)).filter((i) => i >= 0);
      l.points = idx.map((i) => l.points[i]);
      // Hidden ranges and markers name point indexes: renumber hidden ones, drop ranges that collapse.
      if (l.hidden) {
        const at = (k) => idx.filter((i) => i <= k).length - 1;
        l.hidden = l.hidden.map(([a, b]) => [at(a), at(b)]).filter(([a, b]) => a < b);
        if (!l.hidden.length) delete l.hidden;
      }
    }
    if (l.points.length >= 1 && !isUnnamed(l)) return true;
    held.push(l);
    return false;
  });
  return { body, held };
}

// ---- How lines were made ----
//
// The methods a person's drawing can have (the server's CLIENT_LINE_METHODS),
// least to most specific: a line keeps the most specific one it has earned.
// `named_by_order` and `manual_aligned` are for the desk tools that make them.
const METHOD_RANK = ['hand', 'snapped', 'traced', 'named_by_order', 'manual_aligned'];

/** Notes that photo `id`'s line for `climb` was made with `method`. */
function markMethod(id, climb, method) {
  if (!METHOD_RANK.includes(method)) return;
  if (!lineMethods.has(id)) lineMethods.set(id, new Map());
  const m = lineMethods.get(id), was = m.get(climb);
  if (!was || METHOD_RANK.indexOf(method) > METHOD_RANK.indexOf(was)) m.set(climb, method);
}

/**
 * The x-line-methods header for a save of `body` on photo `id`: only drawn
 * climbs being sent. A start only (one point) isn't a drawn line yet, so it
 * claims no method.
 */
function methodsHeader(id, body) {
  const m = lineMethods.get(id);
  if (!m) return {};
  const out = {};
  for (const l of body.lines) if (l.points.length >= 2 && m.has(l.climb_uuid)) out[l.climb_uuid] = m.get(l.climb_uuid);
  return Object.keys(out).length ? { 'x-line-methods': JSON.stringify(out) } : {};
}

/** Whether snap() moved the point, i.e. it landed on another line's point. */
function snapped(px, at) { return at[0] !== px[0] || at[1] !== px[1]; }

function putSidecar(id, body, version) {
  // Say which version these edits started from, so a save over someone else's newer one is refused.
  const base = version ? { 'if-match': `"${version}"` } : { 'if-none-match': '*' };
  return api('PUT', `api/photos/${encodeURIComponent(id)}/annotation`, JSON.stringify(body),
    { ...base, ...methodsHeader(id, body) }, SAVE_TIMEOUT_MS);
}

/** The server's refusal in words, naming the climb a line belongs to. */
function issueText(i, body) {
  const m = /^lines\[(\d+)\]/.exec(i.at || '');
  const l = m && body.lines[Number(m[1])];
  return l ? `${l.climb_name}: ${i.message}` : `${i.at}: ${i.message}`;
}

function setSaving(on) {
  saving = on;
  $('save').disabled = on;
  $('save-all').disabled = on;
  $('save').textContent = on ? 'Saving…' : 'Save';
}

function heldNote(held) {
  if (!held.length) return '';
  return ` Not saved yet: ${heldWhy(held)}.`;
}

/** Why lines were held back from a save, in words. */
function heldWhy(held) {
  const unnamed = held.filter(isUnnamed), short = held.filter((l) => !isUnnamed(l));
  const out = [];
  if (short.length) out.push(`${short.map((l) => l.climb_name).join(', ')} (no points yet; tap its start or delete it)`);
  if (unnamed.length) out.push(`${unnamed.length} unnamed line${unnamed.length === 1 ? '' : 's'} (name them with Name by order)`);
  return out.join('; ');
}

/**
 * The server's warning that two lines' starts run the other way round from
 * OpenBeta's left-to-right order (names swapped?), for the header: on a phone
 * the Check list is below the fold. A warning only; the save went through.
 */
function swappedNote(issues) {
  const sw = (issues || []).filter((i) => i.level === 'warning' && / look swapped: /.test(i.message));
  if (!sw.length) return '';
  const first = sw[0].message.split(': ')[0];
  return ` Check the names: ${first}${sw.length > 1 ? ` (and ${sw.length - 1} more under Check)` : ''}.`;
}

/** Saves the open photo. Gives 'saved', 'held' (saved but for unfinished lines) or 'failed'. */
async function save() {
  if (!cur) return 'failed';
  if (SUGGEST) { askConsent(); return 'failed'; }
  if (saving) return 'failed';
  const id = cur.id;
  const { body, held } = toSave(cur.sidecar);
  if (canon(body) === cur.base) {
    if (cur.saved) setPhotoSave(id, 'saved');
    saveStatus(held.length ? `Everything else is saved.${heldNote(held)}` : 'Already saved.', held.length ? 'bad' : 'ok');
    return held.length ? 'held' : 'saved';
  }
  const sent = canon(cur.sidecar);
  setSaving(true);
  saveStatus('Saving…', 'busy');
  setPhotoSave(id, 'saving');
  const r = await putSidecar(id, body, cur.version);
  setSaving(false);
  setPhotoSave(id, r.status === 200 && r.json?.saved ? 'saved' : 'failed');
  if (r.status === 409 && r.json?.stale) {
    showIssues(r.json.issues);
    saveStatus('Not saved: someone else saved this photo after you opened it.', 'bad');
    if (confirm('Someone else saved this photo after you opened it.\n\nReload it to see their lines? Your unsaved changes will be lost.\n\nCancel keeps your changes on screen so you can note them first.')) {
      clearDraft(id);
      setDirty(false);
      await openPhoto(id);
    }
    return 'failed';
  }
  if (r.status === 200 && r.json?.saved) {
    cur.saved = true; cur.version = r.json.version || null;
    markSaved(r.json.sidecar, true);
    // Edits made while the save was on its way stay on screen, unsaved.
    if (canon(cur.sidecar) === sent) {
      cur.sidecar = r.json.sidecar;
      // Unfinished lines stay on screen to be finished, still unsaved.
      cur.sidecar.lines.push(...held);
    }
    lastErrors = new Map();
    if (sel.line >= lines().length) sel = { line: -1, point: -1, mask: -1 };
    touched();
    const swapped = swappedNote(r.json.issues);
    saveStatus(`Saved at ${clock()}.${heldNote(held)}${swapped}`, held.length ? 'bad' : swapped ? 'warn' : 'ok');
    showIssues(r.json.issues, true);
    render(); renderSide();
    await loadPhotos();
    loadOrigins();
    loadHistory();
    if (findShown) showClimbLines(findShown);
    return held.length ? 'held' : 'saved';
  }
  const issues = r.json?.issues?.length ? r.json.issues : [{ level: 'error', at: '(save)', message: failText(r) }];
  showIssues(issues);
  lastErrors = new Map();
  for (const i of issues) {
    const m = i.level === 'error' && /^lines\[(\d+)\]/.exec(i.at || '');
    const l = m && body.lines[Number(m[1])];
    if (l && !lastErrors.has(l.climb_uuid)) lastErrors.set(l.climb_uuid, i.message);
  }
  const errs = issues.filter((i) => i.level === 'error');
  const why = r.status === 0 || !r.json?.issues?.length
    ? failText(r) + ' Your changes are kept on this device; tap Save to try again.'
    : errs.slice(0, 2).map((i) => issueText(i, body)).join('; ') + (errs.length > 2 ? ` (and ${errs.length - 2} more, listed under Check)` : '');
  saveStatus(`Not saved: ${why}`, 'bad');
  renderSide();
  return 'failed';
}

/** Saves every photo with unsaved changes: the open one, then each draft on this device. */
async function saveAll() {
  if (saving || SUGGEST) return;
  const done = [], failed = [];
  // Every photo to save shows as queued, then saving, then saved or not.
  const others = photos.filter((p) => (!cur || p.id !== cur.id) && hasDraft(p.id));
  for (const p of others) photoSave.set(p.id, 'queued');
  renderPhotoList();
  if (cur && dirty) {
    const name = photoName(currentRow() || { rel: cur.id });
    const out = await save();
    if (out !== 'failed') done.push(cur.id);
    if (out === 'held') failed.push(`${name} (${heldWhy(toSave(cur.sidecar).held)})`);
    if (out === 'failed') failed.push(`${name} (${$('save-status').textContent.replace(/^Not saved: /, '')})`);
  }
  if (others.length) setSaving(true);
  for (const [n, p] of others.entries()) {
    saveStatus(`Saving ${n + 1} of ${others.length}…`, 'busy');
    const d = readDraft(p.id);
    if (!d || !d.sidecar) { clearDraft(p.id); photoSave.delete(p.id); continue; }
    const { body, held } = toSave(d.sidecar);
    setPhotoSave(p.id, 'saving');
    const r = await putSidecar(p.id, body, d.version || null);
    setPhotoSave(p.id, r.status === 200 && r.json?.saved ? 'saved' : 'failed');
    if (r.status === 200 && r.json?.saved) {
      if (held.length) {
        const sc = r.json.sidecar;
        sc.lines.push(...held);
        writeDraft(p.id, { sidecar: sc, version: r.json.version || null, at: Date.now() });
        failed.push(`${photoName(p)} (${heldWhy(held)})`);
      } else {
        clearDraft(p.id);
      }
      done.push(p.id);
    } else if (r.status === 409) {
      failed.push(`${photoName(p)} (someone else saved it; open it to check)`);
    } else {
      const errs = (r.json?.issues || []).filter((i) => i.level === 'error');
      failed.push(`${photoName(p)} (${errs.length ? issueText(errs[0], body) : failText(r)})`);
    }
  }
  if (others.length) setSaving(false);
  await loadPhotos();
  setDirty(dirty);
  if (!failed.length) saveStatus(`Saved ${done.length} photo${done.length === 1 ? '' : 's'} at ${clock()}.`, 'ok');
  else saveStatus(`Saved ${done.length}. Not saved: ${failed.join('; ')}. Open each to fix it.`, 'bad');
}

/** Throws away the open photo's unsaved changes, after asking. */
function discardChanges() {
  if (!cur || !dirty) return;
  if (!confirm('Discard unsaved changes to this photo?\n\nIts lines go back to how they were last saved.')) return;
  clearDraft(cur.id);
  setDirty(false);
  openPhoto(cur.id);
}

// ---------- editing ----------

const lines = () => cur.sidecar.lines;
const W = () => cur.sidecar.photo.width;
const H = () => cur.sidecar.photo.height;

function edit(fn) {
  undoStack.push(JSON.stringify(cur.sidecar)); redoStack = [];
  if (undoStack.length > 200) undoStack.shift();
  fn(); touched(); render(); renderSide();
}

function undo(back = true) {
  const from = back ? undoStack : redoStack, to = back ? redoStack : undoStack;
  if (!cur || !from.length) return;
  to.push(JSON.stringify(cur.sidecar));
  cur.sidecar = JSON.parse(from.pop());
  if (sel.line >= lines().length) sel = { line: -1, point: -1, mask: -1 };
  touched(); render(); renderSide();
}

/** Shows whether the open photo has unsaved changes, and how many photos do. */
function setDirty(d) {
  const was = dirty;
  dirty = d;
  const el = $('dirty');
  el.hidden = !d;
  if (d && cur && !SUGGEST) {
    const n = lines().filter((l) => lineState(l) !== 'saved').length + removedLines();
    el.textContent = n ? `${n} unsaved` : 'unsaved';
    el.title = draftFailed
      ? 'Not saved. This browser would not keep a copy, so save before leaving the photo.'
      : 'Not saved yet. A copy is kept on this device until you save.';
  } else el.textContent = 'unsaved';
  $('discard').hidden = !d || SUGGEST;
  recheck();
  if (!SUGGEST) {
    const n = unsavedPhotos().length;
    const others = unsavedPhotos().some((p) => !cur || p.id !== cur.id);
    $('save-all').hidden = !others;
    $('save-all').textContent = `Save all (${n})`;
    if (was !== d) renderPhotoList();
    renderSaveMark();
  }
}

/** A climb in the open photo's lists (tagged, or a formation's), by uuid. */
function findListedClimb(uuid) {
  return [...climbs.tagged, ...climbs.areas.flatMap((g) => g.climbs)].find((c) => c.uuid === uuid) || null;
}

function pickClimb(c) {
  if (!cur) return;
  const i = lines().findIndex((l) => l.climb_uuid === c.uuid);
  maskMode = false;
  next = null;
  // With an unnamed line selected, picking a climb names that line.
  const picked = sel.line >= 0 ? lines()[sel.line] : null;
  if (picked && isUnnamed(picked) && !c.uuid.startsWith(UNNAMED)) {
    if (i >= 0) { hint(`${c.name} already has a line on this photo.`); return; }
    edit(() => { picked.climb_uuid = c.uuid; picked.climb_name = c.name; });
    hint(`Named it ${c.name}.`);
    return;
  }
  if (i >= 0) {
    sel = { line: i, point: -1, mask: -1 }; render(); renderSide();
    if (lines()[i].points.length === 1) hint(`${c.name} starts at its dot. Tap or click up from there, then Done (Enter).`);
    return;
  }
  edit(() => {
    lines().push({ climb_uuid: c.uuid, climb_name: c.name, points: [], start: 'ground', end: 'top' });
    sel = { line: lines().length - 1, point: -1, mask: -1 };
  });
  hint(`Tap or click up ${c.name} from its start, then Done (Enter).`);
}

function toNorm([x, y]) { return [round(x / W()), round(y / H())]; }
function toPx([u, v]) { return [u * W(), v * H()]; }
function round(v) { return Math.min(1, Math.max(0, Math.round(v * 1e5) / 1e5)); }

/** Snap an image-px point to another line's point within SNAP of the diagonal. */
function snap(px, skipLine) {
  const r = SNAP * Math.hypot(W(), H());
  let best = null, bestD = r;
  lines().forEach((l, li) => {
    if (li === skipLine) return;
    for (const p of l.points) {
      const q = toPx(p), d = Math.hypot(q[0] - px[0], q[1] - px[1]);
      if (d < bestD) { best = q; bestD = d; }
    }
  });
  return best || px;
}

// Hidden segments are stored as point-index ranges [a, b]; edit them as a set of segment indexes.
function hiddenSet(l) {
  const s = new Set();
  for (const [a, b] of l.hidden || []) for (let i = a; i < b; i++) s.add(i);
  return s;
}
function setHidden(l, s) {
  const idx = [...s].filter((i) => i >= 0 && i < l.points.length - 1).sort((a, b) => a - b);
  const out = [];
  for (const i of idx) {
    if (out.length && out[out.length - 1][1] === i) out[out.length - 1][1] = i + 1;
    else out.push([i, i + 1]);
  }
  if (out.length) l.hidden = out; else delete l.hidden;
}

function insertPoint(l, seg, p) {
  const h = hiddenSet(l), n = new Set();
  for (const i of h) { if (i < seg) n.add(i); else if (i === seg) { n.add(i); n.add(i + 1); } else n.add(i + 1); }
  l.points.splice(seg + 1, 0, p);
  setHidden(l, n);
}

function deletePoint(l, k) {
  const h = hiddenSet(l), n = new Set();
  for (const i of h) {
    if (i < k - 1) n.add(i);
    else if (i === k - 1) { if (k < l.points.length - 1 && h.has(k)) n.add(i); }
    else if (i > k) n.add(i - 1);
  }
  l.points.splice(k, 1);
  setHidden(l, n);
}

// ---------- view ----------

function fit() {
  if (!cur) return;
  const st = $('stage').getBoundingClientRect();
  const s = Math.min(st.width / W(), st.height / H()) * 0.96;
  view = { s, tx: (st.width - W() * s) / 2, ty: (st.height - H() * s) / 2 };
  applyView();
}

function applyView() {
  $('view').style.transform = `translate(${view.tx}px, ${view.ty}px) scale(${view.s})`;
  render();
}

function zoomAt(sx, sy, factor) {
  const s = Math.min(8, Math.max(0.02, view.s * factor));
  view.tx = sx - (sx - view.tx) * (s / view.s);
  view.ty = sy - (sy - view.ty) * (s / view.s);
  view.s = s; applyView();
}

function stagePoint(e) {
  const r = $('stage').getBoundingClientRect();
  return [e.clientX - r.left, e.clientY - r.top];
}
function imagePoint(e) {
  const [sx, sy] = stagePoint(e);
  return [(sx - view.tx) / view.s, (sy - view.ty) / view.s];
}

// ---------- hit testing (image px, tolerances in screen px) ----------

/** While a line is selected only its own points are hit, so clicking another
 *  line's point adds a point snapped onto it (a shared start or finish). */
function hitPoint(px) {
  const r = HIT_POINT_PX * hitScale / view.s;
  const order = sel.line >= 0 ? [sel.line] : [...lines().keys()];
  for (const li of order) {
    const pts = lines()[li].points;
    for (let k = pts.length - 1; k >= 0; k--) {
      const q = toPx(pts[k]);
      if (Math.hypot(q[0] - px[0], q[1] - px[1]) <= r) return { line: li, point: k };
    }
  }
  return null;
}

function hitMask(px) {
  const m = cur.sidecar.rock_mask || [], r = HIT_POINT_PX * hitScale / view.s;
  for (let k = 0; k < m.length; k++) {
    const q = toPx(m[k]);
    if (Math.hypot(q[0] - px[0], q[1] - px[1]) <= r) return k;
  }
  return -1;
}

function hitSegment(px, li) {
  if (li < 0) return -1;
  const pts = lines()[li].points.map(toPx), r = HIT_SEGMENT_PX * hitScale / view.s;
  for (let i = 0; i < pts.length - 1; i++) if (distToSegment(px, pts[i], pts[i + 1]) <= r) return i;
  return -1;
}

function distToSegment(p, a, b) {
  const dx = b[0] - a[0], dy = b[1] - a[1], len = dx * dx + dy * dy;
  const t = len ? Math.max(0, Math.min(1, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len)) : 0;
  return Math.hypot(p[0] - a[0] - t * dx, p[1] - a[1] - t * dy);
}

// ---------- pointer input ----------

// A mouse or pen acts on press, as before. A finger acts on release, so that a
// one-finger drag can pan and a second finger can start a pinch without first
// dropping a stray point.
function onDown(e) {
  if (!cur || e.target.closest('#tools')) return;
  if (e.pointerType === 'touch' && penDown) return;
  if (e.pointerType === 'pen') penDown = true;
  document.body.classList.remove('photos-open');
  $('stage').focus();
  $('stage').setPointerCapture(e.pointerId);
  hitScale = e.pointerType === 'touch' ? 2.2 : e.pointerType === 'pen' ? 1.5 : 1;
  pointers.set(e.pointerId, stagePoint(e));
  if (pointers.size === 2) { startPinch(); return; }
  if (pointers.size > 2) return;
  if (e.button === 1 || e.button === 2 || spaceDown) { drag = { kind: 'pan', last: stagePoint(e) }; return; }
  if (e.button !== 0) return;
  const px = imagePoint(e);
  const touch = e.pointerType === 'touch';

  if (pieceMode) {
    if (touch) drag = { kind: 'tap', at: stagePoint(e), px };
    else flipPiece(px);
    return;
  }
  if (maskMode) {
    const k = hitMask(px);
    if (k >= 0) { sel.mask = k; startDrag('mask', { k }, false, e); render(); return; }
  } else if (!tool && !next) {
    const hp = hitPoint(px);
    if (hp) {
      sel = { line: hp.line, point: hp.point, mask: -1 };
      startDrag('point', hp, false, e); renderSide(); render(); return;
    }
  }
  if (touch) { drag = { kind: 'tap', at: stagePoint(e), px }; return; }
  act(px, e.shiftKey, e);
}

/** What a click or tap on the photo does, away from an existing point. */
function act(px, shift, e) {
  if (pieceMode) { flipPiece(px); return; }
  if (maskMode) {
    edit(() => {
      cur.sidecar.rock_mask = cur.sidecar.rock_mask || [];
      cur.sidecar.rock_mask.push(toNorm(px));
      sel.mask = cur.sidecar.rock_mask.length - 1;
    });
    return;
  }
  if (tool) { useTool(px); return; }
  const seg = hitSegment(px, sel.line);
  if (seg >= 0) {
    const l = lines()[sel.line];
    if (shift) {
      edit(() => { const h = hiddenSet(l); h.has(seg) ? h.delete(seg) : h.add(seg); setHidden(l, h); });
    } else {
      edit(() => { insertPoint(l, seg, toNorm(px)); sel.point = seg + 1; });
      // A mouse or pen can keep dragging the new point; a finger has already lifted.
      if (e) startDrag('point', { line: sel.line, point: seg + 1 }, true, e);
    }
    return;
  }
  if (sel.line < 0) {
    if (next) { startNext(px); return; }
    hint('Pick a climb in the list first.');
    return;
  }
  const l = lines()[sel.line], at = snap(px, sel.line), pt = toNorm(at), last = l.points[l.points.length - 1];
  // A double tap snaps to the same spot; the server refuses a line that repeats a point.
  if (last && last[0] === pt[0] && last[1] === pt[1]) return;
  edit(() => {
    l.points.push(pt);
    sel.point = l.points.length - 1;
  });
  if (snapped(px, at)) markMethod(cur.id, l.climb_uuid, 'snapped');
  if (follow && last) followSegment(sel.line, last, pt);
}

function setFollow(on) {
  follow = !!on && !SUGGEST;
  localSet(FOLLOW_KEY, follow ? '1' : '0');
  hint(follow ? 'Follow rock is on: each new segment follows the crack or edge between your taps.' : '');
  renderTools();
  prepareRock();
}

// Follow rock in the browser (issue 165): a worker builds the photo's crack and
// edge map from its pixels and traces each segment with the same Rust code the
// server runs (trace-worker.js with lines.wasm, beside the desk page), so a segment bends as soon
// as it is drawn instead of after a trip to the server. The server's trace route
// stays the fallback: no workers or WebAssembly, a module that won't load, or a
// phone too slow to build the map in time all send segments there instead.
const WORK_SIZE = 1600;    // the long side the server traces at (extract::photo::WORK_SIZE)
const rock = { worker: null, broken: false, key: '', built: null, calls: new Map(), seq: 0 };

/** Gives up on tracing here for this visit: every segment goes to the server. */
function rockBroken() {
  rock.broken = true;
  if (rock.worker) rock.worker.terminate();
  rock.worker = null; rock.key = ''; rock.built = null;
  for (const c of rock.calls.values()) { clearTimeout(c.timer); c.reject(new Error('the trace worker stopped')); }
  rock.calls.clear();
}

/** Sends one message to the trace worker (started on first use); resolves with its answer. */
function rockCall(msg, transfer = []) {
  if (rock.broken) return Promise.reject(new Error('no trace worker'));
  if (!rock.worker) {
    try {
      rock.worker = new Worker('trace-worker.js');
    } catch (e) {
      rockBroken();
      return Promise.reject(e);
    }
    rock.worker.onmessage = (e) => {
      const c = rock.calls.get(e.data.id);
      if (!c) return;
      rock.calls.delete(e.data.id); clearTimeout(c.timer);
      if (e.data.ok) c.resolve(e.data); else c.reject(new Error(e.data.error));
    };
    rock.worker.onerror = (e) => { e.preventDefault(); rockBroken(); };
  }
  const id = ++rock.seq;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { rock.calls.delete(id); reject(new Error('timed out')); }, TRACE_TIMEOUT_MS);
    rock.calls.set(id, { resolve, reject, timer });
    rock.worker.postMessage({ ...msg, id }, transfer);
  });
}

/**
 * Starts building the shown photo's edge map in the worker, once per photo, while
 * Follow is on. Returns a promise of whether the map is ready, or null when
 * segments must go to the server. A failed build (or one slower than the server
 * would be) sends every segment to the server from then on.
 */
function prepareRock() {
  if (!follow || SUGGEST || !cur || rock.broken) return null;
  if (typeof Worker === 'undefined' || typeof WebAssembly === 'undefined') { rock.broken = true; return null; }
  const img = $('img');
  if (!img.complete || !img.naturalWidth) return null;
  const key = `${cur.id}|${img.naturalWidth}x${img.naturalHeight}`;
  if (rock.key === key && rock.built) return rock.built;
  rock.key = key;
  rock.built = (async () => {
    const s = Math.min(1, WORK_SIZE / Math.max(img.naturalWidth, img.naturalHeight));
    const w = Math.max(1, Math.round(img.naturalWidth * s)), h = Math.max(1, Math.round(img.naturalHeight * s));
    const canvas = document.createElement('canvas');
    canvas.width = w; canvas.height = h;
    const g = canvas.getContext('2d', { willReadFrequently: true });
    g.imageSmoothingQuality = 'high';
    g.drawImage(img, 0, 0, w, h);
    const pixels = g.getImageData(0, 0, w, h).data.buffer;
    await rockCall({ op: 'build', key, width: w, height: h, pixels }, [pixels]);
    return true;
  })().catch(() => {
    if (rock.key === key) rockBroken();
    return false;
  });
  return rock.built;
}

/** The segment traced in the browser, `{ points, followed }` as the server sends it, or null. */
async function rockTrace(from, to) {
  const built = prepareRock();
  if (!built) return null;
  const key = rock.key;
  if (!(await built) || rock.key !== key) return null;
  try {
    return await rockCall({ op: 'trace', key, from, to });
  } catch {
    return null;
  }
}

/**
 * Routes the segment from `from` to `to` on line `li` along the rock (in the
 * browser when it can, else on the server), and puts the bends in as their own undo step, so one undo makes the
 * segment straight again. A reply that arrives after the line changed under it
 * (undo, another photo, the segment moved) is dropped.
 */
async function followSegment(li, from, to) {
  const id = cur.id, l = lines()[li];
  following++; renderTools();
  const here = await rockTrace(from, to);
  const r = here ? { status: 200, json: here }
    : await api('POST', `api/photos/${encodeURIComponent(id)}/trace`, JSON.stringify({ from, to }), {}, TRACE_TIMEOUT_MS);
  following--; renderTools();
  if (!cur || cur.id !== id || lines()[li] !== l) return;
  const same = (a, b) => a && b && a[0] === b[0] && a[1] === b[1];
  const k = l.points.findIndex((p, i) => i > 0 && same(l.points[i - 1], from) && same(p, to));
  if (k < 0) return;
  if (r.status !== 200 || !Array.isArray(r.json?.points)) {
    hint(`Couldn't follow the rock, so that segment is straight. ${failText(r)}`);
    return;
  }
  if (!r.json.followed) return;
  const inner = r.json.points.slice(1, -1)
    .filter((p) => Array.isArray(p) && p.length === 2 && p.every((v) => Number.isFinite(v) && v >= 0 && v <= 1));
  if (!inner.length) return;
  edit(() => {
    inner.forEach((p, i) => insertPoint(l, k - 1 + i, [round(p[0]), round(p[1])]));
    if (sel.line === li && sel.point >= k) sel.point += inner.length;
  });
  markMethod(id, l.climb_uuid, 'traced');
  hint('Followed the rock. Undo (Ctrl+Z) makes that segment straight.');
}

function setTool(t) {
  tool = t;
  hint(t === 'hidden' ? 'Tap a segment to mark it hidden (dashed) or visible.'
    : t ? `Tap where the ${t} is.` : '');
  render();
}

function useTool(px) {
  if (sel.line < 0) { setTool(null); return; }
  const l = lines()[sel.line];
  if (tool === 'hidden') {
    const seg = hitSegment(px, sel.line);
    if (seg < 0) { hint('That is not on the line. Tap a segment of it.'); return; }
    edit(() => { const h = hiddenSet(l); h.has(seg) ? h.delete(seg) : h.add(seg); setHidden(l, h); });
  } else {
    const kind = tool;
    edit(() => { (l.markers = l.markers || []).push({ kind, at: toNorm(snap(px, -1)) }); });
  }
  setTool(null);
}

function finishLine() {
  const done = sel.line >= 0 && !maskMode ? lines()[sel.line] : null;
  sel = { line: -1, point: -1, mask: -1 }; maskMode = false; tool = null;
  // Done on a drawn line walks on to the next climb with no line. Done (or Esc)
  // with nothing being drawn ends the walk.
  if (done && done.points.length >= 2 && isUnnamed(done)) offerUnnamed();
  else if (done && done.points.length >= 2) offerNext(done.climb_uuid);
  else { next = null; hint(''); }
  render(); renderSide();
}

// ---------- walking the climbs ----------

/**
 * Where a climb sits left to right: OpenBeta's left_right_index, unknown last.
 * The same rule as the server's (topo's sort_left_to_right, issue 181), which
 * already sends every list in this order; this only keeps the walk right when
 * lists are joined.
 */
function lrKey(c) {
  const i = c.left_right_index;
  // OpenBeta writes 999999 when it doesn't know the order.
  return Number.isInteger(i) && i >= 0 && i < 999999 ? i : Infinity;
}

function byLeftToRight(list) {
  return list.map((c, k) => [c, k])
    .sort(([a, i], [b, j]) => (lrKey(a) - lrKey(b)) || (i - j))
    .map(([c]) => c);
}

/**
 * The photo's climbs in the order the walk visits them: the climbs tagged on
 * it, then the rest of its own formations (the photo's area and any formation
 * already in use), each left to right. Nearby formations aren't walked.
 */
function walkOrder() {
  const out = [], seen = new Set();
  const add = (c) => { if (!seen.has(c.uuid)) { seen.add(c.uuid); out.push(c); } };
  byLeftToRight(climbs.tagged || []).forEach(add);
  for (const g of climbs.areas || []) if (g.reason !== 'nearby') byLeftToRight(g.climbs).forEach(add);
  return out;
}

/** The next climb after `after` (a climb uuid) with no drawn line and not skipped, wrapping round. */
function nextClimb(after) {
  const order = walkOrder();
  const drawn = new Set(lines().filter((l) => l.points.length >= 2).map((l) => l.climb_uuid));
  const from = order.findIndex((c) => c.uuid === after) + 1;
  for (let k = 0; k < order.length; k++) {
    const c = order[(from + k) % order.length];
    if (!drawn.has(c.uuid) && !walkSkipped.has(c.uuid)) return c;
  }
  return null;
}

/** Offers the next undrawn climb after `after`, or says the walk is over. */
function offerNext(after) {
  const c = nextClimb(after);
  next = c ? { climb: c } : null;
  if (c) hint(`Next: ${c.name}. Tap its start, or Skip (N).`);
  else if (walkOrder().length) {
    const n = walkSkipped.size;
    hint(n ? `No more climbs without a line here (${n} skipped).` : 'Every climb on this photo has a line.');
  } else hint('');
  render();
}

/** Skips the offered climb for the one after it; with none offered, starts the walk. */
function skipNext() {
  if (!cur) return;
  if (next && next.unnamed) return;
  if (next) { walkSkipped.add(next.climb.uuid); offerNext(next.climb.uuid); return; }
  sel = { line: -1, point: -1, mask: -1 }; maskMode = false; tool = null;
  walkSkipped = new Set();
  offerNext(null);
  renderSide();
}

function stopWalk() {
  next = null; hint(''); render();
}

/** Offers a new unnamed line: the next tap starts it. */
function offerUnnamed() {
  if (!cur) return;
  sel = { line: -1, point: -1, mask: -1 }; maskMode = false; tool = null;
  next = { unnamed: true };
  hint('Tap the start of the next line, then up it and Done. Name them all with Name by order.');
  render(); renderSide();
}

/** The next free unnamed id and name on this photo. */
function newUnnamed() {
  let n = 1;
  for (const l of lines()) {
    const k = isUnnamed(l) ? Number(l.climb_uuid.slice(UNNAMED.length)) : 0;
    if (k >= n) n = k + 1;
  }
  return { uuid: `${UNNAMED}${n}`, name: `Unnamed ${n}` };
}

/** The first tap with a climb offered starts its line there. */
function startNext(px) {
  const c = next.unnamed ? newUnnamed() : next.climb;
  next = null;
  edit(() => {
    let i = lines().findIndex((l) => l.climb_uuid === c.uuid);
    if (i < 0) {
      lines().push({ climb_uuid: c.uuid, climb_name: c.name, points: [], start: 'ground', end: 'top' });
      i = lines().length - 1;
    }
    const l = lines()[i];
    const at = snap(px, i);
    l.points.push(toNorm(at));
    sel = { line: i, point: l.points.length - 1, mask: -1 };
    if (snapped(px, at)) markMethod(cur.id, c.uuid, 'snapped');
  });
  hint(`Tap up ${c.name}, then Done (Enter).`);
}

/** The bar over the photo naming the climb the walk offers. */
function renderNext() {
  const bar = $('next-bar');
  bar.hidden = !next || maskMode || sel.line >= 0;
  const n = cur ? unnamedLines().length : 0;
  $('next-order').hidden = !n;
  $('next-order').textContent = `Name by order (${n})`;
  $('next-skip').hidden = !!next?.unnamed;
  if (bar.hidden) return;
  $('next-name').textContent = next.unnamed ? 'a new line, named later' : next.climb.name;
  $('next-grade').textContent = next.unnamed ? '' : (next.climb.grade || '');
}

// ---------- naming lines by order ----------

/** Unnamed lines with a start, left to right by where they start. */
function unnamedLines() {
  return lines().map((l, i) => [l, i])
    .filter(([l]) => isUnnamed(l) && l.points.length)
    .sort(([a, i], [b, j]) => (a.points[0][0] - b.points[0][0]) || (i - j))
    .map(([, i]) => i);
}

/** Where names can come from: the tagged climbs, then each formation, as listed. */
function orderSources() {
  const out = [];
  if (climbs.tagged?.length) out.push({ key: 'tagged', label: 'Tagged on this photo', climbs: climbs.tagged });
  for (const g of climbs.areas || []) out.push({ key: g.uuid, label: g.name, climbs: g.climbs });
  return out;
}

/** A source's climbs that have no line here yet, left to right. */
function candidates(src) {
  const used = new Set(lines().filter((l) => !isUnnamed(l)).map((l) => l.climb_uuid));
  return src ? byLeftToRight(src.climbs).filter((c) => !used.has(c.uuid)) : [];
}

/** The pairing on show: [line index, climb or null] for each unnamed line, left to right. */
function orderPairs() {
  if (!order) return [];
  const src = orderSources().find((x) => x.key === order.source);
  const cs = candidates(src);
  return unnamedLines().map((li, k) => [li, cs[k + order.offset] || null]);
}

function openOrder() {
  if (!cur) return;
  const n = unnamedLines().length;
  if (!n) { hint('Draw some lines first: New unnamed line (U), then tap up each one.'); return; }
  const srcs = orderSources();
  if (!srcs.length) { hint('No climbs listed for this photo to name the lines from.'); return; }
  // The first source with a climb for every line, else the one with the most.
  const best = srcs.find((x) => candidates(x).length >= n)
    || srcs.reduce((a, b) => (candidates(b).length > candidates(a).length ? b : a));
  order = { source: best.key, offset: 0 };
  next = null;
  sel = { line: -1, point: -1, mask: -1 }; maskMode = false; tool = null;
  $('order-source').replaceChildren(...srcs.map((x) => new Option(`${x.label} (${candidates(x).length})`, x.key)));
  $('order-source').value = order.source;
  renderOrder(); render(); renderSide();
  $('order').scrollIntoView({ block: 'nearest' });
}

function closeOrder() { order = null; renderOrder(); render(); }

/** Shifts every pairing by one climb, left (-1) or right (+1). */
function shiftOrder(d) {
  if (!order) return;
  const n = unnamedLines().length;
  const m = candidates(orderSources().find((x) => x.key === order.source)).length;
  order.offset = Math.max(-(n - 1), Math.min(Math.max(m - 1, 0), order.offset + d));
  renderOrder(); render();
}

function applyOrder() {
  const pairs = orderPairs().filter(([, c]) => c);
  if (!pairs.length) { hint('No climb is paired with a line. Shift or pick another formation.'); return; }
  edit(() => {
    for (const [li, c] of pairs) { lines()[li].climb_uuid = c.uuid; lines()[li].climb_name = c.name; }
  });
  // The server records these as named by order, not picked by hand.
  for (const [, c] of pairs) markMethod(cur.id, c.uuid, 'named_by_order');
  const left = unnamedLines().length;
  order = null;
  renderOrder(); render();
  hint(`Named ${pairs.length} line${pairs.length === 1 ? '' : 's'}.${left ? ` ${left} still unnamed.` : ''} Save to keep them.`);
}

/** 0 -> "1st", 1 -> "2nd", 10 -> "11th", 21 -> "22nd". */
function ORDINAL(k) {
  const n = k + 1, t = n % 100;
  return n + (t >= 11 && t <= 13 ? 'th' : ({ 1: 'st', 2: 'nd', 3: 'rd' }[n % 10] || 'th'));
}

function renderOrder() {
  const box = $('order');
  box.hidden = !order;
  if (!order) return;
  const pairs = orderPairs();
  const m = candidates(orderSources().find((x) => x.key === order.source)).length;
  $('order-pairs').replaceChildren(...pairs.map(([li, c], k) => {
    const item = document.createElement('li');
    const sw = document.createElement('span');
    sw.className = 'swatch'; sw.style.background = COLORS[li % COLORS.length];
    const where = document.createElement('span');
    where.textContent = `${ORDINAL(k)} from left (line ${li + 1}) → `;
    const name = document.createElement('strong');
    name.textContent = c ? c.name : 'stays unnamed';
    if (!c) name.className = 'muted';
    const grade = document.createElement('small');
    grade.textContent = c?.grade ? ` ${c.grade}` : '';
    item.append(sw, where, name, grade);
    return item;
  }));
  const named = pairs.filter(([, c]) => c).length;
  $('order-apply').textContent = `Name ${named} line${named === 1 ? '' : 's'}`;
  $('order-apply').disabled = !named;
  $('order-left').disabled = order.offset <= -(pairs.length - 1);
  $('order-right').disabled = order.offset >= m - 1;
}

function deleteSelected() {
  if (maskMode && sel.mask >= 0) {
    edit(() => { cur.sidecar.rock_mask.splice(sel.mask, 1); if (!cur.sidecar.rock_mask.length) delete cur.sidecar.rock_mask; sel.mask = -1; });
  } else if (sel.line >= 0 && sel.point >= 0) {
    edit(() => { const l = lines()[sel.line]; deletePoint(l, sel.point); sel.point = Math.min(sel.point, l.points.length - 1); });
  }
}

function startDrag(kind, target, alreadySnapshotted, e) {
  drag = { kind, ...target, snap: alreadySnapshotted ? null : JSON.stringify(cur.sidecar), moved: false,
    at: stagePoint(e), touch: e.pointerType === 'touch' };
}

function onMove(e) {
  if (!cur) return;
  lastPointer = imagePoint(e);
  if (pointers.has(e.pointerId)) pointers.set(e.pointerId, stagePoint(e));
  if (!drag || !pointers.has(e.pointerId)) return;
  if (drag.kind === 'pinch') { movePinch(); return; }
  const p = stagePoint(e);
  if (drag.kind === 'tap') {
    if (Math.hypot(p[0] - drag.at[0], p[1] - drag.at[1]) > TAP_SLOP_PX) drag = { kind: 'pan', last: drag.at };
    else return;
  }
  if (drag.kind === 'pan') {
    view.tx += p[0] - drag.last[0]; view.ty += p[1] - drag.last[1]; drag.last = p; applyView(); return;
  }
  // A finger wobbles: don't nudge a point it only meant to select.
  if (!drag.moved && drag.touch && Math.hypot(p[0] - drag.at[0], p[1] - drag.at[1]) <= TAP_SLOP_PX) return;
  if (!drag.moved && drag.snap) { undoStack.push(drag.snap); redoStack = []; }
  drag.moved = true;
  if (drag.kind === 'point') {
    const l = lines()[drag.line], at = snap(lastPointer, drag.line);
    l.points[drag.point] = toNorm(at);
    if (snapped(lastPointer, at)) markMethod(cur.id, l.climb_uuid, 'snapped');
  }
  if (drag.kind === 'mask') cur.sidecar.rock_mask[drag.k] = toNorm(lastPointer);
  render();
}

function onUp(e) {
  if (e.pointerType === 'pen') penDown = false;
  if (!pointers.delete(e.pointerId)) return;
  if (drag && drag.kind === 'pinch') { if (pointers.size < 2) drag = null; return; }
  if (pointers.size > 0) return;
  const done = drag;
  drag = null;
  if (!done) return;
  if (done.kind === 'tap' && e.type === 'pointerup') act(done.px, false, null);
  else if (done.moved) { touched(); renderSide(); }
}

function startPinch() {
  const [a, b] = [...pointers.values()];
  drag = { kind: 'pinch', dist: Math.hypot(a[0] - b[0], a[1] - b[1]), mid: [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2] };
}
function movePinch() {
  const [a, b] = [...pointers.values()];
  if (!b) return;
  const dist = Math.hypot(a[0] - b[0], a[1] - b[1]), mid = [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2];
  view.tx += mid[0] - drag.mid[0]; view.ty += mid[1] - drag.mid[1];
  zoomAt(mid[0], mid[1], dist / drag.dist);
  drag.dist = dist; drag.mid = mid;
}

function onKey(e) {
  if (!cur || e.target.matches('input, select, textarea')) return;
  // The carry dialog has the keyboard while it's open: Escape closes it, nothing reaches the stage.
  if (carry) { if (e.key === 'Escape') closeCarry(); return; }
  const k = e.key.toLowerCase(), mod = e.ctrlKey || e.metaKey;
  if (mod && k === 's') { e.preventDefault(); save(); return; }
  if (mod && k === 'z') { e.preventDefault(); undo(!e.shiftKey); return; }
  if (mod) return;
  if (k === ' ') { spaceDown = true; $('stage').classList.add('panning'); e.preventDefault(); return; }
  if (pieceMode && (k === 'enter' || k === 'escape')) { leavePieces(); return; }
  if (k === 'enter' || k === 'escape') { finishLine(); return; }
  if (k === 'f') { fit(); return; }
  if (k === 'm') { toggleMask(); return; }
  if (k === 'r' && !SUGGEST) { setFollow(!follow); return; }
  if (k === 'n') { skipNext(); return; }
  if (k === 'u') { offerUnnamed(); return; }
  if (k === 'o') { openOrder(); return; }
  if (k === 'delete' || k === 'backspace') {
    e.preventDefault();
    deleteSelected();
    return;
  }
  if (MARKER_KEYS[k] && sel.line >= 0 && lastPointer) {
    edit(() => {
      const l = lines()[sel.line];
      (l.markers = l.markers || []).push({ kind: MARKER_KEYS[k], at: toNorm(snap(lastPointer, -1)) });
    });
  }
}

function toggleMask() {
  if (pieceMode) leavePieces();
  maskMode = !maskMode; tool = null;
  if (maskMode) { sel = { line: -1, point: -1, mask: -1 }; next = null; }
  hint(maskMode ? 'Tap or click around the rock. Drag to adjust, Delete removes, M when done.' : '');
  render(); renderSide();
}

// ---------- rock pieces ----------

/**
 * Loads the open photo's pieces and the route-line module that picks and
 * outlines them. Piece mode is offered only once both are here: the module
 * comes from this server too, so without it there is no signal for the pieces
 * either.
 */
async function loadPieces(id) {
  if (SUGGEST || typeof climbidLines === 'undefined') return;
  const r = await api('GET', `api/photos/${encodeURIComponent(id)}/pieces`);
  if (!cur || cur.id !== id || r.status !== 200 || !Array.isArray(r.json?.pieces) || !r.json.pieces.length) return;
  const list = r.json.pieces;
  let rust;
  try {
    rust = await climbidLines.rockPieces(r.json.width, r.json.height, list);
  } catch (_) {
    return;
  }
  if (!cur || cur.id !== id) { rust.free(); return; }
  if (pieces && pieces.rust) pieces.rust.free();
  pieces = { id, list, flags: list.map((p) => !!p.rock), rust, preview: null };
  renderPieces();
}

/** The mask the current flags make, drawn while picking and set by Use. */
function previewPieces() {
  pieces.preview = pieces.rust.mask(pieces.flags);
}

function enterPieces() {
  if (!pieces || !cur || pieces.id !== cur.id) return;
  maskMode = false; tool = null; next = null;
  sel = { line: -1, point: -1, mask: -1 };
  pieceMode = true;
  previewPieces();
  hint('Tap a piece to switch it between rock (green) and not rock. The dashed outline is the mask it makes. Then Use as rock mask.');
  render(); renderSide(); renderPieces();
}

function leavePieces() {
  pieceMode = false;
  hint('');
  render(); renderPieces();
}

/** Flips the smallest piece under image point `px`. */
function flipPiece(px) {
  if (!pieces) return;
  const best = pieces.rust.at(px[0] / W(), px[1] / H());
  if (best < 0) return;
  pieces.flags[best] = !pieces.flags[best];
  previewPieces();
  render(); renderPieces();
}

function usePieces() {
  if (!pieces || !cur) return;
  previewPieces();
  const m = pieces.preview;
  if (!m) {
    hint("Couldn't make the mask: pick at least one rock piece big enough to outline.");
    return;
  }
  edit(() => { cur.sidecar.rock_mask = m.rock_mask; sel.mask = -1; });
  leavePieces();
  hint(m.kept < 0.95
    ? `Rock mask set from the biggest group of rock pieces (${Math.round(m.kept * 100)}% of what you picked). Trace the rest by hand if it matters.`
    : 'Rock mask set from the rock pieces. Save to keep it.');
}

function renderPieces() {
  const has = !!pieces && !!cur && pieces.id === cur.id;
  $('pieces-mode').hidden = !has || SUGGEST;
  $('pieces-mode').classList.toggle('on', pieceMode);
  $('pieces-bar').hidden = !pieceMode;
  if (has) {
    const n = pieces.flags.filter(Boolean).length;
    $('pieces-count').textContent = `${n} of ${pieces.list.length} pieces are rock`;
  }
}

function drawPieces(svg, u) {
  pieces.list.forEach((p, i) => {
    const d = p.rings.map((r) => 'M' + r.map((q) => `${q[0] * W()},${q[1] * H()}`).join('L') + 'Z').join('');
    const rock = pieces.flags[i];
    el('path', { d, 'fill-rule': 'evenodd', 'data-piece': i, 'data-rock': rock ? '1' : '0',
      fill: rock ? 'rgba(52,199,89,.35)' : 'rgba(0,0,0,.45)',
      stroke: rock ? '#34c759' : 'rgba(255,255,255,.55)', 'stroke-width': 1.2 * u }, svg);
  });
  // The mask Use would set, so each tap shows what it does to the outline.
  const m = pieces.preview;
  if (m) {
    el('polygon', { points: m.rock_mask.map(toPx).map((p) => p.join(',')).join(' '), class: 'pieces-preview',
      fill: 'none', stroke: '#fff', 'stroke-width': 2 * u, 'stroke-dasharray': `${6 * u} ${4 * u}` }, svg);
  }
}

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
  $('face-replace-label').hidden = !lines().some((l) => l.points.length >= 2);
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
    count.textContent = `${l.points.length === 1 ? 'start only' : `${l.points.length} pts`}${l.markers?.length ? `, ${l.markers.length} markers` : ''}`;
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
    renderCheck(l);
  }
  renderClimbs();
}

// ---- Checked at the crag ----
//
// A line confirmed standing at the base of the climb, as against one drawn from
// memory or carried by the matcher. Recorded by the server against the line as
// saved, so a line changed since shows its check as out of date.

/** Today on this phone, YYYY-MM-DD: the day the climber stands at the base. */
function localDay(d = new Date()) {
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

function checkText(c) {
  if (!c) return 'Not checked at the crag.';
  const who = c.by ? ` by ${c.by}` : '';
  return c.current
    ? `Checked at the crag ${c.checked_on}${who}.`
    : `Checked at the crag ${c.checked_on}${who}, but the line has changed since.`;
}

function renderCheck(l) {
  const o = origins.get(l.climb_uuid), c = o && o.check;
  const saved = lineState(l) === 'saved';
  $('check-state').textContent = saved ? checkText(c) : 'Save this line before marking it checked.';
  $('check-line').disabled = !saved || !!(c && c.current && c.checked_on === localDay());
  $('uncheck-line').hidden = !c;
}

async function setCheck(l, on) {
  const id = cur.id;
  const uri = `api/photos/${encodeURIComponent(id)}/checks/${encodeURIComponent(l.climb_uuid)}`;
  const r = on
    ? await api('PUT', uri, JSON.stringify({ checked_on: localDay() }))
    : await api('DELETE', uri);
  if (!cur || cur.id !== id) return;
  if (r.status !== 200 && r.status !== 204 && !(r.status === 404 && !on)) {
    $('check-state').textContent = `Not checked: ${failText(r)}`;
    return;
  }
  const o = origins.get(l.climb_uuid);
  if (o) {
    if (on) o.check = r.json; else delete o.check;
  }
  await loadOrigins();
  if (cur && cur.id === id && sel.line >= 0) renderCheck(lines()[sel.line]);
}

/**
 * Lists `issues` under the photo. `checked`: they come from this browser's
 * check of unsaved changes (recheck), not from the server.
 */
function showIssues(issues, saved, checked = false) {
  const ul = $('issues');
  ul.replaceChildren();
  ul.dataset.checked = checked ? '1' : '';
  if (!issues || !issues.length) {
    const li = document.createElement('li');
    li.className = 'ok';
    li.textContent = saved ? 'Saved, no issues.' : checked ? 'Not saved yet. No issues found.' : 'Not saved yet.';
    ul.appendChild(li); return;
  }
  if (checked) {
    const li = document.createElement('li');
    li.className = 'note'; li.textContent = 'Not saved yet. Save would report:';
    ul.appendChild(li);
  }
  for (const i of issues) {
    const li = document.createElement('li');
    li.className = i.level; li.textContent = `${i.at}: ${i.message}`;
    ul.appendChild(li);
  }
}

function hint(text) { $('hint').textContent = text; }

// ---------- checks before Save (issue 182) ----------
//
// The server's save checks (topo's validate, the same Rust) run in this browser
// on each edit, against the climb data the server has, so a problem shows while
// drawing instead of after Save. The server still checks on Save, including
// against the photo file itself.

let checker = null;

async function loadChecker() {
  if (typeof climbidLines === 'undefined') return;
  try {
    // The suggest page has no climb list to check against; its lines still get
    // the format checks.
    const r = SUGGEST ? null : await api('GET', 'api/climbs/all');
    checker = await climbidLines.checker(r && r.status === 200 ? r.json : null);
  } catch (_) {
    return;
  }
  recheck();
}

/** Shows what Save would report for the open photo's unsaved changes. */
function recheck() {
  if (!checker || !cur || !dirty) return;
  const { body } = toSave(cur.sidecar);
  // The suggest page's photo isn't one of the desk's files: no file name to match.
  const found = checker.check(body, SUGGEST ? '' : cur.id);
  showIssues(cur.photoIssue ? [cur.photoIssue, ...found] : found, false, true);
}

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
  $('photo-area').onchange = setArea;
  $('photo-area').onkeydown = (e) => {
    if (e.key === 'Enter') { e.preventDefault(); e.target.blur(); }
    // A search box clears itself on Escape; here Escape puts the wall back.
    if (e.key === 'Escape') { e.preventDefault(); e.target.value = areaPath(currentRow()); e.target.blur(); }
  };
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
function lineShape(l) { return JSON.stringify([l.points, l.hidden || []]); }

/** Climbs the climber drew or moved; Identify's untouched guesses aren't among them. */
function editedClimbs() {
  return lines()
    .filter((l) => l.points.length >= 2 && !isUnnamed(l) && suggestStart.get(l.climb_uuid) !== lineShape(l))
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
  if (!lines().some((l) => l.points.length >= 2 && !isUnnamed(l))) { hint('Draw and name at least one line first.'); return; }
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
  form.append('lines', JSON.stringify(lines().filter((l) => l.points.length >= 2 && !isUnnamed(l))));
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
    const first = photos.find((p) => p.id === want) || photos[0];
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
