//! The desk Follow tool's crack and edge map (issue 165).

use climbid_engine_lines::trace;
use wasm_bindgen::prelude::*;

/// A photo's crack and edge map, for tracing desk segments along the rock
/// (`climbid_engine_lines::trace::EdgeMap`): `new EdgeMap(width, height, rgba)`
/// with a canvas's pixels at working size, then `trace(...)` per segment.
#[wasm_bindgen]
pub struct EdgeMap(trace::EdgeMap);

#[wasm_bindgen]
impl EdgeMap {
    /// Builds the map of a `width` x `height` image from its RGBA pixels.
    ///
    /// # Errors
    ///
    /// When the image is empty or `rgba` doesn't hold `width * height * 4` bytes.
    #[wasm_bindgen(constructor)]
    pub fn new(width: usize, height: usize, rgba: &[u8]) -> Result<EdgeMap, String> {
        if width == 0
            || height == 0
            || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
        {
            return Err("the pixels must be width x height RGBA".into());
        }
        Ok(Self(trace::EdgeMap::from_rgba(width, height, rgba)))
    }

    /// Traces the segment from `(fx, fy)` to `(tx, ty)`, in photo fractions.
    /// Gives `[followed, x0, y0, x1, y1, ...]`: 1 when the segment follows a
    /// crack or edge (0 when it stays straight, and the points are just the
    /// two ends), then the points, ends exactly as given (after clamping to 0-1).
    #[must_use]
    pub fn trace(&self, fx: f64, fy: f64, tx: f64, ty: f64) -> Vec<f64> {
        let t = self.0.trace([fx, fy], [tx, ty]);
        let mut out = vec![f64::from(u8::from(t.followed))];
        out.extend(t.points.iter().flatten());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_map_traces_along_a_dark_crack() {
        let (w, h) = (120, 120);
        let crack = |y: f64| 60.0 + 15.0 * (y / 20.0).sin();
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
                let v = if (x - crack(y)).abs() <= 2.0 {
                    40
                } else {
                    130 + (i * 7 % 11) as u8
                };
                [v, v, v, 255]
            })
            .collect();
        let map = EdgeMap::new(w, h, &rgba).unwrap();
        let (from, to) = (
            [crack(5.0) / 120.0, 5.0 / 120.0],
            [crack(115.0) / 120.0, 115.0 / 120.0],
        );
        let out = map.trace(from[0], from[1], to[0], to[1]);
        assert_eq!(out[0], 1.0, "{out:?}");
        assert_eq!(out[1..3], from);
        assert_eq!(out[out.len() - 2..], to);
        assert!(out.len() > 7, "bends: {out:?}");
        let straight = EdgeMap::new(4, 4, &[100; 64])
            .unwrap()
            .trace(0.1, 0.1, 0.9, 0.9);
        assert_eq!(straight, vec![0.0, 0.1, 0.1, 0.9, 0.9]);
    }

    #[test]
    fn an_edge_map_refuses_the_wrong_number_of_bytes() {
        assert!(EdgeMap::new(4, 4, &[0; 63]).is_err());
        assert!(EdgeMap::new(0, 0, &[]).is_err());
    }
}
