//! Route-line geometry the server and the browser share.
//!
//! A line identify carries onto a photo is dense: a point every few pixels, each
//! segment flagged hidden or not. People edit lines as a few control points with
//! hidden point ranges (`docs/annotation-format.md`). [`editable`] turns the one
//! into the other. The server uses it when it carries approved lines onto other
//! reference photos (`matcher::canonical`); the browser uses it, through the
//! `crates/lines-wasm` module, when a climber edits or sends Identify's lines.
//! One copy, so the two can't drift apart (issue 166).
//!
//! [`share`] lays out the share image (lines, badges, legend, mark) that the
//! browser paints (issue 145). [`trace`] routes a desk segment along the cracks
//! and edges between two taps (issue 165).
//!
//! [`mask`] turns the rock pieces a person picked into a rock mask (issue 183).
//! [`carry`] carries lines between two photos by spots a person tapped on
//! both, with [`homography`]'s fit (issue 184).

pub mod carry;
pub mod homography;
pub mod mask;
pub mod share;
pub mod trace;

/// A point as fractions of the photo's width and height.
pub type Pt = [f64; 2];

/// Simplifying tolerance for an editable line, as a fraction of the photo side.
pub const SIMPLIFY: f64 = 0.004;

/// How far outside the photo a point may sit and still count as inside: a line
/// that ends right on the edge keeps its end.
const EDGE_SLACK: f64 = 0.01;

/// An editable line: control points, and the point-index ranges `[a, b]` whose
/// segments are hidden (the sidecar `Line`'s `points` and `hidden`).
#[derive(Debug, Clone, PartialEq)]
pub struct Editable {
    pub points: Vec<Pt>,
    pub hidden: Vec<[usize; 2]>,
}

/// The editable line for a dense one: the part inside the photo, rounded to 5
/// places, simplified with [`SIMPLIFY`]. `hidden[i]` says whether the segment
/// from `pts[i]` to `pts[i + 1]` is hidden; missing flags count as seen.
///
/// Points where the line goes from seen to hidden or back are always kept, and a
/// kept segment is hidden when most of the stretch it stands for was. `None`
/// when fewer than two points lie inside the photo.
pub fn editable(pts: &[Pt], hidden: &[bool]) -> Option<Editable> {
    let inside = |q: &Pt| {
        q.iter()
            .all(|v| (-EDGE_SLACK..=1.0 + EDGE_SLACK).contains(v))
    };
    let first = pts.iter().position(inside)?;
    let last = pts.iter().rposition(inside)?;
    if last <= first {
        return None;
    }
    let pts: Vec<Pt> = pts[first..=last]
        .iter()
        .map(|q| [round(q[0]), round(q[1])])
        .collect();
    let flag = |i: usize| hidden.get(i).copied().unwrap_or(false);
    let hidden: Vec<bool> = (first..last).map(flag).collect();
    let mut fixed = vec![0, pts.len() - 1];
    fixed.extend((1..hidden.len()).filter(|&i| hidden[i] != hidden[i - 1]));
    let keep = simplify(&pts, SIMPLIFY, &fixed);
    let mut ranges: Vec<[usize; 2]> = Vec::new();
    for (k, w) in keep.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let n = (a..b).filter(|&i| hidden[i]).count();
        if n * 2 > b - a {
            match ranges.last_mut() {
                Some(r) if r[1] == k => r[1] = k + 1,
                _ => ranges.push([k, k + 1]),
            }
        }
    }
    Some(Editable {
        points: keep.iter().map(|&i| pts[i]).collect(),
        hidden: ranges,
    })
}

/// Rounds a fraction to 5 places, inside the photo: what the annotation format stores.
pub fn round(v: f64) -> f64 {
    ((v * 1e5).round() / 1e5).clamp(0.0, 1.0)
}

/// Ramer-Douglas-Peucker between the `fixed` indexes, which are always kept:
/// the indexes of `pts` to keep, in order.
pub fn simplify(pts: &[Pt], eps: f64, fixed: &[usize]) -> Vec<usize> {
    let mut keep: Vec<usize> = fixed.iter().copied().filter(|&i| i < pts.len()).collect();
    keep.sort_unstable();
    keep.dedup();
    let mut stack: Vec<(usize, usize)> = keep.windows(2).map(|w| (w[0], w[1])).collect();
    while let Some((a, b)) = stack.pop() {
        let mut best = None;
        let mut best_d = eps;
        for i in a + 1..b {
            let d = dist_to_segment(pts[i], pts[a], pts[b]);
            if d > best_d {
                best = Some(i);
                best_d = d;
            }
        }
        if let Some(i) = best {
            keep.push(i);
            stack.push((a, i));
            stack.push((i, b));
        }
    }
    keep.sort_unstable();
    keep.dedup();
    keep
}

