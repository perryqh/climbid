// Route-line geometry from Rust (issue 166).
//
// The browser runs the same code the server does, compiled to a small
// WebAssembly module (crates/lines-wasm, built into lines.wasm and
// lines-glue.js by scripts/build_lines_wasm.sh), instead of a JavaScript copy
// that could drift from it. The module is about 100 KB and loads only when
// a page first needs it: pages that never touch lines don't fetch it, and it
// never loads the extraction model.
//
// Used by the reference-photo offer (reference.js) and the /suggest/ editor
// (desk.js) to turn an identify answer's drawn lines into editable ones, by
// the share image (share.js) for its layout, and by the desk (desk.js) to pick
// rock pieces and outline them as a rock mask (issue 183).
"use strict";

const climbidLines = (() => {
  // Beside this script: /web/ for the app's pages and /suggest/, and wherever
  // the desk is mounted for the desk, which serves its own copy.
  const HERE = (document.currentScript && document.currentScript.src) || "/web/lines.js";
  const GLUE = new URL("lines-glue.js", HERE).href;
  const MODULE = new URL("lines.wasm", HERE).href;
  let ready = null;

  function addScript(src) {
    return new Promise((resolve, reject) => {
      const s = document.createElement("script");
      s.src = src;
      s.onload = resolve;
      s.onerror = () => reject(new Error(`couldn't load ${src}`));
      document.head.append(s);
    });
  }

  /** Loads the module once; a failed load is tried again next time. */
  function load() {
    if (!ready) {
      ready = (async () => {
        if (typeof climbidLinesWasm === "undefined") await addScript(GLUE);
        await climbidLinesWasm({ module_or_path: MODULE });
      })();
      ready.catch(() => { ready = null; });
    }
    return ready;
  }

  /**
   * The editable line for a dense one, as Rust's `climbid_engine_lines::editable`
   * makes it: `{ points, hidden }` (hidden point ranges, maybe empty), or null
   * when fewer than two points lie inside the photo. `dashed[i]` says whether
   * the segment after point i is hidden. Call after load().
   */
  function editable(points, dashed) {
    const flat = new Float64Array(points.length * 2);
    points.forEach(([x, y], i) => { flat[2 * i] = x; flat[2 * i + 1] = y; });
    const flags = Uint8Array.from(dashed || [], (d) => (d ? 1 : 0));
    const out = climbidLinesWasm.editable(flat, flags);
    if (!out.length) return null;
    const n = out[0], pts = [], hidden = [];
    for (let i = 0; i < n; i++) pts.push([out[1 + 2 * i], out[2 + 2 * i]]);
    for (let k = 1 + 2 * n; k + 1 < out.length; k += 2) hidden.push([out[k], out[k + 1]]);
    return { points: pts, hidden };
  }

  /**
   * An identify answer's drawn lines as sidecar lines a person can edit or
   * send: the part inside the photo, simplified, with the dashed stretches as
   * hidden ranges. Climbs listed without a line (legend only) are left out.
   */
  async function answerLines(resp) {
    await load();
    const out = [];
    for (const c of resp.climbs || []) {
      if (!c.line || c.line.points.length < 2) continue;
      const e = editable(c.line.points, c.line.dashed);
      if (!e) continue;
      const line = { climb_uuid: c.climb_uuid, climb_name: c.name, points: e.points, start: "ground", end: "top" };
      if (e.hidden.length) line.hidden = e.hidden;
      out.push(line);
    }
    return out;
  }

  /** Whether an answer has any drawn line to offer (without loading the module). */
  function hasDrawnLines(resp) {
    return (resp.climbs || []).some((c) => c.line && c.line.points.length >= 2);
  }

  /**
   * The share image's layout (Rust's `climbid_engine_lines::share::scene`) for
   * a `width` x `height` photo of `area` (or none): `{ width, height, shapes }`,
   * the shapes to paint in order over the photo. `climbs` are
   * `{ label, color, points, dashed }` in the answer's order, `points` in photo
   * fractions (empty for a legend-only climb). Loads the module first.
   */
  async function shareScene(width, height, area, climbs) {
    await load();
    const s = new climbidLinesWasm.ShareScene(width, height, area || "");
    try {
      for (const c of climbs) s.climb(c.label, c.color, Float64Array.from((c.points || []).flat()), !!c.dashed);
      return JSON.parse(s.json());
    } finally {
      s.free();
    }
  }

  /**
   * A photo's rock pieces in Rust (`climbid_engine_lines::mask`, the code the
   * server's pieces/mask route runs): `list` is the server's
   * `[{ rings: [[[u, v], ...], ...] }, ...]` for a `width` x `height` image.
   * Gives `{ at(u, v), mask(flags), free() }`: `at` is the index of the piece a
   * tap means (the smallest holding it) or -1; `mask` is `{ rock_mask, kept }`
   * for the pieces whose flag is true, or null when nothing chosen is big
   * enough to outline. Loads the module first.
   */
  async function rockPieces(width, height, list) {
    await load();
    const r = new climbidLinesWasm.RockPieces(width, height);
    for (const p of list) {
      r.piece(Float64Array.from(p.rings.flat(2)), Uint32Array.from(p.rings, (ring) => ring.length));
    }
    return {
      at: (u, v) => r.at(u, v),
      mask(flags) {
        const out = r.mask(Uint8Array.from(flags, (f) => (f ? 1 : 0)));
        if (!out.length) return null;
        const pts = [];
        for (let k = 1; k + 1 < out.length; k += 2) pts.push([out[k], out[k + 1]]);
        return { rock_mask: pts, kept: out[0] };
      },
      free: () => r.free(),
    };
  }

  return { load, editable, answerLines, hasDrawnLines, shareScene, rockPieces };
})();
