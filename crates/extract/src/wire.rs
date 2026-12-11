//! One photo's features as compact bytes: what a phone would upload instead of the
//! photo once extraction runs in the browser (issue 144).
//!
//! Layout, little endian:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `XFD1` |
//! | 2, 2 | working image width, height (as the matcher's `Extracted` keeps them) |
//! | 2, 2 | width, height of the photo's part of the network input; keypoint positions are pixels of it |
//! | 4 | feature count, at most [`TOP_K`] |
//! | 76 each | x, y (`u16` pixels), score (`f32`), descriptor scale (`f32`), 64 `i8` values |
//!
//! Features come best score first, as `XFeat` returns them. The descriptor is
//! already quantized exactly as the matcher stores it ([`crate::quant`]), and
//! positions are whole pixels, so decoding gives the matcher the same numbers it
//! would have computed itself from the same network output. 4,096 features are
//! 311 KB.

use crate::quant::{self, DIM};
use crate::xfeat::{TOP_K, XFeature};
use anyhow::{Result, bail, ensure};

const MAGIC: &[u8; 4] = b"XFD1";
const HEADER: usize = 16;
/// Bytes per feature.
pub const FEATURE_BYTES: usize = 2 + 2 + 4 + 4 + DIM;
/// The most bytes well-formed features can be: [`TOP_K`] of them. A server can
/// refuse anything longer before decoding it.
pub const MAX_LEN: usize = HEADER + TOP_K * FEATURE_BYTES;

/// Decoded features, checked to be well formed.
#[derive(Debug, Clone, PartialEq)]
pub struct Features {
    pub width: u32,
    pub height: u32,
    pub content_w: u16,
    pub content_h: u16,
    /// Keypoint pixels in the photo's part of the network input.
    pub pixels: Vec<[u16; 2]>,
    pub scores: Vec<f32>,
    /// Per-descriptor scale and [`DIM`] values each, row after row.
    pub scales: Vec<f32>,
    pub values: Vec<i8>,
}

impl Features {
    pub fn len(&self) -> usize {
        self.scores.len()
    }

    pub fn is_empty(&self) -> bool {
        self.scores.is_empty()
    }

    /// Position of feature `i` as fractions of the image, computed exactly as
    /// [`crate::xfeat::detect`] computes them.
    pub fn point(&self, i: usize) -> [f64; 2] {
        let [x, y] = self.pixels[i];
        [
            f64::from(x) / f64::from(self.content_w),
            f64::from(y) / f64::from(self.content_h),
        ]
    }
}

/// Encodes `features` from [`crate::xfeat::detect`] on an input whose photo part
/// was `content_w` x `content_h`, for a working image `width` x `height`.
pub fn encode(
    width: u32,
    height: u32,
    content_w: usize,
    content_h: usize,
    features: &[XFeature],
) -> Result<Vec<u8>> {
    let u16_of = |v: usize, what: &str| {
        u16::try_from(v).map_err(|_| anyhow::anyhow!("{what} {v} does not fit the wire format"))
    };
    let (cw, ch) = (u16_of(content_w, "width")?, u16_of(content_h, "height")?);
    ensure!(
        features.len() <= TOP_K,
        "{} features, over {TOP_K}",
        features.len()
    );
    let mut out = Vec::with_capacity(HEADER + features.len() * FEATURE_BYTES);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&u16_of(width as usize, "width")?.to_le_bytes());
    out.extend_from_slice(&u16_of(height as usize, "height")?.to_le_bytes());
    out.extend_from_slice(&cw.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&(features.len() as u32).to_le_bytes());
    let mut q = Vec::with_capacity(DIM);
    for f in features {
        // detect() made pt = x / content_w from a whole pixel x, so this is exact.
        let x = (f.pt[0] * content_w as f64).round();
        let y = (f.pt[1] * content_h as f64).round();
        ensure!(
            (0.0..content_w as f64).contains(&x) && (0.0..content_h as f64).contains(&y),
            "keypoint {:?} outside the photo",
            f.pt
        );
        out.extend_from_slice(&(x as u16).to_le_bytes());
        out.extend_from_slice(&(y as u16).to_le_bytes());
        out.extend_from_slice(&f.score.to_le_bytes());
        q.clear();
        let scale = quant::quantize_into(&f.desc, &mut q);
        out.extend_from_slice(&scale.to_le_bytes());
        out.extend(q.iter().map(|&v| v.to_le_bytes()[0]));
    }
    Ok(out)
}

