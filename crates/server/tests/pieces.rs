//! Rock pieces end to end: the batch routes and the desk's rock mask.

use axum::Router;
use axum::extract::Extension;
use axum::http::{StatusCode, header};
use climbid_engine_server::desk::{Scope, State};
use climbid_engine_server::pieces::*;
use climbid_engine_server::serve::Server;
use http_body_util::BodyExt;
use std::sync::Arc;
use tower::ServiceExt;

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

/// Whether `p` is inside polygon `poly` (even-odd).
fn inside(poly: &[[f64; 2]], p: [f64; 2]) -> bool {
    let mut c = false;
    for k in 0..poly.len() {
        let (a, b) = (poly[k], poly[(k + 1) % poly.len()]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
        {
            c = !c;
        }
    }
    c
}

// ---- routes ----

use climbid_engine_server::auth::{Accounts, Crags};

use axum::body::Body;

use axum::http::Request;

use std::path::Path;

const BATCH_KEY: &str = "batch-key-for-tests";

const APP_KEY: &str = "identify-key";

struct Fx {
    _dir: tempfile::TempDir,
    server: Arc<Server>,
    app: Router,
    desk: Router,
}

/// A server with the desk over two photos (a, b) and one batch key.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    for id in ["a", "b"] {
        std::fs::write(
            photos.join(format!("{id}.jpg")),
            climbid_engine_topo::photo::testing::jpeg(40, 30, None),
        )
        .unwrap();
    }
    let accounts = Accounts::open(Path::new(":memory:"), &[], &[]).unwrap();
    let desk = State::load(&photos, &dir.path().join("annotations.db"), None).unwrap();
    let server = Server::new(
        climbid_engine_matcher::identify::Index { references: vec![] },
        &[APP_KEY.into()],
        None,
        150.0,
        1,
        None,
        Some((climbid_engine_server::auth::testing::verifier(), accounts)),
    )
    .unwrap()
    .with_web(climbid_engine_server::web::WebConfig::new(
        vec!["https://climbid.app".into()],
        climbid_engine_server::auth::testing::CLIENT_ID.into(),
    ))
    .unwrap()
    .with_desk(desk, dir.path().join("cache"))
    .unwrap()
    .with_batch_keys(&[BATCH_KEY.into(), "  ".into()]);
    let server = Arc::new(server);
    Fx {
        app: climbid_engine_server::serve::app(server.clone()),
        desk: climbid_engine_server::desk::app(server.desk().cloned().unwrap()),
        server,
        _dir: dir,
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
    body: Option<String>,
) -> (StatusCode, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        b = b.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    let res = app
        .clone()
        .oneshot(b.body(body.map(Body::from).unwrap_or_default()).unwrap())
        .await
        .unwrap();
    let s = res.status();
    (
        s,
        res.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
}

fn js(b: &[u8]) -> serde_json::Value {
    serde_json::from_slice(b).unwrap_or(serde_json::Value::Null)
}

fn body_for(model: &str) -> String {
    serde_json::json!({
        "model": model, "width": 1024, "height": 768,
        "pieces": [
            { "rings": [rect(0.0, 0.0, 1.0, 0.3)], "rock": false },
            { "rings": [rect(0.0, 0.3, 1.0, 1.0)], "rock": true }
        ]
    })
    .to_string()
}

#[tokio::test]
async fn batch_routes_need_the_batch_key_not_an_identify_key() {
    let f = fx();
    for key in [None, Some(APP_KEY), Some("nope"), Some("")] {
        for (m, uri, body) in [
            ("GET", "/v1/batch/pieces/todo?model=m", None),
            ("GET", "/v1/batch/photos/a/image", None),
            ("PUT", "/v1/batch/pieces/a", Some(body_for("m"))),
        ] {
            let (s, _) = call(&f.app, m, uri, key, body).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {uri} with {key:?}");
        }
    }
    assert!(
        f.server
            .desk()
            .unwrap()
            .store()
            .rock_pieces("a")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_batch_lists_photos_fetches_them_and_sends_pieces_once_per_model() {
    let f = fx();
    let (s, b) = call(
        &f.app,
        "GET",
        "/v1/batch/pieces/todo?model=m1",
        Some(BATCH_KEY),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let rows: Vec<TodoRow> = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(rows[0].image, "/v1/batch/photos/a/image");

    let (s, img) = call(&f.app, "GET", &rows[0].image, Some(BATCH_KEY), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(&img[..2], &[0xFF, 0xD8], "the stored JPEG");

    let (s, b) = call(
        &f.app,
        "PUT",
        "/v1/batch/pieces/a",
        Some(BATCH_KEY),
        Some(body_for("m1")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{}", js(&b));
    assert_eq!(js(&b)["saved"], 2);

    let (_, b) = call(
        &f.app,
        "GET",
        "/v1/batch/pieces/todo?model=m1",
        Some(BATCH_KEY),
        None,
    )
    .await;
    let rows: Vec<TodoRow> = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["b"],
        "a is done"
    );
    // A new model redoes every photo.
    let (_, b) = call(
        &f.app,
        "GET",
        "/v1/batch/pieces/todo?model=m2&limit=1",
        Some(BATCH_KEY),
        None,
    )
    .await;
    let rows: Vec<TodoRow> = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["a"],
        "limit 1"
    );
}

#[tokio::test]
async fn bad_pieces_and_unknown_photos_are_refused_and_nothing_is_stored() {
    let f = fx();
    let (s, b) = call(
        &f.app,
        "PUT",
        "/v1/batch/pieces/zzz",
        Some(BATCH_KEY),
        Some(body_for("m")),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{}", js(&b));
    let (s, _) = call(
        &f.app,
        "GET",
        "/v1/batch/photos/zzz/image",
        Some(BATCH_KEY),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(
        &f.app,
        "PUT",
        "/v1/batch/pieces/a",
        Some(BATCH_KEY),
        Some("{".into()),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let bad = body_for("m").replace("[1.0,0.3]", "[1.5,0.3]");
    assert!(bad.contains("1.5"));
    let (s, b) = call(
        &f.app,
        "PUT",
        "/v1/batch/pieces/a",
        Some(BATCH_KEY),
        Some(bad),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        js(&b)["error"].as_str().unwrap().contains("fractions"),
        "{}",
        js(&b)
    );
    assert!(
        f.server
            .desk()
            .unwrap()
            .store()
            .rock_pieces("a")
            .unwrap()
            .is_none()
    );
    let (s, _) = call(
        &f.app,
        "GET",
        "/v1/batch/pieces/todo",
        Some(BATCH_KEY),
        None,
    )
    .await;
    assert!(s.is_client_error(), "the model is required");
}

#[tokio::test]
async fn the_desk_reads_pieces_and_turns_flags_into_a_rock_mask() {
    let f = fx();
    let (s, _) = call(&f.desk, "GET", "/api/photos/a/pieces", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "none yet");
    call(
        &f.app,
        "PUT",
        "/v1/batch/pieces/a",
        Some(BATCH_KEY),
        Some(body_for("m1")),
    )
    .await;
    let (s, b) = call(&f.desk, "GET", "/api/photos/a/pieces", None, None).await;
    assert_eq!(s, StatusCode::OK);
    let out: PiecesOut = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        (out.model.as_str(), out.width, out.height),
        ("m1", 1024, 768)
    );
    assert_eq!(
        out.pieces.iter().map(|p| p.rock).collect::<Vec<_>>(),
        [false, true]
    );

    let (s, b) = call(
        &f.desk,
        "POST",
        "/api/photos/a/pieces/mask",
        None,
        Some(r#"{"rock": [false, true]}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{}", js(&b));
    let mask: Vec<[f64; 2]> = serde_json::from_value(js(&b)["rock_mask"].clone()).unwrap();
    assert!(inside(&mask, [0.5, 0.7]) && !inside(&mask, [0.5, 0.1]));
    assert!((js(&b)["kept"].as_f64().unwrap() - 1.0).abs() < 1e-9);

    // Flipping the sky piece to rock takes it in.
    let (_, b) = call(
        &f.desk,
        "POST",
        "/api/photos/a/pieces/mask",
        None,
        Some(r#"{"rock": [true, true]}"#.into()),
    )
    .await;
    let mask: Vec<[f64; 2]> = serde_json::from_value(js(&b)["rock_mask"].clone()).unwrap();
    assert!(inside(&mask, [0.5, 0.1]));

    for (bad, want) in [
        (r#"{"rock": [true]}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (
            r#"{"rock": [false, false]}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let (s, _) = call(
            &f.desk,
            "POST",
            "/api/photos/a/pieces/mask",
            None,
            Some(bad.into()),
        )
        .await;
        assert_eq!(s, want, "{bad}");
    }
    let (s, _) = call(
        &f.desk,
        "POST",
        "/api/photos/b/pieces/mask",
        None,
        Some(r#"{"rock": [true]}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "b has none");
}

#[tokio::test]
async fn the_desk_routes_keep_to_the_editors_crags() {
    let f = fx();
    call(
        &f.app,
        "PUT",
        "/v1/batch/pieces/a",
        Some(BATCH_KEY),
        Some(body_for("m1")),
    )
    .await;
    let app = climbid_engine_server::desk::app(f.server.desk().cloned().unwrap())
        .layer(Extension(Scope(Crags::Within(vec!["elsewhere".into()]))));
    let (s, _) = call(&app, "GET", "/api/photos/a/pieces", None, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(
        &app,
        "POST",
        "/api/photos/a/pieces/mask",
        None,
        Some(r#"{"rock": [false, true]}"#.into()),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_desk_routes_on_the_full_server_need_sign_in() {
    let f = fx();
    let (s, _) = call(
        &f.app,
        "GET",
        "/desk/api/photos/a/pieces",
        Some(BATCH_KEY),
        None,
    )
    .await;
    assert!(
        s == StatusCode::UNAUTHORIZED || s == StatusCode::FORBIDDEN,
        "{s}"
    );
}
