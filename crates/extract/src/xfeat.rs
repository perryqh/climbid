//! `XFeat` keypoints and descriptors, run from Rust with tract (pure-Rust ONNX inference).
//!
//! `XFeat`: "Accelerated Features for Lightweight Image Matching", CVPR 2024,
//! <https://github.com/verlab/accelerated_features> (Apache-2.0). `models/xfeat.onnx`
//! is its backbone exported with `scripts/export_xfeat.py`; the graph also
//! L2-normalizes the descriptor map and turns keypoint logits into a full-resolution
//! heatmap. Everything after that (NMS, scoring, top-k, sampling descriptors,
//! matching) mirrors `XFeat.detectAndCompute` and `XFeat.match` here.

use anyhow::{Context, Result};
use image::{DynamicImage, imageops::FilterType};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tract_onnx::prelude::*;

const MODEL: &[u8] = include_bytes!("../models/xfeat.onnx");
pub const TOP_K: usize = 4096;
const DETECTION_THRESHOLD: f32 = 0.05;
const NMS_KERNEL: usize = 5;
/// Minimum cosine similarity for a match (`XFeat`'s default).
pub const MIN_COSSIM: f32 = 0.82;

type Plan = Arc<TypedRunnableModel>;

/// Optimized models by input size. Photos only ever use [`INPUT_SIZES`], so this holds
/// at most four (plus any size a parity check asks for with [`detect_on_gray`]).
pub(crate) fn plan(h: usize, w: usize) -> Result<Plan> {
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

/// The network's input sizes, (height, width): 4:3 and 16:9, landscape and portrait.
/// Every photo is fitted to one of them, so the model is compiled at most four times
/// however varied the photos' shapes. A 4:3 phone photo at the 1600 px working size
/// lands on the first exactly as before fixed sizes (1600 x 1200 squeezed to 1184, a
/// multiple of 32 as `XFeat` needs).
pub const INPUT_SIZES: [(usize, usize); 4] = [(1184, 1600), (1600, 1184), (896, 1600), (1600, 896)];

/// Within this many pixels of an input size in both directions, a photo is squeezed
/// to fill it (as `XFeat`'s own rounding down to multiples of 32 does). Further off, it
/// keeps its shape and the rest is padding.
const SQUEEZE_PX: usize = 32;

/// A prepared network input: `h` x `w` gray values 0 to 255, of which the photo fills
/// the top-left `content_h` x `content_w` and the rest repeats its edge pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub h: usize,
    pub w: usize,
    pub content_h: usize,
    pub content_w: usize,
    pub data: Vec<f32>,
}

/// The input size for a `w` x `h` photo: the orientation that fits, then the aspect
/// ratio closest to the photo's. Returns (height, width).
pub fn input_size(w: u32, h: u32) -> (usize, usize) {
    let aspect = |a: f64, b: f64| (a.max(1.0) / b.max(1.0)).ln();
    let photo = aspect(f64::from(w), f64::from(h));
    *INPUT_SIZES
        .iter()
        .filter(|(sh, sw)| (w >= h) == (sw >= sh))
        .min_by(|a, b| {
            let d = |s: &&(usize, usize)| (aspect(s.1 as f64, s.0 as f64) - photo).abs();
            d(a).total_cmp(&d(b))
        })
        .expect("an input size for each orientation")
}

/// Network input: mean of RGB, fitted to its [`input_size`] (squeezed when close,
/// else scaled down to fit, never up, and padded), values 0 to 255. Resizing happens
/// at 0 to 1 because `image` clamps float pixels to that range.
pub fn gray_input(image: &DynamicImage) -> Input {
    let rgb = image.to_rgb32f();
    let (w, h) = rgb.dimensions();
    let mut gray = image::ImageBuffer::<image::Luma<f32>, Vec<f32>>::new(w, h);
    for (x, y, p) in rgb.enumerate_pixels() {
        gray.put_pixel(x, y, image::Luma([(p[0] + p[1] + p[2]) / 3.0]));
    }
    let (ih, iw) = input_size(w, h);
    let s = (iw as f64 / f64::from(w.max(1)))
        .min(ih as f64 / f64::from(h.max(1)))
        .min(1.0);
    let fit = |v: u32, max: usize| ((f64::from(v) * s).round() as usize).clamp(1, max);
    let (mut cw, mut ch) = (fit(w, iw), fit(h, ih));
    if iw - cw < SQUEEZE_PX && ih - ch < SQUEEZE_PX {
        (cw, ch) = (iw, ih);
    }
    let gray = if (cw as u32, ch as u32) == (w, h) {
        gray
    } else {
        image::imageops::resize(&gray, cw as u32, ch as u32, FilterType::Triangle)
    };
    let src = gray.into_raw();
    let mut data = Vec::with_capacity(ih * iw);
    for y in 0..ih {
        let row = &src[y.min(ch - 1) * cw..][..cw];
        data.extend(row.iter().map(|v| v * 255.0));
        let edge = row[cw - 1] * 255.0;
        data.extend(std::iter::repeat_n(edge, iw - cw));
    }
    Input {
        h: ih,
        w: iw,
        content_h: ch,
        content_w: cw,
        data,
    }
}

