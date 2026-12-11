// Reads a photo's features on the phone (issue 151), off the page's thread so
// the page stays smooth and can give up on a slow phone: identify.js ends this
// worker if a photo takes longer than its budget, and uploads the photo instead.
//
// Messages in: {id, op: "load", js, wasm} first (the module's glue and the
// module, from /web/me), then {id, op: "warm", width, height} or {id, op:
// "extract", width, height, pixels} (upright RGBA, an ArrayBuffer), or the
// offline identify ops (offline.js): "offline_add" {bytes}, "offline_remove"
// {crag}, "offline_covers" {lat, lng}, "offline_identify" {features, lat, lng,
// accuracy_m}, "offline_identify_crops" {features, lengths, rects, lat, lng,
// accuracy_m}, and Field Mode's face check (docs/faces.md): "face_check" {key,
// angle, starts}. Each is
// answered {id, ok: true, ...} or {id, ok: false, error}. Ops run one at a
// time, in order: a call into the module holds this thread until it returns.
"use strict";

let module = null;

self.onmessage = async (e) => {
  const { id, op } = e.data;
  try {
    if (op === "load") {
      if (!module) {
        const m = await import(e.data.js);
        await m.default({ module_or_path: e.data.wasm });
        module = m;
      }
      self.postMessage({ id, ok: true });
      return;
    }
    if (!module) throw new Error("not loaded");
    if (op === "warm") {
      module.warm_up_for(e.data.width, e.data.height);
      self.postMessage({ id, ok: true });
      return;
    }
    if (op === "extract") {
      const started = performance.now();
      const out = module.extract_rgba(e.data.width, e.data.height, new Uint8Array(e.data.pixels));
      const features = out.buffer.slice(out.byteOffset, out.byteOffset + out.byteLength);
      self.postMessage({ id, ok: true, features, ms: performance.now() - started }, [features]);
      return;
    }
    // Offline identify (issue 167, offline.js): crags held in the module.
    if (op === "offline_add") {
      const crags = JSON.parse(module.offline_add(new Uint8Array(e.data.bytes)));
      self.postMessage({ id, ok: true, crags });
      return;
    }
    if (op === "offline_remove") {
      self.postMessage({ id, ok: true, removed: module.offline_remove(e.data.crag) });
      return;
    }
    if (op === "offline_covers") {
      self.postMessage({ id, ok: true, covers: module.offline_covers(e.data.lat, e.data.lng) });
      return;
    }
    if (op === "offline_identify") {
      const started = performance.now();
      const d = e.data;
      const answer = module.offline_identify(new Uint8Array(d.features), d.lat ?? undefined, d.lng ?? undefined, d.accuracy_m ?? undefined);
      self.postMessage({ id, ok: true, answer, ms: performance.now() - started });
      return;
    }
    if (op === "offline_identify_crops") {
      const started = performance.now();
      const d = e.data;
      const answer = module.offline_identify_crops(new Uint8Array(d.features), new Uint32Array(d.lengths), new Float64Array(d.rects),
        d.lat ?? undefined, d.lng ?? undefined, d.accuracy_m ?? undefined);
      self.postMessage({ id, ok: true, answer, ms: performance.now() - started });
      return;
    }
    // Field Mode: will the face's key lines carry onto this angle?
    if (op === "face_check") {
      const started = performance.now();
      const d = e.data;
      const check = JSON.parse(module.face_check(new Uint8Array(d.key), new Uint8Array(d.angle), JSON.stringify(d.starts || [])));
      self.postMessage({ id, ok: true, check, ms: performance.now() - started });
      return;
    }
    throw new Error(`unknown op ${op}`);
  } catch (err) {
    self.postMessage({ id, ok: false, error: String((err && err.message) || err) });
  }
};
