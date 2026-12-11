//! RANSAC homography fitting, on the plain fit in `climbid_engine_lines::homography`.

use crate::features::XorShift;

pub use climbid_engine_lines::homography::{
    Homography, MAX_ANISOTROPY, MAX_SCALE, MIN_SCALE, P2, Warp,
};

#[derive(Debug, Clone)]
pub struct RansacFit {
    pub h: Homography,
    /// Indexes into the input pairs.
    pub inliers: Vec<usize>,
}

/// RANSAC over 4-point samples, then a least-squares refit on the inliers.
pub fn ransac(
    pairs: &[(P2, P2)],
    threshold: f64,
    iterations: usize,
    seed: u64,
) -> Option<RansacFit> {
    if pairs.len() < 4 {
        return None;
    }
    let mut rng = XorShift(seed | 1);
    let mut best: Vec<usize> = Vec::new();
    for _ in 0..iterations {
        let mut idx = [0usize; 4];
        let mut k = 0;
        while k < 4 {
            let i = rng.below(pairs.len());
            if !idx[..k].contains(&i) {
                idx[k] = i;
                k += 1;
            }
        }
        let sample: Vec<_> = idx.iter().map(|&i| pairs[i]).collect();
        let Some(h) = Homography::fit(&sample, None) else {
            continue;
        };
        let inl: Vec<usize> = (0..pairs.len())
            .filter(|&i| h.error(pairs[i].0, pairs[i].1) < threshold)
            .collect();
        if inl.len() > best.len() {
            best = inl;
        }
    }
    if best.len() < 4 {
        return None;
    }
    // Refit on inliers, then recollect inliers once with the refined model.
    let fit_on =
        |set: &[usize]| Homography::fit(&set.iter().map(|&i| pairs[i]).collect::<Vec<_>>(), None);
    let h = fit_on(&best)?;
    let inliers: Vec<usize> = (0..pairs.len())
        .filter(|&i| h.error(pairs[i].0, pairs[i].1) < threshold)
        .collect();
    let h = fit_on(&inliers).unwrap_or(h);
    Some(RansacFit { h, inliers })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nalgebra::Matrix3;

    fn truth() -> Homography {
        Homography(Matrix3::new(
            0.9, 0.08, 30.0, -0.05, 1.1, 12.0, 0.0001, -0.00005, 1.0,
        ))
    }

    fn grid() -> Vec<P2> {
        (0..10)
            .flat_map(|i| {
                (0..8).map(move |j| [f64::from(i) * 70.0 + 5.0, f64::from(j) * 60.0 + 3.0])
            })
            .collect()
    }

    #[test]
    fn fits_exact_points() {
        let h = truth();
        let pairs: Vec<_> = grid()
            .into_iter()
            .map(|p| (p, h.apply(p).unwrap()))
            .collect();
        let f = Homography::fit(&pairs, None).unwrap();
        for (a, b) in &pairs {
            assert!(f.error(*a, *b) < 1e-6);
        }
    }

    #[test]
    fn ransac_ignores_outliers() {
        let h = truth();
        let mut rng = XorShift(5);
        let mut pairs: Vec<_> = grid()
            .into_iter()
            .map(|p| (p, h.apply(p).unwrap()))
            .collect();
        let good = pairs.len();
        for _ in 0..60 {
            pairs.push((
                [rng.unit() * 700.0, rng.unit() * 500.0],
                [rng.unit() * 700.0, rng.unit() * 500.0],
            ));
        }
        let fit = ransac(&pairs, 2.0, 500, 1).unwrap();
        assert!(
            fit.inliers.len() >= good && fit.inliers.len() < good + 5,
            "{}",
            fit.inliers.len()
        );
        assert!(
            fit.h
                .error([300.0, 200.0], h.apply([300.0, 200.0]).unwrap())
                < 0.5
        );
    }

    #[test]
    fn warp_of_plausible_and_folding_maps() {
        let size = (1200.0, 1600.0);
        let w = Homography::identity().warp(size);
        assert!(!w.folds && w.plausible());
        assert!((w.scale - 1.0).abs() < 1e-9 && (w.anisotropy - 1.0).abs() < 1e-9);
        // A mild perspective change, as between two photos of one wall.
        let w = truth().warp(size);
        assert!(!w.folds, "{w:?}");
        // The plane's horizon (depth 0) runs through the frame: the far side folds back.
        let horizon = Homography(Matrix3::new(1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -0.001, 1.0));
        assert!(horizon.warp(size).folds);
        // Mirror image.
        let mirror = Homography(Matrix3::new(
            -1.0, 0.0, 1200.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0,
        ));
        assert!(mirror.warp(size).folds);
        // Squashed to a sliver.
        let squash = Homography(Matrix3::new(1.0, 0.0, 0.0, 0.0, 0.05, 0.0, 0.0, 0.0, 1.0));
        let w = squash.warp(size);
        assert!(!w.folds && !w.plausible() && w.anisotropy > 10.0, "{w:?}");
        // Tiny: the whole reference lands in a few pixels.
        let tiny = Homography(Matrix3::new(0.02, 0.0, 0.0, 0.0, 0.02, 0.0, 0.0, 0.0, 1.0));
        assert!(!tiny.warp(size).plausible());
    }

    #[test]
    fn too_few_points() {
        assert!(Homography::fit(&[([0.0, 0.0], [1.0, 1.0])], None).is_none());
        assert!(ransac(&[], 1.0, 10, 1).is_none());
    }
}
