//! The browser's extraction module, as the web app serves it (issue 151): the
//! versioned URLs, pre-gzipped delivery and caching, and how `/web/me` and the
//! identify route depend on there being a module at all.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use climbid_engine_server::extract_module::{ExtractModule, JS_FILE, WASM_FILE};
use climbid_engine_server::serve::PhoneFeatures;
use climbid_engine_server::testing::http::{
    FRIEND, ORIGIN, Opts, PERRY, TEST_MODULE, build, get, identify_parts_req, json, send, signed_in,
};
use climbid_engine_server::testing::photos::{Part, features, fields, near};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn app(phone_features: PhoneFeatures, extract: Option<ExtractModule>) -> Router {
    build(Opts {
        references: true,
        phone_features,
        extract,
        ..Default::default()
    })
}

/// GETs `path` with `accept_encoding`, returning the raw (still encoded) body.
async fn fetch(
    app: &Router,
    path: &str,
    accept_encoding: Option<&str>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::get(path);
    if let Some(a) = accept_encoding {
        req = req.header(header::ACCEPT_ENCODING, a);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (s, h) = (res.status(), res.headers().clone());
    (
        s,
        h,
        res.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
}

const BROWSER: Option<&str> = Some("gzip, deflate, br, zstd");

#[tokio::test]
async fn serves_the_module_gzipped_and_cached_for_a_year() {
    let app = app(PhoneFeatures::Off, Some(TEST_MODULE));
    // No session: it's public code, and the service worker fetches it too.
    let (s, h, body) = fetch(&app, &TEST_MODULE.wasm_path(), BROWSER).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        body, TEST_MODULE.wasm_gz,
        "sent as built, not compressed again"
    );
    assert_eq!(h[header::CONTENT_TYPE], "application/wasm");
    assert_eq!(h[header::CONTENT_ENCODING], "gzip");
    assert_eq!(
        h[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(h[header::VARY], "accept-encoding");
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert!(body.starts_with(&[0x1f, 0x8b]), "a gzip stream");

    let (s, h, body) = fetch(&app, &TEST_MODULE.js_path(), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, TEST_MODULE.js);
    assert_eq!(h[header::CONTENT_TYPE], "text/javascript");
    assert!(h.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(
        h[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
}

#[tokio::test]
async fn refuses_a_client_that_cannot_take_gzip() {
    let app = app(PhoneFeatures::Off, Some(TEST_MODULE));
    for ae in [None, Some("identity"), Some("br"), Some("gzip;q=0")] {
        let (s, _, _) = fetch(&app, &TEST_MODULE.wasm_path(), ae).await;
        assert_eq!(s, StatusCode::NOT_ACCEPTABLE, "{ae:?}");
    }
}

#[tokio::test]
async fn other_versions_and_files_are_not_found() {
    let app = app(PhoneFeatures::Everyone, Some(TEST_MODULE));
    for path in [
        format!("/web/extract/ffffffffffffffff/{WASM_FILE}"),
        format!("/web/extract/ffffffffffffffff/{JS_FILE}"),
        format!("/web/extract/{}/other.wasm", TEST_MODULE.version),
        format!("/web/extract/{}/{WASM_FILE}.gz", TEST_MODULE.version),
        format!("/web/extract/{}", TEST_MODULE.version),
        "/web/extract/".to_string(),
    ] {
        let (s, _, _) = fetch(&app, &path, BROWSER).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn nothing_is_served_without_a_module_or_without_the_web_app() {
    let none = app(PhoneFeatures::Everyone, None);
    let (s, _, _) = fetch(&none, &TEST_MODULE.wasm_path(), BROWSER).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let off = build(Opts {
        web: false,
        extract: Some(TEST_MODULE),
        ..Default::default()
    });
    for p in [TEST_MODULE.wasm_path(), TEST_MODULE.js_path()] {
        let (s, _, _) = fetch(&off, &p, BROWSER).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{p}");
    }
}

#[tokio::test]
async fn me_names_the_module_to_whoever_extracts_on_the_phone() {
    let app = app(PhoneFeatures::SuperAdmins, Some(TEST_MODULE));
    let c = signed_in(&app, PERRY).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&c))).await;
    let m = json(&body);
    assert_eq!(m["phone_features"], true);
    assert_eq!(m["extract_js"], TEST_MODULE.js_path());
    assert_eq!(m["extract_wasm"], TEST_MODULE.wasm_path());
    // Not to anyone else.
    let c = signed_in(&app, FRIEND).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&c))).await;
    let m = json(&body);
    for k in ["phone_features", "extract_js", "extract_wasm"] {
        assert!(m.get(k).is_none(), "{k}: {m}");
    }
}

#[tokio::test]
async fn without_a_module_the_flag_turns_nothing_on() {
    // A build without the module (a local build) can't extract on the phone,
    // whatever the flag says: the page uploads photos and features are refused.
    let app = app(PhoneFeatures::Everyone, None);
    let c = signed_in(&app, PERRY).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&c))).await;
    let m = json(&body);
    assert!(m.get("phone_features").is_none(), "{m}");
    assert!(m.get("extract_js").is_none(), "{m}");
    let wire = features(7);
    let (s, _, body) = send(
        &app,
        identify_parts_req(
            Some(&c),
            Some(ORIGIN),
            &[Part::features(&wire)],
            &fields(&near()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn pages_may_compile_the_module() {
    let app = app(PhoneFeatures::Off, Some(TEST_MODULE));
    let (_, h, _) = send(&app, get("/identify", None)).await;
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    let script = csp
        .split(';')
        .map(str::trim)
        .find(|d| d.starts_with("script-src"))
        .unwrap();
    assert!(script.contains("'wasm-unsafe-eval'"), "{script}");
    // Compiling WebAssembly, not running strings as script.
    assert!(!script.contains("'unsafe-eval'"), "{script}");
    assert!(!script.contains("'unsafe-inline'"), "{script}");
}

#[test]
fn a_build_without_the_module_says_so() {
    // Tests are built without CLIMBID_EXTRACT_WASM.
    if std::env::var_os("CLIMBID_EXTRACT_WASM").is_none() {
        assert!(ExtractModule::built_in().is_none());
    }
}
