// climbid-engine desk: pointer input.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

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
  if (sel.line >= 0 && isPinLine(lines()[sel.line])) { placePin(px); return; }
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

/**
 * A tap on a pin's photo: its start first, then where it tops out. A pin has
 * those two points at most, so a later tap moves the top-out.
 */
function placePin(px) {
  const l = lines()[sel.line], pt = toNorm(snap(px, sel.line));
  const same = (a) => a && a[0] === pt[0] && a[1] === pt[1];
  if (l.points.some(same)) return;
  edit(() => {
    if (l.points.length < 2) l.points.push(pt);
    else l.points[1] = pt;
    sel.point = l.points.length - 1;
  });
  hint(pinHint(l.climb_name, l));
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
  if (tool === 'hidden' && isPinLine(l)) {
    hint('A pin has no stretch to hide.');
  } else if (tool === 'hidden') {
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
  if (done && isDrawnLine(done) && isUnnamed(done)) offerUnnamed();
  else if (done && isDrawnLine(done)) offerNext(done.climb_uuid);
  else { next = null; hint(''); }
  render(); renderSide();
}