/// Distance from `p` to the segment from `a` to `b`.
pub fn dist_to_segment(p: Pt, a: Pt, b: Pt) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx * dx + dy * dy;
    let t = if len > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn straight(n: u32) -> Vec<Pt> {
        (0..=n)
            .map(|i| {
                [
                    0.3 + 0.1 / f64::from(n) * f64::from(i),
                    0.9 - 0.8 / f64::from(n) * f64::from(i),
                ]
            })
            .collect()
    }

    #[test]
    fn a_dense_straight_line_becomes_its_two_ends() {
        let e = editable(&straight(20), &[false; 20]).unwrap();
        assert_eq!(e.points, vec![[0.3, 0.9], [0.4, 0.1]]);
        assert_eq!(e.hidden, Vec::<[usize; 2]>::new());
    }

    #[test]
    fn a_hidden_stretch_keeps_its_ends_and_stays_hidden() {
        let hidden: Vec<bool> = (0..10).map(|i| i >= 6).collect();
        let e = editable(&straight(10), &hidden).unwrap();
        assert_eq!(e.points, vec![[0.3, 0.9], [0.36, 0.42], [0.4, 0.1]]);
        assert_eq!(e.hidden, vec![[1, 2]]);
    }

    #[test]
    fn a_hidden_stretch_in_the_middle_gives_one_range() {
        // 21 points, dashed from 6 to 12: the shape the browser tests send.
        let pts: Vec<Pt> = (0..=20).map(|i| [0.3, 0.9 - 0.04 * f64::from(i)]).collect();
        let hidden: Vec<bool> = (0..20).map(|i| (6..=12).contains(&i)).collect();
        let e = editable(&pts, &hidden).unwrap();
        assert_eq!(
            e.points,
            vec![[0.3, 0.9], [0.3, 0.66], [0.3, 0.38], [0.3, 0.1]]
        );
        assert_eq!(e.hidden, vec![[1, 2]]);
    }

    #[test]
    fn neighbouring_hidden_segments_join_into_one_range() {
        // Bends inside the hidden stretch keep points there, so it spans
        // several kept segments: one range, not one per segment.
        let pts = vec![
            [0.1, 0.9],
            [0.2, 0.8],
            [0.3, 0.7],
            [0.5, 0.7],
            [0.6, 0.6],
            [0.6, 0.2],
        ];
        let hidden = [false, true, true, true, false];
        let e = editable(&pts, &hidden).unwrap();
        assert_eq!(e.points, pts);
        assert_eq!(e.hidden, vec![[1, 4]]);
    }

    #[test]
    fn a_corner_is_kept() {
        let pts = vec![[0.1, 0.9], [0.2, 0.5], [0.3, 0.1], [0.5, 0.1], [0.7, 0.1]];
        let e = editable(&pts, &[]).unwrap();
        assert_eq!(e.points, vec![[0.1, 0.9], [0.3, 0.1], [0.7, 0.1]]);
    }

    #[test]
    fn the_part_outside_the_photo_is_dropped_not_pressed_onto_its_edge() {
        let pts = vec![[0.5, 1.4], [0.5, 1.2], [0.5, 0.9], [0.5, 0.5], [0.5, 0.1]];
        let e = editable(&pts, &[true, true, false, false]).unwrap();
        assert_eq!(e.points, vec![[0.5, 0.9], [0.5, 0.1]]);
        assert_eq!(e.hidden, Vec::<[usize; 2]>::new());
    }

    #[test]
    fn a_point_just_past_the_edge_counts_and_is_rounded_onto_it() {
        let e = editable(&[[0.5, 1.005], [0.5, 0.2]], &[]).unwrap();
        assert_eq!(e.points, vec![[0.5, 1.0], [0.5, 0.2]]);
    }

    #[test]
    fn fewer_than_two_points_inside_is_no_line() {
        assert!(editable(&[[2.0, 2.0], [3.0, 3.0]], &[false]).is_none());
        assert!(editable(&[[0.5, 0.5], [3.0, 3.0]], &[false]).is_none());
        assert!(editable(&[[0.5, 0.5]], &[]).is_none());
        assert!(editable(&[], &[]).is_none());
    }

    #[test]
    fn missing_hidden_flags_count_as_seen() {
        let e = editable(&straight(4), &[true]).unwrap();
        assert_eq!(e.points.len(), 3);
        assert_eq!(e.hidden, vec![[0, 1]]);
    }

    #[test]
    fn rounds_to_five_places_inside_the_photo() {
        assert!((round(0.123_456_7) - 0.123_46).abs() < 1e-12);
        assert!(round(-0.2).abs() < f64::EPSILON);
        assert!((round(1.3) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn simplify_keeps_fixed_points_and_ignores_ones_out_of_range() {
        let pts = straight(10);
        assert_eq!(simplify(&pts, SIMPLIFY, &[0, 10]), vec![0, 10]);
        assert_eq!(simplify(&pts, SIMPLIFY, &[10, 4, 0, 4, 99]), vec![0, 4, 10]);
        assert_eq!(simplify(&pts, SIMPLIFY, &[]), Vec::<usize>::new());
    }

    #[test]
    fn distance_to_a_segment_and_to_a_single_point() {
        assert!((dist_to_segment([0.5, 0.5], [0.0, 0.0], [1.0, 0.0]) - 0.5).abs() < 1e-12);
        assert!((dist_to_segment([2.0, 0.0], [0.0, 0.0], [1.0, 0.0]) - 1.0).abs() < 1e-12);
        assert!((dist_to_segment([3.0, 4.0], [0.0, 0.0], [0.0, 0.0]) - 5.0).abs() < 1e-12);
    }
}
