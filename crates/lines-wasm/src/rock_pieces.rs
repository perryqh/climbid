//! The desk's rock pieces: taps and the rock mask (issue 183).

use climbid_engine_lines::{Pt, mask};
use wasm_bindgen::prelude::*;

/// A photo's rock pieces (`climbid_engine_lines::mask`), added a piece at a
/// time: `new RockPieces(width, height)`, `piece(points, ringLengths)` for each
/// piece in the server's order, then `at(u, v)` for the piece a tap means and
/// `mask(rock)` for the rock mask of the pieces flagged rock.
#[wasm_bindgen]
pub struct RockPieces {
    width: u32,
    height: u32,
    pieces: Vec<Vec<Vec<Pt>>>,
}

#[wasm_bindgen]
impl RockPieces {
    /// For the `width` x `height` image the pieces were made on (any scale).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pieces: Vec::new(),
        }
    }

    /// The next piece: its rings' points one after another as `[x0, y0, x1, y1,
    /// ...]` in photo fractions, and how many points each ring has. Points past
    /// the rings' lengths are ignored.
    pub fn piece(&mut self, points: &[f64], ring_lengths: &[u32]) {
        let mut pts = points.as_chunks::<2>().0.iter().copied();
        let rings = ring_lengths
            .iter()
            .map(|&n| pts.by_ref().take(n as usize).collect())
            .collect();
        self.pieces.push(rings);
    }

    /// The index of the piece a tap at `(u, v)` (photo fractions) means: the
    /// smallest holding it. -1 when none does.
    #[must_use]
    pub fn at(&self, u: f64, v: f64) -> i32 {
        mask::piece_at(self.pieces.iter().map(Vec::as_slice), [u, v]).map_or(-1, |i| i as i32)
    }

    /// The rock mask of the pieces whose `rock` flag is 1 (missing flags count
    /// as 0): `[kept, x0, y0, x1, y1, ...]`, or empty when nothing chosen is big
    /// enough to outline.
    #[must_use]
    pub fn mask(&self, rock: &[u8]) -> Vec<f64> {
        let chosen = self
            .pieces
            .iter()
            .zip(rock)
            .filter(|(_, r)| **r != 0)
            .map(|(p, _)| p.as_slice());
        let Some(m) = mask::from_pieces(self.width, self.height, chosen) else {
            return Vec::new();
        };
        let mut out = vec![m.kept];
        out.extend(m.points.iter().flatten());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rock_pieces_answer_taps_and_masks_like_the_crate() {
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| [x0, y0, x1, y0, x1, y1, x0, y1];
        let mut p = RockPieces::new(1200, 800);
        p.piece(&rect(0.0, 0.0, 1.0, 0.3), &[4]);
        let wall: Vec<f64> = rect(0.0, 0.3, 1.0, 1.0)
            .into_iter()
            .chain(rect(0.6, 0.5, 0.8, 0.8))
            .collect();
        p.piece(&wall, &[4, 4]);
        p.piece(&rect(0.6, 0.5, 0.8, 0.8), &[4]);
        assert_eq!(p.at(0.5, 0.15), 0);
        assert_eq!(p.at(0.7, 0.65), 2, "the tree inside the wall");
        assert_eq!(p.at(0.3, 0.6), 1);
        assert_eq!(p.at(2.0, 2.0), -1);

        let out = p.mask(&[0, 1, 1]);
        let want =
            mask::from_pieces(1200, 800, [p.pieces[1].as_slice(), p.pieces[2].as_slice()]).unwrap();
        assert_eq!(out[0], want.kept);
        assert_eq!(
            &out[1..],
            want.points
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>()
                .as_slice()
        );
        assert_eq!(p.mask(&[0, 0, 0]), Vec::<f64>::new());
        assert_eq!(p.mask(&[]), Vec::<f64>::new(), "missing flags are not rock");
    }

    #[test]
    fn a_short_piece_keeps_the_points_it_has() {
        let mut p = RockPieces::new(100, 100);
        // Says 4 + 4 points but sends 5: the second ring gets one.
        p.piece(&[0.1, 0.1, 0.9, 0.1, 0.9, 0.9, 0.1, 0.9, 0.5, 0.5], &[4, 4]);
        assert_eq!(p.pieces[0][0].len(), 4);
        assert_eq!(p.pieces[0][1].len(), 1);
    }
}
