//! Photo loading for matching (upright, capped size, guarded decode), the
//! tentative match type, and a small deterministic RNG.
//!
//! Decoding itself is shared with the browser build (`climbid_engine_extract::photo`).
//! The features themselves are `XFeat`'s (`crate::xfeat`). A FAST + BRIEF baseline
//! used to live here; it was dropped once `XFeat` replaced it everywhere.

#[cfg(feature = "native")]
use anyhow::{Context, Result};
#[cfg(feature = "native")]
use climbid_engine_topo::photo::MAX_PIXELS;
#[cfg(feature = "native")]
use image::{DynamicImage, ImageReader};
#[cfg(feature = "native")]
use std::path::Path;

pub use climbid_engine_extract::photo::WORK_SIZE;

#[cfg(feature = "native")]
/// Loads a photo upright (EXIF orientation applied) and scaled so its long side is
/// `WORK_SIZE`. Refuses one over [`MAX_PIXELS`] before decoding it.
pub fn load_upright(path: &Path) -> Result<DynamicImage> {
    let reader = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .with_guessed_format()?;
    climbid_engine_extract::photo::upright_from_reader(reader, MAX_PIXELS)
        .with_context(|| format!("decoding {}", path.display()))
}

/// As [`load_upright`], for a photo held in memory.
#[cfg(feature = "native")]
pub fn load_upright_bytes(bytes: &[u8]) -> Result<DynamicImage> {
    climbid_engine_extract::photo::upright_from_bytes(bytes, MAX_PIXELS)
}

/// A tentative correspondence between feature `a` in one photo and `b` in the other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub distance: u32,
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
    use super::{DynamicImage, XorShift};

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

    /// A sharp, busy texture of small black and white specks: close rock (a
    /// boulder in front of the wall), whose features outscore a farther wall's.
    pub fn busy(w: u32, h: u32, seed: u64) -> image::RgbImage {
        let mut rng = XorShift(seed);
        let mut img = image::RgbImage::from_pixel(w, h, image::Rgb([90, 80, 70]));
        for _ in 0..(w * h / 120) {
            let (cx, cy) = (rng.below(w as usize) as i32, rng.below(h as usize) as i32);
            let r = 1 + rng.below(6) as i32;
            let v = if rng.below(2) == 0 { 20 } else { 240 };
            imageproc::drawing::draw_filled_circle_mut(
                &mut img,
                (cx, cy),
                r,
                image::Rgb([v, v, v]),
            );
        }
        img
    }
}

#[cfg(test)]
mod tests {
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
}
