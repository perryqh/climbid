//! The desk end to end, through its routes: photos, lines, saves, history, origins and checks.

use anyhow::Result;
use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::{StatusCode, header};
use climbid_engine_server::desk::*;
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::folder;
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::testing as pk;
use climbid_engine_topo::store::Store;
use climbid_engine_topo::validate::Issue;
use http_body_util::BodyExt;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

struct Fixture {
    dir: tempfile::TempDir,
    app: Router,
    state: Arc<State>,
    annotations: PathBuf,
}

/// A field dump with one sideways photo (orientation 6) tagged with two Flatiron climbs.
fn fixture() -> Fixture {
    fixture_with(|s| s)
}

fn fixture_with(setup: impl FnOnce(State) -> State) -> Fixture {
    fixture_from(pk::write, setup)
}

/// [`fixture_with`], its pack written by `write_pack`.
fn fixture_from(write_pack: fn(&std::path::Path), setup: impl FnOnce(State) -> State) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("field");
    std::fs::create_dir_all(photos.join("files/photos")).unwrap();
    std::fs::write(
        photos.join("files/photos/flat_1.jpg"),
        climbid_engine_topo::photo::testing::jpeg(40, 30, Some(6)),
    )
    .unwrap();
    std::fs::write(
        photos.join("inventory.json"),
        format!(
            r#"{{"photos": [{{"localPath": "files/photos/flat_1.jpg", "capturedAt": "2026-12-02T16:19:23Z",
                 "targets": [{{"uuid": "{}", "type": "area", "name": "4. Flatiron"}},
                             {{"uuid": "{}", "type": "climb", "name": "Big Flat Iron"}},
                             {{"uuid": "{}", "type": "climb", "name": "The Flatiron"}}]}}]}}"#,
            pk::FLATIRON,
            pk::BIG_FLAT_IRON,
            pk::THE_FLATIRON
        ),
    )
    .unwrap();
    let pack = dir.path().join("pack.db");
    write_pack(&pack);
    let annotations = dir.path().join("annotations.db");
    let state = Arc::new(setup(
        State::load(&photos, &annotations, Some(&pack)).unwrap(),
    ));
    Fixture {
        app: app(state.clone()),
        state,
        annotations,
        dir,
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<String>,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(body.map_or_default(Body::from))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn template_is_upright_and_save_round_trips() {
    let f = fixture();
    let (s, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list[0]["id"], "flat_1");
    assert_eq!(list[0]["status"], "none");

    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    assert_eq!(a["saved"], false);
    assert_eq!(
        (
            a["sidecar"]["photo"]["width"].as_u64(),
            a["sidecar"]["photo"]["height"].as_u64()
        ),
        (Some(30), Some(40))
    );
    assert_eq!(a["sidecar"]["photo"]["area_uuid"], pk::FLATIRON);

    let mut sidecar = a["sidecar"].clone();
    sidecar["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
        "points": [[0.4, 0.9], [0.45, 0.3]], "markers": [{"kind": "anchor", "at": [0.45, 0.3]}]
    }]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sidecar.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["issues"], serde_json::json!([]));
    let written = climbid_engine_server::testing::db::text(&f.annotations, "flat_1");
    assert!(written.contains("Big Flat Iron"));

    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(
        (list[0]["status"].as_str(), list[0]["lines"].as_u64()),
        (Some("ok"), Some(1))
    );
}

