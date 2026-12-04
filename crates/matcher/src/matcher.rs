//! One photo's XFeat features, cached by photo hash, and matching two photos.

use crate::features::{self, Match, load_upright};
use crate::xfeat::{self, XFeature};
use anyhow::{Context, Result};
use image::DynamicImage;
use std::path::Path;

/// One photo, upright at working size, with its XFeat features (CVPR 2024).
pub struct Extracted {
    /// The working image; None when the features came from the cache.
    pub image: Option<DynamicImage>,
    pub width: u32,
    pub height: u32,
    pub features: Vec<XFeature>,
}

impl Extracted {
    pub fn from_path(path: &Path) -> Result<Self> {
        Self::from_image(load_upright(path)?)
    }

    /// From a photo held in memory (a JPEG upload), without touching disk.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Self::from_image(features::load_upright_bytes(bytes)?)
    }

    pub fn from_image(image: DynamicImage) -> Result<Self> {
        let (width, height) = (image.width(), image.height());
        let features = xfeat::detect_and_compute(&image)?;
        Ok(Self {
            image: Some(image),
            width,
            height,
            features,
        })
    }

    /// Features from `cache` when there, else extracted from the photo and written there.
    /// The file name carries the photo's hash, so an edited photo never reuses stale
    /// features.
    pub fn cached(path: &Path, sha256: &str, cache: &Path) -> Result<Self> {
        let file = cache.join(format!("{sha256}.xfeat"));
        if let Ok(bytes) = std::fs::read(&file)
            && let Some(x) = decode(&bytes)
        {
            return Ok(x);
        }
        let x = Self::from_path(path)?;
        std::fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;
        let tmp = file.with_extension("xfeat.tmp");
        std::fs::write(&tmp, encode(&x)).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &file)?;
        Ok(x)
    }

    /// Keeps only the features whose position (fractions of the image) passes `keep`.
    pub fn retain(&mut self, keep: impl Fn([f64; 2]) -> bool) {
        self.features.retain(|x| keep(x.pt));
    }

    pub fn len(&self) -> usize {
        self.features.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Tentative matches between two photos: mutual nearest neighbours by cosine similarity.
pub fn match_pair(a: &Extracted, b: &Extracted) -> Vec<Match> {
    xfeat::match_xfeat(&a.features, &b.features, xfeat::MIN_COSSIM)
}

const MAGIC: &[u8; 4] = b"XF01";

/// Cache layout (little endian): magic, width, height, count, then per feature
/// x, y (fractions), score and the 64 descriptor floats.
fn encode(x: &Extracted) -> Vec<u8> {
    let f = &x.features;
    let mut out = Vec::with_capacity(16 + f.len() * 67 * 4);
    out.extend_from_slice(MAGIC);
    for v in [x.width, x.height, f.len() as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for k in f {
        for v in [k.pt[0] as f32, k.pt[1] as f32, k.score]
            .iter()
            .chain(&k.desc)
        {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn decode(b: &[u8]) -> Option<Extracted> {
    if b.len() < 16 || &b[..4] != MAGIC {
        return None;
    }
    let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (width, height, n) = (u(4), u(8), u(12) as usize);
    let body = &b[16..];
    if body.len() != n * 67 * 4 {
        return None;
    }
    let floats: Vec<f32> = body
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    let feats = floats
        .as_chunks::<67>()
        .0
        .iter()
        .map(|c| XFeature {
            pt: [c[0] as f64, c[1] as f64],
            score: c[2],
            desc: c[3..].to_vec(),
        })
        .collect();
    Some(Extracted {
        image: None,
        width,
        height,
        features: feats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_round_trips() {
        let x =
            Extracted::from_image(crate::features::tests_support::texture(320, 256, 5)).unwrap();
        let y = decode(&encode(&x)).unwrap();
        assert_eq!((y.width, y.height, y.len()), (320, 256, x.len()));
        let (a, b) = (&x.features, &y.features);
        assert_eq!(a[7].desc, b[7].desc);
        assert!((a[7].pt[0] - b[7].pt[0]).abs() < 1e-6);
        assert!(decode(b"nope").is_none());
    }

    /// Photo-wide RANSAC fit over XFeat matches, with points in pixels of an 800 x 600 image.
    fn fit(a: &Extracted, b: &Extracted, px_thresh: f64) -> Option<crate::homography::RansacFit> {
        let px = |p: [f64; 2]| [p[0] * 800.0, p[1] * 600.0];
        let pairs: Vec<_> = match_pair(a, b)
            .iter()
            .map(|m| (px(m.a), px(m.b)))
            .collect();
        crate::homography::ransac(&pairs, px_thresh, 1000, 1)
    }

    #[test]
    fn different_textures_share_no_geometry() {
        use crate::features::tests_support::texture;
        let a = Extracted::from_image(texture(800, 600, 7)).unwrap();
        let b = Extracted::from_image(texture(800, 600, 99)).unwrap();
        let inliers = fit(&a, &b, 4.0).map_or(0, |f| f.inliers.len());
        assert!(inliers < 16, "{inliers} inliers between unrelated images");
    }

    #[test]
    fn recovers_a_known_warp() {
        let a = crate::features::tests_support::texture(800, 600, 7);
        let truth =
            nalgebra::Matrix3::new(0.85, 0.06, 40.0, -0.04, 0.9, 30.0, 0.00008, 0.00003, 1.0);
        let m: [f32; 9] = std::array::from_fn(|i| (truth[(i / 3, i % 3)] / truth[(2, 2)]) as f32);
        let proj = imageproc::geometric_transformations::Projection::from_matrix(m).unwrap();
        let b = imageproc::geometric_transformations::warp(
            &a.to_rgb8(),
            proj,
            imageproc::geometric_transformations::Interpolation::Bilinear,
            imageproc::geometric_transformations::Border::Constant(image::Rgb([0, 0, 0])),
        );
        let fa = Extracted::from_image(a).unwrap();
        let fb = Extracted::from_image(DynamicImage::ImageRgb8(b)).unwrap();
        let fit = fit(&fa, &fb, 3.0).unwrap();
        assert!(fit.inliers.len() > 100, "{}", fit.inliers.len());
        let h = crate::homography::Homography(truth);
        for p in [[200.0, 150.0], [600.0, 450.0], [400.0, 300.0]] {
            let err = fit.h.error(p, h.apply(p).unwrap());
            assert!(err < 2.0, "{err}");
        }
    }
}
