//! Which keypoints and descriptors to match photos with.

use crate::features::{self, Feature, Match, load_upright, match_features};
use crate::transfer::Params;
use crate::xfeat::{self, XFeature};
use anyhow::Result;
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
    pub image: DynamicImage,
    pub width: u32,
    pub height: u32,
    pub descriptors: Descriptors,
}

impl Extracted {
    pub fn from_path(path: &Path, kind: Kind) -> Result<Self> {
        Self::from_image(load_upright(path)?, kind)
    }

    pub fn from_image(image: DynamicImage, kind: Kind) -> Result<Self> {
        let (width, height) = (image.width(), image.height());
        let descriptors = match kind {
            Kind::Brief => Descriptors::Brief(features::extract(image.clone()).features),
            Kind::Xfeat => Descriptors::Xfeat(xfeat::detect_and_compute(&image)?),
        };
        Ok(Self {
            image,
            width,
            height,
            descriptors,
        })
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
