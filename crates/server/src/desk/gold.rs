//! The gold test set.

use super::{ApiError, Scope, Shared, State, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::State as AxState;
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::folder::PhotoEntry;
use climbid_engine_topo::store::Origin;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

// ---- The gold test set ----

/// One formation's part of the gold test set: held-out test photos whose lines
/// a person drew, the only honest way to score lines the system makes.
#[derive(Serialize, Debug, PartialEq)]
pub struct GoldArea {
    /// None: photos with no area yet.
    pub area_uuid: Option<String>,
    pub area_name: Option<String>,
    /// Reference photos with lines (what Identify matches against).
    pub references: usize,
    /// Test photos, with lines or not yet.
    pub test_photos: usize,
    /// Test photos with at least one line a person drew.
    pub gold_photos: usize,
    /// Lines on test photos that a person drew.
    pub gold_lines: usize,
    /// Lines on test photos that weren't (carried or guessed), so don't score anything.
    pub not_gold_lines: usize,
}

/// How many gold photos a formation should have: from two visits, so one
/// day's light isn't the whole test.
pub const GOLD_PER_AREA: usize = 2;

#[derive(Serialize, Debug)]
pub struct GoldOut {
    pub per_area: usize,
    /// Formations short of [`GOLD_PER_AREA`] gold photos first, then by name.
    pub areas: Vec<GoldArea>,
}

impl State {
    /// The gold test set in `crags`, by formation.
    pub fn gold_set(&self, crags: &Crags) -> GoldOut {
        let mut by_area: BTreeMap<Option<String>, GoldArea> = BTreeMap::new();
        let photos: Vec<PhotoEntry> = self
            .folder()
            .photos
            .values()
            .filter(|e| self.check_area(e, crags).is_ok())
            .cloned()
            .collect();
        for e in photos {
            let Some(sc) = self.read_sidecar(&e.id).ok().flatten() else {
                continue;
            };
            let key = e.area.as_ref().map(|a| a.uuid.clone());
            let row = by_area.entry(key.clone()).or_insert_with(|| GoldArea {
                area_uuid: key,
                area_name: e.area.as_ref().map(|a| a.name.clone()),
                references: 0,
                test_photos: 0,
                gold_photos: 0,
                gold_lines: 0,
                not_gold_lines: 0,
            });
            let drawn: Vec<_> = sc.lines.iter().filter(|l| l.points.len() >= 2).collect();
            match sc.photo.role {
                climbid_engine_topo::format::Role::Reference => {
                    if !drawn.is_empty() {
                        row.references += 1;
                    }
                }
                climbid_engine_topo::format::Role::Test => {
                    row.test_photos += 1;
                    let origins: HashMap<String, Origin> = self
                        .store
                        .origins_of_photo(&e.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|o| (o.climb_uuid.clone(), o))
                        .collect();
                    let gold = drawn
                        .iter()
                        .filter(|l| origins.get(&l.climb_uuid).is_none_or(Origin::by_a_person))
                        .count();
                    row.gold_lines += gold;
                    row.not_gold_lines += drawn.len() - gold;
                    if gold > 0 {
                        row.gold_photos += 1;
                    }
                }
            }
        }
        let mut areas: Vec<GoldArea> = by_area.into_values().collect();
        areas.sort_by(|a, b| {
            (a.gold_photos >= GOLD_PER_AREA, &a.area_name, &a.area_uuid).cmp(&(
                b.gold_photos >= GOLD_PER_AREA,
                &b.area_name,
                &b.area_uuid,
            ))
        });
        GoldOut {
            per_area: GOLD_PER_AREA,
            areas,
        }
    }
}

pub(super) async fn gold_set(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Result<Json<GoldOut>, ApiError> {
    let crags = crags(scope);
    tokio::task::spawn_blocking(move || Json(st.gold_set(&crags)))
        .await
        .map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::app;
    use crate::desk::test_fixtures::{Crag, as_crag_admin, call, crag, draw};
    use axum::http::StatusCode;
    use climbid_engine_topo::folder;
    use climbid_engine_topo::pack::testing as pk;

    /// Marks photo `id` as a test photo with these hand-drawn lines.
    async fn draw_test(c: &Crag, id: &str, lines: &[(&str, &str)]) {
        draw(c, id, lines).await;
        let desk = app(c.st.clone());
        let uri = format!("/api/photos/{id}/annotation");
        let (_, a) = call(&desk, "GET", &uri, None).await;
        let mut sc = a["sidecar"].clone();
        sc["photo"]["role"] = "test".into();
        let (s, out) = call(&desk, "PUT", &uri, Some(sc.to_string())).await;
        assert_eq!(s, StatusCode::OK, "{out}");
    }

    #[tokio::test]
    async fn the_gold_set_counts_test_photos_with_lines_a_person_drew_per_formation() {
        let c = crag();
        draw(&c, "flat_1", &[(pk::BIG_FLAT_IRON, "Big Flat Iron")]).await;
        // ped_1 is a test photo: one line drawn by hand, one carried onto it
        // by hand-editing its origin (as an old carry would have left it).
        draw_test(
            &c,
            "ped_1",
            &[("local:ped-a", "Ped A"), ("local:ped-b", "Ped B")],
        )
        .await;
        c.st.record_origins(&[Origin {
            photo_id: "ped_1".into(),
            climb_uuid: "local:ped-b".into(),
            kind: "redrawn".into(),
            from_photo: Some("flat_1".into()),
            by: None,
            approved_by: None,
            at: folder::now_rfc3339(),
            seq: 0,
            method: Some("carried".into()),
        }]);
        draw_test(&c, "west_1", &[(pk::WEST_CLIMB, "Other Side")]).await;

        let everyone = app(c.st.clone());
        let (s, out) = call(&everyone, "GET", "/api/gold", None).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["per_area"], GOLD_PER_AREA);
        let row = |out: &serde_json::Value, photo_area: &str| {
            out["areas"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["area_uuid"] == photo_area)
                .cloned()
        };
        let area_of = |id: &str| c.st.entry(id).ok().unwrap().area.unwrap().uuid;
        let ped = row(&out, &area_of("ped_1")).unwrap();
        assert_eq!(ped["test_photos"], 1);
        assert_eq!(ped["gold_photos"], 1);
        assert_eq!(ped["gold_lines"], 1, "the carried line isn't gold");
        assert_eq!(ped["not_gold_lines"], 1);
        let flat = row(&out, &area_of("flat_1")).unwrap();
        assert_eq!(
            (flat["references"].as_u64(), flat["test_photos"].as_u64()),
            (Some(1), Some(0))
        );
        assert!(row(&out, &area_of("west_1")).is_some());
        // Short formations (fewer than two gold photos) come first: all of them here.
        assert!(
            out["areas"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["gold_photos"].as_u64().unwrap() < GOLD_PER_AREA as u64)
        );

        // A crag admin sees their own crags only.
        let east = as_crag_admin(&c, &[pk::PARK]);
        let (_, mine) = call(&east, "GET", "/api/gold", None).await;
        assert!(row(&mine, &area_of("west_1")).is_none());
        assert!(row(&mine, &area_of("ped_1")).is_some());
        let none = as_crag_admin(&c, &[]);
        let (s, nothing) = call(&none, "GET", "/api/gold", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(nothing["areas"], serde_json::json!([]));
    }
}
