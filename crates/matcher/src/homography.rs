//! Homographies: normalized DLT fitting and RANSAC.

use crate::features::XorShift;
use nalgebra::{Matrix3, SMatrix, SymmetricEigen, Vector3};

pub type P2 = [f64; 2];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography(pub Matrix3<f64>);

impl Homography {
    pub fn identity() -> Self {
        Self(Matrix3::identity())
    }

    pub fn apply(&self, p: P2) -> Option<P2> {
        let v = self.0 * Vector3::new(p[0], p[1], 1.0);
        (v.z.abs() > 1e-12).then(|| [v.x / v.z, v.y / v.z])
    }

    /// Distance between where `a` lands and `b`, or infinity if `a` maps to infinity.
    pub fn error(&self, a: P2, b: P2) -> f64 {
        self.apply(a)
            .map_or(f64::INFINITY, |q| (q[0] - b[0]).hypot(q[1] - b[1]))
    }

    /// Weighted least-squares fit (direct linear transform with Hartley normalization).
    /// Needs at least 4 pairs; returns None for degenerate input.
    pub fn fit(pairs: &[(P2, P2)], weights: Option<&[f64]>) -> Option<Self> {
        if pairs.len() < 4 {
            return None;
        }
        let (ta, na) = normalizer(pairs.iter().map(|p| p.0));
        let (tb, nb) = normalizer(pairs.iter().map(|p| p.1));
        let mut ata = SMatrix::<f64, 9, 9>::zeros();
        for (i, (a, b)) in pairs.iter().enumerate() {
            let w = weights.map_or(1.0, |w| w[i]);
            let (x, y) = na(*a);
            let (u, v) = nb(*b);
            let r1 = [-x, -y, -1.0, 0.0, 0.0, 0.0, u * x, u * y, u];
            let r2 = [0.0, 0.0, 0.0, -x, -y, -1.0, v * x, v * y, v];
            for r in [r1, r2] {
                for (j, rj) in r.iter().enumerate() {
                    for (k, rk) in r.iter().enumerate() {
                        ata[(j, k)] += w * rj * rk;
                    }
                }
            }
        }
        let eig = SymmetricEigen::new(ata);
        let (imin, _) = eig
            .eigenvalues
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.total_cmp(b.1))?;
        let h = eig.eigenvectors.column(imin);
        let hn = Matrix3::new(h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8]);
        let full = tb.try_inverse()? * hn * ta;
        let s = full[(2, 2)];
        if !s.is_finite() || s.abs() < 1e-12 {
            return None;
        }
        let out = Self(full / s);
        out.is_sane().then_some(out)
    }

    /// Whether the map from a `size` frame is a plausible view change: it doesn't
    /// fold or tear anything inside the frame, and doesn't stretch it beyond what two
    /// photos of the same wall can show. See [`Warp`].
    pub fn warp(&self, size: (f64, f64)) -> Warp {
        let (w, h) = size;
        // Sign so the projective depth is positive at the frame centre.
        let m = {
            let c = self.0 * Vector3::new(w / 2.0, h / 2.0, 1.0);
            if c.z < 0.0 { -self.0 } else { self.0 }
        };
        let det = m.determinant();
        let corners = [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
        let depth = |p: P2| m[(2, 0)] * p[0] + m[(2, 1)] * p[1] + m[(2, 2)];
        // The depth is affine in x and y, so positive at the four corners means positive
        // across the frame: the horizon of the plane stays outside the photo.
        let folds = det <= 0.0 || corners.iter().any(|&p| depth(p) <= 0.0) || !det.is_finite();
        if folds {
            return Warp {
                folds: true,
                scale: 0.0,
                scale_range: f64::INFINITY,
                anisotropy: f64::INFINITY,
            };
        }
        // Local area change at p is det / depth^3; its square root is the linear scale.
        let local = |p: P2| (det / depth(p).powi(3)).sqrt();
        let scales: Vec<f64> = corners.iter().map(|&p| local(p)).collect();
        let (lo, hi) = scales
            .iter()
            .fold((f64::INFINITY, 0.0f64), |(a, b), &s| (a.min(s), b.max(s)));
        // Stretch at the centre: ratio of the Jacobian's singular values.
        let (cx, cy) = (w / 2.0, h / 2.0);
        let d = depth([cx, cy]);
        let u = m[(0, 0)] * cx + m[(0, 1)] * cy + m[(0, 2)];
        let v = m[(1, 0)] * cx + m[(1, 1)] * cy + m[(1, 2)];
        let j = nalgebra::Matrix2::new(
            (m[(0, 0)] - u / d * m[(2, 0)]) / d,
            (m[(0, 1)] - u / d * m[(2, 1)]) / d,
            (m[(1, 0)] - v / d * m[(2, 0)]) / d,
            (m[(1, 1)] - v / d * m[(2, 1)]) / d,
        );
        let sv = j.singular_values();
        let (s0, s1) = (sv[0].max(sv[1]), sv[0].min(sv[1]));
        Warp {
            folds: false,
            scale: local([cx, cy]),
            scale_range: hi / lo,
            anisotropy: if s1 > 0.0 { s0 / s1 } else { f64::INFINITY },
        }
    }

    /// Rejects fits that fold or flip the image (negative determinant of the linear part).
    fn is_sane(&self) -> bool {
        let m = &self.0;
        let det2 = m[(0, 0)] * m[(1, 1)] - m[(0, 1)] * m[(1, 0)];
        det2 > 0.0 && m.iter().all(|v| v.is_finite())
    }
}

