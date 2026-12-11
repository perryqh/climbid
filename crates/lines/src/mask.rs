//! A rock mask from rock pieces (issue 87, moved here for issue 183).
//!
//! The nightly segmentation model splits a reference photo into pieces, each a
//! set of even-odd rings in photo fractions. A person picks which pieces are
//! rock; [`from_pieces`] turns those into the one outline a sidecar's
//! `rock_mask` holds. The server runs it for `POST .../pieces/mask` and the desk
//! runs the same code in the browser (`crates/lines-wasm`), so the mask follows
//! each tap without a round trip.

use crate::{Pt, dist_to_segment, round};

/// The mask grid's long side, in cells. Fine enough for a mask that only has to
/// keep features off trees and sky; coarse enough to be quick on a phone and on
/// the server's one CPU.
const GRID: usize = 400;
/// Gaps up to this many cells between chosen pieces are closed, so neighbouring
/// pieces of one wall join into one mask.
const CLOSE_CELLS: usize = 3;
/// The most points a mask made from pieces has.
pub const MAX_MASK_POINTS: usize = 80;

/// A rock mask built from the chosen pieces.
#[derive(Debug, Clone, PartialEq)]
pub struct Mask {
    /// One outline, in 0-1 fractions, ready for the sidecar's `rock_mask`.
    pub points: Vec<Pt>,
    /// Share of the chosen pieces' area inside it, 0 to 1. Below 1 when chosen
    /// pieces lie apart and only the biggest group could be kept.
    pub kept: f64,
}

/// The rock mask for the `chosen` pieces (each its rings) of a `width` x
/// `height` photo: the pieces drawn on a grid with the photo's shape, small gaps
/// closed, the biggest joined group kept with its holes filled, and its outline
/// simplified. None when nothing is chosen or what is chosen is too small to
/// outline.
pub fn from_pieces<'a>(
    width: u32,
    height: u32,
    chosen: impl IntoIterator<Item = &'a [Vec<Pt>]>,
) -> Option<Mask> {
    let (gw, gh) = if width >= height {
        (
            GRID,
            ((GRID as f64 * f64::from(height) / f64::from(width.max(1))).round() as usize).max(2),
        )
    } else {
        (
            ((GRID as f64 * f64::from(width) / f64::from(height)).round() as usize).max(2),
            GRID,
        )
    };
    let mut grid = vec![false; gw * gh];
    for rings in chosen {
        fill_even_odd(&mut grid, gw, gh, rings);
    }
    let chosen = grid.iter().filter(|c| **c).count();
    if chosen == 0 {
        return None;
    }
    let grid = erode(&dilate(&grid, gw, gh, CLOSE_CELLS), gw, gh, CLOSE_CELLS);
    let blob = fill_holes(&biggest_group(&grid, gw, gh), gw, gh);
    let kept_cells = blob.iter().zip(&grid).filter(|(b, g)| **b && **g).count();
    let outline = trace_outline(&blob, gw, gh)?;
    let simple = simplify_ring(&outline, 1.0, MAX_MASK_POINTS - 2);
    // The outline is closed; RDP keeps its first point twice (start and end).
    let mut pts: Vec<Pt> = simple
        .iter()
        .map(|p| [round(p[0] / gw as f64), round(p[1] / gh as f64)])
        .collect();
    pts.dedup();
    if pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    if pts.len() < 3 {
        return None;
    }
    Some(Mask {
        points: pts,
        kept: (kept_cells as f64 / grid.iter().filter(|c| **c).count().max(1) as f64).min(1.0),
    })
}

/// Whether `p` is inside `rings`, combined even-odd (a ring inside another is a hole).
pub fn inside(rings: &[Vec<Pt>], p: Pt) -> bool {
    let mut c = false;
    for r in rings {
        for k in 0..r.len() {
            let (a, b) = (r[k], r[(k + 1) % r.len()]);
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
            {
                c = !c;
            }
        }
    }
    c
}

