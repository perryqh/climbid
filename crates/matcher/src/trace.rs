//! Lines that follow the rock: between two taps on the desk, route the segment
//! along the strongest crack or edge nearby instead of drawing it straight.
//!
//! This is "intelligent scissors" (live-wire): a least-cost path over a cost map
//! where cracks (thin features darker than the rock around them) and edges (strong
//! brightness changes, such as an arete or the lip of a roof) are cheap and plain
//! rock is dear. The search stays inside a corridor around the straight segment,
//! so a line can bend to follow a crack but never wanders off to another one, and
//! one segment costs a few milliseconds once the photo's [`EdgeMap`] is built.
//!
//! When nothing worth following lies between the taps, the trace says so and the
//! segment stays straight: on blank rock a wiggly line is worse than a straight one.

use crate::features::{load_upright, load_upright_bytes};
use anyhow::Result;
use image::DynamicImage;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::Path;

/// A path pixel counts as on a crack or edge at this feature strength or more
/// (0 = plain rock, 1 = as strong as the photo's strongest cracks and edges).
pub const ON_FEATURE: f32 = 0.35;

/// The segment follows the path only when at least this share of the path's
/// pixels are on a crack or edge. Below it, the path was hopping between bits
/// of texture and the segment stays straight.
pub const MIN_COVERAGE: f32 = 0.75;

/// The segment follows the path only when the path is at most this much longer
/// than the straight segment. Longer paths were weaving between bits of texture
/// on open rock; on real photos, paths along cracks, corners and aretes between
/// two taps came out 4 to 9 percent longer, paths across open faces 17 to 41.
pub const MAX_DETOUR: f64 = 1.3;

/// Added to every step's cost, so that among equally good paths the shorter wins
/// and the path doesn't take long detours through middling texture.
const STEP_COST: f32 = 0.25;

/// The corridor's half width, as a fraction of the segment's length, and its
/// bounds in working pixels (the working image's long side is 1600 px).
const CORRIDOR_FRACTION: f64 = 0.25;
const CORRIDOR_MIN_PX: f64 = 8.0;
const CORRIDOR_MAX_PX: f64 = 80.0;

/// Points closer than this to the simplified path are dropped (working pixels).
const SIMPLIFY_PX: f64 = 1.5;

/// A path that never strays further than this from the straight segment is
/// returned as the straight segment (working pixels).
const STRAIGHT_PX: f64 = 2.0;

/// The most points a traced segment adds between its two ends.
pub const MAX_INNER_POINTS: usize = 40;

/// Segments shorter than this stay straight (working pixels).
const MIN_SEGMENT_PX: f64 = 4.0;

/// A photo's cost map at working size: 0 for its strongest cracks and edges, 255
/// for plain rock. About 2 MB for a 1600 x 1200 photo.
pub struct EdgeMap {
    w: usize,
    h: usize,
    cost: Vec<u8>,
}

/// One traced segment, in 0-1 fractions of the upright photo.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    /// The segment's points, `from` first and `to` last, exactly as given.
    pub points: Vec<[f64; 2]>,
    /// True when the segment follows a crack or edge; false when it stayed
    /// straight (then `points` is just the two ends).
    pub followed: bool,
    /// Share of the path found that runs on a crack or edge, 0 to 1.
    pub coverage: f32,
}

