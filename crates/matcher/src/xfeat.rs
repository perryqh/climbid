//! XFeat keypoints and descriptors, run from Rust with tract (pure-Rust ONNX inference).
//!
//! XFeat: "Accelerated Features for Lightweight Image Matching", CVPR 2024,
//! https://github.com/verlab/accelerated_features (Apache-2.0). `models/xfeat.onnx`
//! is its backbone exported with `scripts/export_xfeat.py`; the graph also
//! L2-normalizes the descriptor map and turns keypoint logits into a full-resolution
//! heatmap. Everything after that (NMS, scoring, top-k, sampling descriptors,
//! matching) mirrors `XFeat.detectAndCompute` and `XFeat.match` here.

use crate::features::Match;
use anyhow::{Context, Result};
use image::{DynamicImage, imageops::FilterType};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tract_onnx::prelude::*;

const MODEL: &[u8] = include_bytes!("../models/xfeat.onnx");
pub const TOP_K: usize = 4096;
const DETECTION_THRESHOLD: f32 = 0.05;
const NMS_KERNEL: usize = 5;
/// Minimum cosine similarity for a match (XFeat's default).
pub const MIN_COSSIM: f32 = 0.82;

type Plan = Arc<TypedRunnableModel>;

/// Optimized models by input size; photos from one phone share a size, so this stays tiny.
fn plan(h: usize, w: usize) -> Result<Plan> {
    static PLANS: OnceLock<Mutex<HashMap<(usize, usize), Plan>>> = OnceLock::new();
    let plans = PLANS.get_or_init(Mutex::default);
    if let Some(p) = plans.lock().unwrap().get(&(h, w)) {
        return Ok(p.clone());
    }
    let p: Plan = tract_onnx::onnx()
        .model_for_read(&mut std::io::Cursor::new(MODEL))
        .context("reading the XFeat model")?
        .with_input_fact(0, f32::fact([1, 1, h, w]).into())?
        .into_optimized()?
        .into_runnable()?;
    plans.lock().unwrap().insert((h, w), p.clone());
    Ok(p)
}

#[derive(Debug, Clone, PartialEq)]
pub struct XFeature {
    /// Position as fractions of the image.
    pub pt: [f64; 2],
    pub score: f32,
    /// L2-normalized, 64 floats.
    pub desc: Vec<f32>,
}

/// Network input: mean of RGB, resized down to multiples of 32 (as XFeat's preprocess does),
/// values 0 to 255. Resizing happens at 0 to 1 because `image` clamps float pixels to that range.
pub fn gray_input(image: &DynamicImage) -> (usize, usize, Vec<f32>) {
    let rgb = image.to_rgb32f();
    let (w, h) = rgb.dimensions();
    let mut gray = image::ImageBuffer::<image::Luma<f32>, Vec<f32>>::new(w, h);
    for (x, y, p) in rgb.enumerate_pixels() {
        gray.put_pixel(x, y, image::Luma([(p[0] + p[1] + p[2]) / 3.0]));
    }
    let (h32, w32) = ((h / 32 * 32) as usize, (w / 32 * 32) as usize);
    let gray = if (w32 as u32, h32 as u32) != (w, h) {
        image::imageops::resize(&gray, w32 as u32, h32 as u32, FilterType::Triangle)
    } else {
        gray
    };
    (
        h32,
        w32,
        gray.into_raw().into_iter().map(|v| v * 255.0).collect(),
    )
}

/// Keypoints and descriptors for one image.
pub fn detect_and_compute(image: &DynamicImage) -> Result<Vec<XFeature>> {
    let (h, w, data) = gray_input(image);
    detect_on_gray(h, w, data)
}

