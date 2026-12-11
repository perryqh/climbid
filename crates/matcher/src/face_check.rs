//! Field Mode's check of a new angle against a face's key photo (docs/faces.md):
//! will the key's lines carry onto this photo? It runs on the phone, right
//! after the shot, before any line is drawn, so it can't look at lines: it asks
//! whether the two photos show the same face well enough to carry anything
//! (the same test identify and carrying use) and how much of the key's view
//! lands inside this photo.

use crate::canonical::same_wall;
use crate::homography::P2;
use crate::matcher::Extracted;
use crate::transfer::{PairGeometry, Params, to_norm, to_px};
use serde::Serialize;

/// Points per side of the grid laid over the key photo to measure how much of
/// it lands inside the angle.
const GRID: usize = 16;

/// At least this share of the key's view inside the angle reads as "will carry".
/// A guess to tune with the field set: a line needs 30% of itself inside the
/// photo to be placed at all ([`crate::canonical::MIN_IN_FRAME`]), and most of
/// a face's climbs should land.
pub const WILL_CARRY: f64 = 0.7;

/// An angle this close to the key (in degrees of swing, and in size) adds
/// little for identify that the key doesn't already give it.
pub const SAME_DEG: f64 = 8.0;
pub const SAME_SCALE: (f64, f64) = (0.8, 1.25);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The key's view lands in this photo: lines will carry.
    WillCarry,
    /// Same face, but part of the key's view is outside this photo: lines there
    /// will need drawing.
    Partly,
    /// Almost the key photo again: fine, but it adds little.
    SameAsKey,
    /// Not the key's face (or too far round): make it a key of its own.
    DifferentFace,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FaceCheck {
    pub verdict: Verdict,
    /// Matches the photo-wide fit explains.
    pub inliers: usize,
    /// Rough camera swing from the key, in degrees (see `eval::view_change_deg`).
    pub view_deg: Option<f64>,
    /// Share of the key's view that lands inside this photo.
    pub in_frame: f64,
    /// The key photo's corners as they land on this photo (fractions of it,
    /// possibly outside 0..1), clockwise from top left. Empty unless same face.
    pub outline: Vec<P2>,
    /// The start taps on the key (fractions of the key) where they land on this
    /// photo, or None when they fall outside it. Empty unless same face.
    pub starts: Vec<Option<P2>>,
}

/// Swing in degrees from the fit's squash (the same estimate as eval-lines).
fn swing(anisotropy: f64) -> f64 {
    if anisotropy.is_finite() && anisotropy > 1.0 {
        (1.0 / anisotropy).acos().to_degrees()
    } else {
        0.0
    }
}

