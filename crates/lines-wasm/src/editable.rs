//! The editable line for a dense one, from an identify answer.

use climbid_engine_lines::Pt;
use wasm_bindgen::prelude::*;

/// The editable line for a dense one (`climbid_engine_lines::editable`).
///
/// `points` is `[x0, y0, x1, y1, ...]` in photo fractions; `hidden[i]` is 1
/// when the segment after point `i` is hidden. Gives `[n, x0, y0, ..., a0, b0,
/// ...]`: the number of points, the points, then the hidden ranges as index
/// pairs. Empty when fewer than two points lie inside the photo.
#[wasm_bindgen]
#[must_use]
pub fn editable(points: &[f64], hidden: &[u8]) -> Vec<f64> {
    let pts: &[Pt] = points.as_chunks::<2>().0;
    let hidden: Vec<bool> = hidden.iter().map(|&h| h != 0).collect();
    let Some(e) = climbid_engine_lines::editable(pts, &hidden) else {
        return Vec::new();
    };
    #[allow(clippy::cast_precision_loss)] // point counts are far below 2^52
    let mut out = vec![e.points.len() as f64];
    out.extend(e.points.iter().flatten());
    #[allow(clippy::cast_precision_loss)]
    out.extend(e.hidden.iter().flatten().map(|&i| i as f64));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_points_then_hidden_ranges() {
        let pts: Vec<f64> = (0..=10)
            .flat_map(|i| [0.3 + 0.01 * f64::from(i), 0.9 - 0.08 * f64::from(i)])
            .collect();
        let hidden: Vec<u8> = (0..10).map(|i| u8::from(i >= 6)).collect();
        assert_eq!(
            editable(&pts, &hidden),
            vec![3.0, 0.3, 0.9, 0.36, 0.42, 0.4, 0.1, 1.0, 2.0]
        );
    }

    #[test]
    fn no_line_is_empty() {
        assert_eq!(editable(&[2.0, 2.0, 3.0, 3.0], &[0]), Vec::<f64>::new());
        assert_eq!(editable(&[], &[]), Vec::<f64>::new());
    }

    #[test]
    fn an_odd_trailing_number_is_ignored() {
        assert_eq!(
            editable(&[0.5, 0.9, 0.5, 0.1, 0.7], &[]),
            vec![2.0, 0.5, 0.9, 0.5, 0.1]
        );
    }
}