/// The same, from a prepared `h` x `w` gray tensor (values 0 to 255).
pub fn detect_on_gray(h: usize, w: usize, data: Vec<f32>) -> Result<Vec<XFeature>> {
    let input: Tensor = tract_ndarray::Array4::from_shape_vec((1, 1, h, w), data)?.into();
    let out = plan(h, w)?.run(tvec!(input.into()))?;
    let feats = out[0].to_plain_array_view::<f32>()?; // 1 x 64 x h/8 x w/8
    let heat = out[1].to_plain_array_view::<f32>()?; // 1 x 1 x h x w
    let rel = out[2].to_plain_array_view::<f32>()?; // 1 x 1 x h/8 x w/8
    let (fh, fw) = (h / 8, w / 8);
    let heat = heat.as_slice().context("heatmap layout")?;
    let rel = rel.as_slice().context("reliability layout")?;
    let feats = feats.as_slice().context("feature layout")?;

    // 5x5 non-maximum suppression over the heatmap.
    let r = NMS_KERNEL / 2;
    let mut kpts: Vec<(usize, usize)> = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let v = heat[y * w + x];
            if v <= DETECTION_THRESHOLD {
                continue;
            }
            let mut is_max = true;
            'win: for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                    if heat[yy * w + xx] > v {
                        is_max = false;
                        break 'win;
                    }
                }
            }
            if is_max {
                kpts.push((x, y));
            }
        }
    }

    // Score = heatmap (nearest) x reliability (bilinear), sampled as grid_sample would.
    let mut scored: Vec<(f32, usize, usize)> = kpts
        .into_iter()
        .map(|(x, y)| {
            let s = sample_nearest(heat, h, w, x as f32, y as f32, h, w)
                * sample_bilinear(rel, fh, fw, x as f32, y as f32, h, w);
            (s, x, y)
        })
        .filter(|(s, _, _)| *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.2, a.1).cmp(&(b.2, b.1))));
    scored.truncate(TOP_K);

    let plane = fh * fw;
    Ok(scored
        .into_iter()
        .map(|(score, x, y)| {
            let mut desc: Vec<f32> = (0..64)
                .map(|c| {
                    sample_bicubic(
                        &feats[c * plane..(c + 1) * plane],
                        fh,
                        fw,
                        x as f32,
                        y as f32,
                        h,
                        w,
                    )
                })
                .collect();
            let n = desc.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-12);
            desc.iter_mut().for_each(|v| *v /= n);
            XFeature {
                pt: [x as f64 / w as f64, y as f64 / h as f64],
                score,
                desc,
            }
        })
        .collect())
}

/// Maps a keypoint at pixel (x, y) of the `h` x `w` input to source coordinates of a
/// `th` x `tw` map, as XFeat's InterpolateSparse2d + grid_sample(align_corners=False) do.
fn src_coords(x: f32, y: f32, h: usize, w: usize, th: usize, tw: usize) -> (f32, f32) {
    let gx = 2.0 * x / (w as f32 - 1.0) - 1.0;
    let gy = 2.0 * y / (h as f32 - 1.0) - 1.0;
    (
        ((gx + 1.0) * tw as f32 - 1.0) / 2.0,
        ((gy + 1.0) * th as f32 - 1.0) / 2.0,
    )
}

fn at(map: &[f32], th: usize, tw: usize, x: i64, y: i64) -> f32 {
    if x < 0 || y < 0 || x >= tw as i64 || y >= th as i64 {
        0.0
    } else {
        map[y as usize * tw + x as usize]
    }
}

fn sample_nearest(map: &[f32], th: usize, tw: usize, x: f32, y: f32, h: usize, w: usize) -> f32 {
    let (ix, iy) = src_coords(x, y, h, w, th, tw);
    at(
        map,
        th,
        tw,
        ix.round_ties_even() as i64,
        iy.round_ties_even() as i64,
    )
}

