// climbid-engine desk: saving, and how lines were made.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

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