/// The summed area of `rings` (each ring's absolute shoelace area), in squared
/// fractions: enough to tell a small piece from a big one.
pub fn area(rings: &[Vec<Pt>]) -> f64 {
    rings
        .iter()
        .map(|r| {
            let mut s = 0.0;
            for k in 0..r.len() {
                let (a, b) = (r[k], r[(k + 1) % r.len()]);
                s += a[0] * b[1] - b[0] * a[1];
            }
            s.abs() / 2.0
        })
        .sum()
}

/// The piece a tap at `p` means: the smallest of `pieces` (by [`area`]) that
/// holds `p`, so a tree drawn inside the wall wins over the wall. The first
/// one wins a tie. None when no piece holds it.
pub fn piece_at<'a>(pieces: impl IntoIterator<Item = &'a [Vec<Pt>]>, p: Pt) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (i, rings) in pieces.into_iter().enumerate() {
        if !inside(rings, p) {
            continue;
        }
        let a = area(rings);
        if best.is_none_or(|(_, b)| a < b) {
            best = Some((i, a));
        }
    }
    best.map(|(i, _)| i)
}

/// Ramer-Douglas-Peucker: drops points within `eps` of the simplified outline,
/// raising `eps` until at most `max_inner` points sit between the two ends.
fn simplify_ring(pts: &[Pt], eps: f64, max_inner: usize) -> Vec<Pt> {
    // Close the ring so the last stretch back to the start is simplified too.
    let mut ring = pts.to_vec();
    if let Some(&f) = pts.first() {
        ring.push(f);
    }
    let mut eps = eps;
    loop {
        let out = rdp(&ring, eps);
        if out.len() <= max_inner + 2 {
            return out;
        }
        eps *= 1.5;
    }
}

fn rdp(pts: &[Pt], eps: f64) -> Vec<Pt> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0, pts.len() - 1)];
    while let Some((s, e)) = stack.pop() {
        let (mut far, mut at) = (0.0, 0);
        for (i, p) in pts.iter().enumerate().take(e).skip(s + 1) {
            let d = dist_to_segment(*p, pts[s], pts[e]);
            if d > far {
                far = d;
                at = i;
            }
        }
        if far > eps {
            keep[at] = true;
            stack.push((s, at));
            stack.push((at, e));
        }
    }
    pts.iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}

/// Sets every cell whose centre is inside `rings` (even-odd), flipping cells
/// already set by other pieces only to set, never to clear.
fn fill_even_odd(grid: &mut [bool], gw: usize, gh: usize, rings: &[Vec<Pt>]) {
    let mut xs = Vec::new();
    for y in 0..gh {
        let v = (y as f64 + 0.5) / gh as f64;
        xs.clear();
        for r in rings {
            for k in 0..r.len() {
                let (a, b) = (r[k], r[(k + 1) % r.len()]);
                if (a[1] <= v) != (b[1] <= v) {
                    xs.push(a[0] + (v - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                }
            }
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.as_chunks::<2>().0 {
            // Cells whose centres lie between the two crossings.
            let x0 = (pair[0] * gw as f64 - 0.5).ceil().max(0.0) as usize;
            let x1 = ((pair[1] * gw as f64 - 0.5).floor()).min(gw as f64 - 1.0);
            if x1 < 0.0 {
                continue;
            }
            for x in x0..=(x1 as usize) {
                grid[y * gw + x] = true;
            }
        }
    }
}

fn dilate(g: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    square(g, w, h, r, true)
}

fn erode(g: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    square(g, w, h, r, false)
}

/// Dilation (any set within `r`) or erosion (all set within `r`) by a square,
/// done as two passes. Off the grid counts as unset for dilation and set for
/// erosion, so a mask touching the photo's edge keeps touching it.
fn square(g: &[bool], w: usize, h: usize, r: usize, any: bool) -> Vec<bool> {
    let pass = |src: &[bool], horizontal: bool| -> Vec<bool> {
        let mut out = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut hit = !any;
                for d in 0..=2 * r {
                    let off = d as isize - r as isize;
                    let (xx, yy) = if horizontal {
                        (x as isize + off, y as isize)
                    } else {
                        (x as isize, y as isize + off)
                    };
                    let v = if xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize {
                        !any
                    } else {
                        src[yy as usize * w + xx as usize]
                    };
                    if any && v {
                        hit = true;
                        break;
                    }
                    if !any && !v {
                        hit = false;
                        break;
                    }
                }
                out[y * w + x] = hit;
            }
        }
        out
    };
    pass(&pass(g, true), false)
}

/// The biggest 8-connected group of set cells.
fn biggest_group(g: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut label = vec![0u32; w * h];
    let (mut best, mut best_n, mut next) = (0u32, 0usize, 0u32);
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !g[start] || label[start] != 0 {
            continue;
        }
        next += 1;
        label[start] = next;
        stack.push(start);
        let mut n = 0;
        while let Some(i) = stack.pop() {
            n += 1;
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if g[j] && label[j] == 0 {
                        label[j] = next;
                        stack.push(j);
                    }
                }
            }
        }
        if n > best_n {
            (best, best_n) = (next, n);
        }
    }
    label.iter().map(|&l| l != 0 && l == best).collect()
}

