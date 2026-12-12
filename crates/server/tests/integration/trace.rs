//! Desk lines that follow cracks and edges, through the route.

use axum::Router;
use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, StatusCode};
use climbid_engine_server::desk::{Scope, State};
use climbid_engine_store::accounts::Crags;
use http_body_util::BodyExt;
use image::{GrayImage, Luma};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

/// Crack centre x (upright pixels) at upright height y.
fn crack_x(y: f64) -> f64 {
    150.0 + 30.0 * (y / 45.0).sin()
}

/// An upright 300 x 400 photo of plain rock with a wavy vertical crack, stored
/// sideways (orientation 6) the way the Pixel stores some photos.
fn sideways_crack_photo() -> Vec<u8> {
    let upright = GrayImage::from_fn(300, 400, |x, y| {
        let n = ((x * 7 + y * 13) % 11) as u8;
        if (f64::from(x) + 0.5 - crack_x(f64::from(y) + 0.5)).abs() <= 2.0 {
            Luma([30 + n])
        } else {
            Luma([125 + n])
        }
    });
    // Orientation 6 means "rotate 90 degrees clockwise to view", so store the
    // upright picture turned 90 degrees anticlockwise.
    let stored = image::imageops::rotate270(&upright);
    let mut plain = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 92)
        .encode_image(&image::DynamicImage::ImageLuma8(stored).to_rgb8())
        .unwrap();
    climbid_engine_topo::photo::testing::with_orientation(&plain, 6)
}

#[allow(dead_code)] // not every test uses every part
struct Fixture {
    _dir: tempfile::TempDir,
    state: Arc<State>,
    photo: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("field");
    std::fs::create_dir_all(photos.join("files/photos")).unwrap();
    let photo = photos.join("files/photos/crack_1.jpg");
    std::fs::write(&photo, sideways_crack_photo()).unwrap();
    std::fs::write(
        photos.join("files/photos/blank_1.jpg"),
        climbid_engine_topo::photo::testing::jpeg(60, 40, None),
    )
    .unwrap();
    std::fs::write(
        photos.join("inventory.json"),
        r#"{"photos": [
            {"localPath": "files/photos/crack_1.jpg", "capturedAt": "2026-12-02T16:19:23Z", "targets": []},
            {"localPath": "files/photos/blank_1.jpg", "capturedAt": "2026-12-02T16:20:23Z", "targets": []}]}"#,
    )
    .unwrap();
    let state = Arc::new(State::load(&photos, &dir.path().join("annotations.db"), None).unwrap());
    Fixture {
        _dir: dir,
        state,
        photo,
    }
}

async fn post(app: Router, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

fn body(from: [f64; 2], to: [f64; 2]) -> String {
    serde_json::json!({ "from": from, "to": to }).to_string()
}

fn points(v: &serde_json::Value) -> Vec<[f64; 2]> {
    serde_json::from_value(v["points"].clone()).unwrap()
}

#[tokio::test]
async fn a_segment_follows_the_crack_in_upright_fractions_of_a_sideways_photo() {
    let f = fixture();
    let from = [crack_x(15.0) / 300.0, 15.0 / 400.0];
    let to = [crack_x(385.0) / 300.0, 385.0 / 400.0];
    let (s, out) = post(
        climbid_engine_server::desk::app(f.state.clone()),
        "/api/photos/crack_1/trace",
        &body(from, to),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["followed"], true, "{out}");
    let pts = points(&out);
    assert_eq!(pts[0], from);
    assert_eq!(*pts.last().unwrap(), to);
    assert!(pts.len() > 4, "{pts:?}");
    for p in &pts {
        let (x, y) = (p[0] * 300.0, p[1] * 400.0);
        assert!(
            (x - crack_x(y)).abs() < 5.0,
            "{x:.0},{y:.0} is off the crack"
        );
    }
}

#[tokio::test]
async fn a_segment_on_plain_rock_stays_straight() {
    let f = fixture();
    let (s, out) = post(
        climbid_engine_server::desk::app(f.state.clone()),
        "/api/photos/blank_1/trace",
        &body([0.1, 0.2], [0.8, 0.9]),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(out["followed"], false);
    assert_eq!(points(&out), vec![[0.1, 0.2], [0.8, 0.9]]);
}

#[tokio::test]
async fn bad_points_are_refused() {
    let f = fixture();
    for bad in [
        r#"{"from": [0.1, 0.2], "to": [1.2, 0.5]}"#,
        r#"{"from": [-0.1, 0.2], "to": [0.2, 0.5]}"#,
        r#"{"from": [0.1, 0.2], "to": [0.5, 1e999]}"#,
    ] {
        let (s, _) = post(
            climbid_engine_server::desk::app(f.state.clone()),
            "/api/photos/crack_1/trace",
            bad,
        )
        .await;
        assert!(
            s == StatusCode::UNPROCESSABLE_ENTITY || s == StatusCode::BAD_REQUEST,
            "{bad}: {s}"
        );
    }
    for bad in [
        r#"{"from": [0.1], "to": [0.2, 0.5]}"#,
        r#"{"to": [0.2, 0.5]}"#,
        "nope",
    ] {
        let (s, _) = post(
            climbid_engine_server::desk::app(f.state.clone()),
            "/api/photos/crack_1/trace",
            bad,
        )
        .await;
        assert!(s.is_client_error(), "{bad}: {s}");
    }
}

#[tokio::test]
async fn an_unknown_photo_is_not_found() {
    let f = fixture();
    let (s, _) = post(
        climbid_engine_server::desk::app(f.state.clone()),
        "/api/photos/nope/trace",
        &body([0.1, 0.1], [0.2, 0.2]),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_photo_outside_the_editors_crags_is_refused() {
    let f = fixture();
    let app = climbid_engine_server::desk::app(f.state.clone()).layer(Extension(Scope(
        Crags::Within(vec!["some-other-crag".into()]),
    )));
    let (s, _) = post(
        app,
        "/api/photos/crack_1/trace",
        &body([0.1, 0.1], [0.2, 0.2]),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}
