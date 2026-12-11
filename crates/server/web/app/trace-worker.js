// The desk's Follow tool, run in the browser (issue 165): builds a photo's crack
// and edge map from its pixels and traces each new segment along the rock, with
// the same Rust code the server runs (crates/lines, in lines.wasm). Off the
// page's thread, so building the map (about a second on a phone) never stalls
// drawing; each segment after that takes a few milliseconds.
//
// Messages in: {id, op: "build", key, width, height, pixels} (upright RGBA at
// working size, an ArrayBuffer), then {id, op: "trace", key, from, to} (photo
// fractions). Each is answered {id, ok: true, ...} or {id, ok: false, error}. One
// map is kept: building another frees it. A trace for a key other than the
// map's is refused, so a late reply can't mix two photos up.
"use strict";

// Beside this script: /web/ in the web app, the desk's own copies on the desk.
importScripts(new URL("lines-glue.js", self.location.href).href);
const ready = climbidLinesWasm({ module_or_path: new URL("lines.wasm", self.location.href).href });

let map = null;
let mapKey = null;

self.onmessage = async (e) => {
  const { id, op } = e.data;
  try {
    await ready;
    if (op === "build") {
      const started = performance.now();
      if (map) { map.free(); map = null; mapKey = null; }
      map = new climbidLinesWasm.EdgeMap(e.data.width, e.data.height, new Uint8Array(e.data.pixels));
      mapKey = e.data.key;
      self.postMessage({ id, ok: true, ms: performance.now() - started });
      return;
    }
    if (op === "trace") {
      if (!map || mapKey !== e.data.key) throw new Error("no map for this photo");
      const { from, to } = e.data;
      const out = map.trace(from[0], from[1], to[0], to[1]);
      const points = [];
      for (let i = 1; i + 1 < out.length; i += 2) points.push([out[i], out[i + 1]]);
      self.postMessage({ id, ok: true, followed: out[0] === 1, points });
      return;
    }
    throw new Error(`unknown op ${op}`);
  } catch (err) {
    self.postMessage({ id, ok: false, error: String(err && err.message || err) });
  }
};
