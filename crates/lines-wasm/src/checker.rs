//! The desk's save checks, run while drawing (issue 182).

use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::{Listing, Pack};
use climbid_engine_topo::validate::{self, Issue, Level};
use wasm_bindgen::prelude::*;

use crate::json;

/// The desk's save checks (`climbid_engine_topo::validate`, issue 182): the
/// checks the server runs on Save, run on each edit so problems show while
/// drawing. Checked against the pack in the listing `/desk/api/climbs/all`
/// sends, when the server has one; the server's checks against the photo file
/// itself (size, hash) still happen on Save.
#[wasm_bindgen]
pub struct Checker {
    pack: Option<Pack>,
}

#[wasm_bindgen]
impl Checker {
    /// From the listing's JSON, or empty for none. A listing with no areas is
    /// what a server without a pack sends (climbs tagged in the folder), and the
    /// server doesn't check climbs then, so neither does this.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(listing: &str) -> Checker {
        let pack = serde_json::from_str::<Listing>(listing)
            .ok()
            .filter(|l| !l.areas.is_empty())
            .map(Pack::from_listing);
        Self { pack }
    }

    /// Whether climbs are checked against a pack.
    #[must_use]
    pub fn has_pack(&self) -> bool {
        self.pack.is_some()
    }

    /// The issues in a sidecar's JSON, saved as photo `photo_id`:
    /// `[{level, at, message}]`, errors first as the server lists them. JSON
    /// that isn't a sidecar is one error at `(sidecar)`.
    #[must_use]
    pub fn check(&self, sidecar: &str, photo_id: &str) -> String {
        // The server stamps `updated_at` on save; a draft may not have one yet.
        let parsed = serde_json::from_str::<serde_json::Value>(sidecar).and_then(|mut v| {
            if let Some(o) = v.as_object_mut() {
                o.entry("updated_at").or_insert_with(|| "".into());
            }
            serde_json::from_value::<Sidecar>(v)
        });
        let issues = match parsed {
            Ok(s) => validate::validate(
                &s,
                &validate::Context {
                    file_stem: Some(photo_id).filter(|p| !p.is_empty()),
                    photo: None,
                    pack: self.pack.as_ref(),
                },
            ),
            Err(e) => vec![Issue {
                level: Level::Error,
                at: "(sidecar)".into(),
                message: e.to_string(),
            }],
        };
        json(&issues)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issues(json: &str) -> Vec<(String, String)> {
        let v: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
        v.iter()
            .map(|i| {
                (
                    i["level"].as_str().unwrap().to_string(),
                    i["at"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn sidecar(lines: &str) -> String {
        format!(
            r#"{{"schema": "climbid-engine/topo@1", "photo": {{"id": "p1", "width": 400, "height": 300, "role": "reference", "area_uuid": "{FLAT}"}},
               "lines": {lines}}}"#
        )
    }

    const FLAT: &str = "2a82b15c-6cae-57d6-a74f-d83fd841eac0";

    const BIG: &str = "8d002171-91e2-571a-b168-d055a6ebeebc";

    const THE: &str = "d2b37cb1-3d2c-5dbd-81b6-cb950ecf1fa2";

    fn checker() -> Checker {
        Checker::new(&format!(
            r#"{{"climbs": [
                {{"uuid": "{BIG}", "name": "Big Flat Iron", "grade": "5.4", "left_right_index": 2, "area_uuid": "{FLAT}"}},
                {{"uuid": "{THE}", "name": "The Flatiron", "grade": "5.6", "left_right_index": 1, "area_uuid": "{FLAT}"}}],
              "areas": [{{"uuid": "{FLAT}", "name": "4. Flatiron", "parent_uuid": null, "lat": 43.4, "lng": -89.7}}]}}"#
        ))
    }

    #[test]
    fn the_checker_finds_what_the_server_would() {
        let c = checker();
        assert!(c.has_pack());
        let line = |uuid: &str, x: f64| {
            let name = match uuid {
                BIG => "Big Flat Iron",
                THE => "The Flatiron",
                _ => "n",
            };
            format!(
                r#"{{"climb_uuid": "{uuid}", "climb_name": "{name}", "points": [[{x}, 0.9], [{x}, 0.1]], "start": "ground", "end": "top"}}"#
            )
        };
        // Two good lines in OpenBeta's order: nothing to say.
        let ok = sidecar(&format!("[{}, {}]", line(THE, 0.2), line(BIG, 0.6)));
        assert_eq!(issues(&c.check(&ok, "p1")), vec![]);
        // Swapped starts: a warning, as after a save.
        let swapped = sidecar(&format!("[{}, {}]", line(THE, 0.6), line(BIG, 0.2)));
        let got = issues(&c.check(&swapped, "p1"));
        assert!(got.iter().any(|(l, _)| l == "warning"), "{got:?}");
        // One line per climb, an unknown climb, and the wrong photo id: errors.
        let twice = sidecar(&format!("[{}, {}]", line(THE, 0.2), line(THE, 0.6)));
        assert!(
            issues(&c.check(&twice, "p1"))
                .iter()
                .any(|(l, at)| l == "error" && at.starts_with("lines[1]"))
        );
        let unknown = sidecar(&format!(
            "[{}]",
            line("00000000-0000-4000-8000-0000000000ff", 0.2)
        ));
        assert!(
            issues(&c.check(&unknown, "p1"))
                .iter()
                .any(|(l, at)| l == "error" && at.starts_with("lines[0]"))
        );
        assert!(
            issues(&c.check(&ok, "other"))
                .iter()
                .any(|(l, at)| l == "error" && at == "photo.id")
        );
        // Not a sidecar at all.
        assert_eq!(
            issues(&c.check("{", "p1")),
            vec![("error".to_string(), "(sidecar)".to_string())]
        );
    }

    #[test]
    fn without_a_pack_climbs_are_not_checked() {
        for listing in ["", r#"{"climbs": [], "areas": []}"#, "nonsense"] {
            let c = Checker::new(listing);
            assert!(!c.has_pack(), "{listing}");
            let s = sidecar(
                r#"[{"climb_uuid": "00000000-0000-4000-8000-0000000000ff", "climb_name": "n", "points": [[0.2, 0.9], [0.2, 0.1]], "start": "ground", "end": "top"}]"#,
            );
            assert_eq!(issues(&c.check(&s, "p1")), vec![], "{listing}");
        }
    }
}