/// Decodes and checks bytes from [`encode`]. Anything malformed is refused, since
/// these will come from phones: wrong magic or length, too many features, a size of
/// zero or over [`crate::WORK_SIZE`], a keypoint outside the photo, a score or scale
/// that is negative or not finite, or scores not best first.
pub fn decode(b: &[u8]) -> Result<Features> {
    ensure!(b.len() >= HEADER && &b[..4] == MAGIC, "not XFeat features");
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let f32_at = |i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (width, height, cw, ch) = (u16_at(4), u16_at(6), u16_at(8), u16_at(10));
    let n = u32::from_le_bytes([b[12], b[13], b[14], b[15]]) as usize;
    let max = crate::WORK_SIZE as u16;
    for (v, what) in [
        (width, "width"),
        (height, "height"),
        (cw, "input width"),
        (ch, "input height"),
    ] {
        ensure!((1..=max).contains(&v), "{what} {v} is not 1 to {max}");
    }
    ensure!(n <= TOP_K, "{n} features, over {TOP_K}");
    ensure!(
        b.len() == HEADER + n * FEATURE_BYTES,
        "{} bytes for {n} features, expected {}",
        b.len(),
        HEADER + n * FEATURE_BYTES
    );
    let mut f = Features {
        width: u32::from(width),
        height: u32::from(height),
        content_w: cw,
        content_h: ch,
        pixels: Vec::with_capacity(n),
        scores: Vec::with_capacity(n),
        scales: Vec::with_capacity(n),
        values: Vec::with_capacity(n * DIM),
    };
    for i in 0..n {
        let o = HEADER + i * FEATURE_BYTES;
        let (x, y, score, scale) = (u16_at(o), u16_at(o + 2), f32_at(o + 4), f32_at(o + 8));
        if x >= cw || y >= ch {
            bail!("feature {i} at ({x}, {y}) is outside the {cw} x {ch} photo");
        }
        ensure!(
            score.is_finite() && score >= 0.0,
            "feature {i} has score {score}"
        );
        ensure!(
            scale.is_finite() && scale >= 0.0,
            "feature {i} has scale {scale}"
        );
        if let Some(&prev) = f.scores.last() {
            ensure!(
                score <= prev,
                "feature {i} scores higher than the one before it"
            );
        }
        f.pixels.push([x, y]);
        f.scores.push(score);
        f.scales.push(scale);
        f.values
            .extend(b[o + 12..o + FEATURE_BYTES].iter().map(|&v| v as i8));
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` features on a `cw` x `ch` input, best first, with varied descriptors.
    fn features(n: usize, cw: usize, ch: usize) -> Vec<XFeature> {
        (0..n)
            .map(|i| {
                let (x, y) = ((i * 37) % cw, (i * 53) % ch);
                let mut desc: Vec<f32> = (0..DIM)
                    .map(|k| ((i * 7 + k) as f32 * 0.61).sin())
                    .collect();
                let norm = desc.iter().map(|v| v * v).sum::<f32>().sqrt();
                for v in &mut desc {
                    *v /= norm;
                }
                XFeature {
                    pt: [x as f64 / cw as f64, y as f64 / ch as f64],
                    score: 1.0 - i as f32 / (n as f32 + 1.0),
                    desc,
                }
            })
            .collect()
    }

    #[test]
    fn round_trips_positions_scores_and_quantized_descriptors_exactly() {
        let fs = features(500, 1600, 1184);
        let b = encode(1600, 1200, 1600, 1184, &fs).unwrap();
        assert_eq!(b.len(), HEADER + 500 * FEATURE_BYTES);
        let d = decode(&b).unwrap();
        assert_eq!(
            (d.width, d.height, d.content_w, d.content_h, d.len()),
            (1600, 1200, 1600, 1184, 500)
        );
        let mut q = Vec::new();
        for (i, f) in fs.iter().enumerate() {
            // Bit for bit what detect() produced.
            assert_eq!(d.point(i), f.pt);
            assert_eq!(d.scores[i], f.score);
            q.clear();
            let s = quant::quantize_into(&f.desc, &mut q);
            assert_eq!(d.scales[i], s);
            assert_eq!(&d.values[i * DIM..(i + 1) * DIM], q.as_slice());
        }
    }

    #[test]
    fn four_thousand_features_are_about_311_kb() {
        assert_eq!(FEATURE_BYTES, 76);
        let b = encode(1600, 1200, 1600, 1184, &features(TOP_K, 1600, 1184)).unwrap();
        assert_eq!(b.len(), 16 + 4096 * 76);
        assert_eq!(b.len(), MAX_LEN);
        assert_eq!(decode(&b).unwrap().len(), TOP_K);
    }

    #[test]
    fn no_features_is_valid() {
        let b = encode(300, 200, 300, 200, &[]).unwrap();
        assert!(decode(&b).unwrap().is_empty());
    }

    #[test]
    fn refuses_what_it_cannot_encode() {
        assert!(encode(1600, 1200, 1600, 1184, &features(TOP_K + 1, 1600, 1184)).is_err());
        assert!(encode(70_000, 1200, 1600, 1184, &[]).is_err());
        let mut off = features(1, 100, 100);
        off[0].pt = [1.0, 0.5];
        assert!(encode(100, 100, 100, 100, &off).is_err());
    }

    fn error(b: &[u8]) -> String {
        format!("{:#}", decode(b).unwrap_err())
    }

    #[test]
    fn refuses_malformed_bytes() {
        let good = encode(320, 256, 320, 256, &features(10, 320, 256)).unwrap();
        decode(&good).unwrap();
        let o = HEADER; // first feature
        let set = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut b = good.clone();
            edit(&mut b);
            b
        };
        assert!(error(b"").contains("not XFeat"));
        assert!(error(&set(&|b| b[0] = b'Y')).contains("not XFeat"));
        assert!(error(&good[..good.len() - 1]).contains("expected"));
        assert!(error(&set(&|b| b.push(0))).contains("expected"));
        assert!(
            error(&set(&|b| b[12..16].copy_from_slice(&5000u32.to_le_bytes())))
                .contains("over 4096")
        );
        assert!(error(&set(&|b| b[4..6].copy_from_slice(&0u16.to_le_bytes()))).contains("width 0"));
        assert!(
            error(&set(&|b| b[10..12].copy_from_slice(&1601u16.to_le_bytes())))
                .contains("input height 1601")
        );
        assert!(
            error(&set(&|b| b[o..o + 2].copy_from_slice(&320u16.to_le_bytes())))
                .contains("outside")
        );
        assert!(
            error(&set(
                &|b| b[o + 2..o + 4].copy_from_slice(&256u16.to_le_bytes())
            ))
            .contains("outside")
        );
        for bad in [f32::NAN, f32::INFINITY, -1.0] {
            assert!(
                error(&set(
                    &|b| b[o + 4..o + 8].copy_from_slice(&bad.to_le_bytes())
                ))
                .contains("score")
            );
            assert!(
                error(&set(
                    &|b| b[o + 8..o + 12].copy_from_slice(&bad.to_le_bytes())
                ))
                .contains("scale")
            );
        }
        // The second feature scoring above the first.
        let o2 = HEADER + FEATURE_BYTES;
        assert!(
            error(&set(
                &|b| b[o2 + 4..o2 + 8].copy_from_slice(&5.0f32.to_le_bytes())
            ))
            .contains("higher")
        );
    }
}
