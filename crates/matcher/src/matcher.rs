//! One photo's `XFeat` features, cached by photo hash, and matching two photos.

use crate::descriptors::{self, Descriptors};
use crate::features::Match;
#[cfg(feature = "native")]
use crate::features::{self, load_upright};
use crate::xfeat::{self, XFeature};
#[cfg(feature = "native")]
use anyhow::Context;
use anyhow::Result;
use image::DynamicImage;
#[cfg(feature = "native")]
use std::path::Path;

/// One photo, upright at working size, with its `XFeat` features (CVPR 2024), stored
/// flat: positions, scores and descriptors in parallel arrays, best score first.
#[derive(Clone)]
pub struct Extracted {
    /// The working image; None when the features came from the cache.
    pub image: Option<DynamicImage>,
    pub width: u32,
    pub height: u32,
    /// Keypoint positions as fractions of the image.
    points: Vec<[f32; 2]>,
    scores: Vec<f32>,
    descriptors: Descriptors,
}

impl Extracted {
    #[cfg(feature = "native")]
    pub fn from_path(path: &Path) -> Result<Self> {
        Self::from_image(load_upright(path)?)
    }

    /// From a photo held in memory (a JPEG upload), without touching disk.
    #[cfg(feature = "native")]
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Self::from_image(features::load_upright_bytes(bytes)?)
    }

    /// Features of `image` shrunk to `scale` of its size, at most
    /// [`scaled_budget`] of them: a reference as a photo from farther back sees it.
    pub fn shrunk(image: &DynamicImage, scale: f64) -> Result<Self> {
        let mut x = Self::from_image(shrink(image, scale))?;
        x.image = None;
        x.keep_best(scaled_budget(scale));
        Ok(x)
    }

    pub fn from_image(image: DynamicImage) -> Result<Self> {
        let (width, height) = (image.width(), image.height());
        let features = xfeat::detect_and_compute(&image)?;
        let mut x = Self::from_features(width, height, &features);
        x.image = Some(image);
        Ok(x)
    }

    /// From detector output, without the image.
    pub fn from_features(width: u32, height: u32, features: &[XFeature]) -> Self {
        Self {
            image: None,
            width,
            height,
            points: features
                .iter()
                .map(|f| [f.pt[0] as f32, f.pt[1] as f32])
                .collect(),
            scores: features.iter().map(|f| f.score).collect(),
            descriptors: Descriptors::from_rows(features.iter().map(|f| f.desc.as_slice())),
        }
    }

    /// From features a phone extracted itself ([`climbid_engine_extract::wire`]).
    /// Gives exactly what [`Self::from_features`] gives for the same network output.
    pub fn from_wire(f: climbid_engine_extract::wire::Features) -> Self {
        Self {
            image: None,
            width: f.width,
            height: f.height,
            points: (0..f.len())
                .map(|i| {
                    let [x, y] = f.point(i);
                    [x as f32, y as f32]
                })
                .collect(),
            descriptors: Descriptors::from_quantized(f.values, f.scales),
            scores: f.scores,
        }
    }

    #[cfg(feature = "native")]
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

    #[cfg(feature = "native")]
    /// As [`Self::cached`], and also the features of the photo shrunk to each of
    /// `scales` (of its working size), cached beside them. Decodes the photo at
    /// most once, and only when something isn't cached yet.
    pub fn cached_scales(
        path: &Path,
        sha256: &str,
        cache: &Path,
        scales: &[f64],
    ) -> Result<(Self, Vec<Self>)> {
        let mut image: Option<DynamicImage> = None;
        let mut get = |file: &Path, scale: f64| -> Result<Self> {
            if let Ok(bytes) = std::fs::read(file)
                && let Some(x) = decode(&bytes)
            {
                return Ok(x);
            }
            if image.is_none() {
                image = Some(load_upright(path)?);
            }
            let full = image.as_ref().expect("just loaded");
            let x = if scale >= 1.0 {
                Self::from_image(full.clone())?
            } else {
                Self::shrunk(full, scale)?
            };
            std::fs::create_dir_all(cache)
                .with_context(|| format!("creating {}", cache.display()))?;
            let tmp = file.with_extension("xfeat.tmp");
            std::fs::write(&tmp, encode(&x))
                .with_context(|| format!("writing {}", tmp.display()))?;
            std::fs::rename(&tmp, file)?;
            Ok(x)
        };
        let full = get(&cache.join(format!("{sha256}.xfeat")), 1.0)?;
        let copies = scales
            .iter()
            .map(|&s| {
                let pct = (s * 100.0).round() as u32;
                let k = scaled_budget(s);
                get(&cache.join(format!("{sha256}-x{pct}-k{k}.xfeat")), s).map(|mut x| {
                    x.image = None;
                    x
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((full, copies))
    }

    /// The features exactly as held, for an offline bundle (issue 167): width,
    /// height and count as `u32`, then per feature x, y (fractions), score and
    /// descriptor scale as `f32`, then every feature's [`descriptors::DIM`] `i8`
    /// values. Little endian. 80 bytes a feature. Unlike the wire format, which
    /// rounds positions to pixels, this gives back the very same numbers, so a
    /// phone matches against exactly what the server does.
    pub fn to_exact_bytes(&self) -> Vec<u8> {
        let n = self.len();
        let (q, scales) = self.descriptors.raw();
        let mut out = Vec::with_capacity(12 + n * (16 + descriptors::DIM));
        for v in [self.width, self.height, n as u32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for i in 0..n {
            let [x, y] = self.points[i];
            for v in [x, y, self.scores[i], scales[i]] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out.extend(q.iter().map(|v| v.to_le_bytes()[0]));
        out
    }

    /// Reads [`Self::to_exact_bytes`]. None when the bytes aren't that layout.
    pub fn from_exact_bytes(b: &[u8]) -> Option<Self> {
        let u = |i: usize| {
            b.get(i..i + 4)
                .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        };
        let (width, height, n) = (u(0)?, u(4)?, u(8)? as usize);
        let rows = n.checked_mul(16)?;
        let values = n.checked_mul(descriptors::DIM)?;
        if b.len() != 12usize.checked_add(rows)?.checked_add(values)? {
            return None;
        }
        let floats: Vec<f32> = b[12..12 + rows]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        let rows = floats.as_chunks::<4>().0;
        if rows
            .iter()
            .any(|r| r.iter().any(|v| !v.is_finite()) || r[3] < 0.0)
        {
            return None;
        }
        let q: Vec<i8> = b[12 + n * 16..]
            .iter()
            .map(|&v| i8::from_le_bytes([v]))
            .collect();
        Some(Self {
            image: None,
            width,
            height,
            points: rows.iter().map(|r| [r[0], r[1]]).collect(),
            scores: rows.iter().map(|r| r[2]).collect(),
            descriptors: Descriptors::from_quantized(q, rows.iter().map(|r| r[3]).collect()),
        })
    }

    /// Keeps only the features whose position (fractions of the image) passes `keep`.
    pub fn retain(&mut self, keep: impl Fn([f64; 2]) -> bool) {
        let mask: Vec<bool> = (0..self.len()).map(|i| keep(self.point(i))).collect();
        let mut it = mask.iter();
        self.points.retain(|_| *it.next().unwrap());
        let mut it = mask.iter();
        self.scores.retain(|_| *it.next().unwrap());
        self.points.shrink_to_fit();
        self.scores.shrink_to_fit();
        self.descriptors.retain_mask(&mask);
    }

    /// Keeps only the `n` best-scoring features (they are held best first).
    pub fn keep_best(&mut self, n: usize) {
        if n >= self.len() {
            return;
        }
        let mask: Vec<bool> = (0..self.len()).map(|i| i < n).collect();
        self.points.truncate(n);
        self.scores.truncate(n);
        self.points.shrink_to_fit();
        self.scores.shrink_to_fit();
        self.descriptors.retain_mask(&mask);
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Position of feature `i`, as fractions of the image.
    pub fn point(&self, i: usize) -> [f64; 2] {
        let [x, y] = self.points[i];
        [f64::from(x), f64::from(y)]
    }

    /// Detection score of feature `i`: higher is a sharper, stronger corner.
    pub fn score(&self, i: usize) -> f32 {
        self.scores[i]
    }

    pub fn descriptors(&self) -> &Descriptors {
        &self.descriptors
    }

    /// Heap bytes held by the features (not the working image).
    pub fn feature_bytes(&self) -> usize {
        self.points.capacity() * 8 + self.scores.capacity() * 4 + self.descriptors.heap_bytes()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Features kept for a reference copy shrunk to `scale`: the full budget times
/// the copy's share of the area, so a copy has the feature density of the photo
/// and costs about that share of a full comparison (and of download size).
pub fn scaled_budget(scale: f64) -> usize {
    (climbid_engine_extract::xfeat::TOP_K as f64 * scale * scale).round() as usize
}

/// `image` shrunk to `scale` of its size (at least 1 pixel a side), as a photo
/// of the same rock taken from farther back would show it.
pub fn shrink(image: &DynamicImage, scale: f64) -> DynamicImage {
    let side = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    image.resize_exact(
        side(image.width()),
        side(image.height()),
        image::imageops::FilterType::Triangle,
    )
}

/// Tentative matches between two photos: mutual nearest neighbours by cosine similarity,
/// in order of `a`'s features.
pub fn match_pair(a: &Extracted, b: &Extracted) -> Vec<Match> {
    descriptors::mutual_nearest(&a.descriptors, &b.descriptors, xfeat::MIN_COSSIM)
        .into_iter()
        .map(|(i, j, s)| Match {
            a: a.point(i),
            b: b.point(j),
            distance: ((1.0 - s) * 1000.0) as u32,
        })
        .collect()
}

/// Features of `a` among its best-scoring [`PRESCREEN_K`] that have a close neighbour
/// in `b`: a quick look at whether two photos might share rock, at about a sixteenth
/// of the cost of [`match_pair`].
pub fn prescreen(a: &Extracted, b: &Extracted) -> usize {
    descriptors::count_close(
        &a.descriptors,
        PRESCREEN_K,
        &b.descriptors,
        xfeat::MIN_COSSIM,
    )
}

/// Features [`prescreen`] looks at. They come first because features are kept best
/// score first.
pub const PRESCREEN_K: usize = 256;

#[cfg(feature = "native")]
const MAGIC: &[u8; 4] = b"XF01";

#[cfg(feature = "native")]
/// Cache layout (little endian): magic, width, height, count, then per feature
/// x, y (fractions), score and the 64 descriptor floats.
/// Descriptors are written as floats after quantizing, so reading them back gives the
/// same quantized values, and the format stays the one older builds wrote and read.
fn encode(x: &Extracted) -> Vec<u8> {
    let n = x.len();
    let mut out = Vec::with_capacity(16 + n * 67 * 4);
    out.extend_from_slice(MAGIC);
    for v in [x.width, x.height, n as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for i in 0..n {
        let [px, py] = x.points[i];
        for v in [px, py, x.scores[i]].iter().chain(&x.descriptors.row(i)) {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

#[cfg(feature = "native")]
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
    let rows = floats.as_chunks::<67>().0;
    Some(Extracted {
        image: None,
        width,
        height,
        points: rows.iter().map(|c| [c[0], c[1]]).collect(),
        scores: rows.iter().map(|c| c[2]).collect(),
        descriptors: Descriptors::from_rows(rows.iter().map(|c| &c[3..])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_photo_matches_itself() {
        let x =
            Extracted::from_image(crate::features::tests_support::texture(320, 256, 3)).unwrap();
        assert!(x.len() > 100, "{}", x.len());
        assert_eq!(match_pair(&x, &x).len(), x.len());
    }

    /// Features sent by a phone give the matcher exactly what extracting the same
    /// photo here does: same points, scores and quantized descriptors, so the same
    /// matches and verdicts.
    #[test]
    fn features_from_the_wire_equal_features_extracted_here() {
        for (w, h, seed) in [(320, 256, 5), (200, 300, 6), (1600, 1200, 7)] {
            let img = crate::features::tests_support::texture(w, h, seed);
            let here = Extracted::from_image(img.clone()).unwrap();
            let bytes = climbid_engine_extract::extract_image(&img).unwrap();
            let sent = Extracted::from_wire(climbid_engine_extract::wire::decode(&bytes).unwrap());
            assert_eq!((sent.width, sent.height), (here.width, here.height));
            assert_eq!(sent.points, here.points);
            assert_eq!(sent.scores, here.scores);
            assert_eq!(sent.descriptors, here.descriptors);
            let other =
                Extracted::from_image(crate::features::tests_support::texture(w, h, seed + 10))
                    .unwrap();
            assert_eq!(match_pair(&sent, &here).len(), here.len());
            assert_eq!(match_pair(&sent, &other), match_pair(&here, &other));
            assert_eq!(prescreen(&sent, &other), prescreen(&here, &other));
        }
    }

    #[test]
    fn exact_bytes_give_back_the_very_same_features() {
        let mut x =
            Extracted::from_image(crate::features::tests_support::texture(320, 256, 8)).unwrap();
        x.retain(|p| p[0] < 0.7);
        let b = x.to_exact_bytes();
        assert_eq!(b.len(), 12 + x.len() * 80);
        let y = Extracted::from_exact_bytes(&b).unwrap();
        assert_eq!((y.width, y.height), (x.width, x.height));
        assert_eq!(y.points, x.points);
        assert_eq!(y.scores, x.scores);
        assert_eq!(y.descriptors, x.descriptors);
        let other =
            Extracted::from_image(crate::features::tests_support::texture(320, 256, 9)).unwrap();
        assert_eq!(match_pair(&y, &other), match_pair(&x, &other));
        assert!(y.image.is_none());
    }

    #[test]
    fn exact_bytes_refuse_anything_else() {
        let x =
            Extracted::from_image(crate::features::tests_support::texture(200, 160, 4)).unwrap();
        let b = x.to_exact_bytes();
        assert!(Extracted::from_exact_bytes(&b[..b.len() - 1]).is_none());
        assert!(Extracted::from_exact_bytes(&[b.as_slice(), &[0]].concat()).is_none());
        assert!(Extracted::from_exact_bytes(&b[..8]).is_none());
        assert!(Extracted::from_exact_bytes(&[]).is_none());
        // A count that would overflow the length check.
        let mut huge = b[..12].to_vec();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Extracted::from_exact_bytes(&huge).is_none());
        // A scale that isn't a number.
        let mut nan = b.clone();
        nan[12 + 12..12 + 16].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(Extracted::from_exact_bytes(&nan).is_none());
        let empty = Extracted::from_exact_bytes(&[0u8; 12]).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn shrunk_copies_are_cached_beside_the_photo_features() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("wall.png");
        crate::features::tests_support::texture(400, 300, 5)
            .save(&photo)
            .unwrap();
        let cache = dir.path().join("cache");
        let (full, scaled) = Extracted::cached_scales(&photo, "abc", &cache, &[0.7, 0.5]).unwrap();
        assert_eq!((full.width, full.height), (400, 300));
        let sizes: Vec<_> = scaled.iter().map(|x| (x.width, x.height)).collect();
        assert_eq!(sizes, vec![(280, 210), (200, 150)]);
        assert!(scaled[1].len() <= scaled_budget(0.5));
        for f in ["abc.xfeat", "abc-x70-k2007.xfeat", "abc-x50-k1024.xfeat"] {
            assert!(cache.join(f).exists(), "{f}");
        }
        // Read back from the cache, even with the photo gone.
        std::fs::remove_file(&photo).unwrap();
        let (again, again_scaled) =
            Extracted::cached_scales(&photo, "abc", &cache, &[0.7, 0.5]).unwrap();
        assert_eq!(again.points, full.points);
        assert_eq!(again_scaled[1].points, scaled[1].points);
    }

    #[test]
    fn cache_round_trips() {
        let x =
            Extracted::from_image(crate::features::tests_support::texture(320, 256, 5)).unwrap();
        let y = decode(&encode(&x)).unwrap();
        assert_eq!((y.width, y.height, y.len()), (320, 256, x.len()));
        // The same features back (to float rounding): a cached photo matches as a fresh one.
        for i in 0..x.len() {
            let (a, b) = (x.descriptors.row(i), y.descriptors.row(i));
            assert!(
                a.iter().zip(&b).all(|(p, q)| (p - q).abs() <= 1e-6),
                "row {i}"
            );
        }
        assert_eq!(x.points, y.points);
        assert_eq!(x.scores, y.scores);
        assert!(decode(b"nope").is_none());
    }

    /// Photo-wide RANSAC fit over `XFeat` matches, with points in pixels of an 800 x 600 image.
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
