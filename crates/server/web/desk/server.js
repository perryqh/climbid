// climbid-engine desk: talking to the server.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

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