impl EdgeMap {
    /// Builds the cost map of a photo file, upright and at working size.
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self::from_image(&load_upright(path)?))
    }

    /// As [`EdgeMap::load`], for a photo held in memory.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Ok(Self::from_image(&load_upright_bytes(bytes)?))
    }

    /// Builds the cost map of an upright image (used as is, at any size).
    pub fn from_image(img: &DynamicImage) -> Self {
        let gray = img.to_luma32f();
        let (w, h) = (gray.width() as usize, gray.height() as usize);
        let g: Vec<f32> = gray.into_raw();
        let cracks = crack_strength(&g, w, h);
        let edges = edge_strength(&g, w, h);
        // Scale by the photo's own strong features, but never so far that the
        // grain of open rock reads as cracks: on a photo with no real cracks, the
        // 98th percentile is just texture. The floors sit between the texture of
        // plain rock (about 0.02 and 0.01) and Devil's Lake field photos (0.10, 0.05).
        let crack_top = percentile(&cracks, 0.98).max(CRACK_FLOOR);
        let edge_top = percentile(&edges, 0.98).max(EDGE_FLOOR);
        let cost = cracks
            .iter()
            .zip(&edges)
            .map(|(c, e)| {
                let c = (c / crack_top).min(1.0);
                // Edges count a little less than cracks: a route follows a crack
                // far more often than it follows a change in colour.
                let e = EDGE_WEIGHT * (e / edge_top).min(1.0);
                (255.0 * (1.0 - c.max(e))).round() as u8
            })
            .collect();
        Self { w, h, cost }
    }

    /// The cost map as a grey image (dark = cheap), for checking by eye.
    pub fn cost_image(&self) -> image::GrayImage {
        image::GrayImage::from_raw(self.w as u32, self.h as u32, self.cost.clone())
            .expect("the map holds w x h costs")
    }

    /// The working size this map was built at.
    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// Feature strength at a working pixel, 0 to 1.
    fn strength(&self, i: usize) -> f32 {
        1.0 - f32::from(self.cost[i]) / 255.0
    }

    /// Traces from `from` to `to` (0-1 fractions of the upright photo; values
    /// outside 0-1 are clamped). The ends are returned exactly as given.
    pub fn trace(&self, from: [f64; 2], to: [f64; 2]) -> Trace {
        let from = [from[0].clamp(0.0, 1.0), from[1].clamp(0.0, 1.0)];
        let to = [to[0].clamp(0.0, 1.0), to[1].clamp(0.0, 1.0)];
        let straight = |coverage| Trace {
            points: vec![from, to],
            followed: false,
            coverage,
        };
        let (w, h) = (self.w as f64, self.h as f64);
        let a = [from[0] * w, from[1] * h];
        let b = [to[0] * w, to[1] * h];
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if len < MIN_SEGMENT_PX {
            return straight(0.0);
        }
        let Some(path) = self.search(a, b, len) else {
            return straight(0.0);
        };
        let on = path
            .iter()
            .filter(|&&i| self.strength(i) >= ON_FEATURE)
            .count();
        let coverage = on as f32 / path.len().max(1) as f32;
        if coverage < MIN_COVERAGE {
            return straight(coverage);
        }
        // Pixel centres, with the exact taps at the two ends.
        let mut pts: Vec<[f64; 2]> = path
            .iter()
            .map(|&i| [(i % self.w) as f64 + 0.5, (i / self.w) as f64 + 0.5])
            .collect();
        pts[0] = a;
        *pts.last_mut().expect("a path has its two ends") = b;
        let pts = simplify(&pts, SIMPLIFY_PX, MAX_INNER_POINTS);
        let off = pts
            .iter()
            .map(|p| dist_to_segment(*p, a, b))
            .fold(0.0, f64::max);
        if off < STRAIGHT_PX || pts.len() <= 2 {
            return straight(coverage);
        }
        let path_len: f64 = pts
            .windows(2)
            .map(|q| (q[1][0] - q[0][0]).hypot(q[1][1] - q[0][1]))
            .sum();
        if path_len > MAX_DETOUR * len {
            return straight(coverage);
        }
        let mut points: Vec<[f64; 2]> = pts
            .iter()
            .map(|p| {
                [
                    round5((p[0] / w).clamp(0.0, 1.0)),
                    round5((p[1] / h).clamp(0.0, 1.0)),
                ]
            })
            .collect();
        points[0] = from;
        *points.last_mut().expect("at least two points") = to;
        // Rounding can land an inner point on an end or on its neighbour; the desk
        // refuses a line that repeats a point, so drop repeats.
        points.dedup();
        if points.len() <= 2 {
            return straight(coverage);
        }
        Trace {
            points,
            followed: true,
            coverage,
        }
    }

    /// Least-cost 8-connected path from working point `a` to `b`, inside the
    /// corridor around the segment. Returns pixel indexes, `a`'s first.
    fn search(&self, a: [f64; 2], b: [f64; 2], len: f64) -> Option<Vec<usize>> {
        const STEPS: [(isize, isize, f32); 8] = [
            (1, 0, 1.0),
            (-1, 0, 1.0),
            (0, 1, 1.0),
            (0, -1, 1.0),
            (1, 1, std::f32::consts::SQRT_2),
            (1, -1, std::f32::consts::SQRT_2),
            (-1, 1, std::f32::consts::SQRT_2),
            (-1, -1, std::f32::consts::SQRT_2),
        ];
        let half = (len * CORRIDOR_FRACTION).clamp(CORRIDOR_MIN_PX, CORRIDOR_MAX_PX);
        let pix = |p: [f64; 2]| {
            (
                (p[0].floor() as isize).clamp(0, self.w as isize - 1) as usize,
                (p[1].floor() as isize).clamp(0, self.h as isize - 1) as usize,
            )
        };
        let (sx, sy) = pix(a);
        let (ex, ey) = pix(b);
        let x0 = ((a[0].min(b[0]) - half).floor().max(0.0)) as usize;
        let y0 = ((a[1].min(b[1]) - half).floor().max(0.0)) as usize;
        let x1 = ((a[0].max(b[0]) + half).ceil() as usize).min(self.w - 1);
        let y1 = ((a[1].max(b[1]) + half).ceil() as usize).min(self.h - 1);
        let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
        let inside = |x: usize, y: usize| {
            dist_to_segment([x as f64 + 0.5, y as f64 + 0.5], a, b) <= half
                || (x, y) == (sx, sy)
                || (x, y) == (ex, ey)
        };
        let local = |x: usize, y: usize| (y - y0) * bw + (x - x0);
        let mut best = vec![f32::INFINITY; bw * bh];
        let mut prev = vec![u32::MAX; bw * bh];
        let mut heap = BinaryHeap::new();
        let start = local(sx, sy);
        let goal = local(ex, ey);
        best[start] = 0.0;
        // Non-negative f32s order the same as their bits.
        heap.push(Reverse((0f32.to_bits(), start as u32)));
        while let Some(Reverse((d, i))) = heap.pop() {
            let (d, i) = (f32::from_bits(d), i as usize);
            if d > best[i] {
                continue;
            }
            if i == goal {
                break;
            }
            let (lx, ly) = (i % bw, i / bw);
            for (dx, dy, step) in STEPS {
                let nx = lx as isize + dx;
                let ny = ly as isize + dy;
                if nx < 0 || ny < 0 || nx >= bw as isize || ny >= bh as isize {
                    continue;
                }
                let (nx, ny) = (nx as usize, ny as usize);
                if !inside(nx + x0, ny + y0) {
                    continue;
                }
                let c = f32::from(self.cost[(ny + y0) * self.w + nx + x0]) / 255.0;
                let nd = d + (STEP_COST + c * c) * step;
                let n = ny * bw + nx;
                if nd < best[n] {
                    best[n] = nd;
                    prev[n] = i as u32;
                    heap.push(Reverse((nd.to_bits(), n as u32)));
                }
            }
        }
        if !best[goal].is_finite() {
            return None;
        }
        let mut path = vec![goal];
        let mut i = goal;
        while i != start {
            i = prev[i] as usize;
            path.push(i);
        }
        path.reverse();
        Some(
            path.into_iter()
                .map(|i| (i / bw + y0) * self.w + i % bw + x0)
                .collect(),
        )
    }
}

