//! Lines that follow the rock, on the server: the photo decoded and handed to
//! the shared tracing code in `climbid_engine_lines::trace`, which the desk also
//! runs in the browser (issue 165). See that module for how tracing works.

use crate::features::{load_upright, load_upright_bytes};
use anyhow::Result;
use image::DynamicImage;
use std::path::Path;

pub use climbid_engine_lines::trace::{
    CORRIDOR_FRACTION, CORRIDOR_MAX_PX, CORRIDOR_MIN_PX, EdgeMap, MAX_DETOUR, MAX_INNER_POINTS,
    MIN_COVERAGE, ON_FEATURE, Trace, dist_to_segment, simplify,
};

/// Builds the cost map of a photo file, upright and at working size.
pub fn load(path: &Path) -> Result<EdgeMap> {
    Ok(from_image(&load_upright(path)?))
}

/// As [`load`], for a photo held in memory.
pub fn from_bytes(bytes: &[u8]) -> Result<EdgeMap> {
    Ok(from_image(&load_upright_bytes(bytes)?))
}

/// Builds the cost map of an upright image (used as is, at any size).
#[must_use]
pub fn from_image(img: &DynamicImage) -> EdgeMap {
    let gray = img.to_luma32f();
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    EdgeMap::from_gray(w, h, gray.as_raw())
}

/// A cost map as a grey image (dark = cheap), for checking by eye.
#[must_use]
pub fn cost_image(map: &EdgeMap) -> image::GrayImage {
    let (w, h) = map.size();
    image::GrayImage::from_raw(w as u32, h as u32, map.costs().to_vec())
        .expect("the map holds w x h costs")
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
        let map = from_image(&DynamicImage::ImageLuma8(with_crack(rock(w, h, 7))));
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
        let map = from_image(&DynamicImage::ImageLuma8(with_crack(rock(w, h, 3))));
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
        let map = from_image(&DynamicImage::ImageLuma8(rock(400, 400, 11)));
        let (from, to) = ([0.2, 0.1], [0.6, 0.9]);
        let t = map.trace(from, to);
        assert!(!t.followed, "{t:?}");
        assert_eq!(t.points, vec![from, to]);
        assert!(t.coverage < MIN_COVERAGE);
    }

    #[test]
    fn a_blank_photo_stays_straight_and_does_not_divide_by_zero() {
        let img = GrayImage::from_pixel(100, 80, Luma([90]));
        let map = from_image(&DynamicImage::ImageLuma8(img));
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
        let map = from_image(&DynamicImage::ImageLuma8(img));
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
        let map = from_image(&DynamicImage::ImageLuma8(img));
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
        let map = from_image(&DynamicImage::ImageLuma8(img));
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
        let map = from_image(&DynamicImage::ImageLuma8(with_crack(rock(400, 400, 1))));
        let t = map.trace([0.5, 0.5], [0.5, 0.5]);
        assert_eq!(t.points, vec![[0.5, 0.5], [0.5, 0.5]]);
        let t = map.trace([0.5, 0.5], [0.505, 0.5]);
        assert_eq!(t.points.len(), 2);
    }

    #[test]
    fn ends_outside_the_photo_are_clamped_and_never_panic() {
        let map = from_image(&DynamicImage::ImageLuma8(with_crack(rock(200, 150, 2))));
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
        let map = from_image(&DynamicImage::ImageLuma8(with_crack(rock(400, 400, 4))));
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
        let map = from_bytes(&bytes).unwrap();
        assert_eq!(map.size(), (400, 300));
        let t = map.trace(
            [crack_x(20.0) / 400.0, 20.0 / 300.0],
            [crack_x(280.0) / 400.0, 280.0 / 300.0],
        );
        assert!(t.followed);
        assert!(from_bytes(b"not a photo").is_err());
    }
}
