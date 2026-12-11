"use strict";

// ---- Features read on the phone (issue 151) ----
//
// Identify uploads them; Field Mode (capture.js, through photo-check.js) reads
// them to warn about a poor reference photo (issue 164).
//
// For whoever /web/me says (phone_features), the page reads the photo's
// features itself with the same extraction the server runs, built for the
// browser, and uploads those (about 300 KB) instead of the photo. The photo
// stays on the phone unless the climber chooses to keep it, report it or
// share it. Anything that goes wrong sends the photo, as before: no module
// (it didn't load, or this browser has no WebAssembly SIMD), a photo taken
// before the module is ready, a slow phone, or the server refusing features.

// Longest a photo's features may take. Past this the photo goes instead, and
// this visit stops trying: a phone that slow is better off sending photos.
const EXTRACT_BUDGET_MS = 3000;
// A tiny module that only validates where WebAssembly SIMD is supported
// (tract needs it), from wasm-feature-detect.
const SIMD_TEST = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11]);

const phone = {
  worker: null,
  loading: null,
  ready: false,
  /** Why it's off for the rest of this visit, once it is, and the error if any: shown nowhere, read by tests. */
  off: null,
  error: null,
  calls: new Map(),
  seq: 0,

  /**
   * Whether this account, in this browser, reads features on the phone: to
   * upload them (phone_features), or to identify offline (offline_identify,
   * offline.js).
   */
  wanted() {
    const w = climbid.who;
    if (!w || !(w.phone_features || w.offline_identify) || !w.extract_js || !w.extract_wasm || this.off) return false;
    let simd = false;
    try { simd = typeof Worker !== "undefined" && typeof WebAssembly === "object" && WebAssembly.validate(SIMD_TEST); } catch (_) { /* no WebAssembly */ }
    if (!simd) { this.off = "no_simd"; return false; }
    return true;
  },

  call(op, data, transfer) {
    return new Promise((ok, fail) => {
      const id = ++this.seq;
      this.calls.set(id, { ok, fail });
      this.worker.postMessage({ id, op, ...data }, transfer || []);
    });
  },

  /** Starts the worker and loads the module, once. Resolves whether it's ready. */
  load() {
    if (!this.wanted()) return Promise.resolve(false);
    if (!this.loading) {
      this.worker = new Worker("/web/extract-worker.js");
      this.worker.onmessage = (e) => {
        const c = this.calls.get(e.data.id);
        if (!c) return;
        this.calls.delete(e.data.id);
        if (e.data.ok) c.ok(e.data); else c.fail(new Error(e.data.error));
      };
      this.worker.onerror = () => this.stop("worker_failed");
      const w = climbid.who;
      this.loading = this.call("load", { js: w.extract_js, wasm: w.extract_wasm })
        .then(() => { this.ready = true; return true; }, (e) => { this.error = e.message; this.stop("load_failed"); return false; });
    }
    return this.loading;
  },

  /** Loads the module and readies the network for upright and sideways photos. */
  warm() {
    this.load().then((ok) => {
      if (!ok) return;
      for (const [width, height] of [[1200, 1600], [1600, 1200]]) this.call("warm", { width, height }).catch(() => {});
    });
  },

  /** Turns it off for this visit, ending the worker and anything it was doing. */
  stop(reason) {
    this.off = this.off || reason;
    if (this.worker) this.worker.terminate();
    this.worker = null;
    this.ready = false;
    for (const c of this.calls.values()) c.fail(new Error(reason));
    this.calls.clear();
  },

  /**
   * Field Mode (docs/faces.md): whether a face's key lines will carry onto an
   * angle, from both photos' features (XFD1 bytes) and the key's start taps.
   * The check's answer ({verdict, in_frame, outline, starts, ...}), or null
   * when the module isn't ready or the check fails.
   */
  async faceCheck(key, angle, starts) {
    if (!this.ready) return null;
    try {
      const r = await this.call("face_check", { key: key.slice().buffer, angle: angle.slice().buffer, starts: starts || [] });
      return r.check;
    } catch (_) {
      return null;
    }
  },

  /**
   * The features of `image` (ImageData) as XFD1 bytes, with how long they took:
   * {bytes, ms}. Null to send the photo instead.
   */
  async extract(image) {
    if (!this.wanted()) return null;
    if (!this.ready) { this.load(); return null; } // not this photo: it would wait for the download
    const started = performance.now();
    let timer;
    const late = new Promise((_, fail) => { timer = setTimeout(() => fail(new Error("slow")), EXTRACT_BUDGET_MS); });
    try {
      const msg = { width: image.width, height: image.height, pixels: image.data.buffer };
      const r = await Promise.race([this.call("extract", msg, [image.data.buffer]), late]);
      return { bytes: new Uint8Array(r.features), ms: Math.round(performance.now() - started) };
    } catch (e) {
      if (e.message === "slow" || !this.worker) this.stop("slow");
      return null; // one photo it couldn't read: the photo goes, and the next one tries again
    } finally {
      clearTimeout(timer);
    }
  },
};
