//! Keypoints and binary descriptors: FAST corners with upright BRIEF, over a small
//! scale pyramid. Pure Rust, deterministic.
//!
//! This is the baseline matcher. Photos of a wall are taken upright, so
//! descriptors skip rotation, which keeps them more distinctive. The pyramid
//! covers the change in scale between a photo from the base and one from
//! further back.

use anyhow::{Context, Result};
use climbid_engine_topo::photo::{MAX_PIXELS, check_pixels};
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use std::path::Path;

/// Long side of the working image in pixels.
pub const WORK_SIZE: u32 = 1600;
const LEVELS: [f32; 4] = [
    1.0,
    std::f32::consts::FRAC_1_SQRT_2,
    0.5,
    0.5 * std::f32::consts::FRAC_1_SQRT_2,
];
const PATCH_RADIUS: i32 = 15;
const FAST_THRESHOLD: u8 = 18;
const CELL: u32 = 24; // grid cell for spreading keypoints, in level pixels
const PER_LEVEL: usize = 2500;

/// One keypoint: position as fractions of the upright image, and a 256-bit descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Feature {
    pub pt: [f64; 2],
    pub level: u8,
    pub desc: [u64; 4],
}

/// Features of one photo, plus the working image (for overlays).
pub struct PhotoFeatures {
    pub width: u32,
    pub height: u32,
    pub features: Vec<Feature>,
    pub image: DynamicImage,
}

/// Loads a photo upright (EXIF orientation applied) and scaled so its long side is `WORK_SIZE`.
pub fn load_upright(path: &Path) -> Result<DynamicImage> {
    let reader = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .with_guessed_format()?;
    decode_upright(reader).with_context(|| format!("decoding {}", path.display()))
}

/// As [`load_upright`], for a photo held in memory.
pub fn load_upright_bytes(bytes: &[u8]) -> Result<DynamicImage> {
    let reader = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    decode_upright(reader).context("decoding photo")
}

/// Decoder limits: no single allocation over a [`MAX_PIXELS`] RGBA buffer. The
/// `image` crate's default is 512 MiB per allocation, which a few concurrent
/// requests on a small server could still turn into an out-of-memory kill.
fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 4);
    limits
}

fn decode_upright<R: std::io::BufRead + std::io::Seek>(
    mut reader: ImageReader<R>,
) -> Result<DynamicImage> {
    reader.limits(decode_limits());
    let mut dec = reader.into_decoder()?;
    // The header's claimed size, checked before any pixels are decoded.
    let (w, h) = dec.dimensions();
    check_pixels(w, h)?;
    let orientation = dec.orientation()?;
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    let long = img.width().max(img.height());
    if long > WORK_SIZE {
        let s = WORK_SIZE as f32 / long as f32;
        img = img.resize_exact(
            (img.width() as f32 * s).round() as u32,
            (img.height() as f32 * s).round() as u32,
            FilterType::Triangle,
        );
    }
    Ok(img)
}

pub fn extract_path(path: &Path) -> Result<PhotoFeatures> {
    let image = load_upright(path)?;
    Ok(extract(image))
}

pub fn extract(image: DynamicImage) -> PhotoFeatures {
    let gray = image.to_luma8();
    let (w, h) = gray.dimensions();
    let pairs = test_pairs();
    let mut features = Vec::new();
    for (li, &s) in LEVELS.iter().enumerate() {
        let lw = ((w as f32) * s).round() as u32;
        let lh = ((h as f32) * s).round() as u32;
        if lw < 4 * PATCH_RADIUS as u32 || lh < 4 * PATCH_RADIUS as u32 {
            break;
        }
        let level = if li == 0 {
            gray.clone()
        } else {
            image::imageops::resize(&gray, lw, lh, FilterType::Triangle)
        };
        let smooth = imageproc::filter::gaussian_blur_f32(&level, 1.4);
        for (x, y) in spread_corners(&level) {
            let desc = describe(&smooth, x as i32, y as i32, &pairs);
            features.push(Feature {
                pt: [(x as f64 + 0.5) / lw as f64, (y as f64 + 0.5) / lh as f64],
                level: li as u8,
                desc,
            });
        }
    }
    PhotoFeatures {
        width: w,
        height: h,
        features,
        image,
    }
}

