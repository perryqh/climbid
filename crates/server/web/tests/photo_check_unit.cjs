// Unit tests for Field Mode's photo check (photo-check.js, issue 164): the
// sharpness measure, reading XFD1 features, and the verdict rules, on pixels
// and bytes made here. Plain node, no browser: capture_check.cjs drives the page.
//
//   node crates/server/web/tests/photo_check_unit.cjs
'use strict';

const assert = require('node:assert/strict');
const photoCheck = require('../app/photo-check.js');

const W = 200, H = 150;

/** RGBA pixels from a gray value per pixel. */
function rgba(gray) {
  const out = new Uint8ClampedArray(W * H * 4);
  for (let i = 0; i < W * H; i++) {
    const v = gray(i % W, Math.floor(i / W));
    out.set([v, v, v, 255], i * 4);
  }
  return out;
}

// A repeatable "random" texture, like rock grain.
function noise(seed) {
  let s = seed;
  const vals = new Float32Array(W * H);
  for (let i = 0; i < vals.length; i++) { s = (s * 1103515245 + 12345) % 2147483648; vals[i] = s / 2147483648; }
  return vals;
}

/** Box blur of a gray field, `r` pixels each way, `passes` times (near Gaussian). */
function blurred(vals, r, passes = 3) {
  let a = Float32Array.from(vals);
  for (let p = 0; p < passes; p++) {
    const b = new Float32Array(a.length);
    for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
      let sum = 0, n = 0;
      for (let dy = -r; dy <= r; dy++) for (let dx = -r; dx <= r; dx++) {
        const xx = x + dx, yy = y + dy;
        if (xx >= 0 && yy >= 0 && xx < W && yy < H) { sum += a[yy * W + xx]; n++; }
      }
      b[y * W + x] = sum / n;
    }
    a = b;
  }
  return a;
}

/** Stretches a field to 0..255 around its own mean, times `contrast`, plus `base`. */
function stretched(vals, contrast = 1, base = 128) {
  let lo = Infinity, hi = -Infinity;
  for (const v of vals) { lo = Math.min(lo, v); hi = Math.max(hi, v); }
  return (x, y) => base + contrast * ((vals[y * W + x] - lo) / (hi - lo) - 0.5) * 200;
}

/** XFD1 bytes for features at (x, y) pixels of a cw x ch input, each with a score. */
function xfd1(cw, ch, feats) {
  const b = Buffer.alloc(16 + feats.length * 76);
  b.write('XFD1', 0, 'latin1');
  b.writeUInt16LE(cw, 4); b.writeUInt16LE(ch, 6); b.writeUInt16LE(cw, 8); b.writeUInt16LE(ch, 10);
  b.writeUInt32LE(feats.length, 12);
  feats.forEach(([x, y, score], k) => {
    const at = 16 + k * 76;
    b.writeUInt16LE(x, at); b.writeUInt16LE(y, at + 2); b.writeFloatLE(score, at + 4); b.writeFloatLE(0.01, at + 8);
  });
  return new Uint8Array(b.buffer, b.byteOffset, b.length);
}

/** `n` features spread over the whole cw x ch input, each scoring `score`. */
function spread(n, score, cw = 1600, ch = 1200) {
  return Array.from({ length: n }, (_, k) => [Math.floor(((k * 37) % 1600) / 1600 * cw), Math.floor(((k * 53) % 1200) / 1200 * ch), score]);
}