/// Compiles the model for every input size now, so no request pays for it later.
pub fn warm_up() -> Result<()> {
    for (h, w) in INPUT_SIZES {
        plan(h, w)?;
    }
    Ok(())
}

/// Compiles the model for the one input size a working-size `w` x `h` image uses.
/// The browser build calls this rather than [`warm_up`]: four compiles there cost
/// seconds and memory a phone may not have.
pub fn warm_up_for(w: u32, h: u32) -> Result<()> {
    let (ih, iw) = input_size(w, h);
    plan(ih, iw).map(drop)
}

/// Keypoints and descriptors for one image.
pub fn detect_and_compute(image: &DynamicImage) -> Result<Vec<XFeature>> {
    detect(gray_input(image))
}

/// The same, from a prepared `h` x `w` gray tensor (values 0 to 255) that is all
/// photo: for checking parity with the Python reference at its own size.
pub fn detect_on_gray(h: usize, w: usize, data: Vec<f32>) -> Result<Vec<XFeature>> {
    detect(Input {
        h,
        w,
        content_h: h,
        content_w: w,
        data,
    })
}

/// Keypoints and descriptors from a prepared input. Keypoints in the padding are
/// dropped before the top-k; positions are fractions of the photo's part.
pub fn detect(input: Input) -> Result<Vec<XFeature>> {
    let (h, w, ch, cw) = (input.h, input.w, input.content_h, input.content_w);
    let tensor: Tensor = tract_ndarray::Array4::from_shape_vec((1, 1, h, w), input.data)?.into();
    let out = plan(h, w)?.run(tvec!(tensor.into()))?;
    let feats = out[0].to_plain_array_view::<f32>()?; // 1 x 64 x h/8 x w/8
    let heat = out[1].to_plain_array_view::<f32>()?; // 1 x 1 x h x w
    let rel = out[2].to_plain_array_view::<f32>()?; // 1 x 1 x h/8 x w/8
    let (fh, fw) = (h / 8, w / 8);
    let heat = heat.as_slice().context("heatmap layout")?;
    let rel = rel.as_slice().context("reliability layout")?;
    let feats = feats.as_slice().context("feature layout")?;

    // 5x5 non-maximum suppression over the heatmap, inside the photo's part.
    let r = NMS_KERNEL / 2;
    let mut kpts: Vec<(usize, usize)> = Vec::new();
    for y in 0..ch {
        for x in 0..cw {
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
            for v in &mut desc {
                *v /= n;
            }
            XFeature {
                pt: [x as f64 / cw as f64, y as f64 / ch as f64],
                score,
                desc,
            }
        })
        .collect())
}

/// Maps a keypoint at pixel (x, y) of the `h` x `w` input to source coordinates of a
/// `th` x `tw` map, as `XFeat`'s `InterpolateSparse2d` + `grid_sample(align_corners=False)` do.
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