/// The least crack and edge measures that count as fully strong (photo
/// brightness 0-1); see [`EdgeMap::from_image`].
const CRACK_FLOOR: f32 = 0.05;
const EDGE_FLOOR: f32 = 0.03;

/// How much a strong edge counts next to an equally strong crack.
const EDGE_WEIGHT: f32 = 0.8;

/// Crack scales (Gaussian sigma, working pixels): cracks about 3 to 15 px wide.
const CRACK_SIGMAS: [f32; 3] = [1.5, 3.0, 5.0];

/// Dark valleys that are long rather than round, at several widths: the larger
/// Hessian eigenvalue (the curvature across a dark line) minus the smaller one's
/// size (a dark spot curves the same way in every direction, so it cancels),
/// minus the slope (so the dark side of a step edge doesn't count as a crack).
fn crack_strength(g: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    for sigma in CRACK_SIGMAS {
        let s = blur(g, w, h, sigma);
        let at = |x: isize, y: isize| {
            s[(y.clamp(0, h as isize - 1) as usize) * w + x.clamp(0, w as isize - 1) as usize]
        };
        let norm = sigma * sigma;
        for y in 0..h as isize {
            for x in 0..w as isize {
                let c = at(x, y);
                let dxx = at(x + 1, y) - 2.0 * c + at(x - 1, y);
                let dyy = at(x, y + 1) - 2.0 * c + at(x, y - 1);
                let dxy = (at(x + 1, y + 1) - at(x + 1, y - 1) - at(x - 1, y + 1)
                    + at(x - 1, y - 1))
                    / 4.0;
                let mid = f32::midpoint(dxx, dyy);
                let r = (((dxx - dyy) / 2.0).powi(2) + dxy * dxy).sqrt();
                let (big, small) = (mid + r, mid - r);
                // Beside a step from dark to light rock the curvature looks like a
                // valley too, but there the slope is steep; in a crack's middle it
                // is flat. Taking off the slope (scaled the same way) cancels the
                // step's response at its peak and leaves the crack's.
                let slope = ((at(x + 1, y) - at(x - 1, y)) / 2.0)
                    .hypot((at(x, y + 1) - at(x, y - 1)) / 2.0);
                let v = (norm * (big - small.abs()) - sigma * slope).max(0.0);
                let o = &mut out[y as usize * w + x as usize];
                *o = o.max(v);
            }
        }
    }
    out
}

