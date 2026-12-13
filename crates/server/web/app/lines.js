// Route-line geometry from Rust (issue 166).
//
// The browser runs the same code the server does, compiled to a small
// WebAssembly module (crates/lines-wasm, built into lines.wasm and
// lines-glue.js by scripts/build_lines_wasm.sh), instead of a JavaScript copy
// that could drift from it. The module is about 370 KB (145 KB compressed) and loads only when
// a page first needs it: pages that never touch lines don't fetch it, and it
// never loads the extraction model.
//
// Used by the reference-photo offer (reference.js) and the /suggest/ editor
// (web/desk/) to turn an identify answer's drawn lines into editable ones, by
// the share image (share.js) for its layout, by the desk (web/desk/) to pick
// rock pieces and outline them as a rock mask (issue 183), and by Field Mode
// and Coverage for the climb catalogue and distances (issue 181), and by the
// desk to run the server's save checks while drawing (issue 182) and to show
// where Carry by picks will put lines (issue 184), and by Identify and Field
// Mode to read a library photo's EXIF (issue 185).
"use strict";

/**
 * Route-line colours, the one palette every page draws lines with: Identify,
 * History, Reports, the share image, the desk and /suggest/. Bright, so they
 * stand out on rock, with a dark halo under each line. A climb keeps its colour
 * from an answer to "Fix or add lines" because both number climbs the same way.
 */
const LINE_COLORS = ["#f97316", "#22d3ee", "#a3e635", "#f472b6", "#facc15", "#818cf8", "#34d399", "#fb7185"];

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
   * hidden ranges. A boulder problem's pin stays a pin, with the points the
   * answer gives (its start, and its top-out if marked). Climbs listed without
   * a line (legend only) are left out.
   */
  async function answerLines(resp) {
    await load();
    const out = [];
    for (const c of resp.climbs || []) {
      if (c.line && c.line.shape === "pin") {
        const onPhoto = (p) => Array.isArray(p) && p.every((v) => v >= 0 && v <= 1);
        const [start, top] = c.line.points || [];
        if (!onPhoto(start)) continue;
        const inside = onPhoto(top) ? [start, top] : [start];
        const pin = { climb_uuid: c.climb_uuid, climb_name: c.name, shape: "pin", points: inside, start: c.sit_start ? "sit" : "ground", end: "top" };
        if (c.line.approximate) pin.approximate = true;
        out.push(pin);
        continue;
      }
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
    return (resp.climbs || []).some((c) => c.line && (c.line.points.length >= 2 || c.line.shape === "pin"));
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

  /**
   * Great-circle metres between two `{ lat, lng }` (Rust's `topo::geo::metres`).
   * Call after load().
   */
  function metres(a, b) {
    return climbidLinesWasm.metres(a.lat, a.lng, b.lat, b.lng);
  }

  /**
   * The climb catalogue in Rust (`climbid_engine_topo::pack`, issue 181), built
   * from what /desk/api/climbs/all sends, so search, nearby walls and
   * left-to-right order come out as the server's do, with no signal. Loads the
   * module first. Gives:
   * - `size`: how many climbs it holds;
   * - `search(q, limit)`: climbs whose name holds `q`, by name;
   * - `wallsNear({ lat, lng }, reachM, max)`: `[{ uuid, name, distance_m }]`,
   *   areas holding climbs, nearest first;
   * - `climbsIn(area)`: one area's own climbs, left to right;
   * - `taggedOrder([{ uuid, name }])`: tagged climbs left to right where the
   *   catalogue knows them, then the rest as tagged;
   * - `near(area, { lat, lng } | null, onUuids)`: the suggest page's climb
   *   groups for a photo;
   * - `free()`.
   */
  async function catalog(listing) {
    await load();
    const c = new climbidLinesWasm.Catalog(JSON.stringify(listing));
    return {
      size: c.climbs(),
      search: (q, limit = 30) => JSON.parse(c.search(q, limit)),
      wallsNear: (fix, reachM, max) => JSON.parse(c.walls_near(fix.lat, fix.lng, reachM, max)),
      climbsIn: (area) => JSON.parse(c.climbs_in(area)),
      taggedOrder: (tags) => JSON.parse(c.tagged_order(JSON.stringify(tags.map((t) => [t.uuid, t.name])))),
      near: (area, gps, on) => JSON.parse(c.near(area || "", gps ? gps.lat : NaN, gps ? gps.lng : NaN, (on || []).join(","))),
      free: () => c.free(),
    };
  }

  /**
   * The desk's save checks in Rust (`climbid_engine_topo::validate`, issue 182),
   * the ones the server runs on Save, against the pack in `listing` (what
   * /desk/api/climbs/all sends; null for no climb checks). Gives
   * `{ hasPack, check(sidecar, photoId), free() }`; `check` gives the server's
   * `[{ level, at, message }]`. Loads the module first.
   */
  async function checker(listing) {
    await load();
    const c = new climbidLinesWasm.Checker(listing ? JSON.stringify(listing) : "");
    return {
      hasPack: c.has_pack(),
      check: (sidecar, photoId) => JSON.parse(c.check(JSON.stringify(sidecar), photoId || "")),
      free: () => c.free(),
    };
  }

  /**
   * Carry by picks in Rust (`climbid_engine_lines::carry`, issue 184), the code
   * the server's carry route runs: lines from a `fromSize` [w, h] photo onto a
   * `toSize` one by matching spots. `lines` are sidecar lines (`points`,
   * `hidden`). Gives `{ minPicks, maxPicks, run(picks), free() }`; `run` takes
   * the desk's `[{ from: [x, y], to: [x, y] }]` and gives `{ lines: [{ points,
   * hidden } or null per line] }` or `{ refused: why }`. Loads the module first.
   */
  async function carryPicks(fromSize, toSize, lines) {
    await load();
    const c = new climbidLinesWasm.CarryPicks(fromSize[0], fromSize[1], toSize[0], toSize[1]);
    for (const l of lines) c.line(Float64Array.from(l.points.flat()), Uint32Array.from((l.hidden || []).flat()));
    return {
      minPicks: climbidLinesWasm.carry_min_picks(),
      maxPicks: climbidLinesWasm.carry_max_picks(),
      run: (picks) => JSON.parse(c.run(Float64Array.from(picks.flatMap((p) => [...p.from, ...p.to])))),
      free: () => c.free(),
    };
  }

  /**
   * What a photo's EXIF says, read by the server's EXIF reader
   * (`climbid_engine_topo::exif`, issue 185): `{ orientation, gps: [lat, lng]
   * or null, taken_at: { year, month, day, hour, minute, second, millis,
   * offset_minutes } or null }`. `bytes` is a Uint8Array of the file's start.
   */
  async function exif(bytes) {
    await load();
    return JSON.parse(climbidLinesWasm.exif(bytes));
  }

  return { load, editable, answerLines, hasDrawnLines, shareScene, rockPieces, metres, catalog, checker, carryPicks, exif };
})();
