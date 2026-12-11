//! Offline identify (issue 167), end to end: who may list and download crags,
//! what a bundle holds and leaves out, its version and `ETag`, the download
//! allowance, and that the phone answers from a bundle exactly as the server
//! answers from its own index.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::offline::{FORMAT, Offline, decode};
use climbid_engine_server::serve::{PhoneFeatures, Server};
use climbid_engine_server::testing::health::*;
use climbid_engine_server::testing::http::*;
use climbid_engine_server::testing::photos::*;
use climbid_engine_topo::pack::testing::*;
use http_body_util::BodyExt;
use std::sync::Arc;
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    app: Router,
}

/// Desk photos "flat" (a reference on the Flatiron, at East Bluff, one of its
/// lines on The Flatiron) and "west" (a reference on West Bluff), with the test
/// pack. `who` may download crags; everyone extracts on the phone.
fn fixture(who: PhoneFeatures) -> Fixture {
    fixture_with(who, PhoneFeatures::Everyone)
}

/// As [`fixture`], with `phone` deciding who may upload features.
fn fixture_with(who: PhoneFeatures, phone: PhoneFeatures) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    for (id, seed) in [("flat", 7), ("west", 99)] {
        std::fs::write(photos.join(format!("{id}.jpg")), jpeg(seed)).unwrap();
    }
    let annotations = dir.path().join("annotations.db");
    let store = climbid_engine_topo::store::Store::open(&annotations).unwrap();
    store.set_area("flat", Some(FLATIRON)).unwrap();
    store.set_area("west", Some(WEST_BLUFF)).unwrap();
    drop(store);
    let pack_db = dir.path().join("pack.db");
    climbid_engine_topo::pack::testing::write(&pack_db);
    let desk =
        climbid_engine_server::desk::State::load(&photos, &annotations, Some(&pack_db)).unwrap();
    let cache = dir.path().join("cache");
    let mut flat = reference("flat", 7, Some(FLATIRON));
    flat.sidecar.lines[0].climb_uuid = THE_FLATIRON.to_string();
    flat.sidecar.lines[0].note = "loose block at the top".to_string();
    let index = Index {
        references: vec![flat, reference("west", 99, Some(WEST_BLUFF))],
    };
    let st = web_server(index, &[], Some((desk, &cache)), false);
    let st: Server = Arc::into_inner(st).expect("only reference");
    let st = st
        .with_offline_identify(who)
        .with_phone_features(phone)
        .with_extract_module(Some(TEST_MODULE));
    Fixture {
        app: climbid_engine_server::serve::app(Arc::new(st)),
        _dir: dir,
    }
}

