// climbid-engine desk: editing, the view and hit testing.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---------- editing ----------

const lines = () => cur.sidecar.lines;
const W = () => cur.sidecar.photo.width;
const H = () => cur.sidecar.photo.height;

/** A boulder problem's pin: its start, and maybe where it tops out (`shape: 'pin'` in the sidecar). */
function isPinLine(l) { return l.shape === 'pin'; }

/** Finished enough to show and match: a pin with its start, or a route line of two points or more. */
function isDrawnLine(l) { return isPinLine(l) ? l.points.length >= 1 && l.points.length <= 2 : l.points.length >= 2; }

/**
 * Makes line `l` a boulder problem's pin, or a route line again. A pin keeps the
 * line's start and its last point as the top-out; it has no hidden stretches.
 * Back to a line, the points stay and "approximate" goes.
 */
function setPin(l, pin) {
  if (pin) {
    l.shape = 'pin';
    if (l.points.length > 2) l.points = [l.points[0], l.points[l.points.length - 1]];
    delete l.hidden;
  } else {
    delete l.shape;
    delete l.approximate;
    if (l.start === 'sit') l.start = 'ground';
  }
}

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
    const l = lines()[i];
    if (isPinLine(l)) hint(pinHint(c.name, l));
    else if (l.points.length === 1) hint(`${c.name} starts at its dot. Tap or click up from there, then Done (Enter).`);
    return;
  }
  // A boulder problem gets a pin, a route a line; "Mark as" switches either way.
  const pin = !!c.boulder;
  edit(() => {
    const l = { climb_uuid: c.uuid, climb_name: c.name, points: [], start: 'ground', end: 'top' };
    if (pin) l.shape = 'pin';
    lines().push(l);
    sel = { line: lines().length - 1, point: -1, mask: -1 };
  });
  hint(pin ? pinHint(c.name, lines()[sel.line]) : `Tap or click up ${c.name} from its start, then Done (Enter).`);
}

/** What to do next with a pin. */
function pinHint(name, l) {
  if (!l.points.length) return `Tap where ${name} starts. Not sure exactly? Tick "Roughly here". Then Done (Enter).`;
  if (l.points.length === 1) return `Tap where ${name} tops out for an arrow, or Done (Enter) for the pin alone.`;
  return `Tap again to move where ${name} tops out, or drag its points. Done (Enter) when it's right.`;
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
