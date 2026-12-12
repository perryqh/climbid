//! The identify API end to end: keys, uploads, limits, slots, kept photos and the contract.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::{HeaderMap, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::serve::*;
use climbid_engine_server::testing::photos::{assert_fits, fields, form, jpeg, near, reference};
use http_body_util::BodyExt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

const KEY: &str = "test-key";

/// The API server over two references, "wall" (in an area) and "other".
fn server(keep_dir: Option<PathBuf>) -> Arc<Server> {
    let index = Index {
        references: vec![
            reference("wall", 7, Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10")),
            reference("other", 99, None),
        ],
    };
    Arc::new(Server::new(index, &[KEY.into()], keep_dir, 150.0, 2, None, None).unwrap())
}

async fn post(
    app: &Router,
    key: Option<&str>,
    photo: Option<&[u8]>,
    fields: &[(&str, &str)],
) -> (StatusCode, HeaderMap, serde_json::Value) {
    let (ct, body) = form(photo, fields);
    let mut req = Request::post("/v1/identify").header(header::CONTENT_TYPE, ct);
    if let Some(k) = key {
        req = req.header(header::AUTHORIZATION, format!("Bearer {k}"));
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&bytes)));
    (status, headers, json)
}

#[tokio::test]
async fn health_needs_no_key() {
    let app = app(server(None));
    let res = app
        .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        v,
        serde_json::json!({ "status": "ok", "commit": climbid_engine_server::short_commit() })
    );
    // Local and test builds aren't stamped.
    assert_eq!(v["commit"], "dev");
    let text = include_str!("../../../../contracts/identify-v1.yaml");
    let mut doc: serde_json::Value = serde_norway::from_str(text).unwrap();
    doc["$ref"] = "#/paths/~1v1~1health/get/responses/200/content/application~1json/schema".into();
    let check = jsonschema::draft202012::new(&doc).unwrap();
    assert!(
        check.is_valid(&v),
        "/v1/health doesn't fit the contract: {v}"
    );
}

#[tokio::test]
async fn identifies_the_wall_and_returns_its_lines() {
    let app = app(server(None));
    let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "match");
    assert_eq!(v["area_uuid"], "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10");
    assert_eq!(v["image"], serde_json::json!({"width": 480, "height": 640}));
    assert_eq!(v["photo_kept"], false);
    let climbs = v["climbs"].as_array().unwrap();
    let names: Vec<&str> = climbs.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Left Crack", "Right Face"], "left to right");
    for c in climbs {
        assert_eq!(c["tier"], "solid", "{c}");
        let pts = c["line"]["points"].as_array().unwrap();
        assert_eq!(c["line"]["dashed"].as_array().unwrap().len(), pts.len() - 1);
    }
    // The same photo as the reference: the line comes back where it was drawn.
    let start = &climbs[0]["line"]["points"][0];
    assert!((start[0].as_f64().unwrap() - 0.3).abs() < 0.02, "{start}");
    assert!((start[1].as_f64().unwrap() - 0.9).abs() < 0.02, "{start}");
    // The hidden part of the right-hand line is dashed; its start isn't.
    let dashed = climbs[1]["line"]["dashed"].as_array().unwrap();
    assert_eq!(dashed[0], false);
    assert_eq!(dashed[dashed.len() - 1], true);
}

#[tokio::test]
async fn other_rock_nearby_is_no_match_and_far_away_is_no_coverage() {
    let app = app(server(None));
    let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(1234)), &fields(&near())).await;
    assert_eq!(status, StatusCode::OK);
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "no_match");
    assert_eq!(v["area_uuid"], serde_json::Value::Null);
    assert_eq!(v["climbs"], serde_json::json!([]));
    assert_eq!(v["suggestions"], serde_json::json!([]));

    let far = [("lat", "43.5"), ("lng", "-89.7")];
    let (_, _, v) = post(&app, Some(KEY), Some(&jpeg(1234)), &far).await;
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "no_coverage");

    // A bad fix kilometres off still finds the wall: far references are tried
    // when nothing near matches.
    let (_, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &far).await;
    assert_eq!(v["status"], "match");
}

