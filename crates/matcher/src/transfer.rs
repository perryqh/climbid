//! Moving a route line from a reference photo onto another photo of the same rock.
//!
//! Follows "Transferring lines onto the climber's photo" in the design doc:
//! densify the line, try the photo-wide homography, fall back to one fitted
//! from the matches near the line, check which parts of the projected line are
//! backed by matches, and grade the result.

use crate::features::Match;
use crate::homography::{Homography, P2, RansacFit, Warp, ransac};
use crate::matcher::{Extracted, match_pair};
use climbid_engine_topo::format::{Line, Shape, StartKind};
use serde::{Deserialize, Serialize};

/// Serialized into offline bundles (issue 167), so the phone decides with the
/// server's thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Params {
    /// Photo-wide RANSAC threshold, in working-image pixels (long side 1600).
    pub global_px: f64,
    /// Per-line RANSAC threshold, in working-image pixels.
    pub local_px: f64,
    /// Matches within this fraction of the reference width of the line count as "near" it.
    pub corridor: f64,
    pub min_local: usize,
    /// Below this many photo-wide inliers the photos aren't treated as the same rock.
    pub min_global: usize,
    /// A match also needs its inliers to cover at least this share of an 8 x 8 grid
    /// over both photos (see `PairGeometry::spread`).
    pub min_spread: f64,
    /// Below a match, references with at least this many inliers (and a homography
    /// that doesn't fold) are offered as "not sure, maybe one of these".
    pub min_unsure: usize,
    /// Both a match and a "not sure" also need at least this share of the tentative
    /// matches to be inliers. Chance agreement grows with the number of tentative
    /// matches: 1,100 of them between two unrelated textures still give ~18 inliers.
    pub min_ratio: f64,
    pub high_inliers: usize,
    /// A projected point is supported if an inlier lies within this fraction of the diagonal.
    pub support: f64,
    /// Densify step as a fraction of the reference diagonal.
    pub step: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            global_px: 6.0,
            local_px: 4.0,
            corridor: 0.15,
            min_local: 12,
            min_global: 40,
            min_spread: 0.15,
            min_unsure: 15,
            min_ratio: 0.05,
            high_inliers: 25,
            support: 0.05,
            step: 0.01,
        }
    }
}

/// Matches between a reference photo `a` and a target photo `b`, in working-image pixels.
pub struct PairGeometry {
    pub a_size: (f64, f64),
    pub b_size: (f64, f64),
    pub pairs: Vec<(P2, P2)>,
    pub global: Option<RansacFit>,
}

impl PairGeometry {
    pub fn new(a: &Extracted, b: &Extracted, p: &Params) -> Self {
        let a_size = (f64::from(a.width), f64::from(a.height));
        let b_size = (f64::from(b.width), f64::from(b.height));
        let matches = match_pair(a, b);
        let pairs: Vec<(P2, P2)> = matches
            .iter()
            .map(|m: &Match| (to_px(m.a, a_size), to_px(m.b, b_size)))
            .collect();
        let global = ransac(&pairs, p.global_px, 2000, 0x5eed);
        Self {
            a_size,
            b_size,
            pairs,
            global,
        }
    }

    pub fn global_inliers(&self) -> usize {
        self.global.as_ref().map_or(0, |g| g.inliers.len())
    }

    pub fn same_rock(&self, p: &Params) -> bool {
        self.global_inliers() >= p.min_global
    }

    /// How the photo-wide fit moves the reference frame; None without a fit.
    pub fn warp(&self) -> Option<Warp> {
        self.global.as_ref().map(|g| g.h.warp(self.a_size))
    }

    /// Where the reference photo's centre lands in the query, as fractions of the
    /// query (outside 0..1 when it's off the photo); None without a fit.
    pub fn centre(&self) -> Option<[f64; 2]> {
        let g = self.global.as_ref()?;
        let [x, y] = g.h.apply([self.a_size.0 / 2.0, self.a_size.1 / 2.0])?;
        Some([x / self.b_size.0, y / self.b_size.1]).filter(|c| c.iter().all(|v| v.is_finite()))
    }

    /// Share of inliers among the tentative matches.
    pub fn inlier_ratio(&self) -> f64 {
        if self.pairs.is_empty() {
            0.0
        } else {
            self.global_inliers() as f64 / self.pairs.len() as f64
        }
    }

