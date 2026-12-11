// climbid-engine desk: walking the climbs and naming lines by order.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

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
