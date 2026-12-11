//! The share image's layout (issue 145).

use climbid_engine_lines::share;
use wasm_bindgen::prelude::*;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