    /// How widely the photo-wide inliers cover both photos: the share of cells in a
    /// `SPREAD_GRID` x `SPREAD_GRID` grid holding at least one inlier, the smaller of the
    /// two photos. Real matches between photos of one wall cover the wall; chance
    /// agreements bunch up on one patch of texture.
    pub fn spread(&self) -> f64 {
        let Some(g) = &self.global else { return 0.0 };
        let cover = |side: fn(&(P2, P2)) -> P2, size: (f64, f64)| {
            let n = SPREAD_GRID;
            let mut cells = vec![false; n * n];
            for &i in &g.inliers {
                let q = side(&self.pairs[i]);
                let cx = ((q[0] / size.0 * n as f64) as usize).min(n - 1);
                let cy = ((q[1] / size.1 * n as f64) as usize).min(n - 1);
                cells[cy * n + cx] = true;
            }
            cells.iter().filter(|c| **c).count() as f64 / (n * n) as f64
        };
        cover(|p| p.0, self.a_size).min(cover(|p| p.1, self.b_size))
    }
}

/// Grid size for [`PairGeometry::spread`].
pub const SPREAD_GRID: usize = 8;

pub fn to_px(p: P2, size: (f64, f64)) -> P2 {
    [p[0] * size.0, p[1] * size.1]
}

pub fn to_norm(p: P2, size: (f64, f64)) -> P2 {
    [p[0] / size.0, p[1] / size.1]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Global,
    Local,
}

#[derive(Debug, Clone, Serialize)]
pub struct Projected {
    pub climb_uuid: String,
    pub climb_name: String,
    /// A route line, or a boulder problem's pin (its start, then its top-out if marked).
    #[serde(skip_serializing_if = "Shape::is_line")]
    pub shape: Shape,
    /// A pin placed roughly: the start isn't confirmed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
    /// How the climb starts, as the reference line says.
    #[serde(skip)]
    pub start: StartKind,
    /// Densified line on the target, as fractions of the target image.
    pub points: Vec<P2>,
    /// Per segment between consecutive points: drawn dashed (hidden in the reference, or unsupported).
    pub dashed: Vec<bool>,
    /// Per segment: hidden in the reference line itself (behind an arete, over a roof).
    #[serde(skip)]
    pub hidden: Vec<bool>,
    pub tier: Tier,
    pub method: Method,
    /// Matches near the line, and how many of them the chosen homography explains.
    pub corridor_matches: usize,
    pub inliers: usize,
    /// Share of the line inside the target photo, and share backed by nearby inliers.
    pub in_frame: f64,
    pub supported: f64,
}

pub use climbid_engine_lines::carry::densify;

fn dist_to_polyline(p: P2, line: &[P2]) -> f64 {
    if line.len() == 1 {
        return (p[0] - line[0][0]).hypot(p[1] - line[0][1]);
    }
    line.windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l2 = dx * dx + dy * dy;
            let t = if l2 > 0.0 {
                (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
        })
        .fold(f64::INFINITY, f64::min)
}

