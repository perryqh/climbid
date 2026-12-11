"use strict";

// Checks a reference photo in Field Mode right after it's taken (issue 164), so
// the admin can retake a poor one while they're still at the wall. It only
// advises: capture.js offers Retake and Keep it, and never refuses a photo.
//
// Where the phone reads features (`phone`, phone.js), the check uses what the
// matcher will see: how many features the photo has, how much of the frame
// they cover, and how strong they are. Anywhere else (no module yet, the flag
// off, a slow phone) it falls back to a sharpness measure on the pixels.
//
// Thresholds, from 2026-12-11 runs of the real extraction on field photos at
// 1600 px, blurred and cropped on purpose (numbers in PR for issue 164):
// - Sharp photos had a median feature score of 0.14 to 0.19 and features in
//   every cell of an 8 x 8 grid. Gaussian blur of 3 px or more, or 60 px of
//   motion blur, put the median under 0.10. Blur of 1.5 px, or 25 px of
//   motion, barely moved it, so those aren't flagged: they still match.
// - A photo that's two thirds sky still had features in 24 cells; one with a
//   thin strip of rock at the bottom had 16, and a 60 px strip had 8.
// - XFeat finds its full 4096 features on almost anything with texture, so
//   the count alone only catches a nearly blank photo.
// - Sharpness (variance of the Laplacian over variance of the gray, x 1000)
//   was 42 to 950 on sharp photos and under 2.3 with 3 px of blur; it holds
//   up in dim light, where both variances fall together.

const photoCheck = {
  /** Long side the photo is checked at: the matcher's working size. */
  EDGE: 1600,
  /** Fewer features than this: almost nothing to match. */
  FEW_FEATURES: 400,
  /** Features in fewer of the 8 x 8 grid's cells than this: little rock in the frame. */
  FEW_CELLS: 20,
  /** Median feature score under this: the rock's detail is faint (blur, focus). */
  WEAK_SCORE: 0.1,
  /** Without features: sharpness under this is blurry. */
  BLURRY: 3,
  /** Without features: gray variance under this is a blank frame (lens cap, sky). */
  BLANK: 25,

  /**
   * Sharpness of upright RGBA pixels: variance of the 4-neighbour Laplacian of
   * the gray image, over the gray image's own variance, times 1000; and that
   * gray variance. Contrast cancels out, so a dim photo isn't called blurry.
   */
  sharpness(width, height, rgba) {
    const n = width * height;
    const g = new Float32Array(n);
    let sum = 0, sum2 = 0;
    for (let i = 0, j = 0; i < n; i++, j += 4) {
      const v = 0.299 * rgba[j] + 0.587 * rgba[j + 1] + 0.114 * rgba[j + 2];
      g[i] = v;
      sum += v;
      sum2 += v * v;
    }
    const grayVar = n ? Math.max(0, sum2 / n - (sum / n) ** 2) : 0;
    let ls = 0, ls2 = 0, m = 0;
    for (let y = 1; y < height - 1; y++) {
      for (let x = 1, i = y * width + 1; x < width - 1; x++, i++) {
        const l = g[i - 1] + g[i + 1] + g[i - width] + g[i + width] - 4 * g[i];
        ls += l;
        ls2 += l * l;
        m++;
      }
    }
    const lapVar = m ? Math.max(0, ls2 / m - (ls / m) ** 2) : 0;
    return { sharpness: grayVar > 0 ? (1000 * lapVar) / grayVar : 0, grayVar };
  },

  /**
   * What a photo's features (XFD1 bytes, see the extract crate's wire module)
   * say about it: {count, median, cells}. Null if they aren't XFD1.
   */
  featureStats(bytes) {
    if (!bytes || bytes.length < 16 || String.fromCharCode(...bytes.subarray(0, 4)) !== "XFD1") return null;
    const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const cw = v.getUint16(8, true), ch = v.getUint16(10, true);
    const count = Math.min(v.getUint32(12, true), Math.floor((bytes.length - 16) / 76));
    const scores = new Float32Array(count);
    const cells = new Set();
    for (let k = 0; k < count; k++) {
      const at = 16 + k * 76;
      const x = v.getUint16(at, true), y = v.getUint16(at + 2, true);
      scores[k] = v.getFloat32(at + 4, true);
      if (cw && ch) cells.add(Math.min(7, Math.floor((x / cw) * 8)) * 8 + Math.min(7, Math.floor((y / ch) * 8)));
    }
    scores.sort();
    return { count, median: count ? scores[Math.floor((count - 1) / 2)] : 0, cells: cells.size };
  },

  /**
   * What's wrong with a photo, from its numbers: "little_rock", "blurry", or
   * null when it looks fine. `features` (from featureStats) wins when there are
   * any: it's what the matcher will see.
   */
  verdict({ features, sharpness, grayVar }) {
    if (features) {
      if (features.count < this.FEW_FEATURES || features.cells < this.FEW_CELLS) return "little_rock";
      if (features.median < this.WEAK_SCORE) return "blurry";
      return null;
    }
    if (grayVar < this.BLANK) return "little_rock";
    if (sharpness < this.BLURRY) return "blurry";
    return null;
  },

  /** Words for a verdict, to show the admin. */
  advice(verdict) {
    return {
      little_rock: "There's little rock in this photo, so it won't make a good reference. Step closer or fill the frame with the wall.",
      blurry: "This photo looks blurry, so the rock's detail is faint. Hold still, let the camera focus, and retake.",
    }[verdict] || "";
  },

  /**
   * Checks a photo (a Blob the browser can decode): {verdict, sharpness,
   * grayVar, features, bytes (XFD1, or null), ms}. Reads features on the phone when it can.
   */
  async run(blob) {
    const started = performance.now();
    const bmp = await createImageBitmap(blob);
    const scale = Math.min(1, this.EDGE / Math.max(bmp.width, bmp.height));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bmp.width * scale));
    canvas.height = Math.max(1, Math.round(bmp.height * scale));
    const ctx = canvas.getContext("2d");
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(bmp, 0, 0, canvas.width, canvas.height);
    bmp.close();
    const image = ctx.getImageData(0, 0, canvas.width, canvas.height);
    // Before the features: reading them hands the pixels to the worker.
    const { sharpness, grayVar } = this.sharpness(image.width, image.height, image.data);
    let features = null;
    let bytes = null;
    if (typeof phone !== "undefined" && phone.wanted()) {
      const f = await phone.extract(image);
      if (f) { features = this.featureStats(f.bytes); bytes = f.bytes; }
    }
    const out = { sharpness, grayVar, features };
    // The raw features too, for Field Mode's face check (capture.js).
    return { verdict: this.verdict(out), ...out, bytes, ms: Math.round(performance.now() - started) };
  },
};

if (typeof module !== "undefined") module.exports = photoCheck; // for node unit tests
