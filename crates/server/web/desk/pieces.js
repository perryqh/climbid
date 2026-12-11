// climbid-engine desk: rock pieces.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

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