/// A GET whose body may be binary.
async fn fetch(
    app: &Router,
    path: &str,
    cookie: Option<&str>,
    etag: Option<&str>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut b = Request::get(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(e) = etag {
        b = b.header(header::IF_NONE_MATCH, e);
    }
    let res = app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (s, h) = (res.status(), res.headers().clone());
    (
        s,
        h,
        res.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
}

async fn crags(app: &Router, cookie: &str) -> serde_json::Value {
    let (s, h, b) = fetch(app, "/web/offline/crags", Some(cookie), None).await;
    let body = String::from_utf8(b).unwrap();
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
    json(&body)
}

async fn me(app: &Router, cookie: &str) -> serde_json::Value {
    let (s, _, body) = send(app, get("/web/me", Some(cookie))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
}

#[tokio::test]
async fn the_flag_decides_who_may_download() {
    for (flag, perry, friend) in [
        (PhoneFeatures::Off, false, false),
        (PhoneFeatures::SuperAdmins, true, false),
        (PhoneFeatures::Everyone, true, true),
    ] {
        let f = fixture(flag);
        for (who, allowed) in [(PERRY, perry), (FRIEND, friend)] {
            let c = signed_in(&f.app, who).await;
            assert_eq!(
                me(&f.app, &c).await.get("offline_identify").is_some(),
                allowed,
                "{flag:?} {who}"
            );
            let want = if allowed {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            let (s, _, _) = fetch(&f.app, "/web/offline/crags", Some(&c), None).await;
            assert_eq!(s, want, "{flag:?} {who} list");
            let (s, _, _) = fetch(
                &f.app,
                &format!("/web/offline/crags/{PARK}"),
                Some(&c),
                None,
            )
            .await;
            assert_eq!(s, want, "{flag:?} {who} download");
        }
    }
}

#[tokio::test]
async fn offline_alone_still_gets_the_module_but_uploads_no_features() {
    let f = fixture_with(PhoneFeatures::Everyone, PhoneFeatures::Off);
    let c = signed_in(&f.app, FRIEND).await;
    let m = me(&f.app, &c).await;
    assert_eq!(m["offline_identify"], true, "{m}");
    assert!(m.get("phone_features").is_none(), "{m}");
    // The page reads features with the module to identify offline...
    assert!(
        m["extract_js"]
            .as_str()
            .unwrap()
            .starts_with("/web/extract/"),
        "{m}"
    );
    assert!(m["extract_wasm"].as_str().is_some(), "{m}");
    // ...but the server still takes only photos from this account.
    let (ct, body) = form_with(&[Part::features(&features(7))], &fields(&near()));
    let req = Request::post("/web/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, &c)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(body))
        .unwrap();
    let (s, _, body) = send(&f.app, req).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    // With neither flag, no module.
    let f = fixture_with(PhoneFeatures::Off, PhoneFeatures::Off);
    let c = signed_in(&f.app, FRIEND).await;
    let m = me(&f.app, &c).await;
    assert!(
        m.get("extract_js").is_none() && m.get("offline_identify").is_none(),
        "{m}"
    );
}

#[tokio::test]
async fn signed_out_gets_nothing() {
    let f = fixture(PhoneFeatures::Everyone);
    for path in [
        "/web/offline/crags".to_string(),
        format!("/web/offline/crags/{PARK}"),
    ] {
        let (s, _, b) = fetch(&f.app, &path, None, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{path}");
        assert!(!String::from_utf8_lossy(&b).contains("Flatiron"));
    }
}

#[tokio::test]
async fn crags_are_listed_with_their_version_count_and_size() {
    let f = fixture(PhoneFeatures::Everyone);
    let c = signed_in(&f.app, FRIEND).await;
    let v = crags(&f.app, &c).await;
    let list = v["crags"].as_array().unwrap();
    let names: Vec<&str> = list.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["East Bluff", "West Bluff"]);
    let east = &list[0];
    assert_eq!(east["crag_uuid"], PARK);
    assert_eq!(east["references"], 1);
    let version = east["version"].as_str().unwrap();
    assert_eq!(version.len(), 16);
    assert!(version.chars().all(|c| c.is_ascii_hexdigit()));
    // Placed among its walls, so the page can say how far it is.
    assert!(
        (east["lat"].as_f64().unwrap() - 43.414).abs() < 0.01,
        "{east}"
    );
    let (s, h, b) = fetch(
        &f.app,
        &format!("/web/offline/crags/{PARK}"),
        Some(&c),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(east["bytes"], b.len());
    assert_eq!(h[header::ETAG], format!("\"{version}\""));
    assert_eq!(h[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
    // Listing again gives the same version: nothing changed.
    assert_eq!(crags(&f.app, &c).await["crags"][0]["version"], version);
}

#[tokio::test]
async fn a_bundle_holds_what_identify_reads_and_nothing_private() {
    let f = fixture(PhoneFeatures::Everyone);
    let c = signed_in(&f.app, FRIEND).await;
    let (s, _, b) = fetch(
        &f.app,
        &format!("/web/offline/crags/{PARK}"),
        Some(&c),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let bundle = decode(&b).unwrap();
    let h = &bundle.header;
    assert_eq!(h.format, FORMAT);
    assert_eq!(
        (h.crag_uuid.as_str(), h.crag_name.as_str()),
        (PARK, "East Bluff")
    );
    assert!((h.radius_m - 150.0).abs() < f64::EPSILON);
    assert_eq!(h.references.len(), 1);
    let r = &h.references[0];
    // An opaque id: photo names stay on the server.
    assert_eq!(r.id, format!("{PARK}/0000"));
    assert_eq!(r.area_uuid.as_deref(), Some(FLATIRON));
    assert_eq!(r.gps, Some(AT));
    assert_eq!(r.lines.len(), 2);
    assert_eq!(h.areas[FLATIRON], "4. Flatiron");
    assert_eq!(h.climbs[THE_FLATIRON].grade.as_deref(), Some("5.6"));
    assert!(h.climbs[THE_FLATIRON].mountain_project_url.is_none());
    let text = String::from_utf8_lossy(&b);
    for absent in [
        "\"flat\"",
        "west",
        "loose block",
        "West Bluff",
        "updated_at",
    ] {
        assert!(!text.contains(absent), "{absent} is in the bundle");
    }
    // The features are the server's own, exactly.
    let mine = Extracted::from_bytes(&jpeg(7)).unwrap();
    assert_eq!(
        bundle.references[0].features.to_exact_bytes(),
        mine.to_exact_bytes()
    );
}

#[tokio::test]
async fn a_phone_that_has_the_version_gets_not_modified_for_free() {
    let f = fixture(PhoneFeatures::Everyone);
    let c = signed_in(&f.app, FRIEND).await;
    let path = format!("/web/offline/crags/{PARK}");
    let (_, h, _) = fetch(&f.app, &path, Some(&c), None).await;
    let etag = h[header::ETAG].to_str().unwrap().to_string();
    for _ in 0..climbid_engine_server::offline::BURST + 5 {
        let (s, h, b) = fetch(&f.app, &path, Some(&c), Some(&etag)).await;
        assert_eq!(s, StatusCode::NOT_MODIFIED);
        assert_eq!(b, b"");
        assert_eq!(h[header::ETAG], etag.as_str());
    }
    // Still a full allowance left, less the one download.
    let (s, _, _) = fetch(&f.app, &path, Some(&c), Some("\"0000000000000000\"")).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn downloads_past_the_allowance_are_refused_with_a_wait() {
    let f = fixture(PhoneFeatures::Everyone);
    let (friend, perry) = (
        signed_in(&f.app, FRIEND).await,
        signed_in(&f.app, PERRY).await,
    );
    let path = format!("/web/offline/crags/{PARK}");
    for i in 0..climbid_engine_server::offline::BURST {
        let (s, _, _) = fetch(&f.app, &path, Some(&friend), None).await;
        assert_eq!(s, StatusCode::OK, "download {i}");
    }
    let (s, h, _) = fetch(&f.app, &path, Some(&friend), None).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert!(h.contains_key(header::RETRY_AFTER));
    // Each account has its own allowance.
    let (s, _, _) = fetch(&f.app, &path, Some(&perry), None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn an_unknown_crag_is_not_found() {
    let f = fixture(PhoneFeatures::Everyone);
    let c = signed_in(&f.app, FRIEND).await;
    // A wall, not a crag; a crag with no reference photos; nonsense.
    for uuid in [FLATIRON, "00000000-0000-4000-8000-00000000dead", "nope"] {
        let (s, _, _) = fetch(
            &f.app,
            &format!("/web/offline/crags/{uuid}"),
            Some(&c),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uuid}");
    }
}

/// The server's answer to features, through the web page's identify.
async fn server_answer(
    app: &Router,
    cookie: &str,
    wire: &[u8],
    at: &[(&str, &str)],
) -> serde_json::Value {
    let (ct, body) = form_with(&[Part::features(wire)], at);
    let req = Request::post("/web/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(body))
        .unwrap();
    let (s, _, body) = send(app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
}

#[tokio::test]
async fn the_phone_answers_from_a_bundle_exactly_as_the_server_does() {
    let f = fixture(PhoneFeatures::Everyone);
    let c = signed_in(&f.app, FRIEND).await;
    let mut off = Offline::default();
    for crag in [PARK, WEST_BLUFF] {
        let (_, _, b) = fetch(
            &f.app,
            &format!("/web/offline/crags/{crag}"),
            Some(&c),
            None,
        )
        .await;
        off.add(decode(&b).unwrap());
    }
    let near = near();
    let far = [("lat", "44.5"), ("lng", "-88.0"), ("accuracy_m", "120")];
    // The Flatiron's photo, West Bluff's, and rock nobody has photographed;
    // nearby, kilometres off, and with no fix at all.
    for seed in [7, 99, 5] {
        let wire = features(seed);
        let query = Extracted::from_wire(climbid_engine_extract::wire::decode(&wire).unwrap());
        for at in [fields(&near), far.to_vec(), vec![]] {
            let server = server_answer(&f.app, &c, &wire, &at).await;
            let get = |k: &str| {
                at.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.parse::<f64>().unwrap())
            };
            let gps = get("lat").zip(get("lng")).map(|(a, b)| [a, b]);
            let phone = serde_json::to_value(off.identify(&query, gps, get("accuracy_m"))).unwrap();
            assert_fits("IdentifyResponse", &phone);
            for k in [
                "status",
                "image",
                "area_uuid",
                "area_name",
                "climbs",
                "suggestions",
                "retake",
                "new_view",
                "photo_kept",
            ] {
                assert_eq!(phone.get(k), server.get(k), "seed {seed} at {at:?}: {k}");
            }
            assert_eq!(phone["on_phone"], true);
            if seed == 7 && !at.is_empty() {
                assert_eq!(phone["status"], "match", "{phone}");
                assert_eq!(phone["climbs"][0]["grade"], "5.6", "{phone}");
            }
        }
    }
}
