//! The route-line geometry of `climbid-engine-lines` for the browser (issue 166).
//!
//! Built with `scripts/build_lines_wasm.sh` into `crates/server/web/app/` (the
//! module and its glue are checked in; CI rebuilds them and fails if they
//! differ). The web app loads it through `web/app/lines.js`. It is a separate,
//! small (about 100 KB) module so pages that only handle lines don't load the
//! extraction model. It also outlines the desk's rock pieces (issue 183).
//!
//! Numbers cross as flat arrays, which wasm-bindgen passes without extra
//! dependencies: points as `[x0, y0, x1, y1, ...]`.

use climbid_engine_lines::{Pt, mask, share};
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

/// The share image's layout (`climbid_engine_lines::share`), built a climb at
/// a time: `new ShareScene(width, height, area)`, `climb(...)` for each climb in
/// the answer's order, then `json()`.
#[wasm_bindgen]
pub struct ShareScene {
    width: f64,
    height: f64,
    area: String,
    climbs: Vec<share::Climb>,
}

#[wasm_bindgen]
impl ShareScene {
    /// For a `width` x `height` photo of `area` (empty when the answer names no wall).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(width: f64, height: f64, area: String) -> Self {
        Self {
            width,
            height,
            area,
            climbs: Vec::new(),
        }
    }

    /// The next climb: its legend `label`, its `color`, its line as
    /// `[x0, y0, x1, y1, ...]` in photo fractions (empty for none), and whether
    /// the line is approximate.
    pub fn climb(&mut self, label: String, color: String, points: &[f64], dashed: bool) {
        let points = points.as_chunks::<2>().0.to_vec();
        self.climbs.push(share::Climb {
            label,
            color,
            points,
            dashed,
        });
    }

    /// The scene as JSON (`climbid_engine_lines::share::Scene::to_json`).
    #[must_use]
    pub fn json(&self) -> String {
        let area = Some(self.area.as_str()).filter(|a| !a.is_empty());
        share::scene(self.width, self.height, area, &self.climbs).to_json()
    }
}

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
    fn a_share_scene_is_built_a_climb_at_a_time() {
        let mut s = ShareScene::new(400.0, 300.0, String::new());
        s.climb(
            "A 5.6".into(),
            "#f97316".into(),
            &[0.2, 0.9, 0.3, 0.1],
            false,
        );
        s.climb("B".into(), "#22d3ee".into(), &[], true);
        let want = share::scene(
            400.0,
            300.0,
            None,
            &[
                share::Climb {
                    label: "A 5.6".into(),
                    color: "#f97316".into(),
                    points: vec![[0.2, 0.9], [0.3, 0.1]],
                    dashed: false,
                },
                share::Climb {
                    label: "B".into(),
                    color: "#22d3ee".into(),
                    points: vec![],
                    dashed: true,
                },
            ],
        );
        assert_eq!(s.json(), want.to_json());
    }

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

    #[test]
    fn an_odd_trailing_number_is_ignored() {
        assert_eq!(
            editable(&[0.5, 0.9, 0.5, 0.1, 0.7], &[]),
            vec![2.0, 0.5, 0.9, 0.5, 0.1]
        );
    }
}