/// Long, straight-ish brightness edges (an arete, the lip of a roof): gradient
/// size times how consistently the gradient points one way nearby, so the rims
/// of small blotches and lichen spots count for little.
fn edge_strength(g: &[f32], w: usize, h: usize) -> Vec<f32> {
    let s = blur(g, w, h, 1.5);
    let at = |x: isize, y: isize| {
        s[(y.clamp(0, h as isize - 1) as usize) * w + x.clamp(0, w as isize - 1) as usize]
    };
    let (mut gx, mut gy) = (vec![0f32; w * h], vec![0f32; w * h]);
    for y in 0..h as isize {
        for x in 0..w as isize {
            let i = y as usize * w + x as usize;
            gx[i] = (at(x + 1, y) - at(x - 1, y)) / 2.0;
            gy[i] = (at(x, y + 1) - at(x, y - 1)) / 2.0;
        }
    }
    let xx: Vec<f32> = gx.iter().map(|v| v * v).collect();
    let yy: Vec<f32> = gy.iter().map(|v| v * v).collect();
    let xy: Vec<f32> = gx.iter().zip(&gy).map(|(a, b)| a * b).collect();
    let (xx, yy, xy) = (
        blur(&xx, w, h, 4.0),
        blur(&yy, w, h, 4.0),
        blur(&xy, w, h, 4.0),
    );
    (0..w * h)
        .map(|i| {
            let tr = xx[i] + yy[i];
            if tr <= 1e-12 {
                return 0.0;
            }
            let r = ((xx[i] - yy[i]).powi(2) + 4.0 * xy[i] * xy[i]).sqrt();
            let coherence = r / tr;
            gx[i].hypot(gy[i]) * coherence * coherence
        })
        .collect()
}

fn round5(v: f64) -> f64 {
    (v * 1e5).round() / 1e5
}

/// Gaussian blur, separable, edges clamped.
fn blur(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let r = (3.0 * sigma).ceil() as isize;
    let kernel: Vec<f32> = (-r..=r)
        .map(|i| (-((i * i) as f32) / (2.0 * sigma * sigma)).exp())
        .collect();
    let sum: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.iter().map(|k| k / sum).collect();
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (k, kv) in kernel.iter().enumerate() {
                let xx = (x as isize + k as isize - r).clamp(0, w as isize - 1) as usize;
                acc += kv * src[y * w + xx];
            }
            tmp[y * w + x] = acc;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (k, kv) in kernel.iter().enumerate() {
                let yy = (y as isize + k as isize - r).clamp(0, h as isize - 1) as usize;
                acc += kv * tmp[yy * w + x];
            }
            out[y * w + x] = acc;
        }
    }
    out
}