/// FAST-9 corners, best per grid cell, the strongest `PER_LEVEL` overall.
fn spread_corners(img: &GrayImage) -> Vec<(u32, u32)> {
    let (w, h) = img.dimensions();
    let margin = PATCH_RADIUS as u32 + 3;
    let corners = imageproc::corners::corners_fast9(img, FAST_THRESHOLD);
    let cols = w.div_ceil(CELL) as usize;
    let rows = h.div_ceil(CELL) as usize;
    let mut best: Vec<Option<(f32, u32, u32)>> = vec![None; cols * rows];
    for c in corners {
        if c.x < margin || c.y < margin || c.x >= w - margin || c.y >= h - margin {
            continue;
        }
        let i = (c.y / CELL) as usize * cols + (c.x / CELL) as usize;
        if best[i].is_none_or(|(s, _, _)| c.score > s) {
            best[i] = Some((c.score, c.x, c.y));
        }
    }
    let mut kept: Vec<(f32, u32, u32)> = best.into_iter().flatten().collect();
    kept.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
    kept.truncate(PER_LEVEL);
    kept.into_iter().map(|(_, x, y)| (x, y)).collect()
}

/// 256 point pairs in the 31x31 patch, Gaussian around the centre (sigma about 6.6),
/// from a fixed seed so every photo uses the same tests.
fn test_pairs() -> Vec<[(i32, i32); 2]> {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let mut gauss = || loop {
        // Irwin-Hall approximation of a normal: sum of 12 uniforms minus 6.
        let z: f64 = (0..12).map(|_| rng.unit()).sum::<f64>() - 6.0;
        let v = (z * 6.6).round() as i32;
        if v.abs() <= PATCH_RADIUS {
            return v;
        }
    };
    (0..256)
        .map(|_| [(gauss(), gauss()), (gauss(), gauss())])
        .collect()
}

fn describe(img: &GrayImage, x: i32, y: i32, pairs: &[[(i32, i32); 2]]) -> [u64; 4] {
    let px = |dx: i32, dy: i32| img.get_pixel((x + dx) as u32, (y + dy) as u32).0[0];
    let mut d = [0u64; 4];
    for (i, [(ax, ay), (bx, by)]) in pairs.iter().enumerate() {
        if px(*ax, *ay) < px(*bx, *by) {
            d[i / 64] |= 1 << (i % 64);
        }
    }
    d
}

pub fn hamming(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    (0..4).map(|i| (a[i] ^ b[i]).count_ones()).sum()
}

/// A tentative correspondence between feature `a` in one photo and `b` in the other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub distance: u32,
}

/// Mutual nearest neighbours that pass Lowe's ratio test.
pub fn match_features(a: &[Feature], b: &[Feature], ratio: f32, max_distance: u32) -> Vec<Match> {
    let nearest = |from: &[Feature], to: &[Feature]| -> Vec<Option<(usize, u32)>> {
        from.iter()
            .map(|f| {
                let (mut i1, mut d1, mut d2) = (usize::MAX, u32::MAX, u32::MAX);
                for (j, g) in to.iter().enumerate() {
                    let d = hamming(&f.desc, &g.desc);
                    if d < d1 {
                        (d2, d1, i1) = (d1, d, j);
                    } else if d < d2 {
                        d2 = d;
                    }
                }
                (i1 != usize::MAX && d1 <= max_distance && (d1 as f32) < ratio * d2 as f32)
                    .then_some((i1, d1))
            })
            .collect()
    };
    let ab = nearest(a, b);
    let ba = nearest(b, a);
    ab.iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let (j, d) = (*m)?;
            (ba[j].map(|(k, _)| k) == Some(i)).then_some(Match {
                a: a[i].pt,
                b: b[j].pt,
                distance: d,
            })
        })
        .collect()
}

/// Small deterministic PRNG (xorshift64*), so runs are repeatable.
#[derive(Clone)]
pub struct XorShift(pub u64);

impl XorShift {
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

/// Test helpers for this crate's and other crates' tests.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod tests_support {
    use super::*;