/// Bicubic convolution weights with A = -0.75 (`PyTorch`'s `grid_sample`).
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic "rock": gray blocks at several scales, no drawing crate needed.
    fn texture(w: u32, h: u32, seed: u64) -> DynamicImage {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut v = vec![128.0f32; (w * h) as usize];
        for cell in [48u32, 24, 12, 6] {
            for by in (0..h).step_by(cell as usize) {
                for bx in (0..w).step_by(cell as usize) {
                    let d = (next() % 97) as f32 - 48.0;
                    for y in by..(by + cell).min(h) {
                        for x in bx..(bx + cell).min(w) {
                            v[(y * w + x) as usize] += d * 0.6;
                        }
                    }
                }
            }
        }
        DynamicImage::ImageLuma8(image::GrayImage::from_fn(w, h, |x, y| {
            image::Luma([v[(y * w + x) as usize].clamp(0.0, 255.0) as u8])
        }))
    }

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb(rgb)))
    }

    #[test]
    fn every_photo_shape_gets_one_of_four_input_sizes() {
        // Phone photos at the working size, both ways up.
        assert_eq!(input_size(1600, 1200), (1184, 1600));
        assert_eq!(input_size(1200, 1600), (1600, 1184));
        assert_eq!(input_size(1600, 1205), (1184, 1600)); // Pixel, 4080 x 3072
        assert_eq!(input_size(1600, 900), (896, 1600));
        assert_eq!(input_size(900, 1600), (1600, 896));
        // Square goes landscape; 3:2 is nearer 4:3; very wide is nearer 16:9.
        assert_eq!(input_size(1200, 1200), (1184, 1600));
        assert_eq!(input_size(1600, 1066), (1184, 1600));
        assert_eq!(input_size(1600, 600), (896, 1600));
        assert_eq!(input_size(1, 1), (1184, 1600));
        // Whatever the shape, only the four sizes come out.
        let mut seen = std::collections::BTreeSet::new();
        for w in (1..=1600).step_by(37) {
            for h in (1..=1600).step_by(41) {
                seen.insert(input_size(w, h));
            }
        }
        assert_eq!(seen.len(), 4);
        assert!(seen.iter().all(|s| INPUT_SIZES.contains(s)));
        for (h, w) in INPUT_SIZES {
            assert_eq!((h % 32, w % 32), (0, 0), "XFeat needs multiples of 32");
        }
    }

    #[test]
    fn a_phone_photo_is_squeezed_as_before_fixed_sizes() {
        // 1600 x 1200 used to become 1600 x 1184 (rounding down to 32); it still does.
        let x = gray_input(&solid(1600, 1200, [200, 100, 0]));
        assert_eq!(
            (x.h, x.w, x.content_h, x.content_w),
            (1184, 1600, 1184, 1600)
        );
        assert_eq!(x.data.len(), 1184 * 1600);
        assert!(
            x.data.iter().all(|v| (v - 100.0).abs() < 0.5),
            "{}",
            x.data[0]
        );
        let x = gray_input(&solid(900, 1600, [30, 30, 30]));
        assert_eq!((x.h, x.w, x.content_h, x.content_w), (1600, 896, 1600, 896));
    }

    #[test]
    fn an_odd_shape_keeps_its_aspect_and_is_padded_with_its_edge() {
        // Square: scaled to 1184 x 1184, then 416 columns of padding on the right.
        let mut img = image::RgbImage::from_pixel(1200, 1200, image::Rgb([0, 0, 0]));
        for y in 0..1200 {
            for x in 1100..1200 {
                img.put_pixel(x, y, image::Rgb([90, 90, 90]));
            }
        }
        let x = gray_input(&DynamicImage::ImageRgb8(img));
        assert_eq!(
            (x.h, x.w, x.content_h, x.content_w),
            (1184, 1600, 1184, 1184)
        );
        for y in [0, 600, 1183] {
            let row = &x.data[y * 1600..(y + 1) * 1600];
            assert!(row[..1000].iter().all(|&v| v < 0.5));
            assert!(
                row[1184..].iter().all(|&v| (v - 90.0).abs() < 0.5),
                "padding repeats the edge"
            );
        }
    }

    #[test]
    fn a_small_photo_is_padded_not_enlarged() {
        let x = gray_input(&solid(70, 40, [200, 100, 0]));
        assert_eq!((x.h, x.w, x.content_h, x.content_w), (896, 1600, 40, 70));
        assert!(x.data.iter().all(|v| (v - 100.0).abs() < 0.5));
        // Bottom rows repeat the last photo row too.
        let x = gray_input(&solid(1, 1, [255, 255, 255]));
        assert_eq!((x.content_h, x.content_w), (1, 1));
        assert!(x.data.iter().all(|v| (v - 255.0).abs() < 0.5));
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
    fn no_keypoint_comes_from_the_padding() {
        // Rock texture in the top-left 300 x 200 of a padded input: every keypoint is a
        // fraction of that part, so inside 0..1.
        let img = texture(300, 200, 3);
        let x = gray_input(&img);
        assert_eq!((x.content_h, x.content_w), (200, 300));
        let f = detect(x).unwrap();
        assert!(f.len() > 100, "{}", f.len());
        assert!(
            f.iter()
                .all(|k| (0.0..1.0).contains(&k.pt[0]) && (0.0..1.0).contains(&k.pt[1]))
        );
    }

    #[test]
    fn runs_on_a_small_image_with_unit_descriptors_best_first() {
        let f = detect_and_compute(&texture(320, 256, 3)).unwrap();
        assert!(f.len() > 100, "{}", f.len());
        assert!(
            f.iter()
                .all(|x| (x.desc.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-3)
        );
        assert!(f.windows(2).all(|p| p[0].score >= p[1].score));
    }

    #[test]
    fn is_deterministic() {
        let img = texture(320, 256, 4);
        assert_eq!(
            detect_and_compute(&img).unwrap(),
            detect_and_compute(&img).unwrap()
        );
    }

    #[test]
    fn warm_up_compiles_every_input_size() {
        warm_up().unwrap();
        for (h, w) in INPUT_SIZES {
            let t = std::time::Instant::now();
            plan(h, w).unwrap();
            assert!(t.elapsed().as_millis() < 50, "{h} x {w} was not cached");
        }
    }
}
