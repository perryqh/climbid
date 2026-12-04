//! Which keypoints and descriptors to match photos with.

use crate::features::{self, Feature, Match, load_upright, match_features};
use crate::transfer::Params;
use crate::xfeat::{self, XFeature};
use anyhow::{Context, Result};
use image::DynamicImage;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Learned XFeat features (CVPR 2024), mutual nearest neighbours by cosine similarity.
    #[default]
    Xfeat,
    /// FAST corners with upright BRIEF over a scale pyramid. Fast, but weak across real viewpoint changes.
    Brief,
}

pub enum Descriptors {
    Brief(Vec<Feature>),
    Xfeat(Vec<XFeature>),
}

/// One photo, upright at working size, with its features.
pub struct Extracted {
    /// The working image; None when the features came from the cache.
    pub image: Option<DynamicImage>,
    pub width: u32,
    pub height: u32,
    pub descriptors: Descriptors,
}

impl Extracted {
    pub fn from_path(path: &Path, kind: Kind) -> Result<Self> {
        Self::from_image(load_upright(path)?, kind)
    }

    /// From a photo held in memory (a JPEG upload), without touching disk.
    pub fn from_bytes(bytes: &[u8], kind: Kind) -> Result<Self> {
        Self::from_image(features::load_upright_bytes(bytes)?, kind)
    }

    pub fn from_image(image: DynamicImage, kind: Kind) -> Result<Self> {
        let (width, height) = (image.width(), image.height());
        let descriptors = match kind {
            Kind::Brief => Descriptors::Brief(features::extract(image.clone()).features),
            Kind::Xfeat => Descriptors::Xfeat(xfeat::detect_and_compute(&image)?),
        };
        Ok(Self {
            image: Some(image),
            width,
            height,
            descriptors,
        })
    }

    /// Features from `cache` when there, else extracted from the photo and written there.
    /// Only XFeat features are cached; the file name carries the photo's hash, so an
    /// edited photo never reuses stale features.
    pub fn cached(path: &Path, sha256: &str, cache: &Path) -> Result<Self> {
        let file = cache.join(format!("{sha256}.xfeat"));
        if let Ok(bytes) = std::fs::read(&file)
            && let Some(x) = decode(&bytes)
        {
            return Ok(x);
        }
        let x = Self::from_path(path, Kind::Xfeat)?;
        std::fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;
        let tmp = file.with_extension("xfeat.tmp");
        std::fs::write(&tmp, encode(&x)).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &file)?;
        Ok(x)
    }

    /// Keeps only the features whose position (fractions of the image) passes `keep`.
    pub fn retain(&mut self, keep: impl Fn([f64; 2]) -> bool) {
        match &mut self.descriptors {
            Descriptors::Brief(f) => f.retain(|x| keep(x.pt)),
            Descriptors::Xfeat(f) => f.retain(|x| keep(x.pt)),
        }
    }

    pub fn len(&self) -> usize {
        match &self.descriptors {
            Descriptors::Brief(f) => f.len(),
            Descriptors::Xfeat(f) => f.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Tentative matches between two photos extracted with the same kind.
pub fn match_pair(a: &Extracted, b: &Extracted, p: &Params) -> Vec<Match> {
    match (&a.descriptors, &b.descriptors) {
        (Descriptors::Brief(x), Descriptors::Brief(y)) => {
            match_features(x, y, p.ratio, p.max_hamming)
        }
        (Descriptors::Xfeat(x), Descriptors::Xfeat(y)) => {
            xfeat::match_xfeat(x, y, xfeat::MIN_COSSIM)
        }
        _ => Vec::new(),
    }
}

const MAGIC: &[u8; 4] = b"XF01";

/// Cache layout (little endian): magic, width, height, count, then per feature
/// x, y (fractions), score and the 64 descriptor floats.
fn encode(x: &Extracted) -> Vec<u8> {
    let Descriptors::Xfeat(f) = &x.descriptors else {
        return Vec::new();
    };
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
        descriptors: Descriptors::Xfeat(feats),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_round_trips() {
        let x = Extracted::from_image(
            crate::features::tests_support::texture(320, 256, 5),
            Kind::Xfeat,
        )
        .unwrap();
        let y = decode(&encode(&x)).unwrap();
        assert_eq!((y.width, y.height, y.len()), (320, 256, x.len()));
        let (Descriptors::Xfeat(a), Descriptors::Xfeat(b)) = (&x.descriptors, &y.descriptors)
        else {
            panic!()
        };
        assert_eq!(a[7].desc, b[7].desc);
        assert!((a[7].pt[0] - b[7].pt[0]).abs() < 1e-6);
        assert!(decode(b"nope").is_none());
    }
}
