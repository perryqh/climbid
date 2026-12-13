//! Carry by picks (issue 184): lines carried from one photo of a wall onto
//! another by the view change that matching spots a person tapped on both
//! give, for when the matcher can't pair the photos. The server runs it when
//! the desk sends the spots (`matcher::canonical::carry_by_picks`); the desk
//! runs the same code in the browser to show where the lines will land, or why
//! the spots won't do, while they're tapped.

use crate::homography::Homography;
use crate::{Editable, Pt, editable};

/// A carried line has to land at least this much inside the target photo.
pub const MIN_IN_FRAME: f64 = 0.3;

/// How finely a line is sampled before it's moved, as a share of the source
/// photo's diagonal (the matcher's default `Params::step`).
pub const STEP: f64 = 0.01;

/// Fewest and most matching spots a person can pick to carry lines by hand.
pub const MIN_PICKS: usize = 4;
pub const MAX_PICKS: usize = 12;
/// With more than four spots, each must land within this share of the target
/// photo's diagonal of where the fit puts it, or one was picked wrong.
pub const MAX_PICK_ERROR: f64 = 0.03;
/// The spots must cover at least this share of each photo...
const MIN_PICK_AREA: f64 = 0.01;
/// ...and with exactly four, no three may be this close to a line (triangle
/// area as a share of the photo).
const MIN_PICK_TRIANGLE: f64 = 0.002;

/// Why spots a person picked can't carry lines.
#[derive(Debug, Clone, PartialEq)]
pub enum PickRefusal {
    TooFew,
    TooMany,
    /// A spot outside its photo.
    OutOfFrame,
    /// The spots are bunched together or (nearly) in a line on one photo.
    Bunched,
    /// The spots don't agree on one view change: the worst is this share of the
    /// target's diagonal off.
    Disagree(f64),
    /// The fit would mirror the photo or throw part of it to infinity.
    Folds,
}

impl std::fmt::Display for PickRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooFew => write!(f, "pick at least {MIN_PICKS} matching spots on both photos"),
            Self::TooMany => write!(f, "pick at most {MAX_PICKS} matching spots"),
            Self::OutOfFrame => write!(f, "every spot must be on its photo"),
            Self::Bunched => write!(
                f,
                "spread the spots out: they're bunched together, or three are nearly in a line"
            ),
            Self::Disagree(e) => write!(
                f,
                "the spots don't agree with each other (one is about {:.0}% of the photo off); \
                 check each pair marks the same spot",
                e * 100.0
            ),
            Self::Folds => write!(
                f,
                "those spots would flip or fold the photo; check they're in the same order on both"
            ),
        }
    }
}

/// A line to carry: its control points (photo fractions) and hidden point ranges.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub points: &'a [Pt],
    pub hidden: &'a [[usize; 2]],
}

/// Carries `lines` from a photo of `from_size` (pixels, upright) onto one of
/// `to_size`, by the view change that `picks` (matching spots, as fractions of
/// each photo: (on from, on to)) give, sampling each line every `step` of the
/// source diagonal ([`STEP`]). Each comes back as an editable line on the
/// target, or None when less than [`MIN_IN_FRAME`] of it lands there.
pub fn by_picks(
    lines: &[Source],
    from_size: (f64, f64),
    to_size: (f64, f64),
    picks: &[(Pt, Pt)],
    step: f64,
) -> Result<Vec<Option<Editable>>, PickRefusal> {
    if picks.len() < MIN_PICKS {
        return Err(PickRefusal::TooFew);
    }
    if picks.len() > MAX_PICKS {
        return Err(PickRefusal::TooMany);
    }
    let unit = |q: &Pt| q.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v));
    if !picks.iter().all(|(a, b)| unit(a) && unit(b)) {
        return Err(PickRefusal::OutOfFrame);
    }
    for side in [0, 1] {
        let pts: Vec<Pt> = picks
            .iter()
            .map(|p| if side == 0 { p.0 } else { p.1 })
            .collect();
        if hull_area(&pts) < MIN_PICK_AREA {
            return Err(PickRefusal::Bunched);
        }
        if pts.len() == MIN_PICKS {
            for (i, j, k) in [(0, 1, 2), (0, 1, 3), (0, 2, 3), (1, 2, 3)] {
                if triangle(pts[i], pts[j], pts[k]) < MIN_PICK_TRIANGLE {
                    return Err(PickRefusal::Bunched);
                }
            }
        }
    }
    let pairs: Vec<(Pt, Pt)> = picks
        .iter()
        .map(|(a, b)| (to_px(*a, from_size), to_px(*b, to_size)))
        .collect();
    let h = Homography::fit(&pairs, None).ok_or(PickRefusal::Folds)?;
    if h.warp(from_size).folds {
        return Err(PickRefusal::Folds);
    }
    let diag = to_size.0.hypot(to_size.1);
    let worst = pairs
        .iter()
        .map(|(a, b)| h.error(*a, *b) / diag)
        .fold(0.0, f64::max);
    if worst > MAX_PICK_ERROR {
        return Err(PickRefusal::Disagree(worst));
    }
    let step = step * from_size.0.hypot(from_size.1);
    Ok(lines
        .iter()
        .map(|l| place(l, &h, from_size, to_size, step))
        .collect())
}