fn sample_bilinear(map: &[f32], th: usize, tw: usize, x: f32, y: f32, h: usize, w: usize) -> f32 {
    let (ix, iy) = src_coords(x, y, h, w, th, tw);
    let (x0, y0) = (ix.floor(), iy.floor());
    let (tx, ty) = (ix - x0, iy - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    at(map, th, tw, x0, y0) * (1.0 - tx) * (1.0 - ty)
        + at(map, th, tw, x0 + 1, y0) * tx * (1.0 - ty)
        + at(map, th, tw, x0, y0 + 1) * (1.0 - tx) * ty
        + at(map, th, tw, x0 + 1, y0 + 1) * tx * ty
}

/// Bicubic convolution weights with A = -0.75 (PyTorch's grid_sample).
fn cubic_weights(t: f32) -> [f32; 4] {
    let a = -0.75f32;
    let c1 = |x: f32| ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0;
    let c2 = |x: f32| ((a * x - 5.0 * a) * x + 8.0 * a) * x - 4.0 * a;
    [c2(t + 1.0), c1(t), c1(1.0 - t), c2(2.0 - t)]
}

fn sample_bicubic(map: &[f32], th: usize, tw: usize, x: f32, y: f32, h: usize, w: usize) -> f32 {
    let (ix, iy) = src_coords(x, y, h, w, th, tw);
    let (x0, y0) = (ix.floor(), iy.floor());
    let (wx, wy) = (cubic_weights(ix - x0), cubic_weights(iy - y0));
    let (x0, y0) = (x0 as i64, y0 as i64);
    let mut v = 0.0;
    for (j, wyj) in wy.iter().enumerate() {
        for (i, wxi) in wx.iter().enumerate() {
            v += wyj * wxi * at(map, th, tw, x0 - 1 + i as i64, y0 - 1 + j as i64);
        }
    }
    v
}

/// Mutual nearest neighbours by cosine similarity, above `min_cossim`.
pub fn match_xfeat(a: &[XFeature], b: &[XFeature], min_cossim: f32) -> Vec<Match> {
    let dot = |p: &[f32], q: &[f32]| p.iter().zip(q).map(|(x, y)| x * y).sum::<f32>();
    let mut best_ab = vec![(usize::MAX, f32::MIN); a.len()];
    let mut best_ba = vec![(usize::MAX, f32::MIN); b.len()];
    for (i, fa) in a.iter().enumerate() {
        for (j, fb) in b.iter().enumerate() {
            let s = dot(&fa.desc, &fb.desc);
            if s > best_ab[i].1 {
                best_ab[i] = (j, s);
            }
            if s > best_ba[j].1 {
                best_ba[j] = (i, s);
            }
        }
    }
    best_ab
        .iter()
        .enumerate()
        .filter(|(i, (j, s))| *j != usize::MAX && *s > min_cossim && best_ba[*j].0 == *i)
        .map(|(i, (j, s))| Match {
            a: a[i].pt,
            b: b[*j].pt,
            distance: ((1.0 - s) * 1000.0) as u32,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gray_input_is_0_to_255_after_resizing() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            70,
            40,
            image::Rgb([200, 100, 0]),
        ));
        let (h, w, g) = gray_input(&img);
        assert_eq!((h, w), (32, 64));
        assert!(g.iter().all(|v| (v - 100.0).abs() < 0.5), "{}", g[0]);
    }

    #[test]
    fn cubic_weights_sum_to_one() {
        for t in [0.0, 0.25, 0.5, 0.9] {
            let s: f32 = cubic_weights(t).iter().sum();
            assert!((s - 1.0).abs() < 1e-5);
        }
        assert_eq!(cubic_weights(0.0), [0.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn runs_on_a_small_image_and_matches_itself() {
        let img = crate::features::tests_support::texture(320, 256, 3);
        let f = detect_and_compute(&img).unwrap();
        assert!(f.len() > 100, "{}", f.len());
        assert!(
            f.iter()
                .all(|x| (x.desc.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-3)
        );
        let m = match_xfeat(&f, &f, MIN_COSSIM);
        assert_eq!(m.len(), f.len());
    }
}