/// The `q` quantile of `v`, floored so a blank photo doesn't divide by zero.
fn percentile(v: &[f32], q: f64) -> f32 {
    if v.is_empty() {
        return 1.0;
    }
    let mut s = v.to_vec();
    let k = ((s.len() - 1) as f64 * q).round() as usize;
    let (_, x, _) = s.select_nth_unstable_by(k, f32::total_cmp);
    x.max(1e-3)
}

pub(crate) fn dist_to_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 {
        0.0
    } else {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
    };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

/// Ramer-Douglas-Peucker: drops points within `eps` of the simplified path,
/// then, while more than `max_inner` points sit between the ends, raises `eps`.
pub fn simplify(pts: &[[f64; 2]], eps: f64, max_inner: usize) -> Vec<[f64; 2]> {
    let mut eps = eps;
    loop {
        let out = rdp(pts, eps);
        if out.len() <= max_inner + 2 {
            return out;
        }
        eps *= 1.5;
    }
}

fn rdp(pts: &[[f64; 2]], eps: f64) -> Vec<[f64; 2]> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::XorShift;
    use image::{GrayImage, Luma};

    /// Rock-like texture: fine grain plus soft blotches of many sizes, no lines.
    fn rock(w: u32, h: u32, seed: u64) -> GrayImage {
        let mut rng = XorShift(seed);
        let mut img = GrayImage::from_fn(w, h, |_, _| Luma([128 + rng.below(10) as u8]));
        for _ in 0..(w * h / 300) {
            let (cx, cy) = (rng.below(w as usize) as i32, rng.below(h as usize) as i32);
            let r = 3 + rng.below(10) as i32;
            let v = 112 + rng.below(36) as u8;
            imageproc::drawing::draw_filled_circle_mut(&mut img, (cx, cy), r, Luma([v]));
        }
        image::imageops::blur(&img, 1.0)
    }

    /// Crack centre x at height y: a wavy vertical crack.
    fn crack_x(y: f64) -> f64 {
        200.0 + 40.0 * (y / 60.0).sin()
    }

    fn with_crack(mut img: GrayImage) -> GrayImage {
        for y in 0..img.height() {
            let cx = crack_x(f64::from(y) + 0.5);
            for x in 0..img.width() {
                let d = (f64::from(x) + 0.5 - cx).abs();
                if d <= 2.0 {
                    img.put_pixel(x, y, Luma([35]));
                }
            }
        }
        img
    }

    fn norm(p: [f64; 2], w: f64, h: f64) -> [f64; 2] {
        [p[0] / w, p[1] / h]
    }

    /// Largest distance in working px from any point of the traced polyline
    /// (sampled along its segments) to the crack.
    fn off_crack(t: &Trace, w: f64, h: f64) -> f64 {
        let mut worst: f64 = 0.0;
        for s in t.points.windows(2) {
            for k in 0..=20 {
                let f = f64::from(k) / 20.0;
                let x = (s[0][0] + f * (s[1][0] - s[0][0])) * w;
                let y = (s[0][1] + f * (s[1][1] - s[0][1])) * h;
                // Distance to the crack, approximated by horizontal distance on a
                // crack that is mostly vertical, divided by its steepest slope.
                worst = worst.max((x - crack_x(y)).abs());
            }
        }
        worst
    }

    #[test]
    fn a_segment_follows_a_wavy_crack_between_two_taps() {
        let (w, h) = (400u32, 400u32);
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(with_crack(rock(w, h, 7))));
        let (wf, hf) = (f64::from(w), f64::from(h));
        let from = norm([crack_x(20.0), 20.0], wf, hf);
        let to = norm([crack_x(380.0), 380.0], wf, hf);
        let t = map.trace(from, to);
        assert!(t.followed, "{t:?}");
        assert_eq!(t.points[0], from);
        assert_eq!(*t.points.last().unwrap(), to);
        assert!(
            t.points.len() > 4,
            "a wavy crack needs bends: {:?}",
            t.points
        );
        assert!(t.points.len() <= MAX_INNER_POINTS + 2);
        let off = off_crack(&t, wf, hf);
        assert!(off < 4.0, "strays {off:.1} px from the crack");
        // The straight segment would stray much further.
        let straight = Trace {
            points: vec![from, to],
            followed: false,
            coverage: 0.0,
        };
        assert!(off_crack(&straight, wf, hf) > 25.0);
        assert!(t.coverage > 0.9, "{}", t.coverage);
    }

    #[test]
    fn taps_a_little_off_the_crack_still_find_it() {
        let (w, h) = (400u32, 400u32);
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(with_crack(rock(w, h, 3))));
        let (wf, hf) = (f64::from(w), f64::from(h));
        let from = norm([crack_x(40.0) + 5.0, 40.0], wf, hf);
        let to = norm([crack_x(330.0) - 5.0, 330.0], wf, hf);
        let t = map.trace(from, to);
        assert!(t.followed);
        // Inner points (away from the ends that sit off it) lie on the crack.
        for p in &t.points[1..t.points.len() - 1] {
            let (x, y) = (p[0] * wf, p[1] * hf);
            if y > 60.0 && y < 310.0 {
                assert!(
                    (x - crack_x(y)).abs() < 4.0,
                    "point {x:.0},{y:.0} off the crack"
                );
            }
        }
    }

    #[test]
    fn plain_rock_stays_straight() {
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(rock(400, 400, 11)));
        let (from, to) = ([0.2, 0.1], [0.6, 0.9]);
        let t = map.trace(from, to);
        assert!(!t.followed, "{t:?}");
        assert_eq!(t.points, vec![from, to]);
        assert!(t.coverage < MIN_COVERAGE);
    }

    #[test]
    fn a_blank_photo_stays_straight_and_does_not_divide_by_zero() {
        let img = GrayImage::from_pixel(100, 80, Luma([90]));
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(img));
        let t = map.trace([0.1, 0.1], [0.9, 0.9]);
        assert_eq!(t.points, vec![[0.1, 0.1], [0.9, 0.9]]);
        assert!(!t.followed);
        assert!(t.coverage.is_finite());
    }

    #[test]
    fn a_line_along_a_straight_crack_adds_no_points() {
        let mut img = rock(300, 300, 5);
        for y in 0..300 {
            for x in 148..152 {
                img.put_pixel(x, y, Luma([30]));
            }
        }
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(img));
        let t = map.trace([0.5, 0.05], [0.5, 0.95]);
        assert_eq!(t.points, vec![[0.5, 0.05], [0.5, 0.95]], "{t:?}");
        assert!(!t.followed);
        assert!(t.coverage > MIN_COVERAGE, "it is on a crack, just straight");
    }

    #[test]
    fn a_line_follows_a_wavy_edge_between_light_and_dark_rock() {
        // An arete seen from the side: dark rock left of a wavy boundary, light right.
        let (w, h) = (300u32, 300u32);
        let edge = |y: f64| 150.0 + 30.0 * (y / 50.0).sin();
        let mut rng = XorShift(9);
        let img = GrayImage::from_fn(w, h, |x, y| {
            let base = if (f64::from(x) + 0.5) < edge(f64::from(y) + 0.5) {
                60
            } else {
                190
            };
            Luma([base + rng.below(20) as u8])
        });
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(img));
        let (wf, hf) = (f64::from(w), f64::from(h));
        let t = map.trace(
            norm([edge(10.0), 10.0], wf, hf),
            norm([edge(290.0), 290.0], wf, hf),
        );
        assert!(t.followed, "{t:?}");
        for s in t.points.windows(2) {
            for k in 0..=10 {
                let f = f64::from(k) / 10.0;
                let x = (s[0][0] + f * (s[1][0] - s[0][0])) * wf;
                let y = (s[0][1] + f * (s[1][1] - s[0][1])) * hf;
                assert!((x - edge(y)).abs() < 4.0, "{x:.0},{y:.0} off the edge");
            }
        }
    }

    #[test]
    fn the_path_stays_in_its_corridor_and_ignores_a_crack_further_away() {
        // A strong straight crack 100 px left of a short segment on plain rock.
        let mut img = rock(400, 400, 13);
        for y in 0..400 {
            for x in 98..102 {
                img.put_pixel(x, y, Luma([20]));
            }
        }
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(img));
        let (from, to) = ([0.5, 0.3], [0.5, 0.6]);
        let t = map.trace(from, to);
        let half = (0.3 * 400.0 * CORRIDOR_FRACTION).clamp(CORRIDOR_MIN_PX, CORRIDOR_MAX_PX);
        for p in &t.points {
            let d = dist_to_segment([p[0] * 400.0, p[1] * 400.0], [200.0, 120.0], [200.0, 240.0]);
            assert!(d <= half + 1.0, "{p:?} is {d:.0} px out, corridor {half}");
        }
        assert!(!t.followed);
    }

    #[test]
    fn very_short_and_zero_length_segments_stay_straight() {
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(with_crack(rock(400, 400, 1))));
        let t = map.trace([0.5, 0.5], [0.5, 0.5]);
        assert_eq!(t.points, vec![[0.5, 0.5], [0.5, 0.5]]);
        let t = map.trace([0.5, 0.5], [0.505, 0.5]);
        assert_eq!(t.points.len(), 2);
    }

    #[test]
    fn ends_outside_the_photo_are_clamped_and_never_panic() {
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(with_crack(rock(200, 150, 2))));
        for (a, b) in [
            ([-0.5, -0.5], [1.5, 1.5]),
            ([0.0, 0.0], [1.0, 1.0]),
            ([1.0, 0.0], [0.0, 1.0]),
            ([1.0, 1.0], [1.0, 0.0]),
        ] {
            let t = map.trace(a, b);
            assert!(t.points.len() >= 2);
            for p in &t.points {
                assert!(
                    (0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1]),
                    "{p:?}"
                );
            }
            assert_eq!(t.points[0], [a[0].clamp(0.0, 1.0), a[1].clamp(0.0, 1.0)]);
        }
    }

    #[test]
    fn traced_points_never_repeat() {
        let map = EdgeMap::from_image(&DynamicImage::ImageLuma8(with_crack(rock(400, 400, 4))));
        for k in 0..8 {
            let y0 = 10.0 + 40.0 * f64::from(k);
            let t = map.trace(
                [crack_x(y0) / 400.0, y0 / 400.0],
                [crack_x(y0 + 45.0) / 400.0, (y0 + 45.0) / 400.0],
            );
            for s in t.points.windows(2) {
                assert_ne!(s[0], s[1], "{t:?}");
            }
        }
    }

    #[test]
    fn the_map_is_built_from_a_jpeg_at_working_size() {
        let img = DynamicImage::ImageLuma8(with_crack(rock(400, 300, 6))).to_rgb8();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&img)
            .unwrap();
        let map = EdgeMap::from_bytes(&bytes).unwrap();
        assert_eq!(map.size(), (400, 300));
        let t = map.trace(
            [crack_x(20.0) / 400.0, 20.0 / 300.0],
            [crack_x(280.0) / 400.0, 280.0 / 300.0],
        );
        assert!(t.followed);
        assert!(EdgeMap::from_bytes(b"not a photo").is_err());
    }

    #[test]
    fn simplify_keeps_corners_and_caps_the_point_count() {
        let pts = vec![
            [0.0, 0.0],
            [5.0, 0.1],
            [10.0, 0.0],
            [10.0, 10.0],
            [10.1, 15.0],
            [10.0, 20.0],
        ];
        assert_eq!(
            simplify(&pts, 1.0, 40),
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 20.0]]
        );
        let zig: Vec<[f64; 2]> = (0..500)
            .map(|i| [f64::from(i), if i % 2 == 0 { 0.0 } else { 9.0 }])
            .collect();
        let s = simplify(&zig, 1.0, 10);
        assert!(s.len() <= 12, "{}", s.len());
        assert_eq!(s[0], zig[0]);
        assert_eq!(*s.last().unwrap(), *zig.last().unwrap());
        assert_eq!(simplify(&pts[..2], 1.0, 0), pts[..2].to_vec());
    }

    #[test]
    fn distance_to_a_segment_and_to_a_point() {
        assert_eq!(dist_to_segment([5.0, 3.0], [0.0, 0.0], [10.0, 0.0]), 3.0);
        assert_eq!(dist_to_segment([-3.0, 4.0], [0.0, 0.0], [10.0, 0.0]), 5.0);
        assert_eq!(dist_to_segment([3.0, 4.0], [0.0, 0.0], [0.0, 0.0]), 5.0);
    }
}