const tests = {
  flatPhotoHasNoSharpnessAndNoContrast() {
    const r = photoCheck.sharpness(W, H, rgba(() => 120));
    assert.equal(r.sharpness, 0);
    assert.equal(r.grayVar, 0);
    assert.equal(photoCheck.verdict({ features: null, ...r }), 'little_rock');
  },

  sharpTextureIsFine() {
    const r = photoCheck.sharpness(W, H, rgba(stretched(noise(1))));
    assert.ok(r.sharpness > 100, `sharp: ${r.sharpness}`);
    assert.equal(photoCheck.verdict({ features: null, ...r }), null);
  },

  blurIsCaughtAndGetsWorseWithMoreBlur() {
    const base = noise(2);
    const light = photoCheck.sharpness(W, H, rgba(stretched(blurred(base, 1))));
    // Blurred white noise keeps more of its edge than blurred rock, so it takes
    // more blur to get there than the 3 px that sank the field photos.
    const heavy = photoCheck.sharpness(W, H, rgba(stretched(blurred(base, 8))));
    assert.ok(heavy.sharpness < light.sharpness, `${heavy.sharpness} < ${light.sharpness}`);
    assert.ok(heavy.grayVar >= photoCheck.BLANK, 'still has contrast, so it is blur, not a blank frame');
    assert.equal(photoCheck.verdict({ features: null, ...heavy }), 'blurry');
  },

  dimLightIsNotCalledBlurry() {
    const field = noise(3);
    const bright = photoCheck.sharpness(W, H, rgba(stretched(field, 1, 128)));
    const dim = photoCheck.sharpness(W, H, rgba(stretched(field, 0.3, 40)));
    // Contrast cancels out: within rounding to whole gray levels.
    assert.ok(Math.abs(dim.sharpness - bright.sharpness) / bright.sharpness < 0.1, `${dim.sharpness} vs ${bright.sharpness}`);
    assert.equal(photoCheck.verdict({ features: null, ...dim }), null);
  },

  tinyImagesDoNotBreakIt() {
    assert.deepEqual(photoCheck.sharpness(1, 1, new Uint8ClampedArray([9, 9, 9, 255])), { sharpness: 0, grayVar: 0 });
    assert.deepEqual(photoCheck.sharpness(0, 0, new Uint8ClampedArray(0)), { sharpness: 0, grayVar: 0 });
  },

  featureStatsReadCountMedianAndCells() {
    const f = photoCheck.featureStats(xfd1(1600, 1200, [[0, 0, 0.3], [1599, 1199, 0.1], [800, 600, 0.2]]));
    assert.equal(f.count, 3);
    assert.ok(Math.abs(f.median - 0.2) < 1e-6);
    assert.equal(f.cells, 3, 'top left, bottom right, middle');
    const all = photoCheck.featureStats(xfd1(1600, 1200, spread(4096, 0.15)));
    assert.equal(all.count, 4096);
    assert.equal(all.cells, 64, 'features everywhere fill the 8 x 8 grid');
    // Even count: the lower middle one, as the Rust calibration took it.
    const even = photoCheck.featureStats(xfd1(100, 100, [[1, 1, 0.4], [2, 2, 0.1], [3, 3, 0.3], [4, 4, 0.2]]));
    assert.ok(Math.abs(even.median - 0.2) < 1e-6);
  },

  featureStatsRefuseWhatIsNotXfd1() {
    assert.equal(photoCheck.featureStats(null), null);
    assert.equal(photoCheck.featureStats(new Uint8Array(8)), null);
    const wrong = xfd1(10, 10, []);
    wrong[0] = 0x58; wrong[3] = 0x32; // "XFD2"
    assert.equal(photoCheck.featureStats(wrong), null);
    const empty = photoCheck.featureStats(xfd1(10, 10, []));
    assert.deepEqual(empty, { count: 0, median: 0, cells: 0 });
  },

  featureStatsTrustTheBytesOverTheHeader() {
    // A header claiming more features than the bytes hold reads only what's there.
    const b = xfd1(1600, 1200, spread(10, 0.2));
    new DataView(b.buffer, b.byteOffset).setUint32(12, 4096, true);
    assert.equal(photoCheck.featureStats(b).count, 10);
  },

  featuresWinOverPixels() {
    const blurryPixels = { sharpness: 0.5, grayVar: 900 };
    const fine = photoCheck.featureStats(xfd1(1600, 1200, spread(4096, 0.15)));
    assert.equal(photoCheck.verdict({ features: fine, ...blurryPixels }), null, 'the matcher can use it');
    const weak = photoCheck.featureStats(xfd1(1600, 1200, spread(4096, 0.06)));
    assert.equal(photoCheck.verdict({ features: weak, sharpness: 500, grayVar: 900 }), 'blurry');
  },

  littleRockFromFewFeaturesOrFewCells() {
    const pixels = { sharpness: 500, grayVar: 900 };
    const few = photoCheck.featureStats(xfd1(1600, 1200, spread(399, 0.3)));
    assert.equal(photoCheck.verdict({ features: few, ...pixels }), 'little_rock');
    // 4096 strong features, all in the bottom eighth (a strip of rock under sky).
    const strip = photoCheck.featureStats(xfd1(1600, 1200, spread(4096, 0.3).map(([x, y, s]) => [x, 1050 + (y % 150), s])));
    assert.equal(strip.cells, 8);
    assert.equal(photoCheck.verdict({ features: strip, ...pixels }), 'little_rock');
    // Rock in the bottom third (two thirds sky) is still fine, as in calibration.
    const third = photoCheck.featureStats(xfd1(1600, 1200, spread(4096, 0.3).map(([x, y, s]) => [x, 800 + (y % 400), s])));
    assert.ok(third.cells >= photoCheck.FEW_CELLS, `${third.cells} cells`);
    assert.equal(photoCheck.verdict({ features: third, ...pixels }), null);
  },

  thresholdsSitAtTheirEdges() {
    const at = (median, cells, count = 4096) => photoCheck.verdict({ features: { count, median, cells }, sharpness: 0, grayVar: 0 });
    assert.equal(at(photoCheck.WEAK_SCORE, 64), null);
    assert.equal(at(photoCheck.WEAK_SCORE - 0.001, 64), 'blurry');
    assert.equal(at(0.2, photoCheck.FEW_CELLS), null);
    assert.equal(at(0.2, photoCheck.FEW_CELLS - 1), 'little_rock');
    assert.equal(at(0.2, 64, photoCheck.FEW_FEATURES), null);
    assert.equal(at(0.2, 64, photoCheck.FEW_FEATURES - 1), 'little_rock');
    const px = (sharpness, grayVar) => photoCheck.verdict({ features: null, sharpness, grayVar });
    assert.equal(px(photoCheck.BLURRY, 900), null);
    assert.equal(px(photoCheck.BLURRY - 0.01, 900), 'blurry');
    assert.equal(px(500, photoCheck.BLANK), null);
    assert.equal(px(500, photoCheck.BLANK - 0.01), 'little_rock');
  },

  everyVerdictHasAdvice() {
    assert.match(photoCheck.advice('blurry'), /blurry.*retake/i);
    assert.match(photoCheck.advice('little_rock'), /little rock.*closer/i);
    assert.equal(photoCheck.advice(null), '');
  },
};

for (const [name, fn] of Object.entries(tests)) {
  fn();
  console.log(`ok - ${name}`);
}
console.log('photo_check_unit: ok');