/// Moves points to their centroid and scales them to mean distance sqrt(2).
fn normalizer(pts: impl Iterator<Item = P2> + Clone) -> (Matrix3<f64>, impl Fn(P2) -> (f64, f64)) {
    let n = pts.clone().count() as f64;
    let (sx, sy) = pts
        .clone()
        .fold((0.0, 0.0), |(x, y), p| (x + p[0], y + p[1]));
    let (cx, cy) = (sx / n, sy / n);
    let mean = pts.map(|p| (p[0] - cx).hypot(p[1] - cy)).sum::<f64>() / n;
    let s = if mean > 1e-12 {
        std::f64::consts::SQRT_2 / mean
    } else {
        1.0
    };
    let t = Matrix3::new(s, 0.0, -s * cx, 0.0, s, -s * cy, 0.0, 0.0, 1.0);
    (t, move |p: P2| (s * (p[0] - cx), s * (p[1] - cy)))
}

/// How a homography moves a photo's frame.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Warp {
    /// Some part of the frame is mirrored or crosses the plane's horizon, so lines
    /// drawn there would come out folded over or thrown to infinity.
    pub folds: bool,
    /// Linear scale at the frame centre (2 means things look twice as big).
    pub scale: f64,
    /// Largest over smallest linear scale at the frame's corners: how much perspective
    /// changes between the two views.
    pub scale_range: f64,
    /// Largest over smallest stretch at the centre: 1 is a similarity, big is a squash.
    pub anisotropy: f64,
}

/// The smallest and largest [`Warp::scale`] a plausible view change has.
pub const MIN_SCALE: f64 = 1.0 / 6.0;
pub const MAX_SCALE: f64 = 6.0;
/// The largest [`Warp::anisotropy`] a plausible view change has.
pub const MAX_ANISOTROPY: f64 = 4.0;

impl Warp {
    /// A view change two photos of the same wall can plausibly have. The bounds are
    /// loose on purpose; real pairs are measured by `climbid-matcher eval-identify`.
    /// `scale_range` isn't bounded: photos tilted up a cliff legitimately reach 6.
    pub fn plausible(&self) -> bool {
        !self.folds
            && (MIN_SCALE..=MAX_SCALE).contains(&self.scale)
            && self.anisotropy <= MAX_ANISOTROPY
    }
}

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