/// Checks `angle` against `key`. `starts`: start taps on the key, as fractions.
pub fn check(key: &Extracted, angle: &Extracted, starts: &[P2], p: &Params) -> FaceCheck {
    let g = PairGeometry::new(key, angle, p);
    let inliers = g.global_inliers();
    let warp = g.warp();
    let view_deg = warp.map(|w| swing(w.anisotropy));
    let fit = g.global.as_ref().filter(|_| same_wall(&g, p));
    let Some(fit) = fit else {
        return FaceCheck {
            verdict: Verdict::DifferentFace,
            inliers,
            view_deg,
            in_frame: 0.0,
            outline: vec![],
            starts: vec![],
        };
    };
    let land = |q: P2| {
        fit.h
            .apply(to_px(q, g.a_size))
            .map(|r| to_norm(r, g.b_size))
    };
    let inside = |r: P2| (0.0..=1.0).contains(&r[0]) && (0.0..=1.0).contains(&r[1]);
    let mut hits = 0usize;
    for i in 0..GRID {
        for j in 0..GRID {
            let q = [
                (i as f64 + 0.5) / GRID as f64,
                (j as f64 + 0.5) / GRID as f64,
            ];
            if land(q).is_some_and(inside) {
                hits += 1;
            }
        }
    }
    let in_frame = hits as f64 / (GRID * GRID) as f64;
    let outline: Vec<P2> = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
        .into_iter()
        .filter_map(land)
        .collect();
    let starts = starts
        .iter()
        .map(|&s| land(s).filter(|r| inside(*r)))
        .collect();
    // Both photos are read at the same working size, so the fit's scale compares them.
    let scale = warp.map_or(1.0, |w| w.scale);
    let same = view_deg.is_some_and(|d| d < SAME_DEG)
        && (SAME_SCALE.0..=SAME_SCALE.1).contains(&scale)
        && in_frame >= 0.9;
    let verdict = if same {
        Verdict::SameAsKey
    } else if in_frame >= WILL_CARRY {
        Verdict::WillCarry
    } else {
        Verdict::Partly
    };
    FaceCheck {
        verdict,
        inliers,
        view_deg,
        in_frame,
        outline,
        starts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::tests_support::texture;
    use image::DynamicImage;

    fn warped(m: nalgebra::Matrix3<f64>, seed: u64) -> (Extracted, Extracted) {
        let a = texture(800, 600, seed);
        let w: [f32; 9] = std::array::from_fn(|i| (m[(i / 3, i % 3)] / m[(2, 2)]) as f32);
        let proj = imageproc::geometric_transformations::Projection::from_matrix(w).unwrap();
        let b = imageproc::geometric_transformations::warp(
            &a.to_rgb8(),
            proj,
            imageproc::geometric_transformations::Interpolation::Bilinear,
            imageproc::geometric_transformations::Border::Constant(image::Rgb([0, 0, 0])),
        );
        (
            Extracted::from_image(a).unwrap(),
            Extracted::from_image(DynamicImage::ImageRgb8(b)).unwrap(),
        )
    }

    #[test]
    fn the_key_again_is_same_as_key_and_its_starts_land_where_they_were() {
        let (k, a) = warped(nalgebra::Matrix3::identity(), 7);
        let c = check(&k, &a, &[[0.3, 0.8], [0.6, 0.85]], &Params::default());
        assert_eq!(c.verdict, Verdict::SameAsKey, "{c:?}");
        assert!(c.in_frame > 0.99, "{c:?}");
        assert_eq!(c.outline.len(), 4);
        for (got, want) in c.starts.iter().zip([[0.3, 0.8], [0.6, 0.85]]) {
            let g = got.unwrap();
            assert!(
                (g[0] - want[0]).abs() < 0.01 && (g[1] - want[1]).abs() < 0.01,
                "{g:?}"
            );
        }
    }

    #[test]
    fn a_turned_view_that_keeps_the_face_in_frame_will_carry() {
        // A mild perspective change, shrunk a little so the face stays inside.
        let m = nalgebra::Matrix3::new(0.8, 0.05, 60.0, -0.03, 0.85, 40.0, 0.00012, 0.00002, 1.0);
        let (k, a) = warped(m, 7);
        let c = check(&k, &a, &[], &Params::default());
        assert_eq!(c.verdict, Verdict::WillCarry, "{c:?}");
        assert!(c.view_deg.unwrap() > 1.0, "{c:?}");
    }

    #[test]
    fn a_view_that_crops_half_the_key_is_partly() {
        // Shifted and enlarged: the key's left half falls off this photo.
        let m = nalgebra::Matrix3::new(1.4, 0.0, -420.0, 0.0, 1.4, -100.0, 0.0, 0.0, 1.0);
        let (k, a) = warped(m, 7);
        let c = check(&k, &a, &[[0.1, 0.5], [0.8, 0.5]], &Params::default());
        assert_eq!(c.verdict, Verdict::Partly, "{c:?}");
        assert!(c.in_frame < WILL_CARRY, "{c:?}");
        assert_eq!(c.starts[0], None, "the left start falls off: {c:?}");
        assert!(c.starts[1].is_some(), "{c:?}");
    }

    #[test]
    fn another_rock_is_a_different_face() {
        let k = Extracted::from_image(texture(800, 600, 7)).unwrap();
        let a = Extracted::from_image(texture(800, 600, 99)).unwrap();
        let c = check(&k, &a, &[[0.5, 0.5]], &Params::default());
        assert_eq!(c.verdict, Verdict::DifferentFace, "{c:?}");
        assert!(c.outline.is_empty() && c.starts.is_empty(), "{c:?}");
    }
}