fn to_px(p: Pt, size: (f64, f64)) -> Pt {
    [p[0] * size.0, p[1] * size.1]
}

fn to_norm(p: Pt, size: (f64, f64)) -> Pt {
    [p[0] / size.0, p[1] / size.1]
}

fn place(
    l: &Source,
    h: &Homography,
    from: (f64, f64),
    to: (f64, f64),
    step: f64,
) -> Option<Editable> {
    // One point (a boulder problem's pin) moves on its own, when it lands on the photo.
    if let [only] = l.points {
        let q = h.apply(to_px(*only, from)).map(|q| to_norm(q, to))?;
        let inside = q.iter().all(|v| (0.0..=1.0).contains(v));
        // Rounded to 5 places, like every editable line.
        return inside.then(|| Editable {
            points: vec![q.map(|v| (v * 1e5).round() / 1e5)],
            hidden: vec![],
        });
    }
    if l.points.is_empty() {
        return None;
    }
    let ctrl: Vec<Pt> = l.points.iter().map(|&q| to_px(q, from)).collect();
    let dense = densify(&ctrl, step);
    let pts: Vec<Pt> = dense
        .iter()
        .map(|d| h.apply(d.0).map(|q| to_norm(q, to)))
        .collect::<Option<_>>()?;
    let inside = |q: &&Pt| (0.0..=1.0).contains(&q[0]) && (0.0..=1.0).contains(&q[1]);
    if (pts.iter().filter(inside).count() as f64) < MIN_IN_FRAME * pts.len() as f64 {
        return None;
    }
    let mut seg = vec![false; l.points.len() - 1];
    for [a, b] in l.hidden {
        for s in *a..*b {
            if let Some(x) = seg.get_mut(s) {
                *x = true;
            }
        }
    }
    let hidden: Vec<bool> = (0..pts.len().saturating_sub(1))
        .map(|i| seg[dense[i].1.min(seg.len() - 1)])
        .collect();
    editable(&pts, &hidden)
}

/// Catmull-Rom spline through the control points, sampled about every `step` pixels.
/// Returns the samples and, for each, the control segment it lies on.
pub fn densify(ctrl: &[Pt], step: f64) -> Vec<(Pt, usize)> {
    if ctrl.len() < 2 {
        return ctrl.iter().map(|&p| (p, 0)).collect();
    }
    let at = |i: isize| ctrl[i.clamp(0, ctrl.len() as isize - 1) as usize];
    let mut out = Vec::new();
    for seg in 0..ctrl.len() - 1 {
        let (p0, p1, p2, p3) = (
            at(seg as isize - 1),
            at(seg as isize),
            at(seg as isize + 1),
            at(seg as isize + 2),
        );
        let len = (p2[0] - p1[0]).hypot(p2[1] - p1[1]);
        let n = ((len / step).ceil() as usize).max(1);
        for k in 0..n {
            let t = k as f64 / n as f64;
            let (t2, t3) = (t * t, t * t * t);
            let c = |a: f64, b: f64, c: f64, d: f64| {
                0.5 * ((2.0 * b)
                    + (-a + c) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
                    + (-a + 3.0 * b - 3.0 * c + d) * t3)
            };
            out.push((
                [c(p0[0], p1[0], p2[0], p3[0]), c(p0[1], p1[1], p2[1], p3[1])],
                seg,
            ));
        }
    }
    out.push((*ctrl.last().unwrap(), ctrl.len() - 2));
    out
}

fn triangle(a: Pt, b: Pt, c: Pt) -> f64 {
    ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0
}

