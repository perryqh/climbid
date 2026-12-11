//! The climb catalogue for Field Mode and Coverage with no signal (issue 181).

use climbid_engine_topo::pack::{ClimbRow, Listing, Pack};
use wasm_bindgen::prelude::*;

use crate::json;

/// Great-circle metres between two GPS points (`climbid_engine_topo::geo::metres`).
#[wasm_bindgen]
#[must_use]
pub fn metres(lat_a: f64, lng_a: f64, lat_b: f64, lng_b: f64) -> f64 {
    climbid_engine_topo::geo::metres([lat_a, lng_a], [lat_b, lng_b])
}

/// The climb catalogue (`climbid_engine_topo::pack`, issue 181), built from the
/// listing `/desk/api/climbs/all` sends: the same searches and lists the server
/// gives, for a phone with no signal. Answers are JSON.
#[wasm_bindgen]
pub struct Catalog {
    pack: Pack,
}

#[wasm_bindgen]
impl Catalog {
    /// From the listing's JSON. Throws on JSON that isn't a listing.
    #[wasm_bindgen(constructor)]
    pub fn new(listing: &str) -> Result<Catalog, JsError> {
        let l: Listing = serde_json::from_str(listing)?;
        Ok(Self {
            pack: Pack::from_listing(l),
        })
    }

    /// How many climbs it holds.
    #[must_use]
    pub fn climbs(&self) -> usize {
        self.pack.climbs.len()
    }

    /// Climbs whose name holds `query` (case ignored), by name, at most `limit`:
    /// `[ClimbRow]`, as the desk's search answers.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> String {
        rows(self.pack.search(query, limit))
    }

    /// The walls (areas holding climbs) within `reach_m` of the point, nearest
    /// first, at most `max`: `[{uuid, name, distance_m}]`.
    #[must_use]
    pub fn walls_near(&self, lat: f64, lng: f64, reach_m: f64, max: usize) -> String {
        json(&self.pack.walls_near([lat, lng], reach_m, max))
    }

    /// The climbs of one area itself, left to right: `[ClimbRow]`.
    #[must_use]
    pub fn climbs_in(&self, area: &str) -> String {
        rows(self.pack.climbs_in(area))
    }

    /// Tagged climbs in the order pages list them (known ones left to right,
    /// then the rest as tagged). `tags` is JSON `[[uuid, name], ...]`; gives
    /// `[ClimbRow]`, or `[]` for JSON that isn't such a list.
    #[must_use]
    pub fn tagged_order(&self, tags: &str) -> String {
        let tags: Vec<(String, String)> = serde_json::from_str(tags).unwrap_or_default();
        json(&self.pack.tagged_order(&tags))
    }

    /// The climbs to offer for a photo (the suggest page's `api/near`): `area`
    /// may be empty, `lat`/`lng` NaN when unknown, `on` the climbs already on
    /// the photo, comma separated.
    #[must_use]
    pub fn near(&self, area: &str, lat: f64, lng: f64, on: &str) -> String {
        let area = Some(area).filter(|a| !a.is_empty());
        let gps = Some([lat, lng])
            .filter(|[a, b]| (-90.0..=90.0).contains(a) && (-180.0..=180.0).contains(b));
        let on: Vec<String> = on
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect();
        json(&self.pack.photo_climbs(area, gps, &on))
    }
}

fn rows(v: Vec<&climbid_engine_topo::pack::Climb>) -> String {
    json(&v.into_iter().map(ClimbRow::from).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = r#"{
        "climbs": [
            {"uuid": "b", "name": "Big Flat Iron", "grade": "5.4", "left_right_index": 2, "area_uuid": "flat"},
            {"uuid": "t", "name": "The Flatiron", "grade": "5.6", "left_right_index": 1, "area_uuid": "flat"},
            {"uuid": "u", "name": "Unknown Spot", "grade": null, "left_right_index": 999999, "area_uuid": "flat"},
            {"uuid": "p", "name": "Pedestal Route", "grade": "5.8", "left_right_index": null, "area_uuid": "ped"}
        ],
        "areas": [
            {"uuid": "park", "name": "East Bluff", "parent_uuid": null, "lat": 43.4136, "lng": -89.7124},
            {"uuid": "flat", "name": "4. Flatiron", "parent_uuid": "park", "lat": 43.41363, "lng": -89.71238},
            {"uuid": "ped", "name": "05: Pedestal Buttress", "parent_uuid": "park", "lat": null, "lng": null}
        ]
    }"#;

    fn names(json: &str) -> Vec<String> {
        let v: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
        v.iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_catalog_answers_like_the_pack() {
        let c = Catalog::new(LISTING).unwrap();
        assert_eq!(c.climbs(), 4);
        assert_eq!(
            names(&c.search("flat", 30)),
            ["Big Flat Iron", "The Flatiron"]
        );
        assert_eq!(names(&c.search("flat", 1)), ["Big Flat Iron"]);
        assert_eq!(c.search("  ", 30), "[]");
        // Left to right, the placeholder index last.
        assert_eq!(
            names(&c.climbs_in("flat")),
            ["The Flatiron", "Big Flat Iron", "Unknown Spot"]
        );
        // Pedestal has no point of its own, so it sits at East Bluff's.
        let near: Vec<serde_json::Value> =
            serde_json::from_str(&c.walls_near(43.41363, -89.71238, 150.0, 6)).unwrap();
        assert_eq!(near[0]["uuid"], "flat");
        assert_eq!(near[1]["uuid"], "ped");
        assert!(near[0]["distance_m"].as_f64().unwrap() < 1.0);
        assert_eq!(
            names(&c.tagged_order(r#"[["local:x", "Mystery"], ["b", "Big"], ["t", "The"]]"#)),
            ["The Flatiron", "Big Flat Iron", "Mystery"]
        );
        assert_eq!(c.tagged_order("not json"), "[]");
        let n: serde_json::Value =
            serde_json::from_str(&c.near("", 43.41363, -89.71238, "p")).unwrap();
        assert_eq!(n["area_name"], "4. Flatiron");
        assert_eq!(n["tagged"][0]["uuid"], "p");
        let n: serde_json::Value =
            serde_json::from_str(&c.near("", f64::NAN, f64::NAN, "")).unwrap();
        assert_eq!(n["area_name"], serde_json::Value::Null);
        assert!((metres(43.0, -89.0, 43.0, -89.0)).abs() < 1e-9);
        assert!((metres(43.0, -89.0, 43.001, -89.0) - 111.19).abs() < 0.1);
    }
}
