//! Carry by picks preview for the desk (issue 184).

use climbid_engine_lines::{Pt, carry};
use wasm_bindgen::prelude::*;

/// Fewest matching spots Carry by picks needs (`climbid_engine_lines::carry`).
#[wasm_bindgen]
#[must_use]
pub fn carry_min_picks() -> usize {
    carry::MIN_PICKS
}

/// Most matching spots Carry by picks takes.
#[wasm_bindgen]
#[must_use]
pub fn carry_max_picks() -> usize {
    carry::MAX_PICKS
}

/// Carry by picks (`climbid_engine_lines::carry::by_picks`, issue 184), so the
/// desk can show where lines will land while the spots are tapped:
/// `new CarryPicks(fromW, fromH, toW, toH)`, `line(points, hidden)` for each
/// line on the source photo, then `run(picks)` as often as the spots change.
#[wasm_bindgen]
pub struct CarryPicks {
    from: (f64, f64),
    to: (f64, f64),
    lines: Vec<(Vec<Pt>, Vec<[usize; 2]>)>,
}

#[wasm_bindgen]
impl CarryPicks {
    /// Between a `from_w` x `from_h` photo and a `to_w` x `to_h` one (upright pixels).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(from_w: f64, from_h: f64, to_w: f64, to_h: f64) -> Self {
        Self {
            from: (from_w, from_h),
            to: (to_w, to_h),
            lines: Vec::new(),
        }
    }

    /// The next line on the source photo: `[x0, y0, ...]` in photo fractions and
    /// its hidden point ranges `[a0, b0, ...]`.
    pub fn line(&mut self, points: &[f64], hidden: &[u32]) {
        let pts = points.as_chunks::<2>().0.to_vec();
        let hidden = hidden
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[a, b]| [*a as usize, *b as usize])
            .collect();
        self.lines.push((pts, hidden));
    }

    /// The lines carried by `picks` (`[fromX, fromY, toX, toY, ...]`, photo
    /// fractions): `{"lines": [{"points", "hidden"} or null per line]}`, null
    /// where a line lands off the target; or `{"refused": why}` in words, as the
    /// server says it.
    #[must_use]
    pub fn run(&self, picks: &[f64]) -> String {
        let picks: Vec<(Pt, Pt)> = picks
            .as_chunks::<4>()
            .0
            .iter()
            .map(|[a, b, c, d]| ([*a, *b], [*c, *d]))
            .collect();
        let sources: Vec<carry::Source> = self
            .lines
            .iter()
            .map(|(p, h)| carry::Source {
                points: p,
                hidden: h,
            })
            .collect();
        match carry::by_picks(&sources, self.from, self.to, &picks, carry::STEP) {
            Ok(out) => {
                let lines: Vec<serde_json::Value> = out
                    .into_iter()
                    .map(|e| {
                        e.map_or(
                            serde_json::Value::Null,
                            |e| serde_json::json!({ "points": e.points, "hidden": e.hidden }),
                        )
                    })
                    .collect();
                serde_json::json!({ "lines": lines }).to_string()
            }
            Err(why) => serde_json::json!({ "refused": why.to_string() }).to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carry_picks_answers_like_the_crate() {
        let mut c = CarryPicks::new(1000.0, 800.0, 1000.0, 800.0);
        c.line(&[0.5, 0.9, 0.5, 0.6, 0.5, 0.3], &[1, 2]);
        c.line(&[0.05, 0.9, 0.05, 0.1], &[]);
        let picks = [
            0.2, 0.2, 0.1, 0.1, 0.8, 0.2, 0.7, 0.1, 0.8, 0.8, 0.7, 0.7, 0.2, 0.8, 0.1, 0.7,
        ];
        let v: serde_json::Value = serde_json::from_str(&c.run(&picks)).unwrap();
        let src = [[0.5, 0.9], [0.5, 0.6], [0.5, 0.3]];
        let want = carry::by_picks(
            &[carry::Source {
                points: &src,
                hidden: &[[1, 2]],
            }],
            (1000.0, 800.0),
            (1000.0, 800.0),
            &[
                ([0.2, 0.2], [0.1, 0.1]),
                ([0.8, 0.2], [0.7, 0.1]),
                ([0.8, 0.8], [0.7, 0.7]),
                ([0.2, 0.8], [0.1, 0.7]),
            ],
            carry::STEP,
        )
        .unwrap();
        let w = want[0].as_ref().unwrap();
        assert_eq!(v["lines"][0]["points"], serde_json::json!(w.points));
        assert_eq!(v["lines"][0]["hidden"], serde_json::json!(w.hidden));
        assert_eq!(
            v["lines"][1],
            serde_json::Value::Null,
            "lands off the photo"
        );
        let v: serde_json::Value = serde_json::from_str(&c.run(&picks[..12])).unwrap();
        assert!(v["refused"].as_str().unwrap().contains("at least 4"));
        assert_eq!((carry_min_picks(), carry_max_picks()), (4, 12));
    }
}