    /// A synthetic "rock": deterministic blotches at many scales.
    pub fn texture(w: u32, h: u32, seed: u64) -> DynamicImage {
        let mut rng = XorShift(seed);
        let mut img = image::RgbImage::from_pixel(w, h, image::Rgb([128, 110, 100]));
        for _ in 0..900 {
            let (cx, cy) = (rng.below(w as usize) as i32, rng.below(h as usize) as i32);
            let r = 2 + rng.below(18) as i32;
            let v = rng.below(255) as u8;
            imageproc::drawing::draw_filled_circle_mut(
                &mut img,
                (cx, cy),
                r,
                image::Rgb([v, v / 2 + 60, v / 3 + 50]),
            );
        }
        DynamicImage::ImageRgb8(img)
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::texture;
    use super::*;
    use climbid_engine_topo::photo::testing::{claim_size, jpeg};

    #[test]
    fn refuses_a_header_claiming_too_many_pixels() {
        // About 2 KB of file claiming 20,000 x 30,000 (600 MP).
        let bytes = claim_size(&jpeg(64, 48, None), 20_000, 30_000);
        let e = format!("{:#}", load_upright_bytes(&bytes).unwrap_err());
        assert!(e.contains("megapixel limit"), "{e}");

        let dir = std::env::temp_dir().join(format!("climbid-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.jpg");
        std::fs::write(&path, &bytes).unwrap();
        let e = format!("{:#}", load_upright(&path).unwrap_err());
        std::fs::remove_dir_all(&dir).ok();
        assert!(e.contains("megapixel limit"), "{e}");
    }

    #[test]
    fn decodes_a_photo_within_the_limit() {
        let img = load_upright_bytes(&jpeg(64, 48, None)).unwrap();
        assert_eq!((img.width(), img.height()), (64, 48));
    }

    #[test]
    fn same_image_matches_itself_at_the_same_places() {
        let f = extract(texture(800, 600, 7));
        assert!(f.features.len() > 300, "{}", f.features.len());
        let m = match_features(&f.features, &f.features, 0.8, 64);
        assert!(m.len() > 200);
        assert!(m.iter().all(|m| m.a == m.b));
    }

    #[test]
    fn different_textures_share_no_geometry() {
        let a = extract(texture(800, 600, 7));
        let b = extract(texture(800, 600, 99));
        let m = match_features(&a.features, &b.features, 0.8, 64);
        let px = |p: [f64; 2]| [p[0] * 800.0, p[1] * 600.0];
        let pairs: Vec<_> = m.iter().map(|m| (px(m.a), px(m.b))).collect();
        let inliers =
            crate::homography::ransac(&pairs, 4.0, 1000, 1).map_or(0, |f| f.inliers.len());
        assert!(inliers < 16, "{inliers} inliers between unrelated images");
    }

    #[test]
    fn recovers_a_known_warp() {
        let a = texture(800, 600, 7);
        let truth =
            nalgebra::Matrix3::new(0.85, 0.06, 40.0, -0.04, 0.9, 30.0, 0.00008, 0.00003, 1.0);
        let inv = truth.try_inverse().unwrap();
        let m: [f32; 9] = std::array::from_fn(|i| (truth[(i / 3, i % 3)] / truth[(2, 2)]) as f32);
        let proj = imageproc::geometric_transformations::Projection::from_matrix(m).unwrap();
        let b = imageproc::geometric_transformations::warp(
            &a.to_rgb8(),
            proj,
            imageproc::geometric_transformations::Interpolation::Bilinear,
            imageproc::geometric_transformations::Border::Constant(image::Rgb([0, 0, 0])),
        );
        let (fa, fb) = (extract(a), extract(DynamicImage::ImageRgb8(b)));
        let matches = match_features(&fa.features, &fb.features, 0.8, 64);
        let px = |p: [f64; 2]| [p[0] * 800.0, p[1] * 600.0];
        let pairs: Vec<_> = matches.iter().map(|m| (px(m.a), px(m.b))).collect();
        let fit = crate::homography::ransac(&pairs, 3.0, 1000, 1).unwrap();
        assert!(fit.inliers.len() > 100, "{}", fit.inliers.len());
        let h = crate::homography::Homography(truth);
        for p in [[200.0, 150.0], [600.0, 450.0], [400.0, 300.0]] {
            let err = fit.h.error(p, h.apply(p).unwrap());
            assert!(err < 2.0, "{err}");
        }
        let _ = inv;
    }
}