/// Projects one reference line onto the target. None when no homography is available near it.
pub fn project_line(line: &Line, g: &PairGeometry, p: &Params) -> Option<Projected> {
    let (wa, ha) = g.a_size;
    let (wb, hb) = g.b_size;
    let diag_a = wa.hypot(ha);
    let diag_b = wb.hypot(hb);
    let ctrl: Vec<P2> = line.points.iter().map(|&q| to_px(q, g.a_size)).collect();
    let dense = densify(&ctrl, p.step * diag_a);
    let dense_pts: Vec<P2> = dense.iter().map(|d| d.0).collect();

    // Matches near the line.
    let corridor_px = p.corridor * wa;
    let near: Vec<(P2, P2)> = g
        .pairs
        .iter()
        .copied()
        .filter(|(a, _)| dist_to_polyline(*a, &dense_pts) <= corridor_px)
        .collect();

    let local = if near.len() >= p.min_local {
        ransac(&near, p.local_px, 600, 0x10ca1)
    } else {
        None
    };
    let global_agree: Vec<usize> = match &g.global {
        Some(gf) => (0..near.len())
            .filter(|&i| gf.h.error(near[i].0, near[i].1) < p.local_px * 1.5)
            .collect(),
        None => vec![],
    };
    let local_n = local.as_ref().map_or(0, |l| l.inliers.len());

    // Prefer the photo-wide fit when it explains (nearly) as much near the line as a local one does.
    let (h, method, inlier_idx): (Homography, Method, Vec<usize>) = match (&g.global, local) {
        (Some(gf), _)
            if global_agree.len() * 10 >= local_n * 8
                && global_agree.len() >= p.min_local.min(4) =>
        {
            (gf.h, Method::Global, global_agree)
        }
        (_, Some(l)) => (l.h, Method::Local, l.inliers),
        (Some(gf), None) => (gf.h, Method::Global, global_agree),
        (None, None) => return None,
    };

    let inlier_b: Vec<P2> = inlier_idx.iter().map(|&i| near[i].1).collect();
    let projected: Vec<Option<P2>> = dense_pts.iter().map(|&q| h.apply(q)).collect();
    if projected.iter().any(Option::is_none) {
        return None;
    }
    let pts: Vec<P2> = projected.into_iter().flatten().collect();
    let inside = |q: &P2| q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= wb && q[1] <= hb;
    let support_px = p.support * diag_b;
    let supported_pt: Vec<bool> = pts
        .iter()
        .map(|q| {
            inlier_b
                .iter()
                .any(|b| (b[0] - q[0]).hypot(b[1] - q[1]) <= support_px)
        })
        .collect();
    let n = pts.len() as f64;
    let in_frame = pts.iter().filter(|q| inside(q)).count() as f64 / n;
    let supported = supported_pt.iter().filter(|s| **s).count() as f64 / n;

    let hidden: Vec<bool> = {
        let mut seg_hidden = vec![false; line.points.len().saturating_sub(1).max(1)];
        for [a, b] in &line.hidden {
            for s in *a..*b {
                if let Some(x) = seg_hidden.get_mut(s) {
                    *x = true;
                }
            }
        }
        seg_hidden
    };
    let seg_hidden: Vec<bool> = (0..pts.len().saturating_sub(1))
        .map(|i| hidden[dense[i].1.min(hidden.len() - 1)])
        .collect();
    let dashed: Vec<bool> = (0..pts.len().saturating_sub(1))
        .map(|i| seg_hidden[i] || !(supported_pt[i] && supported_pt[i + 1]))
        .collect();

    let inliers = inlier_idx.len();
    let tier = if inliers >= p.high_inliers && supported >= 0.7 && in_frame >= 0.7 {
        Tier::High
    } else if inliers >= p.min_local && in_frame >= 0.3 {
        Tier::Medium
    } else {
        Tier::Low
    };

    Some(Projected {
        climb_uuid: line.climb_uuid.clone(),
        climb_name: line.climb_name.clone(),
        shape: line.shape,
        approximate: line.approximate,
        start: line.start,
        points: pts.iter().map(|&q| to_norm(q, g.b_size)).collect(),
        dashed,
        hidden: seg_hidden,
        tier,
        method,
        corridor_matches: near.len(),
        inliers,
        in_frame,
        supported,
    })
}