/// Area of the convex hull of `pts` (monotone chain).
fn hull_area(pts: &[Pt]) -> f64 {
    let mut p: Vec<Pt> = pts.to_vec();
    p.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    let cross = |o: Pt, a: Pt, b: Pt| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    let mut hull: Vec<Pt> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let iter: Box<dyn Iterator<Item = &Pt>> = if pass == 0 {
            Box::new(p.iter())
        } else {
            Box::new(p.iter().rev())
        };
        for &q in iter {
            while hull.len() >= start + 2
                && cross(hull[hull.len() - 2], hull[hull.len() - 1], q) <= 0.0
            {
                hull.pop();
            }
            hull.push(q);
        }
        hull.pop();
    }
    let n = hull.len();
    (0..n)
        .map(|i| {
            let (a, b) = (hull[i], hull[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f64>()
        .abs()
        / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hull_area_counts_only_the_outline() {
        let sq = [
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.5, 0.5],
            [0.2, 0.7],
        ];
        assert!((hull_area(&sq) - 1.0).abs() < 1e-12);
        assert!((hull_area(&[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]) - 0.5).abs() < 1e-12);
        assert_eq!(hull_area(&[[0.1, 0.1], [0.2, 0.2], [0.3, 0.3]]), 0.0);
    }

    const SQUARE: [(Pt, Pt); 4] = [
        ([0.2, 0.2], [0.1, 0.1]),
        ([0.8, 0.2], [0.7, 0.1]),
        ([0.8, 0.8], [0.7, 0.7]),
        ([0.2, 0.8], [0.1, 0.7]),
    ];

    #[test]
    fn a_shift_moves_the_line_and_keeps_its_hidden_stretch() {
        let pts = [[0.5, 0.9], [0.5, 0.6], [0.5, 0.3]];
        let line = Source {
            points: &pts,
            hidden: &[[1, 2]],
        };
        let out = by_picks(&[line], (1000.0, 800.0), (1000.0, 800.0), &SQUARE, STEP).unwrap();
        let e = out[0].as_ref().unwrap();
        // Every spot moved 0.1 left and up, so the line did too.
        assert_eq!(e.points.first(), Some(&[0.4, 0.8]));
        assert_eq!(e.points.last(), Some(&[0.4, 0.2]));
        assert_eq!(e.hidden.len(), 1, "{e:?}");
    }

    #[test]
    fn one_point_moves_on_its_own_when_it_lands_on_the_photo() {
        let pin = [[0.5, 0.9]];
        let off = [[0.05, 0.5]];
        let source = |points| Source {
            points,
            hidden: &[],
        };
        let out = by_picks(
            &[source(&pin), source(&off)],
            (1000.0, 800.0),
            (1000.0, 800.0),
            &SQUARE,
            STEP,
        )
        .unwrap();
        let e = out[0].as_ref().unwrap();
        assert_eq!(e.points.len(), 1);
        assert_eq!(e.points, vec![[0.4, 0.8]]);
        assert_eq!(e.hidden.len(), 0);
        assert_eq!(out[1], None, "lands off the photo");
    }

    #[test]
    fn a_line_that_lands_off_the_photo_or_has_no_points_is_unplaced() {
        let off = [[0.05, 0.9], [0.05, 0.1]];
        let one: [Pt; 0] = [];
        let out = by_picks(
            &[
                Source {
                    points: &off,
                    hidden: &[],
                },
                Source {
                    points: &one,
                    hidden: &[],
                },
            ],
            (1000.0, 800.0),
            (1000.0, 800.0),
            &SQUARE,
            STEP,
        )
        .unwrap();
        assert_eq!(out, vec![None, None]);
    }

    #[test]
    fn spots_that_cannot_carry_say_why() {
        let size = (1000.0, 800.0);
        let go = |picks: &[(Pt, Pt)]| by_picks(&[], size, size, picks, STEP).unwrap_err();
        assert_eq!(go(&SQUARE[..3]), PickRefusal::TooFew);
        assert_eq!(go(&[SQUARE[0]; 13]), PickRefusal::TooMany);
        let mut out = SQUARE;
        out[0].1 = [1.2, 0.1];
        assert_eq!(go(&out), PickRefusal::OutOfFrame);
        let bunched: Vec<(Pt, Pt)> = SQUARE
            .iter()
            .map(|(a, b)| ([a[0] * 0.05, a[1] * 0.05], *b))
            .collect();
        assert_eq!(go(&bunched), PickRefusal::Bunched);
        // Left and right swapped on the target: the photo would be mirrored.
        let mirrored: Vec<(Pt, Pt)> = SQUARE
            .iter()
            .map(|(a, b)| (*a, [0.9 - b[0], b[1]]))
            .collect();
        assert_eq!(go(&mirrored), PickRefusal::Folds);
        // A fifth spot that doesn't fit the other four.
        let mut five = SQUARE.to_vec();
        five.push(([0.5, 0.5], [0.5, 0.5]));
        assert!(matches!(go(&five), PickRefusal::Disagree(e) if e > MAX_PICK_ERROR));
        assert!(go(&SQUARE[..3]).to_string().contains("at least 4"));
    }
}
