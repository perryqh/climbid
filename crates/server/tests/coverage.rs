//! The coverage page and its data, end to end.

use axum::Router;
use axum::http::{StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::health::*;
use climbid_engine_server::testing::http::*;
use climbid_engine_server::testing::photos::*;
use climbid_engine_topo::pack::testing::*;
use std::collections::HashMap;
use std::sync::Arc;

struct Fixture {
    _dir: tempfile::TempDir,
    app: Router,
}

/// The test pack; desk photos on the Flatiron (with lines in the index), on
/// the Pedestal (no lines) and one with no wall. CRAG is crag admin of the
/// Pedestal.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    for (id, seed) in [("flat", 7), ("ped", 8), ("lost", 9)] {
        std::fs::write(photos.join(format!("{id}.jpg")), jpeg(seed)).unwrap();
    }
    let annotations = dir.path().join("annotations.db");
    let store = climbid_engine_topo::store::Store::open(&annotations).unwrap();
    store.set_area("flat", Some(FLATIRON)).unwrap();
    store.set_area("ped", Some(PEDESTAL)).unwrap();
    drop(store);
    let pack_db = dir.path().join("pack.db");
    climbid_engine_topo::pack::testing::write(&pack_db);
    let desk =
        climbid_engine_server::desk::State::load(&photos, &annotations, Some(&pack_db)).unwrap();
    let cache = dir.path().join("cache");
    let index = Index {
        references: vec![climbid_engine_server::testing::photos::reference(
            "flat",
            7,
            Some(FLATIRON),
        )],
    };
    let st = web_server(index, &[PEDESTAL], Some((desk, &cache)), false);
    Fixture {
        app: climbid_engine_server::serve::app(st),
        _dir: dir,
    }
}

fn by_uuid(v: &serde_json::Value) -> HashMap<String, serde_json::Value> {
    v["walls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["uuid"].as_str().unwrap().to_string(), w.clone()))
        .collect()
}

#[tokio::test]
async fn signed_out_gets_nothing() {
    let f = fixture();
    let (s, _, body) = send(&f.app, get("/web/coverage", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(!body.contains("Flatiron"), "{body}");
    let (s, _, _) = send(&f.app, get("/web/coverage", Some("climbid_session=forged"))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_regular_user_sees_each_walls_status() {
    let f = fixture();
    let c = signed_in(&f.app, FRIEND).await;
    let (s, h, body) = send(&f.app, get("/web/coverage", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
    let v = json(&body);
    assert_eq!(v["has_pack"], true);
    let w = by_uuid(&v);
    assert_eq!(w[FLATIRON]["status"], "lines");
    assert_eq!(w[FLATIRON]["references"], 1);
    assert_eq!(w[PEDESTAL]["status"], "photos");
    assert_eq!(w[FAR_WALL]["status"], "none");
    assert!(!w.contains_key(WEST_BLUFF), "no photos at West Bluff");
    assert_eq!(
        v["totals"],
        serde_json::json!({"lines": 1, "photos": 1, "none": 1})
    );
    assert!(!body.contains("\"missing\""), "{body}");
    assert!(!body.contains("unplaced"), "{body}");
    assert!(!body.contains("help_draw"), "{body}");
    assert!(w.values().all(|x| x["editable"] == false));
    // Photo ids stay on the desk.
    assert!(
        !body.contains("\"flat\"") && !body.contains("lost"),
        "{body}"
    );
}

#[tokio::test]
async fn a_crag_admin_sees_whats_missing_on_their_crag_only() {
    let f = fixture();
    let c = signed_in(&f.app, CRAG).await;
    let (s, _, body) = send(&f.app, get("/web/coverage", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    let w = by_uuid(&v);
    assert_eq!(w[PEDESTAL]["editable"], true);
    assert_eq!(w[PEDESTAL]["missing"][0]["uuid"], PEDESTAL_CLIMB);
    assert_eq!(w[FLATIRON]["editable"], false);
    assert!(w[FLATIRON].get("missing").is_none());
    assert!(v.get("unplaced").is_none());
    // The help-draw queue: their Pedestal photo, never the Flatiron one.
    assert_eq!(w[PEDESTAL]["missing"][0]["photo"], "ped");
    assert_eq!(
        v["help_draw"],
        serde_json::json!([{
            "climb_uuid": PEDESTAL_CLIMB, "name": "Pedestal Route", "grade": w[PEDESTAL]["missing"][0]["grade"],
            "wall_uuid": PEDESTAL, "wall": w[PEDESTAL]["name"], "photo": "ped", "why": "wall"
        }])
    );
    assert!(!body.contains("\"flat\""), "{body}");
}

#[tokio::test]
async fn a_super_admin_also_sees_photos_with_no_wall() {
    let f = fixture();
    let c = signed_in(&f.app, PERRY).await;
    let (s, _, body) = send(&f.app, get("/web/coverage", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_eq!(v["unplaced"], 1);
    let w = by_uuid(&v);
    assert!(w.values().all(|x| x["editable"] == true));
    let missing: Vec<_> = w[FLATIRON]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["uuid"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        missing,
        vec![THE_FLATIRON.to_string(), BIG_FLAT_IRON.to_string()],
        "the index's lines are local climbs, so both OpenBeta climbs still need lines"
    );
}

#[tokio::test]
async fn without_the_desk_or_pack_there_is_nothing_to_name() {
    let st = web_server(Index { references: vec![] }, &[], None, false);
    let app = climbid_engine_server::serve::app(st);
    let c = signed_in(&app, FRIEND).await;
    let (s, _, body) = send(&app, get("/web/coverage", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_eq!(v["has_pack"], false);
    assert_eq!(v["walls"], serde_json::json!([]));
}

#[tokio::test]
async fn the_page_is_served_and_off_without_the_web_app() {
    let f = fixture();
    let (s, h, body) = send(&f.app, get("/coverage", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(body.contains("/web/coverage.js"));
    let (s, _, _) = send(&f.app, get("/web/coverage.js", None)).await;
    assert_eq!(s, StatusCode::OK);
    let off = Arc::new(
        Server::new(
            Index { references: vec![] },
            &["k".into()],
            None,
            150.0,
            1,
            None,
            None,
        )
        .unwrap(),
    );
    let app = climbid_engine_server::serve::app(off);
    for p in ["/coverage", "/web/coverage", "/web/coverage.js"] {
        assert_eq!(
            send(&app, get(p, None)).await.0,
            StatusCode::NOT_FOUND,
            "{p}"
        );
    }
}