#[tokio::test]
async fn swapped_names_save_with_a_warning_that_load_repeats() {
    let f = fixture();
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sidecar = a["sidecar"].clone();
    // OpenBeta: The Flatiron (1) is left of Big Flat Iron (2). Drawn the other way round.
    sidecar["lines"] = serde_json::json!([
        {"climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.2, 0.9], [0.25, 0.3]]},
        {"climb_uuid": pk::THE_FLATIRON, "climb_name": "The Flatiron", "points": [[0.6, 0.9], [0.65, 0.3]]}
    ]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sidecar.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "a warning, not a refusal: {out}");
    assert_eq!(out["saved"], true);
    let issues = out["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{out}");
    assert_eq!(issues[0]["level"], "warning");
    assert_eq!(issues[0]["at"], "lines[1].points[0]");
    assert!(
        issues[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("\"The Flatiron\" and \"Big Flat Iron\" look swapped: ")
    );
    assert!(
        climbid_engine_server::testing::db::text(&f.annotations, "flat_1").contains("The Flatiron")
    );
    let (_, again) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    assert_eq!(again["issues"], out["issues"]);
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(list[0]["status"], "warnings");

    // Put right, the warning goes.
    let mut fixed = out["sidecar"].clone();
    fixed["lines"][0]["points"] = serde_json::json!([[0.7, 0.9], [0.75, 0.3]]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(fixed.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["issues"], serde_json::json!([]));
}

#[tokio::test]
async fn invalid_save_is_refused_and_nothing_written() {
    let f = fixture();
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sidecar = a["sidecar"].clone();
    sidecar["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.4, 1.5], [0.45, 0.3]]
    }]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sidecar.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(out["issues"][0]["at"], "lines[0].points[0]");
    assert!(!climbid_engine_server::testing::db::has(
        &f.annotations,
        "flat_1"
    ));

    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some("{".into()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(out["issues"][0]["at"], "(body)");
}

#[tokio::test]
async fn climb_list_puts_tagged_first_left_to_right() {
    let f = fixture();
    let (_, c) = call(&f.app, "GET", "/api/photos/flat_1/climbs", None).await;
    let names: Vec<&str> = c["tagged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["The Flatiron", "Big Flat Iron"]);
    // The photo's own formation (all of it tagged already), then its neighbours,
    // nearest first, with their climbs. Another crag's climbs are not offered.
    let groups: Vec<(&str, &str, usize)> = c["areas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["name"].as_str().unwrap(),
                g["reason"].as_str().unwrap(),
                g["climbs"].as_array().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            ("4. Flatiron", "photo", 0),
            ("05: Pedestal Buttress", "nearby", 1),
            ("12: Far Wall", "nearby", 1)
        ]
    );
    assert!(c["areas"][1]["distance_m"].as_f64().unwrap() < 40.0);
    let (_, s) = call(&f.app, "GET", "/api/climbs?q=pedestal", None).await;
    assert_eq!(s[0]["name"], "Pedestal Route");
    // The whole list, for searching on the phone with no signal.
    let (_, all) = call(&f.app, "GET", "/api/climbs/all", None).await;
    let names: Vec<&str> = all["climbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Pedestal Route"), "{names:?}");
    assert!(names.windows(2).all(|w| w[0] <= w[1]), "sorted by name");
    // Each climb names its area, and that area is in the list with its place.
    let pedestal = all["climbs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Pedestal Route")
        .unwrap();
    let area = all["areas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["uuid"] == pedestal["area_uuid"])
        .expect("the climb's area is listed");
    assert!(area["name"].is_string() && area.get("lat").is_some());
}

#[tokio::test]
async fn unknown_photo_is_404_and_page_is_served() {
    let f = fixture();
    let (s, _) = call(&f.app, "GET", "/api/photos/nope/annotation", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let res = f
        .app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

async fn save_one_line(f: &Fixture, name: &str) -> (StatusCode, serde_json::Value) {
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sidecar = a["sidecar"].clone();
    sidecar["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": name,
        "points": [[0.4, 0.9], [0.45, 0.3]]
    }]);
    call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sidecar.to_string()),
    )
    .await
}

fn history(f: &Fixture) -> Vec<String> {
    climbid_engine_server::testing::db::history(&f.annotations, "flat_1")
}

fn line(climb: &str, name: &str, x: f64) -> climbid_engine_topo::format::Line {
    serde_json::from_value(serde_json::json!({
        "climb_uuid": climb, "climb_name": name, "points": [[x, 0.9], [x, 0.3]]
    }))
    .unwrap()
}

fn saved_lines(f: &Fixture) -> Vec<(String, String)> {
    f.state.sidecar("flat_1").map_or_default(|s| {
        s.lines
            .into_iter()
            .map(|l| (l.climb_uuid, l.climb_name))
            .collect()
    })
}

type Updated = Result<Option<Result<Vec<Issue>, Vec<Issue>>>, String>;

/// Starts an `update_lines` on `flat_1` that adds `add` to the lines it read,
/// and holds it after the read until the returned sender is used.
fn held_update(
    f: &Fixture,
    add: climbid_engine_topo::format::Line,
) -> (
    std::sync::mpsc::Sender<()>,
    std::thread::JoinHandle<Updated>,
) {
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let st = f.state.clone();
    let t = std::thread::spawn(move || {
        st.update_lines("flat_1", |current| {
            let mut lines = current.map_or_default(|s| s.lines.clone());
            read_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            lines.push(add);
            Some(lines)
        })
    });
    read_rx.recv().unwrap();
    (go_tx, t)
}

#[tokio::test]
async fn two_line_updates_at_once_both_land() {
    let f = fixture();
    let (go, first) = held_update(&f, line(pk::BIG_FLAT_IRON, "Big Flat Iron", 0.4));
    // A second update starts while the first has read but not saved.
    let st = f.state.clone();
    let second = std::thread::spawn(move || {
        st.update_lines("flat_1", |current| {
            let mut lines = current.map_or_default(|s| s.lines.clone());
            lines.push(line(pk::THE_FLATIRON, "The Flatiron", 0.6));
            Some(lines)
        })
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!second.is_finished(), "the second waits for the first");
    go.send(()).unwrap();
    first.join().unwrap().unwrap().unwrap().unwrap();
    second.join().unwrap().unwrap().unwrap().unwrap();
    assert_eq!(
        saved_lines(&f),
        vec![
            (pk::BIG_FLAT_IRON.to_string(), "Big Flat Iron".to_string()),
            (pk::THE_FLATIRON.to_string(), "The Flatiron".to_string()),
        ],
        "neither update saved over the other"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desk_save_during_a_line_update_is_not_saved_over() {
    let f = fixture();
    let (go, update) = held_update(&f, line(pk::THE_FLATIRON, "The Flatiron", 0.6));
    // Someone saves Big Flat Iron on the desk while the update is held.
    let app = f.app.clone();
    let (_, a) = call(&app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sidecar = a["sidecar"].clone();
    sidecar["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
        "points": [[0.4, 0.9], [0.45, 0.3]]
    }]);
    let save = tokio::spawn(async move {
        call(
            &app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sidecar.to_string()),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!save.is_finished(), "the desk save waits for the update");
    go.send(()).unwrap();
    update.join().unwrap().unwrap().unwrap().unwrap();
    let (s, body) = save.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{body}");
    // The desk save came last, so its lines are the ones saved: the update
    // didn't write lines it read before the desk save over it.
    assert_eq!(
        saved_lines(&f),
        vec![(pk::BIG_FLAT_IRON.to_string(), "Big Flat Iron".to_string())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_photo_deleted_during_a_line_update_stays_deleted() {
    let f = fixture();
    save_one_line(&f, "Big Flat Iron").await;
    let (go, update) = held_update(&f, line(pk::THE_FLATIRON, "The Flatiron", 0.6));
    let (s, body) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    go.send(()).unwrap();
    assert!(update.join().unwrap().is_err(), "the update is refused");
    // No sidecar came back, and the trash still has the one it took.
    assert!(!climbid_engine_server::testing::db::has(
        &f.annotations,
        "flat_1"
    ));
    assert!(f.state.is_deleted("flat_1"));
    let (_, trash) = call(&f.app, "GET", "/api/trash", None).await;
    assert_eq!(trash[0]["lines"], 1, "{trash}");
}

#[tokio::test]
async fn with_history_each_save_keeps_the_previous_version() {
    let f = fixture_with(State::with_history);
    // The first save has nothing to keep.
    let (s, _) = save_one_line(&f, "First Name").await;
    assert_eq!(s, StatusCode::OK);
    let left = history(&f);
    assert!(left.is_empty(), "{left:?}");
    save_one_line(&f, "Second Name").await;
    save_one_line(&f, "Third Name").await;
    let h = history(&f);
    assert_eq!(
        h.len(),
        2,
        "two earlier versions kept, even within one second"
    );
    assert!(h[0].contains("First Name"), "oldest first");
    assert!(h[1].contains("Second Name"));
    let now = climbid_engine_server::testing::db::text(&f.annotations, "flat_1");
    assert!(now.contains("Third Name"));
    // History files are not sidecars the photo list or checker should see.
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

/// A save with these precondition headers; the status, the body and the
/// response's `ETag`.
async fn put_with(
    f: &Fixture,
    sidecar: &serde_json::Value,
    headers: &[(&str, &str)],
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method("PUT")
        .uri("/api/photos/flat_1/annotation");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = req.body(Body::from(sidecar.to_string())).unwrap();
    let res = f.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// The method recorded for photo `flat_1`'s line for `climb`.
fn method_on_flat(f: &Fixture, climb: &str) -> Option<String> {
    f.state
        .store()
        .origins_of_photo("flat_1")
        .unwrap()
        .into_iter()
        .find(|o| o.climb_uuid == climb)
        .and_then(|o| o.method)
}

fn two_lines(sidecar: &serde_json::Value, x: f64) -> serde_json::Value {
    let mut s = sidecar.clone();
    s["lines"] = serde_json::json!([
        {"climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
         "points": [[x, 0.9], [x + 0.05, 0.3]]},
        {"climb_uuid": pk::THE_FLATIRON, "climb_name": "The Flatiron",
         "points": [[x + 0.2, 0.9], [x + 0.25, 0.3]]}
    ]);
    s
}

#[tokio::test]
async fn a_desk_save_records_how_each_changed_line_was_made() {
    let f = fixture();
    let (a, _) = get_annotation_with_etag(&f).await;
    let sc = a["sidecar"].clone();
    // No header: drawn by hand.
    let (s, out) = put_with(&f, &two_lines(&sc, 0.1), &[]).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(
        method_on_flat(&f, pk::BIG_FLAT_IRON).as_deref(),
        Some("hand")
    );
    assert_eq!(
        method_on_flat(&f, pk::THE_FLATIRON).as_deref(),
        Some("hand")
    );

    // The page says one was snapped and names a third climb that isn't
    // drawn: only the line that moved takes the claim.
    let (a, v) = get_annotation_with_etag(&f).await;
    let mut moved = a["sidecar"].clone();
    moved["lines"][0]["points"] = serde_json::json!([[0.3, 0.9], [0.32, 0.3]]);
    let header = serde_json::json!({
        pk::BIG_FLAT_IRON: "snapped",
        pk::THE_FLATIRON: "named_by_order",
        "local:not-drawn": "manual_aligned",
    })
    .to_string();
    let tag = v.unwrap();
    let (s, out) = put_with(
        &f,
        &moved,
        &[(LINE_METHODS_HEADER, &header), ("if-match", &tag)],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(
        method_on_flat(&f, pk::BIG_FLAT_IRON).as_deref(),
        Some("snapped")
    );
    assert_eq!(
        method_on_flat(&f, pk::THE_FLATIRON).as_deref(),
        Some("hand"),
        "unchanged, so its record stays as it was"
    );
    assert!(
        f.state
            .store()
            .origins_of_photo("flat_1")
            .unwrap()
            .iter()
            .all(|o| o.climb_uuid != "local:not-drawn")
    );

    // The origins API shows it.
    let (s, list) = call(&f.app, "GET", "/api/photos/flat_1/origins", None).await;
    assert_eq!(s, StatusCode::OK);
    let big = list
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["climb_uuid"] == pk::BIG_FLAT_IRON)
        .unwrap();
    assert_eq!(big["method"], "snapped");
    assert_eq!(big["kind"], "drawn");
}

async fn get_annotation_with_etag(f: &Fixture) -> (serde_json::Value, Option<String>) {
    let res = f
        .app
        .clone()
        .oneshot(
            Request::get("/api/photos/flat_1/annotation")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let etag = res
        .headers()
        .get(header::ETAG)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (serde_json::from_slice(&bytes).unwrap(), etag)
}

#[tokio::test]
async fn earlier_versions_list_newest_first_with_their_lines() {
    let f = fixture_with(State::with_history);
    let (s, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h, serde_json::json!({"versions": [], "more": false}));
    let (s, _) = call(&f.app, "GET", "/api/photos/nope/history", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    for name in ["One", "Two", "Three"] {
        let (s, _) = save_one_line(&f, name).await;
        assert_eq!(s, StatusCode::OK);
    }
    let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
    assert_eq!(h["more"], false);
    let v = h["versions"].as_array().unwrap();
    // The current version (Three) isn't listed; the rest are, newest first.
    let names: Vec<&str> = v
        .iter()
        .map(|x| x["lines"][0]["climb_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Two", "One"]);
    assert!(v[0]["seq"].as_i64() > v[1]["seq"].as_i64());
    for x in v {
        assert!(x["saved_at"].as_str().unwrap().ends_with('Z'), "{x}");
        assert!(x["replaced_at"].as_str().unwrap().ends_with('Z'), "{x}");
        assert_eq!(x["lines"][0]["points"][0], serde_json::json!([0.4, 0.9]));
        assert!(x.get("rock_mask").is_none());
    }
}

#[tokio::test]
async fn history_lists_at_most_a_page_skips_unreadable_versions_and_says_there_is_more() {
    let f = fixture_with(State::with_history);
    let (s, _) = save_one_line(&f, "First").await;
    assert_eq!(s, StatusCode::OK);
    // A version from an older format that no longer reads.
    let store = f.state.store().clone();
    let good = climbid_engine_server::testing::db::text(&f.annotations, "flat_1");
    store
        .put_sidecar("flat_1", "{\"not\": \"a sidecar\"}", true)
        .unwrap();
    store.put_sidecar("flat_1", &good, true).unwrap();
    for n in 0..HISTORY_SHOWN + 2 {
        let (s, _) = save_one_line(&f, &format!("Save {n}")).await;
        assert_eq!(s, StatusCode::OK);
    }
    let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
    assert_eq!(h["more"], true);
    let v = h["versions"].as_array().unwrap();
    assert_eq!(v.len(), HISTORY_SHOWN);
    assert_eq!(
        v[0]["lines"][0]["climb_name"],
        format!("Save {HISTORY_SHOWN}")
    );
    assert!(v.iter().all(|x| x["lines"][0]["climb_name"] != "First"));

    // Fewer versions: the unreadable one is left out, the rest still list.
    let f = fixture_with(State::with_history);
    save_one_line(&f, "First").await;
    let good = climbid_engine_server::testing::db::text(&f.annotations, "flat_1");
    let store = f.state.store().clone();
    store
        .put_sidecar("flat_1", "{\"not\": \"a sidecar\"}", true)
        .unwrap();
    store.put_sidecar("flat_1", &good, true).unwrap();
    let (s, _) = save_one_line(&f, "Last").await;
    assert_eq!(s, StatusCode::OK);
    let (s, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
    assert_eq!(s, StatusCode::OK);
    let names: Vec<&str> = h["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["lines"][0]["climb_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["First", "First"], "the version before and after it");
}

#[tokio::test]
async fn restoring_an_earlier_version_is_a_save_that_keeps_the_current_one() {
    let f = fixture_with(State::with_history);
    save_one_line(&f, "Good Line").await;
    save_one_line(&f, "Bad Redraw").await;
    let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
    let good = h["versions"][0].clone();
    assert_eq!(good["lines"][0]["climb_name"], "Good Line");
    // The page puts the old lines back and saves from the current version.
    let (a, _) = get_annotation_with_etag(&f).await;
    let mut sidecar = a["sidecar"].clone();
    sidecar["lines"] = good["lines"].clone();
    let v = format!("\"{}\"", a["version"].as_str().unwrap());
    let (s, body) = put_with(&f, &sidecar, &[("if-match", &v)]).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(
        climbid_engine_server::testing::db::text(&f.annotations, "flat_1").contains("Good Line")
    );
    // The bad one is now history too, so the restore can be undone the same way.
    let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
    assert_eq!(h["versions"][0]["lines"][0]["climb_name"], "Bad Redraw");
    assert_eq!(h["versions"][1]["lines"][0]["climb_name"], "Good Line");
}

#[tokio::test]
async fn save_hook_runs_after_a_good_save_only() {
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let s2 = seen.clone();
    let f = fixture_with(move |st| {
        st.with_on_save(Arc::new(move |id, path, sidecar| {
            assert!(path.exists());
            s2.lock()
                .unwrap()
                .push((id, sidecar.lines[0].climb_name.clone()));
        }))
    });
    let (s, _) = save_one_line(&f, "Big Flat Iron").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![("flat_1".to_string(), "Big Flat Iron".to_string())]
    );
    // A refused save doesn't call it.
    let (s, _) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some("{not json".into()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

fn name_body(name: &str) -> Option<String> {
    Some(serde_json::json!({ "name": name }).to_string())
}

#[tokio::test]
async fn names_are_trimmed_checked_and_cleared() {
    let f = fixture();
    let long = "x".repeat(MAX_NAME_CHARS + 1);
    let refused = [
        name_body(&long),
        name_body("bad\u{7}bell"),
        Some("{not json".into()),
        Some(r#"{"name": 7}"#.into()),
    ];
    for body in refused {
        let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/name", body.clone()).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    }
    assert!(
        climbid_engine_server::testing::db::db(&f.annotations)
            .names()
            .unwrap()
            .is_empty(),
        "nothing written"
    );
    let (s, _) = call(&f.app, "PUT", "/api/photos/nope/name", name_body("A")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let exact = "é".repeat(MAX_NAME_CHARS);
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/name", name_body(&exact)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/name",
        name_body("  Big\tFlat  Iron "),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        out,
        serde_json::json!({ "id": "flat_1", "name": "Big Flat Iron" })
    );
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(list[0]["name"], "Big Flat Iron");
    // Blank, or no name at all, clears it.
    for body in [name_body("   "), Some("{}".into())] {
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/name", body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(out["name"], serde_json::Value::Null);
    }
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(list[0]["name"], serde_json::Value::Null);
    assert!(
        climbid_engine_server::testing::db::db(&f.annotations)
            .names()
            .unwrap()
            .is_empty()
    );
}

fn note_body(n: &str) -> Option<String> {
    Some(serde_json::json!({ "note": n }).to_string())
}

/// A raw request (a voice clip), answering status, content type and body.
async fn send_bytes(
    app: &Router,
    method: &str,
    uri: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = content_type {
        b = b.header(header::CONTENT_TYPE, t);
    }
    let res = app
        .clone()
        .oneshot(b.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let ct = res
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, ct, bytes)
}

/// The first bytes of a `WebM` file (EBML header), then some "audio".
fn webm(n: usize) -> Vec<u8> {
    let mut v = vec![0x1A, 0x45, 0xDF, 0xA3];
    v.resize(n.max(4), 7);
    v
}

fn starts_body(starts: &[(&str, &str, [f64; 2])]) -> Option<String> {
    let starts: Vec<_> = starts
        .iter()
        .map(|(u, n, at)| serde_json::json!({"climb_uuid": u, "climb_name": n, "at": at}))
        .collect();
    Some(serde_json::json!({ "starts": starts }).to_string())
}

#[tokio::test]
async fn capture_starts_become_start_only_lines_and_a_retry_changes_nothing() {
    let saved = Arc::new(Mutex::new(Vec::<String>::new()));
    let s2 = saved.clone();
    let f = fixture_with(move |s| {
        s.with_on_save(Arc::new(move |id, _, _| s2.lock().unwrap().push(id)))
    });
    let edited = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let e2 = edited.clone();
    f.state
        .set_on_edit(Arc::new(move |_, climbs| e2.lock().unwrap().push(climbs)));
    let body = starts_body(&[
        (pk::BIG_FLAT_IRON, "Big Flat Iron", [0.3, 0.9]),
        (pk::THE_FLATIRON, "  The   Flatiron ", [0.2, 0.85]),
    ]);
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body.clone()).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["saved"], true);
    assert_eq!(
        out["placed"],
        serde_json::json!([pk::BIG_FLAT_IRON, pk::THE_FLATIRON])
    );
    assert_eq!(out["kept"], serde_json::json!([]));

    // On the photo's template: upright size, its area, one point per climb.
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    assert_eq!(a["saved"], true);
    assert_eq!(a["issues"], serde_json::json!([]));
    let sc = &a["sidecar"];
    assert_eq!(
        (
            sc["photo"]["width"].as_u64(),
            sc["photo"]["height"].as_u64()
        ),
        (Some(30), Some(40))
    );
    assert_eq!(sc["photo"]["area_uuid"], pk::FLATIRON);
    assert_eq!(sc["lines"][0]["points"], serde_json::json!([[0.3, 0.9]]));
    assert_eq!(sc["lines"][1]["climb_name"], "The Flatiron", "name tidied");
    assert_eq!(sc["lines"][1]["points"], serde_json::json!([[0.2, 0.85]]));
    assert_eq!(sc["lines"][1]["start"], "ground");

    // The desk list counts them as starts, not lines.
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(
        (
            list[0]["status"].as_str(),
            list[0]["lines"].as_u64(),
            list[0]["starts"].as_u64()
        ),
        (Some("ok"), Some(0), Some(2))
    );

    // The live index hears about the save, but nothing spreads and no
    // line origin is recorded: a start isn't a line yet.
    assert_eq!(*saved.lock().unwrap(), ["flat_1"]);
    assert!(edited.lock().unwrap().is_empty());
    assert!(f.state.photo_origins("flat_1").is_empty());

    // The same starts again (an upload retried): nothing written.
    let text = climbid_engine_server::testing::db::text(&f.annotations, "flat_1");
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(out["saved"], false);
    assert_eq!(out["placed"].as_array().unwrap().len(), 2);
    assert_eq!(
        climbid_engine_server::testing::db::text(&f.annotations, "flat_1"),
        text
    );
    assert_eq!(saved.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_start_moves_a_start_but_never_a_drawn_line() {
    let f = fixture();
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sc = a["sidecar"].clone();
    let drawn = serde_json::json!([[0.4, 0.9], [0.45, 0.3]]);
    sc["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": drawn
    }]);
    let (s, _) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sc.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/starts",
        starts_body(&[
            (pk::BIG_FLAT_IRON, "Big Flat Iron", [0.1, 0.1]),
            (pk::THE_FLATIRON, "The Flatiron", [0.2, 0.85]),
        ]),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["placed"], serde_json::json!([pk::THE_FLATIRON]));
    assert_eq!(out["kept"], serde_json::json!([pk::BIG_FLAT_IRON]));
    let sc = f.state.sidecar("flat_1").unwrap();
    assert_eq!(
        serde_json::json!(sc.lines[0].points),
        drawn,
        "drawn line untouched"
    );
    assert_eq!(sc.lines[1].points, vec![[0.2, 0.85]]);

    // Tapped again somewhere else: the start moves, nothing else does.
    let (_, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/starts",
        starts_body(&[(pk::THE_FLATIRON, "The Flatiron", [0.6, 0.8])]),
    )
    .await;
    assert_eq!(out["saved"], true);
    let sc = f.state.sidecar("flat_1").unwrap();
    assert_eq!(sc.lines.len(), 2);
    assert_eq!(serde_json::json!(sc.lines[0].points), drawn);
    assert_eq!(sc.lines[1].points, vec![[0.6, 0.8]]);

    // None sent: nothing to do.
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", starts_body(&[])).await;
    assert_eq!((s, out["saved"].as_bool()), (StatusCode::OK, Some(false)));
}

#[tokio::test]
async fn bad_starts_are_refused_and_nothing_is_written() {
    let f = fixture();
    let too_many: Vec<(String, [f64; 2])> = (0..=MAX_STARTS)
        .map(|i| (format!("local:climb-{i}"), [0.5, 0.5]))
        .collect();
    let too_many: Vec<(&str, &str, [f64; 2])> = too_many
        .iter()
        .map(|(u, at)| (u.as_str(), "X", *at))
        .collect();
    let long = "x".repeat(MAX_START_NAME + 1);
    for (body, why) in [
        (Some("{not json".to_string()), "not JSON"),
        (Some(r#"{"starts": [{"climb_uuid": "local:a", "climb_name": "A", "at": [0.5]}]}"#.into()), "one coordinate"),
        (Some(r#"{"starts": [], "extra": 1}"#.into()), "unknown field"),
        (Some(r#"{"starts": [{"climb_uuid": "local:a", "climb_name": "A", "at": [0.5, 0.5], "end": "top"}]}"#.into()), "unknown start field"),
        (starts_body(&too_many), "too many"),
        (starts_body(&[("local:a", "A", [0.1, 0.1]), ("local:a", "A", [0.2, 0.2])]), "two starts for a climb"),
        (starts_body(&[("local:a", "   ", [0.1, 0.1])]), "no name"),
        (starts_body(&[("local:a", &long, [0.1, 0.1])]), "long name"),
    ] {
        let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{why}");
    }
    // Checked like any line: off the photo, a malformed climb id, a climb
    // the pack doesn't have.
    for (body, at) in [
        (
            starts_body(&[(pk::BIG_FLAT_IRON, "Big Flat Iron", [1.2, 0.5])]),
            "lines[0].points[0]",
        ),
        (
            starts_body(&[("Not A Uuid", "X", [0.5, 0.5])]),
            "lines[0].climb_uuid",
        ),
        (
            starts_body(&[("11111111-2222-4333-8444-555555555555", "Gone", [0.5, 0.5])]),
            "lines[0].climb_uuid",
        ),
    ] {
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert_eq!(out["saved"], false);
        assert_eq!(out["issues"][0]["at"], at, "{out}");
        assert_eq!(out["placed"], serde_json::json!([]));
    }
    assert!(
        !climbid_engine_server::testing::db::has(&f.annotations, "flat_1"),
        "nothing written"
    );
    let (s, _) = call(
        &f.app,
        "PUT",
        "/api/photos/nope/starts",
        starts_body(&[(pk::BIG_FLAT_IRON, "Big Flat Iron", [0.5, 0.5])]),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_crag_admin_puts_starts_only_on_photos_in_their_crags() {
    let c = crag();
    let admin = as_crag_admin(&c, &[pk::PEDESTAL]);
    let (s, out) = call(
        &admin,
        "PUT",
        "/api/photos/ped_1/starts",
        starts_body(&[(pk::PEDESTAL_CLIMB, "Pedestal Route", [0.5, 0.9])]),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (s, _) = call(
        &admin,
        "PUT",
        "/api/photos/west_1/starts",
        starts_body(&[(pk::WEST_CLIMB, "Other Side", [0.5, 0.9])]),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(c.st.sidecar("west_1").is_none());
}

#[tokio::test]
async fn the_desk_saves_a_start_only_line_but_not_an_empty_one() {
    let f = fixture();
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sc = a["sidecar"].clone();
    sc["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.4, 0.9]]
    }]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sc.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let mut empty = out["sidecar"].clone();
    empty["lines"][0]["points"] = serde_json::json!([]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(empty.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(out["issues"][0]["at"], "lines[0].points");
}

#[tokio::test]
async fn drawables_list_tags_starts_and_drawn_climbs_in_the_viewers_crags() {
    let f = fixture();
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sc = a["sidecar"].clone();
    sc["lines"] = serde_json::json!([
        {"climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.4, 0.9], [0.45, 0.3]]},
        // A start only, tapped at the crag (written straight to the store).
        {"climb_uuid": pk::THE_FLATIRON, "climb_name": "The Flatiron", "points": [[0.6, 0.9]]}
    ]);
    f.state
        .store()
        .put_sidecar("flat_1", &sc.to_string(), false)
        .unwrap();
    let all = f.state.drawables(&Crags::All);
    assert_eq!(
        all,
        [Drawable {
            id: "flat_1".into(),
            area: Some(pk::FLATIRON.into()),
            tagged: vec![pk::BIG_FLAT_IRON.into(), pk::THE_FLATIRON.into()],
            starts: vec![pk::THE_FLATIRON.into()],
            drawn: vec![pk::BIG_FLAT_IRON.into()],
            captured_at: Some("2026-12-02T16:19:23Z".into()),
        }]
    );
    assert!(
        f.state
            .drawables(&Crags::Within(vec![pk::PEDESTAL.to_string()]))
            .is_empty(),
        "not their crag"
    );
}

#[tokio::test]
async fn a_crag_admin_notes_only_photos_in_their_crags() {
    let c = crag();
    let admin = as_crag_admin(&c, &[pk::PEDESTAL]);
    let (s, _) = call(
        &admin,
        "PUT",
        "/api/photos/ped_1/note",
        note_body("pedestal"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = send_bytes(
        &admin,
        "PUT",
        "/api/photos/ped_1/voice",
        Some("audio/webm"),
        webm(10),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    for (m, u) in [
        ("PUT", "/api/photos/west_1/note"),
        ("PUT", "/api/photos/west_1/voice"),
        ("GET", "/api/photos/west_1/voice"),
        ("DELETE", "/api/photos/west_1/voice"),
    ] {
        let body = if u.ends_with("note") {
            note_body("x").unwrap().into_bytes()
        } else {
            webm(10)
        };
        let (s, _, _) = send_bytes(&admin, m, u, Some("audio/webm"), body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {u}");
    }
    let notes = climbid_engine_server::testing::db::db(&c.annotations)
        .notes()
        .unwrap();
    assert_eq!(notes.keys().collect::<Vec<_>>(), ["ped_1"]);
}

#[tokio::test]
async fn delete_and_restore_keep_the_name_and_call_the_hooks() {
    let saved = Arc::new(Mutex::new(Vec::<String>::new()));
    let removed = Arc::new(Mutex::new(Vec::<String>::new()));
    let (s2, r2) = (saved.clone(), removed.clone());
    let f = fixture_with(move |s| {
        s.with_on_save(Arc::new(move |id, _, _| s2.lock().unwrap().push(id)))
            .with_on_remove(Arc::new(move |id| r2.lock().unwrap().push(id)))
    });
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sc = a["sidecar"].clone();
    sc["lines"] = serde_json::json!([{
        "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
        "points": [[0.2, 0.9], [0.3, 0.5], [0.35, 0.1]]
    }]);
    let (s, _) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sc.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/name",
        name_body("Flatiron face"),
    )
    .await;

    let (s, out) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(*removed.lock().unwrap(), ["flat_1"]);
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(list, serde_json::json!([]));
    let (_, trash) = call(&f.app, "GET", "/api/trash", None).await;
    assert_eq!(trash[0]["name"], "Flatiron face");
    assert_eq!(trash[0]["lines"], 1);
    // No sign-in on the local desk, so nobody to record.
    assert!(
        trash[0]
            .get("deleted_by")
            .is_none_or(serde_json::Value::is_null)
    );
    // Renaming a deleted photo is refused.
    let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/name", name_body("X")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, out) = call(&f.app, "POST", "/api/trash/flat_1/restore", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        out,
        serde_json::json!({ "id": "flat_1", "name": "Flatiron face" })
    );
    assert_eq!(
        *saved.lock().unwrap(),
        ["flat_1", "flat_1"],
        "a save, then the restore"
    );
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(list[0]["name"], "Flatiron face");
    assert_eq!(list[0]["lines"], 1);
    let left = climbid_engine_server::testing::db::db(&f.annotations)
        .trash()
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
    // Names and the trash aren't sidecars to the checker.
    let reports = climbid_engine_topo::check::check_folder(&f.annotations, None, None).unwrap();
    let files: Vec<_> = reports.iter().map(|r| r.file.as_str()).collect();
    assert_eq!(files, ["flat_1.json"]);
}

#[tokio::test]
async fn a_photo_with_no_lines_deletes_and_restores_without_a_sidecar() {
    let saved = Arc::new(Mutex::new(0));
    let s2 = saved.clone();
    let f =
        fixture_with(move |s| s.with_on_save(Arc::new(move |_, _, _| *s2.lock().unwrap() += 1)));
    let (s, _) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, trash) = call(&f.app, "GET", "/api/trash", None).await;
    assert_eq!(trash[0]["lines"], 0);
    let (s, _) = call(&f.app, "POST", "/api/trash/flat_1/restore", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!climbid_engine_server::testing::db::has(
        &f.annotations,
        "flat_1"
    ));
    assert_eq!(*saved.lock().unwrap(), 0, "nothing for the index to load");
    let (s, _) = call(&f.app, "POST", "/api/trash/../restore", None).await;
    assert_ne!(s, StatusCode::OK);
    let (s, _) = call(&f.app, "DELETE", "/api/photos/nope", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// The server's first start on the database: what was in the old folder
/// (lines, names, deleted photos) is all there.
#[tokio::test]
async fn a_folder_exported_and_imported_again_reads_the_same_on_the_desk() {
    let f = fixture();
    save_one_line(&f, "Big Flat Iron").await;
    let (s, _) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/name",
        name_body("Flatiron face"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let photos = f.dir.path().join("field");
    let reload = |name: &str| {
        let old = f.dir.path().join(format!("{name}-folder"));
        climbid_engine_server::testing::db::db(&f.annotations)
            .export_folder(&old)
            .unwrap();
        let db = f.dir.path().join(format!("{name}.db"));
        Store::open(&db).unwrap().import_folder(&old).unwrap();
        app(Arc::new(State::load(&photos, &db, None).unwrap()))
    };
    let (_, list) = call(&reload("a"), "GET", "/api/photos", None).await;
    assert_eq!(list[0]["name"], "Flatiron face");
    assert_eq!(list[0]["lines"], 1);

    let (s, _) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
    assert_eq!(s, StatusCode::OK);
    let again = reload("b");
    let (_, list) = call(&again, "GET", "/api/photos", None).await;
    assert_eq!(list, serde_json::json!([]));
    let (_, trash) = call(&again, "GET", "/api/trash", None).await;
    assert_eq!(trash[0]["id"], "flat_1");
    assert_eq!(trash[0]["lines"], 1);
    let (s, _) = call(&again, "POST", "/api/trash/flat_1/restore", None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, list) = call(&again, "GET", "/api/photos", None).await;
    assert_eq!(list[0]["lines"], 1, "restored with its line");
}

/// The desk draws lines in Identify's colours: `LINE_COLORS` comes from
/// lines.js, which the page loads before any desk script, so a climb keeps its
/// colour from an answer to "Fix or add lines" (/suggest/ serves this page).
#[test]
fn the_desk_draws_in_the_answers_colours() {
    let lines = INDEX_HTML
        .find("<script src=\"lines.js\">")
        .expect("loads lines.js");
    let state = INDEX_HTML
        .find("<script src=\"desk/state.js\">")
        .expect("loads state.js");
    assert!(lines < state, "lines.js before the desk's scripts");
    let (_, state_js) = DESK_SCRIPTS.iter().find(|(n, _)| *n == "state.js").unwrap();
    assert!(state_js.contains("const COLORS = LINE_COLORS;"));
    assert!(include_str!("../../web/app/lines.js").contains("const LINE_COLORS = ["));
}

#[tokio::test]
async fn mounts_under_a_prefix_and_the_page_uses_relative_paths() {
    let f = fixture();
    let st = State::load(&f.dir.path().join("field"), &f.annotations, None).unwrap();
    let app: Router = app_at(Arc::new(st), "/desk");
    // The server serves every script the page loads, in the page's order (list.js
    // was once loaded by the page but not served, so the desk showed no photos).
    let loaded: Vec<&str> = INDEX_HTML
        .split("<script src=\"desk/")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    let served: Vec<&str> = DESK_SCRIPTS.iter().map(|(name, _)| *name).collect();
    assert_eq!(loaded, served, "index.html's desk scripts and DESK_SCRIPTS");
    let scripts: Vec<String> = DESK_SCRIPTS
        .iter()
        .map(|(name, _)| format!("/desk/desk/{name}"))
        .collect();
    for uri in scripts.iter().map(String::as_str).chain([
        "/desk/",
        "/desk/desk.css",
        "/desk/lines.js",
        "/desk/lines-glue.js",
        "/desk/lines.wasm",
        "/desk/trace-worker.js",
        "/desk/api/photos",
        "/desk/api/trash",
    ]) {
        let res = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{uri}");
    }
    let res = app
        .clone()
        .oneshot(Request::get("/api/photos").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    // Absolute paths would escape the prefix.
    for needle in ["\"/api/", "'/api/", "`/api/", "src=\"/", "href=\"/"] {
        for (name, js) in DESK_SCRIPTS {
            assert!(!js.contains(needle), "desk/{name} has {needle}");
        }
        assert!(!INDEX_HTML.contains(needle), "index.html has {needle}");
    }
}

// ---- Photo areas and crag admins' crags ----

/// Five photos over the test pack: tagged with a wall, tagged with a climb
/// (East Bluff's Pedestal), tagged with a West Bluff climb, untagged but taken
/// at the Pedestal (its sidecar has the GPS), and one with nothing at all.
struct Crag {
    dir: tempfile::TempDir,
    photos: PathBuf,
    annotations: PathBuf,
    pack: PathBuf,
    st: Arc<State>,
}

/// One of the people the tests act as, as a request's [`Actor`] names them.
fn person(c: &Crag, email: &str) -> climbid_engine_topo::db::Person {
    climbid_engine_topo::db::person(&c.st.store().raw(), email).unwrap()
}

fn crag() -> Crag {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("field");
    std::fs::create_dir_all(photos.join("files/photos")).unwrap();
    for id in ["flat_1", "ped_1", "west_1", "gps_1", "none_1"] {
        std::fs::write(
            photos.join(format!("files/photos/{id}.jpg")),
            climbid_engine_topo::photo::testing::jpeg(40, 30, None),
        )
        .unwrap();
    }
    let p = |id: &str, targets: &str| {
        format!(r#"{{"localPath": "files/photos/{id}.jpg", "targets": [{targets}]}}"#)
    };
    let inv = format!(
        r#"{{"photos": [{}, {}, {}, {}, {}]}}"#,
        p(
            "flat_1",
            &format!(
                r#"{{"uuid": "{}", "type": "area", "name": "4. Flatiron"}}"#,
                pk::FLATIRON
            )
        ),
        p(
            "ped_1",
            &format!(
                r#"{{"uuid": "{}", "type": "climb", "name": "Pedestal Route"}}"#,
                pk::PEDESTAL_CLIMB
            )
        ),
        p(
            "west_1",
            &format!(
                r#"{{"uuid": "{}", "type": "climb", "name": "Other Side"}}"#,
                pk::WEST_CLIMB
            )
        ),
        p("gps_1", ""),
        p("none_1", ""),
    );
    std::fs::write(photos.join("inventory.json"), inv).unwrap();
    let annotations = dir.path().join("annotations.db");
    climbid_engine_server::testing::db::db(&annotations)
        .put_sidecar(
            "gps_1",
            r#"{"schema": "climbid-engine/topo@1",
            "photo": {"id": "gps_1", "width": 40, "height": 30, "gps": [43.41372, -89.71205]},
            "lines": [], "updated_at": "2026-12-04T00:00:00Z"}"#,
            false,
        )
        .unwrap();
    let pack = dir.path().join("pack.db");
    pk::write(&pack);
    let st = Arc::new(
        State::load(&photos, &annotations, Some(&pack))
            .unwrap()
            .with_history(),
    );
    // The people the tests act as.
    for e in ["crag@x", "perry@x"] {
        climbid_engine_topo::db::add_test_user(&st.store().raw(), e).unwrap();
    }
    Crag {
        dir,
        photos,
        annotations,
        pack,
        st,
    }
}

/// The desk as a crag admin with these crags sees it.
fn as_crag_admin(c: &Crag, crags: &[&str]) -> Router {
    app(c.st.clone()).layer(Extension(Scope(Crags::Within(
        crags.iter().map(std::string::ToString::to_string).collect(),
    ))))
}

fn areas_by_id(
    list: &serde_json::Value,
) -> BTreeMap<String, (serde_json::Value, serde_json::Value)> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_string(),
                (p["area"]["uuid"].clone(), p["area_from"].clone()),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_photos_area_comes_from_its_tag_climbs_lines_or_gps() {
    let c = crag();
    let (s, list) = call(&app(c.st.clone()), "GET", "/api/photos", None).await;
    assert_eq!(s, StatusCode::OK);
    let j = |v: &str| serde_json::json!(v);
    let null = serde_json::Value::Null;
    assert_eq!(
        areas_by_id(&list),
        BTreeMap::from([
            ("flat_1".into(), (j(pk::FLATIRON), j("tagged"))),
            ("ped_1".into(), (j(pk::PEDESTAL), j("climbs"))),
            ("west_1".into(), (j(pk::WEST_BLUFF), j("climbs"))),
            ("gps_1".into(), (j(pk::PEDESTAL), j("gps"))),
            ("none_1".into(), (null.clone(), null)),
        ])
    );
    // Lines drawn on a photo with no area give it one, and its sidecar says so.
    let app = app(c.st.clone());
    let (_, a) = call(&app, "GET", "/api/photos/none_1/annotation", None).await;
    let mut sc = a["sidecar"].clone();
    sc["lines"] = serde_json::json!([{"climb_uuid": pk::FAR_CLIMB, "climb_name": "Far Away",
                                      "points": [[0.2, 0.9], [0.3, 0.2]]}]);
    let (s, out) = call(
        &app,
        "PUT",
        "/api/photos/none_1/annotation",
        Some(sc.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (_, list) = call(&app, "GET", "/api/photos", None).await;
    assert_eq!(areas_by_id(&list)["none_1"], (j(pk::FAR_WALL), j("lines")));
    let saved = Sidecar::from_json(&climbid_engine_server::testing::db::text(
        &c.annotations,
        "none_1",
    ))
    .unwrap();
    assert_eq!(saved.photo.area_uuid.as_deref(), Some(pk::FAR_WALL));
}

#[tokio::test]
async fn a_crag_admin_sees_and_changes_only_photos_in_their_crags() {
    let c = crag();
    // East Bluff holds the Flatiron and the Pedestal, not West Bluff.
    let east = as_crag_admin(&c, &[pk::PARK]);
    let (s, list) = call(&east, "GET", "/api/photos", None).await;
    assert_eq!(s, StatusCode::OK);
    let ids: Vec<String> = areas_by_id(&list).into_keys().collect();
    assert_eq!(ids, ["flat_1", "gps_1", "ped_1"]);
    for (id, why) in [
        ("west_1", "isn't one of your crags"),
        ("none_1", "has no area yet"),
    ] {
        for (method, uri, body) in [
            ("GET", format!("/api/photos/{id}/annotation"), None),
            ("GET", format!("/api/photos/{id}/image"), None),
            ("GET", format!("/api/photos/{id}/thumb"), None),
            ("GET", format!("/api/photos/{id}/climbs"), None),
            ("GET", format!("/api/photos/{id}/history"), None),
            (
                "PUT",
                format!("/api/photos/{id}/annotation"),
                Some("{}".to_string()),
            ),
            (
                "PUT",
                format!("/api/photos/{id}/name"),
                Some(r#"{"name": "Mine now"}"#.into()),
            ),
            (
                "PUT",
                format!("/api/photos/{id}/area"),
                Some(format!(r#"{{"area_uuid": "{}"}}"#, pk::FLATIRON)),
            ),
            ("DELETE", format!("/api/photos/{id}"), None),
        ] {
            let (s, out) = call(&east, method, &uri, body).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{method} {uri}: {out}");
            assert!(out["error"].as_str().unwrap().contains(why), "{out}");
        }
    }
    // Nothing was written for them.
    assert!(!climbid_engine_server::testing::db::has(
        &c.annotations,
        "west_1"
    ));
    assert!(
        climbid_engine_server::testing::db::db(&c.annotations)
            .names()
            .unwrap()
            .is_empty()
    );
    assert!(
        climbid_engine_server::testing::db::db(&c.annotations)
            .areas()
            .unwrap()
            .is_empty()
    );
    let (_, list) = call(&app(c.st.clone()), "GET", "/api/photos", None).await;
    assert_eq!(areas_by_id(&list).len(), 5, "nothing deleted");

    // Their own photos they can name, delete and restore.
    let (s, _) = call(
        &east,
        "PUT",
        "/api/photos/ped_1/name",
        Some(r#"{"name": "Pedestal left"}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&east, "DELETE", "/api/photos/ped_1", None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&east, "POST", "/api/trash/ped_1/restore", None).await;
    assert_eq!(s, StatusCode::OK);

    // Someone else's deleted photo isn't in their trash, and they can't restore it.
    let (s, _) = call(&app(c.st.clone()), "DELETE", "/api/photos/west_1", None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, trash) = call(&east, "GET", "/api/trash", None).await;
    assert_eq!(trash, serde_json::json!([]));
    let (s, _) = call(&east, "POST", "/api/trash/west_1/restore", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, trash) = call(&app(c.st.clone()), "GET", "/api/trash", None).await;
    assert_eq!(trash[0]["id"], "west_1");

    // The wall picker offers their crags only; the local desk offers all.
    let (_, areas) = call(&east, "GET", "/api/areas", None).await;
    let paths: Vec<&str> = areas
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "East Bluff",
            "East Bluff › 05: Pedestal Buttress",
            "East Bluff › 12: Far Wall",
            "East Bluff › 4. Flatiron"
        ],
        "walls without climbs (Empty Wall) aren't offered"
    );
    let (_, all) = call(&app(c.st.clone()), "GET", "/api/areas", None).await;
    assert!(
        all.as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "West Bluff")
    );
    // No crags at all: nothing to see.
    let nobody = as_crag_admin(&c, &[]);
    let (_, list) = call(&nobody, "GET", "/api/photos", None).await;
    assert_eq!(list, serde_json::json!([]));
    let (_, areas) = call(&nobody, "GET", "/api/areas", None).await;
    assert_eq!(areas, serde_json::json!([]));
}

/// Saves these (climb, name) lines on photo `id` with the unscoped desk.
async fn draw(c: &Crag, id: &str, lines: &[(&str, &str)]) {
    let desk = app(c.st.clone());
    let (_, a) = call(&desk, "GET", &format!("/api/photos/{id}/annotation"), None).await;
    let mut sc = a["sidecar"].clone();
    sc["lines"] = lines
        .iter()
        .enumerate()
        .map(|(i, (climb, name))| {
            let x = 0.2 + 0.1 * i as f64;
            serde_json::json!({"climb_uuid": climb, "climb_name": name,
                               "points": [[x, 0.9], [x, 0.2]]})
        })
        .collect();
    let uri = format!("/api/photos/{id}/annotation");
    let (s, out) = call(&desk, "PUT", &uri, Some(sc.to_string())).await;
    assert_eq!(s, StatusCode::OK, "{id}: {out}");
}

#[tokio::test]
async fn a_line_checked_at_the_crag_shows_until_it_changes_and_can_be_cleared() {
    let c = crag();
    draw(
        &c,
        "flat_1",
        &[
            (pk::BIG_FLAT_IRON, "Big Flat Iron"),
            (pk::THE_FLATIRON, "The Flatiron"),
        ],
    )
    .await;
    let east = as_crag_admin(&c, &[pk::PARK]).layer(Extension(Actor(person(&c, "crag@x"))));
    let uri = format!("/api/photos/flat_1/checks/{}", pk::BIG_FLAT_IRON);
    let today = &folder::now_rfc3339()[..10];
    let (s, out) = call(
        &east,
        "PUT",
        &uri,
        Some(format!(r#"{{"checked_on": "{today}"}}"#)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(
        out,
        serde_json::json!({"checked_on": today, "by": "crag@x", "current": true})
    );
    let check_of = |list: &serde_json::Value, climb: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|o| o["climb_uuid"] == climb)
            .unwrap()
            .get("check")
            .cloned()
    };
    let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
    assert_eq!(check_of(&list, pk::BIG_FLAT_IRON).unwrap()["current"], true);
    assert_eq!(
        check_of(&list, pk::THE_FLATIRON),
        None,
        "only the one checked"
    );

    // Checked again on another day: the newer check replaces it.
    let (s, _) = call(
        &east,
        "PUT",
        &uri,
        Some(r#"{"checked_on": "2026-11-30"}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
    assert_eq!(
        check_of(&list, pk::BIG_FLAT_IRON).unwrap()["checked_on"],
        "2026-11-30"
    );

    // Redrawn from memory: the check was of the old line.
    draw(
        &c,
        "flat_1",
        &[
            (pk::THE_FLATIRON, "The Flatiron"),
            (pk::BIG_FLAT_IRON, "Big Flat Iron"),
        ],
    )
    .await;
    let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
    let check = check_of(&list, pk::BIG_FLAT_IRON).unwrap();
    assert_eq!(check["current"], false);
    assert_eq!(check["checked_on"], "2026-11-30", "still says when");

    // Cleared (checked by mistake): gone, and clearing again finds nothing.
    let (s, _) = call(&east, "DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
    assert_eq!(check_of(&list, pk::BIG_FLAT_IRON), None);
    let (s, _) = call(&east, "DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_check_needs_a_real_day_a_saved_line_and_a_photo_in_your_crags() {
    let c = crag();
    draw(&c, "flat_1", &[(pk::BIG_FLAT_IRON, "Big Flat Iron")]).await;
    draw(&c, "west_1", &[(pk::WEST_CLIMB, "Other Side")]).await;
    let east = as_crag_admin(&c, &[pk::PARK]);
    let uri = format!("/api/photos/flat_1/checks/{}", pk::BIG_FLAT_IRON);
    let future = &folder::rfc3339(climbid_engine_store::clock::now_unix() + 3 * 86_400)[..10];
    for (what, body) in [
        ("not json", "today".to_string()),
        ("no day", "{}".to_string()),
        (
            "unknown field",
            r#"{"checked_on": "2026-12-01", "x": 1}"#.to_string(),
        ),
        ("not a date", r#"{"checked_on": "yesterday"}"#.to_string()),
        ("slashes", r#"{"checked_on": "2026/12/01"}"#.to_string()),
        (
            "time too",
            r#"{"checked_on": "2026-12-01T10:00:00Z"}"#.to_string(),
        ),
        ("month 13", r#"{"checked_on": "2026-13-01"}"#.to_string()),
        ("31 November", r#"{"checked_on": "2026-11-31"}"#.to_string()),
        (
            "29 Feb, no leap",
            r#"{"checked_on": "2026-02-29"}"#.to_string(),
        ),
        ("before 2020", r#"{"checked_on": "2019-12-31"}"#.to_string()),
        ("future", format!(r#"{{"checked_on": "{future}"}}"#)),
        ("a number", r#"{"checked_on": 20261201}"#.to_string()),
    ] {
        let (s, out) = call(&east, "PUT", &uri, Some(body)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{what}: {out}");
    }
    // No line for that climb on the photo, or no saved lines at all.
    let (s, out) = call(
        &east,
        "PUT",
        &format!("/api/photos/flat_1/checks/{}", pk::THE_FLATIRON),
        Some(r#"{"checked_on": "2026-12-01"}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{out}");
    let (s, _) = call(
        &east,
        "PUT",
        "/api/photos/ped_1/checks/local:anything",
        Some(r#"{"checked_on": "2026-12-01"}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Another crag's photo: refused, to check and to clear.
    let west = format!("/api/photos/west_1/checks/{}", pk::WEST_CLIMB);
    let (s, _) = call(
        &east,
        "PUT",
        &west,
        Some(r#"{"checked_on": "2026-12-01"}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&east, "DELETE", &west, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // A photo that isn't there.
    let (s, _) = call(
        &east,
        "PUT",
        "/api/photos/nope/checks/x",
        Some(r#"{"checked_on": "2026-12-01"}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Nothing was recorded by any of it.
    for id in ["flat_1", "ped_1", "west_1"] {
        assert!(c.st.store().checks_of_photo(id).unwrap().is_empty(), "{id}");
    }
    // Leap day and a 29 February that exists are fine; so is tomorrow (UTC+).
    let tomorrow = &folder::rfc3339(climbid_engine_store::clock::now_unix() + 86_400)[..10];
    for day in ["2024-02-29", "2020-01-01", tomorrow] {
        let (s, out) = call(
            &east,
            "PUT",
            &uri,
            Some(format!(r#"{{"checked_on": "{day}"}}"#)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{day}: {out}");
    }
}

#[tokio::test]
async fn a_crag_admin_finds_lines_and_their_origins_in_their_crags_only() {
    const SHARED: &str = "local:shared-crack";
    let c = crag();
    draw(&c, "flat_1", &[(pk::BIG_FLAT_IRON, "Big Flat Iron")]).await;
    draw(&c, "ped_1", &[(SHARED, "Shared Crack")]).await;
    draw(
        &c,
        "west_1",
        &[(pk::WEST_CLIMB, "Other Side"), (SHARED, "Shared Crack")],
    )
    .await;
    let east = as_crag_admin(&c, &[pk::PARK]);
    let everyone = app(c.st.clone());
    let found = |v: &serde_json::Value| -> Vec<(String, u64)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| {
                (
                    x["uuid"].as_str().unwrap().to_string(),
                    x["photos"].as_u64().unwrap(),
                )
            })
            .collect()
    };

    // Searching: West Bluff's climb isn't found, and a climb on both crags
    // counts only the East Bluff photo.
    let (s, all) = call(&east, "GET", "/api/lines?q=", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        found(&all),
        vec![(pk::BIG_FLAT_IRON.to_string(), 1), (SHARED.to_string(), 1)]
    );
    let (_, other) = call(&east, "GET", "/api/lines?q=other", None).await;
    assert_eq!(other, serde_json::json!([]));
    // A super admin finds everything.
    let (_, all) = call(&everyone, "GET", "/api/lines?q=", None).await;
    assert_eq!(
        found(&all),
        vec![
            (pk::BIG_FLAT_IRON.to_string(), 1),
            (pk::WEST_CLIMB.to_string(), 1),
            (SHARED.to_string(), 2)
        ]
    );

    // A climb's photos: only theirs, even asking for the other crag's climb.
    let photos = |v: &serde_json::Value| -> Vec<String> {
        v["photos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["photo_id"].as_str().unwrap().to_string())
            .collect()
    };
    let (s, shared) = call(&east, "GET", &format!("/api/lines/{SHARED}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(photos(&shared), ["ped_1"]);
    let (_, west) = call(
        &east,
        "GET",
        &format!("/api/lines/{}", pk::WEST_CLIMB),
        None,
    )
    .await;
    assert_eq!(photos(&west), Vec::<String>::new());
    let (_, shared) = call(&everyone, "GET", &format!("/api/lines/{SHARED}"), None).await;
    let mut both = photos(&shared);
    both.sort();
    assert_eq!(both, ["ped_1", "west_1"]);

    // A photo's origins: theirs yes, the other crag's and unplaced ones no.
    let (s, mine) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(mine[0]["climb_uuid"], pk::BIG_FLAT_IRON);
    for (id, why) in [
        ("west_1", "isn't one of your crags"),
        ("none_1", "has no area yet"),
    ] {
        let (s, out) = call(&east, "GET", &format!("/api/photos/{id}/origins"), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{id}: {out}");
        assert!(out["error"].as_str().unwrap().contains(why), "{out}");
    }
    let (s, _) = call(&everyone, "GET", "/api/photos/west_1/origins", None).await;
    assert_eq!(s, StatusCode::OK);
    // No crags at all: nothing found anywhere.
    let none = as_crag_admin(&c, &[]);
    let (_, all) = call(&none, "GET", "/api/lines?q=", None).await;
    assert_eq!(all, serde_json::json!([]));
    let (_, shared) = call(&none, "GET", &format!("/api/lines/{SHARED}"), None).await;
    assert_eq!(photos(&shared), Vec::<String>::new());
}

#[tokio::test]
async fn a_photos_wall_can_be_set_within_their_crags_and_is_kept() {
    let c = crag();
    let mine = as_crag_admin(&c, &[pk::FLATIRON, pk::PEDESTAL]);
    let area = |uuid: &str| Some(format!(r#"{{"area_uuid": "{uuid}"}}"#));
    // ped_1 gets a line first, so its sidecar has to follow the move.
    let (_, a) = call(&mine, "GET", "/api/photos/ped_1/annotation", None).await;
    let mut sc = a["sidecar"].clone();
    assert_eq!(sc["photo"]["area_uuid"], pk::PEDESTAL);
    sc["lines"] = serde_json::json!([{"climb_uuid": pk::PEDESTAL_CLIMB, "climb_name": "Pedestal Route",
                                      "points": [[0.2, 0.9], [0.3, 0.2]]}]);
    let (s, out) = call(
        &mine,
        "PUT",
        "/api/photos/ped_1/annotation",
        Some(sc.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");

    // Out of their crags, or not an area at all: refused, nothing changes.
    let (s, _) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::FAR_WALL)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::PARK)).await;
    assert_eq!(
        s,
        StatusCode::FORBIDDEN,
        "the crag above their walls isn't theirs"
    );
    let (s, _) = call(
        &mine,
        "PUT",
        "/api/photos/ped_1/area",
        area("00000000-0000-4000-8000-00000000dead"),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = call(
        &mine,
        "PUT",
        "/api/photos/ped_1/area",
        Some(r#"{"area_uuid": 7}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        climbid_engine_server::testing::db::db(&c.annotations)
            .areas()
            .unwrap()
            .is_empty()
    );

    // Between their walls: done, the sidecar follows, its old version is kept.
    let (s, out) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::FLATIRON)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["area"]["name"], "4. Flatiron");
    assert_eq!(out["area_from"], "desk");
    // With the places above it, so the photo list can move it to its new wall.
    assert_eq!(out["area_path"][0]["name"], "East Bluff");
    assert_eq!(out["area_path"][1]["name"], "4. Flatiron");
    let saved = |id: &str| {
        Sidecar::from_json(&climbid_engine_server::testing::db::text(
            &c.annotations,
            id,
        ))
        .unwrap()
    };
    assert_eq!(
        saved("ped_1").photo.area_uuid.as_deref(),
        Some(pk::FLATIRON)
    );
    assert_eq!(saved("ped_1").lines.len(), 1, "lines untouched");
    assert!(
        !climbid_engine_server::testing::db::history(&c.annotations, "ped_1").is_empty(),
        "ped_1 has no history"
    );
    // A later desk save can't put the old area back.
    let (s, _) = call(
        &mine,
        "PUT",
        "/api/photos/ped_1/annotation",
        Some(sc.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        saved("ped_1").photo.area_uuid.as_deref(),
        Some(pk::FLATIRON)
    );

    // It survives a restart.
    let again = State::load(&c.photos, &c.annotations, Some(&c.pack)).unwrap();
    let (_, list) = call(&app(Arc::new(again)), "GET", "/api/photos", None).await;
    assert_eq!(
        areas_by_id(&list)["ped_1"],
        (serde_json::json!(pk::FLATIRON), serde_json::json!("desk"))
    );

    // Clearing it goes back to the area worked out from its climbs.
    let (s, out) = call(
        &mine,
        "PUT",
        "/api/photos/ped_1/area",
        Some(r#"{"area_uuid": null}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["area"]["uuid"], pk::PEDESTAL);
    assert_eq!(out["area_from"], "climbs");
    assert_eq!(
        saved("ped_1").photo.area_uuid.as_deref(),
        Some(pk::PEDESTAL)
    );
    assert!(
        climbid_engine_server::testing::db::db(&c.annotations)
            .areas()
            .unwrap()
            .is_empty()
    );

    // A super admin (no scope) can give a photo with no area its wall.
    let (s, _) = call(
        &app(c.st.clone()),
        "PUT",
        "/api/photos/none_1/area",
        area(pk::WEST_BLUFF),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let _ = &c.dir;
}

#[tokio::test]
async fn without_a_pack_a_photos_wall_cant_be_set() {
    let f = fixture();
    let st = State::load(&f.dir.path().join("field"), &f.annotations, None).unwrap();
    let (s, out) = call(
        &app(Arc::new(st)),
        "PUT",
        "/api/photos/flat_1/area",
        Some(format!(r#"{{"area_uuid": "{}"}}"#, pk::FLATIRON)),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
}

#[tokio::test]
async fn a_photo_put_on_a_boulder_is_saved_as_one_and_its_starts_become_pins() {
    let saved = Arc::new(Mutex::new(Vec::<Sidecar>::new()));
    let s2 = saved.clone();
    let f = fixture_from(pk::write_with_boulder, move |s| {
        s.with_on_save(Arc::new(move |_, _, sc| s2.lock().unwrap().push(sc)))
    });
    // No lines yet: putting it on the boulder still saves it, as a boulder, so
    // the live index takes it as a reference straight away.
    let body = serde_json::json!({ "area_uuid": pk::EGG }).to_string();
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/area", Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    assert_eq!(a["saved"], true);
    assert_eq!(a["sidecar"]["photo"]["boulder"], true);
    assert_eq!(a["sidecar"]["photo"]["area_uuid"], pk::EGG);
    assert_eq!(a["sidecar"]["lines"], serde_json::json!([]));
    {
        let hooked = saved.lock().unwrap();
        assert_eq!(hooked.len(), 1);
        assert!(hooked[0].photo.boulder && hooked[0].lines.is_empty());
        assert!(climbid_engine_matcher::identify::Reference::counts(
            &hooked[0]
        ));
    }

    // A boulder problem's start tapped at the crag is its whole pin; a
    // route's is still a start only.
    let body = starts_body(&[
        (pk::EGG_SIT, "Egg Sit", [0.4, 0.8]),
        (pk::BIG_FLAT_IRON, "Big Flat Iron", [0.7, 0.9]),
    ]);
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let lines = &a["sidecar"]["lines"];
    assert_eq!(lines[0]["shape"], "pin");
    assert_eq!(lines[0]["points"], serde_json::json!([[0.4, 0.8]]));
    assert!(lines[1].get("shape").is_none(), "{lines}");

    // Off the boulder again: the next save says so.
    let body = serde_json::json!({ "area_uuid": pk::FLATIRON }).to_string();
    let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/area", Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    assert!(a["sidecar"]["photo"].get("boulder").is_none(), "{a}");
}

#[tokio::test]
async fn the_desk_saves_a_rough_pin_and_refuses_a_pin_with_three_points() {
    let f = fixture_from(pk::write_with_boulder, |s| s);
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let mut sidecar = a["sidecar"].clone();
    sidecar["lines"] = serde_json::json!([{
        "climb_uuid": pk::EGG_STAND, "climb_name": "Egg Stand", "shape": "pin",
        "approximate": true, "start": "sit", "points": [[0.5, 0.8]]
    }]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sidecar.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
    let l = &a["sidecar"]["lines"][0];
    assert_eq!(
        (
            l["shape"].as_str(),
            l["approximate"].as_bool(),
            l["start"].as_str()
        ),
        (Some("pin"), Some(true), Some("sit"))
    );
    // Its photo's area isn't a boulder (the Flatiron): it isn't saved as one.
    assert!(a["sidecar"]["photo"].get("boulder").is_none());
    // The desk list counts a pin as drawn, not as a start to draw.
    let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
    assert_eq!(
        (list[0]["lines"].as_u64(), list[0]["starts"].as_u64()),
        (Some(1), Some(0))
    );

    sidecar["lines"][0]["points"] = serde_json::json!([[0.5, 0.8], [0.5, 0.5], [0.5, 0.2]]);
    let (s, out) = call(
        &f.app,
        "PUT",
        "/api/photos/flat_1/annotation",
        Some(sidecar.to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    assert!(
        out["issues"].to_string().contains("a pin has its start"),
        "{out}"
    );
}