/// Sets every unset cell that can't reach the grid's edge through unset cells.
fn fill_holes(g: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut outside = vec![false; w * h];
    let mut stack: Vec<usize> = (0..w * h)
        .filter(|&i| {
            let (x, y) = (i % w, i / w);
            (x == 0 || y == 0 || x == w - 1 || y == h - 1) && !g[i]
        })
        .collect();
    for &i in &stack {
        outside[i] = true;
    }
    while let Some(i) = stack.pop() {
        let (x, y) = ((i % w) as isize, (i / w) as isize);
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let (nx, ny) = (x + dx, y + dy);
            if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                continue;
            }
            let j = ny as usize * w + nx as usize;
            if !g[j] && !outside[j] {
                outside[j] = true;
                stack.push(j);
            }
        }
    }
    outside.iter().map(|o| !o).collect()
}

/// The outer boundary of a single solid group of set cells, as cell corners in
/// grid units, walked clockwise. None for an empty grid.
fn trace_outline(g: &[bool], w: usize, h: usize) -> Option<Vec<Pt>> {
    let set = |x: isize, y: isize| {
        x >= 0 && y >= 0 && x < w as isize && y < h as isize && g[y as usize * w + x as usize]
    };
    // Start at the top-left corner of the first set cell (row-major), heading
    // right along its top edge. Directions: 0 right, 1 down, 2 left, 3 up.
    let first = g.iter().position(|c| *c)?;
    let (sx, sy) = ((first % w) as isize, (first / w) as isize);
    let (mut x, mut y, mut dir) = (sx, sy, 0usize);
    let mut pts = vec![[x as f64, y as f64]];
    let limit = 4 * (w + 1) * (h + 1);
    for _ in 0..limit {
        // Corner (x, y); the cells around it: a above-left, b above-right,
        // c below-left, d below-right. Keep set cells on the right-hand side.
        let (dx, dy) = [(1, 0), (0, 1), (-1, 0), (0, -1)][dir];
        x += dx;
        y += dy;
        if (x, y) == (sx, sy) {
            return Some(pts);
        }
        let ul = set(x - 1, y - 1);
        let ur = set(x, y - 1);
        let dl = set(x - 1, y);
        let dr = set(x, y);
        // The cell ahead-right and ahead-left of the corner, for each heading.
        let (ahead_right, ahead_left) = match dir {
            0 => (dr, ur),
            1 => (dl, dr),
            2 => (ul, dl),
            _ => (ur, ul),
        };
        let new_dir = if ahead_left {
            (dir + 3) % 4 // turn left
        } else if ahead_right {
            dir // straight on
        } else {
            (dir + 1) % 4 // turn right
        };
        if new_dir != dir {
            pts.push([x as f64, y as f64]);
        }
        dir = new_dir;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Pt> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    /// The mask of the pieces flagged true.
    fn mask(w: u32, h: u32, pieces: &[Vec<Vec<Pt>>], rock: &[bool]) -> Option<Mask> {
        from_pieces(
            w,
            h,
            pieces
                .iter()
                .zip(rock)
                .filter(|(_, r)| **r)
                .map(|(p, _)| p.as_slice()),
        )
    }

    fn one(ring: &[Pt], p: Pt) -> bool {
        inside(&[ring.to_vec()], p)
    }

    fn ring_area(ring: &[Pt]) -> f64 {
        area(&[ring.to_vec()])
    }

    #[test]
    fn one_rectangle_piece_becomes_a_four_corner_mask() {
        let m = mask(4000, 3000, &[vec![rect(0.2, 0.3, 0.7, 0.9)]], &[true]).unwrap();
        assert!(m.points.len() >= 4 && m.points.len() <= 6, "{:?}", m.points);
        assert!((ring_area(&m.points) - 0.5 * 0.6).abs() < 0.01);
        assert!(one(&m.points, [0.45, 0.6]));
        assert!(!one(&m.points, [0.1, 0.1]));
        assert!((m.kept - 1.0).abs() < 1e-9);
    }

    #[test]
    fn neighbouring_pieces_join_and_unchosen_ones_are_left_out() {
        // Two rock pieces side by side (a hairline gap between them), sky above.
        let pieces = [
            vec![rect(0.0, 0.0, 1.0, 0.3)],
            vec![rect(0.0, 0.3, 0.495, 1.0)],
            vec![rect(0.5, 0.3, 1.0, 1.0)],
        ];
        let m = mask(1000, 1000, &pieces, &[false, true, true]).unwrap();
        assert!(one(&m.points, [0.25, 0.6]) && one(&m.points, [0.75, 0.6]));
        assert!(one(&m.points, [0.497, 0.6]), "the gap is closed");
        assert!(!one(&m.points, [0.5, 0.15]), "sky stays out");
        assert!((ring_area(&m.points) - 0.7).abs() < 0.01);
        assert!(m.kept > 0.99);
    }

    #[test]
    fn flipping_a_piece_changes_the_mask() {
        let pieces = [
            vec![rect(0.0, 0.0, 1.0, 0.3)],
            vec![rect(0.0, 0.3, 1.0, 1.0)],
        ];
        let rock_only = mask(1000, 800, &pieces, &[false, true]).unwrap();
        let both = mask(1000, 800, &pieces, &[true, true]).unwrap();
        assert!(!one(&rock_only.points, [0.5, 0.1]));
        assert!(one(&both.points, [0.5, 0.1]));
        assert!(mask(1000, 800, &pieces, &[false, false]).is_none());
    }

    #[test]
    fn apart_pieces_keep_the_biggest_and_say_how_much() {
        let pieces = [
            vec![rect(0.05, 0.1, 0.55, 0.9)],
            vec![rect(0.8, 0.4, 0.95, 0.6)],
        ];
        let m = mask(1000, 1000, &pieces, &[true, true]).unwrap();
        assert!(one(&m.points, [0.3, 0.5]));
        assert!(!one(&m.points, [0.87, 0.5]));
        let expect = 0.4 / (0.4 + 0.03);
        assert!((m.kept - expect).abs() < 0.02, "{} vs {expect}", m.kept);
    }

    #[test]
    fn a_hole_in_the_chosen_rock_is_filled() {
        // A piece with a hole (even-odd ring inside), the hole being a tree piece.
        let pieces = [
            vec![rect(0.1, 0.1, 0.9, 0.9), rect(0.4, 0.4, 0.6, 0.6)],
            vec![rect(0.4, 0.4, 0.6, 0.6)],
        ];
        let m = mask(1000, 1000, &pieces, &[true, false]).unwrap();
        // The mask is one outline, so the hole is filled.
        assert!(one(&m.points, [0.5, 0.5]));
        assert!((ring_area(&m.points) - 0.64).abs() < 0.01);
    }

    #[test]
    fn a_wiggly_outline_is_simplified_to_at_most_the_point_cap() {
        // A comb: many teeth along the top edge.
        let mut ring = vec![[0.05, 0.95]];
        for k in 0..60 {
            let x = 0.05 + f64::from(k) * 0.015;
            ring.push([x, 0.3]);
            ring.push([x + 0.0075, 0.1]);
        }
        ring.push([0.95, 0.3]);
        ring.push([0.95, 0.95]);
        let m = mask(4000, 3000, &[vec![ring]], &[true]).unwrap();
        assert!(m.points.len() <= MAX_MASK_POINTS, "{}", m.points.len());
        assert!(m.points.len() >= 4);
        for p in &m.points {
            assert!((0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1]));
        }
        for w in m.points.windows(2) {
            assert_ne!(w[0], w[1]);
        }
    }

    #[test]
    fn a_mask_reaching_the_photo_edge_keeps_reaching_it() {
        let m = mask(1600, 1200, &[vec![rect(0.0, 0.4, 1.0, 1.0)]], &[true]).unwrap();
        let (min_x, max_x, max_y) = m.points.iter().fold((1.0f64, 0.0f64, 0.0f64), |a, p| {
            (a.0.min(p[0]), a.1.max(p[0]), a.2.max(p[1]))
        });
        assert!(
            min_x < 0.005 && max_x > 0.995 && max_y > 0.995,
            "{:?}",
            m.points
        );
    }

    #[test]
    fn portrait_photos_use_a_portrait_grid() {
        let m = mask(3000, 4000, &[vec![rect(0.25, 0.25, 0.75, 0.75)]], &[true]).unwrap();
        assert!((ring_area(&m.points) - 0.25).abs() < 0.01);
    }

    #[test]
    fn a_tiny_piece_that_covers_no_cell_gives_no_mask() {
        let tiny = [vec![rect(0.5, 0.5, 0.5005, 0.5005)]];
        assert!(mask(1000, 1000, &tiny, &[true]).is_none());
    }

    #[test]
    fn a_tap_picks_the_smallest_piece_holding_it() {
        // Sky, the wall with a hole for the tree, and the tree drawn on top.
        let pieces = [
            vec![rect(0.0, 0.0, 1.0, 0.3)],
            vec![rect(0.0, 0.3, 1.0, 1.0), rect(0.6, 0.5, 0.8, 0.8)],
            vec![rect(0.6, 0.5, 0.8, 0.8)],
        ];
        let at = |p| piece_at(pieces.iter().map(Vec::as_slice), p);
        assert_eq!(at([0.5, 0.15]), Some(0));
        assert_eq!(at([0.3, 0.6]), Some(1));
        assert_eq!(at([0.7, 0.65]), Some(2), "the tree, not the wall around it");
        assert_eq!(at([1.5, 0.5]), None);
        // A ring hole is outside its piece.
        assert!(!inside(&pieces[1], [0.7, 0.65]));
        assert!(
            (area(&pieces[1]) - (0.7 + 0.06)).abs() < 1e-9,
            "rings add up"
        );
    }

    #[test]
    fn equal_pieces_go_to_the_first() {
        let pieces = [
            vec![rect(0.0, 0.0, 1.0, 1.0)],
            vec![rect(0.0, 0.0, 1.0, 1.0)],
        ];
        assert_eq!(
            piece_at(pieces.iter().map(Vec::as_slice), [0.5, 0.5]),
            Some(0)
        );
    }

    #[test]
    fn outline_of_a_single_cell_and_of_an_l_shape() {
        let g = vec![false, false, false, false, true, false, false, false, false];
        let o = trace_outline(&g, 3, 3).unwrap();
        assert_eq!(o, vec![[1.0, 1.0], [2.0, 1.0], [2.0, 2.0], [1.0, 2.0]]);
        // L: cells (0,0), (0,1), (1,1).
        let g = vec![true, false, true, true];
        let o = trace_outline(&g, 2, 2).unwrap();
        assert_eq!(o.len(), 6, "{o:?}");
        assert!((ring_area(&o) - 3.0).abs() < 1e-9);
        assert!(trace_outline(&[false; 4], 2, 2).is_none());
    }
}