#[tokio::test]
async fn without_lat_lng_compares_with_every_reference() {
    let app = app(server(None));
    let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["status"], "match");
}

#[tokio::test]
async fn refuses_missing_or_wrong_keys() {
    let app = app(server(None));
    for key in [None, Some("nope"), Some("")] {
        let (status, _, v) = post(&app, key, Some(&jpeg(7)), &fields(&near())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "unauthorized");
    }
}

#[tokio::test]
async fn refuses_malformed_requests() {
    type Case<'a> = (Option<&'a [u8]>, Vec<(&'a str, &'a str)>);
    let app = app(server(None));
    let jpg = jpeg(7);
    let cases: Vec<Case> = vec![
        (None, vec![("lat", "43.4"), ("lng", "-89.7")]),
        (Some(b"\x89PNG not a jpeg"), vec![]),
        (Some(b"\xFF\xD8\xFF truncated"), vec![]),
        (Some(&jpg), vec![("lat", "43.4")]),
        (Some(&jpg), vec![("lat", "91"), ("lng", "0")]),
        (Some(&jpg), vec![("lat", "north"), ("lng", "0")]),
        (Some(&jpg), vec![("heading_deg", "360")]),
    ];
    for (photo, f) in cases {
        let (status, _, v) = post(&app, Some(KEY), photo, &f).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{f:?}: {v}");
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "bad_request");
    }
    // Not multipart at all.
    let res = app
        .clone()
        .oneshot(
            Request::post("/v1/identify")
                .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_photos_over_the_limit() {
    let app = app(server(None));
    let mut big = jpeg(7);
    big.resize(MAX_PHOTO_BYTES + 1024, 0);
    let (status, _, v) = post(&app, Some(KEY), Some(&big), &[]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{v}");
    assert_fits("Error", &v);
    assert_eq!(v["error"]["code"], "too_large");
}

#[tokio::test]
async fn refuses_photos_claiming_too_many_pixels() {
    let app = app(server(None));
    let big = climbid_engine_topo::photo::testing::claim_size(&jpeg(7), 20_000, 30_000);
    assert!(big.len() < MAX_PHOTO_BYTES);
    let (status, _, v) = post(&app, Some(KEY), Some(&big), &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    assert_fits("Error", &v);
    assert_eq!(v["error"]["code"], "bad_request");
    let m = v["error"]["message"].as_str().unwrap();
    assert!(
        m.contains("20000 x 30000") && m.contains("megapixel"),
        "{m}"
    );
}

/// A POST to identify without a key, from `ip` through the local proxy,
/// optionally via a Cloudflare edge naming `visitor`.
async fn anon_post(app: &Router, ip: &str, visitor: Option<&str>, len: Option<u64>) -> StatusCode {
    let mut req = Request::post("/v1/identify").header("x-forwarded-for", ip);
    if let Some(v) = visitor {
        req = req.header("cf-connecting-ip", v);
    }
    if let Some(l) = len {
        req = req.header(header::CONTENT_LENGTH, l);
    }
    let mut req = req.body(Body::empty()).unwrap();
    let proxy: SocketAddr = "127.0.0.1:40000".parse().unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(proxy));
    app.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn writes_without_sign_in_are_limited_per_address() {
    let app = app(server(None));
    for i in 0..ANON_WRITE_BURST {
        let s = anon_post(&app, "198.51.100.7", None, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    assert_eq!(
        anon_post(&app, "198.51.100.7", None, None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Another address has its own allowance.
    assert_eq!(
        anon_post(&app, "203.0.113.20", None, None).await,
        StatusCode::UNAUTHORIZED
    );
    // Through Cloudflare each visitor has their own, not the edge's.
    for i in 0..ANON_WRITE_BURST {
        let s = anon_post(&app, "172.70.1.2", Some("192.0.2.1"), None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    assert_eq!(
        anon_post(&app, "172.70.1.2", Some("192.0.2.1"), None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        anon_post(&app, "172.70.1.2", Some("192.0.2.2"), None).await,
        StatusCode::UNAUTHORIZED
    );
    // A forged Cloudflare header straight to the server buys nothing.
    assert_eq!(
        anon_post(&app, "198.51.100.7", Some("192.0.2.3"), None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn a_big_body_without_sign_in_is_refused_before_it_is_read() {
    let app = app(server(None));
    let s = anon_post(&app, "198.51.100.7", None, Some(ANON_MAX_BODY_BYTES + 1)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Chunked, with no length up front, too.
    let mut req = Request::post("/v1/identify")
        .header(header::TRANSFER_ENCODING, "chunked")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
    ));
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn signed_in_callers_and_reads_skip_the_address_limit() {
    let app = app(server(None));
    for i in 0..ANON_WRITE_BURST + 5 {
        let (ct, body) = form(Some(&jpeg(7)), &fields(&near()));
        let mut req = Request::post("/v1/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
            .header("x-forwarded-for", "198.51.100.7")
            .body(Body::from(body))
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
        ));
        let s = app.clone().oneshot(req).await.unwrap().status();
        assert_ne!(s, StatusCode::SERVICE_UNAVAILABLE, "request {i}");
    }
    for _ in 0..ANON_WRITE_BURST + 5 {
        let mut req = Request::get("/v1/health")
            .header("x-forwarded-for", "198.51.100.7")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
        ));
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn photos_are_kept_only_on_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(server(Some(dir.path().into())));
    let jpg = jpeg(7);

    for keep in [None, Some("false"), Some("yes"), Some("TRUE")] {
        let mut f = near();
        if let Some(k) = keep {
            f.push(("keep_photo", k.into()));
        }
        let (_, _, v) = post(&app, Some(KEY), Some(&jpg), &fields(&f)).await;
        assert_eq!(v["photo_kept"], false, "{keep:?}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let mut f = near();
    f.push(("keep_photo", "true".into()));
    let (_, _, v) = post(&app, Some(KEY), Some(&jpg), &fields(&f)).await;
    assert_eq!(v["photo_kept"], true);
    let rid = v["request_id"].as_str().unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(format!("{rid}.jpg"))).unwrap(),
        jpg
    );
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(format!("{rid}.json"))).unwrap())
            .unwrap();
    assert_eq!(record["consent"], "keep_photo=true");
    assert_eq!(record["status"], "match");
}

#[tokio::test]
async fn opted_in_photos_are_not_kept_when_the_disk_is_nearly_full() {
    let dir = tempfile::tempdir().unwrap();
    let st = Arc::try_unwrap(server(Some(dir.path().into())))
        .ok()
        .unwrap()
        .with_storage(
            climbid_engine_store::storage::Storage::new(2 << 30).with_probe(|_| Ok(1 << 30)),
            climbid_engine_store::storage::Retention::default(),
        );
    let app = app(Arc::new(st));
    let mut f = near();
    f.push(("keep_photo", "true".into()));
    let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&f)).await;
    // Identify still answers; only the photo isn't kept.
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["status"], "match");
    assert_eq!(v["photo_kept"], false);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn opt_in_without_a_keep_dir_keeps_nothing() {
    let app = app(server(None));
    let mut f = near();
    f.push(("keep_photo", "true".into()));
    let (_, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&f)).await;
    assert_eq!(v["photo_kept"], false);
}

#[tokio::test]
async fn over_the_rate_is_busy_with_the_wait() {
    let index = Index { references: vec![] };
    let st = Arc::new(Server::new(index, &[KEY.into()], None, 150.0, 1, Some(1), None).unwrap());
    let app = app(st);
    let mut last = None;
    for _ in 0..11 {
        last = Some(post(&app, Some(KEY), Some(&jpeg(7)), &[]).await);
    }
    let (status, headers, v) = last.unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_fits("Error", &v);
    assert_eq!(v["error"]["code"], "busy");
    assert!(
        headers[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse::<u32>()
            .unwrap()
            > 3000
    );
}