/// Mean symmetric distance between two lines (both as fractions of the same image),
/// as a share of that image's diagonal. Only the parts inside the frame count.
pub fn line_error(projected: &[P2], truth: &[P2], size: (f64, f64)) -> Option<f64> {
    let px = |v: &[P2]| -> Vec<P2> { v.iter().map(|&q| to_px(q, size)).collect() };
    let a: Vec<P2> = px(projected)
        .into_iter()
        .filter(|q| q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= size.0 && q[1] <= size.1)
        .collect();
    let b_ctrl = px(truth);
    let b: Vec<P2> = densify(&b_ctrl, 0.005 * size.0.hypot(size.1))
        .into_iter()
        .map(|d| d.0)
        .collect();
    if a.len() < 2 || b.len() < 2 {
        return None;
    }
    let ab = a.iter().map(|q| dist_to_polyline(*q, &b)).sum::<f64>() / a.len() as f64;
    let ba = b.iter().map(|q| dist_to_polyline(*q, &a)).sum::<f64>() / b.len() as f64;
    Some(f64::midpoint(ab, ba) / size.0.hypot(size.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::format::{EndKind, StartKind};
    use nalgebra::Matrix3;

    fn line(points: Vec<P2>) -> Line {
        Line {
            climb_uuid: "local:test".into(),
            climb_name: "Test".into(),
            points,
            hidden: vec![[1, 2]],
            start: StartKind::Ground,
            end: EndKind::Top,
            markers: vec![],
            note: String::new(),
            shape: Shape::Line,
            approximate: false,
        }
    }

    #[test]
    fn a_pin_projects_its_start_and_top_out_as_a_pin() {
        let truth = Homography(Matrix3::new(
            0.95, 0.03, 25.0, -0.02, 1.02, -15.0, 0.00002, 0.00001, 1.0,
        ));
        let g = geometry(truth);
        let expect = |q: P2| to_norm(truth.apply(to_px(q, g.b_size)).unwrap(), g.b_size);
        let mut pin = line(vec![[0.4, 0.9]]);
        pin.hidden.clear();
        pin.shape = Shape::Pin;
        pin.approximate = true;
        pin.start = StartKind::Sit;
        let p = project_line(&pin, &g, &Params::default()).unwrap();
        assert_eq!(
            (p.shape, p.approximate, p.start),
            (Shape::Pin, true, StartKind::Sit)
        );
        assert_eq!(p.points.len(), 1);
        assert_eq!(p.dashed, [] as [bool; 0]);
        let e = expect([0.4, 0.9]);
        assert!((p.points[0][0] - e[0]).abs() < 1e-3 && (p.points[0][1] - e[1]).abs() < 1e-3);
        assert_eq!(p.tier, Tier::High);

        pin.points.push([0.42, 0.6]);
        let p = project_line(&pin, &g, &Params::default()).unwrap();
        let (first, last) = (p.points[0], *p.points.last().unwrap());
        let (e0, e1) = (expect([0.4, 0.9]), expect([0.42, 0.6]));
        assert!((first[0] - e0[0]).abs() < 1e-3 && (first[1] - e0[1]).abs() < 1e-3);
        assert!((last[0] - e1[0]).abs() < 1e-3 && (last[1] - e1[1]).abs() < 1e-3);
    }

    #[test]
    #[allow(clippy::float_cmp)] // control points pass through unchanged
    fn densify_passes_through_control_points() {
        let ctrl = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
        let d = densify(&ctrl, 1.0);
        assert_eq!(d.first().unwrap().0, [0.0, 0.0]);
        assert_eq!(d.last().unwrap().0, [10.0, 10.0]);
        assert!(d.iter().any(|(p, s)| *p == [10.0, 0.0] && *s == 1));
        assert!(d.len() >= 20);
    }

    /// Synthetic geometry: dense matches that follow a known homography.
    fn geometry(truth: Homography) -> PairGeometry {
        let size = (1200.0, 1600.0);
        let mut pairs = Vec::new();
        for i in 0..30 {
            for j in 0..40 {
                let a = [f64::from(i) * 40.0 + 7.0, f64::from(j) * 40.0 + 9.0];
                pairs.push((a, truth.apply(a).unwrap()));
            }
        }
        let global = ransac(&pairs, 6.0, 300, 1);
        PairGeometry {
            a_size: size,
            b_size: size,
            pairs,
            global,
        }
    }

    #[test]
    fn projects_through_a_known_homography() {
        let truth = Homography(Matrix3::new(
            0.95, 0.03, 25.0, -0.02, 1.02, -15.0, 0.00002, 0.00001, 1.0,
        ));
        let g = geometry(truth);
        let l = line(vec![[0.4, 0.9], [0.42, 0.6], [0.45, 0.3]]);
        let p = project_line(&l, &g, &Params::default()).unwrap();
        assert_eq!((p.tier, p.method), (Tier::High, Method::Global));
        // The hidden middle segment comes out dashed; the first segment stays solid.
        assert!(!p.dashed[0]);
        assert!(p.dashed[p.dashed.len() - 1]);
        let expected: Vec<P2> = l
            .points
            .iter()
            .map(|&q| to_norm(truth.apply(to_px(q, g.b_size)).unwrap(), g.b_size))
            .collect();
        let err = line_error(&p.points, &expected, g.b_size).unwrap();
        assert!(err < 0.002, "{err}");
    }

    #[test]
    fn line_error_is_zero_for_the_same_line_and_grows_with_offset() {
        let a = vec![[0.4, 0.9], [0.45, 0.3]];
        let dense: Vec<P2> = densify(&a, 0.01).into_iter().map(|d| d.0).collect();
        assert!(line_error(&dense, &a, (1000.0, 1000.0)).unwrap() < 1e-6);
        let shifted: Vec<P2> = dense.iter().map(|q| [q[0] + 0.02, q[1]]).collect();
        let e = line_error(&shifted, &a, (1000.0, 1000.0)).unwrap();
        assert!((e - 0.02 / 2f64.sqrt()).abs() < 0.002, "{e}");
    }

    #[test]
    fn no_matches_no_projection() {
        let g = PairGeometry {
            a_size: (100.0, 100.0),
            b_size: (100.0, 100.0),
            pairs: vec![],
            global: None,
        };
        assert!(
            project_line(&line(vec![[0.1, 0.1], [0.2, 0.2]]), &g, &Params::default()).is_none()
        );
    }
}
