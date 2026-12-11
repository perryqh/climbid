//! Fixtures shared by the unit tests of this module's files.

use super::{Scope, State, app};
use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::pack::testing as pk;
use http_body_util::BodyExt;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

pub(super) struct Fixture {
    pub(super) _dir: tempfile::TempDir,
    pub(super) app: Router,
    pub(super) state: Arc<State>,
    pub(super) annotations: PathBuf,
}

/// A field dump with one sideways photo (orientation 6) tagged with two Flatiron climbs.
pub(super) fn fixture() -> Fixture {
    fixture_with(|s| s)
}

pub(super) fn fixture_with(setup: impl FnOnce(State) -> State) -> Fixture {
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
    pk::write(&pack);
    let annotations = dir.path().join("annotations.db");
    let state = Arc::new(setup(
        State::load(&photos, &annotations, Some(&pack)).unwrap(),
    ));
    Fixture {
        app: app(state.clone()),
        state,
        annotations,
        _dir: dir,
    }
}

pub(super) async fn call(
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

pub(super) async fn save_one_line(f: &Fixture, name: &str) -> (StatusCode, serde_json::Value) {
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

pub(super) fn history(f: &Fixture) -> Vec<String> {
    crate::testing::db::history(&f.annotations, "flat_1")
}

pub(super) fn line(climb: &str, name: &str, x: f64) -> climbid_engine_topo::format::Line {
    serde_json::from_value(serde_json::json!({
        "climb_uuid": climb, "climb_name": name, "points": [[x, 0.9], [x, 0.3]]
    }))
    .unwrap()
}

// ---- Photo areas and crag admins' crags ----

/// Five photos over the test pack: tagged with a wall, tagged with a climb
/// (East Bluff's Pedestal), tagged with a West Bluff climb, untagged but taken
/// at the Pedestal (its sidecar has the GPS), and one with nothing at all.
#[allow(dead_code)] // the unit tests here use only some of it
pub(super) struct Crag {
    pub(super) dir: tempfile::TempDir,
    pub(super) photos: PathBuf,
    pub(super) annotations: PathBuf,
    pub(super) pack: PathBuf,
    pub(super) st: Arc<State>,
}

/// The desk as a crag admin with these crags sees it.
pub(super) fn as_crag_admin(c: &Crag, crags: &[&str]) -> Router {
    app(c.st.clone()).layer(Extension(Scope(Crags::Within(
        crags.iter().map(std::string::ToString::to_string).collect(),
    ))))
}

pub(super) fn crag() -> Crag {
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
    crate::testing::db::db(&annotations)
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

/// Saves these (climb, name) lines on photo `id` with the unscoped desk.
pub(super) async fn draw(c: &Crag, id: &str, lines: &[(&str, &str)]) {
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

/// One of the people the tests act as, as a request's [`Actor`] names them.
pub(super) fn person(c: &Crag, email: &str) -> climbid_engine_topo::db::Person {
    climbid_engine_topo::db::person(&c.st.store().raw(), email).unwrap()
}
