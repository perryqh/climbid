//! Identify from features the phone extracted itself (issue 151), end to end:
//! the API route, its refusals and limits, the web page's flag, and keeping
//! the photo afterwards when only features were sent.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::serve::{Server, app};
use climbid_engine_server::testing::http::{
    FRIEND, ORIGIN, Opts, PERRY, build, get, identify_parts_req, json, send, signed_in,
};
use climbid_engine_server::testing::photos::{
    AT, Part, assert_fits, features, fields, form_with, jpeg, near, reference, sha256_hex,
};
use http_body_util::BodyExt;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

const KEY: &str = "test-key";
const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";
/// Where the first feature starts in `XFD1` bytes, after the 16-byte header.
const FIRST: usize = 16;

/// The API server over "wall" (seed 7, in an area) and "other" (seed 99).
fn server(keep_dir: Option<PathBuf>, rate_per_hour: Option<u32>) -> Router {
    let index = Index {
        references: vec![
            reference("wall", 7, Some(AREA)),
            reference("other", 99, None),
        ],
    };
    app(Arc::new(
        Server::new(
            index,
            &[KEY.into()],
            keep_dir,
            150.0,
            2,
            rate_per_hour,
            None,
        )
        .unwrap(),
    ))
}

async fn post(
    app: &Router,
    parts: &[Part<'_>],
    fs: &[(&str, &str)],
) -> (StatusCode, HeaderMap, serde_json::Value) {
    let (ct, body) = form_with(parts, fs);
    let req = Request::post("/v1/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"));
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&bytes)));
    (status, headers, v)
}

// ---- The API ----

#[tokio::test]
async fn features_find_the_same_wall_and_lines_as_the_photo() {
    let app = server(None, None);
    let near = near();
    let (s, _, by_photo) = post(&app, &[Part::photo(&jpeg(7))], &fields(&near)).await;
    assert_eq!(s, StatusCode::OK, "{by_photo}");
    let wire = features(7);
    let (s, _, v) = post(&app, &[Part::features(&wire)], &fields(&near)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "match");
    assert_eq!(v["area_uuid"], AREA);
    // The working size, which for this small photo is the photo's own.
    assert_eq!(v["image"], serde_json::json!({"width": 480, "height": 640}));
    assert_eq!(v["photo_kept"], false);
    // Same climbs, tiers and lines as uploading the photo itself.
    assert_eq!(v["climbs"], by_photo["climbs"]);
}

#[tokio::test]
async fn features_of_other_rock_are_no_match_and_far_away_no_coverage() {
    let app = server(None, None);
    let wire = features(1234);
    let (_, _, v) = post(&app, &[Part::features(&wire)], &fields(&near())).await;
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "no_match");
    assert_eq!(v["climbs"], serde_json::json!([]));
    let (_, _, v) = post(
        &app,
        &[Part::features(&wire)],
        &[("lat", "43.5"), ("lng", "-89.7")],
    )
    .await;
    assert_eq!(v["status"], "no_coverage");
}

#[tokio::test]
async fn features_without_a_location_compare_with_every_reference() {
    // A photo would fall back to its EXIF location; features have none.
    let app = server(None, None);
    let (_, _, v) = post(&app, &[Part::features(&features(7))], &[]).await;
    assert_eq!(v["status"], "match", "{v}");
}

#[tokio::test]
async fn no_features_at_all_is_a_valid_answer_asking_for_more_rock() {
    let app = server(None, None);
    let empty = b"XFD1\xe0\x01\x80\x02\xe0\x01\x80\x02\0\0\0\0";
    let (s, _, v) = post(&app, &[Part::features(empty)], &fields(&near())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "no_match");
    assert_eq!(v["retake"], "more_rock");
}

// ---- Look closer: crops ----

#[tokio::test]
async fn a_crop_that_matches_answers_with_lines_on_the_whole_photo() {
    let app = server(None, None);
    let near = near();
    let (_, _, whole) = post(&app, &[Part::features(&features(7))], &fields(&near)).await;
    // The wall fills the middle quarter of a photo twice the size.
    let wire = features(7);
    let other = features(1234);
    let mut fs = fields(&near);
    fs.push(("crop_rect", "0,0,0.5,0.5"));
    fs.push(("crop_rect", "0.25,0.25,0.5,0.5"));
    let (s, _, v) = post(&app, &[Part::crop(&other), Part::crop(&wire)], &fs).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "match");
    assert_eq!(v["area_uuid"], AREA);
    assert_eq!(
        v["image"],
        serde_json::json!({"width": 960, "height": 1280})
    );
    let (a, b) = (
        whole["climbs"].as_array().unwrap(),
        v["climbs"].as_array().unwrap(),
    );
    assert_eq!(a.len(), b.len());
    for (a, b) in a.iter().zip(b) {
        assert_eq!(a["climb_uuid"], b["climb_uuid"]);
        let (pa, pb) = (
            a["line"]["points"].as_array().unwrap(),
            b["line"]["points"].as_array().unwrap(),
        );
        assert_eq!(pa.len(), pb.len());
        for (p, q) in pa.iter().zip(pb) {
            for k in 0..2 {
                let want = 0.25 + 0.5 * p[k].as_f64().unwrap();
                assert!((q[k].as_f64().unwrap() - want).abs() < 1e-3, "{p} -> {q}");
            }
        }
    }
}

#[tokio::test]
async fn crops_of_other_rock_are_no_match_never_not_sure() {
    let app = server(None, None);
    let wire = features(1234);
    let near = near();
    let mut fs = fields(&near);
    fs.push(("crop_rect", "0,0,0.55,0.55"));
    let (s, _, v) = post(&app, &[Part::crop(&wire)], &fs).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_fits("IdentifyResponse", &v);
    assert_eq!(v["status"], "no_match");
    assert_eq!(v["suggestions"], serde_json::json!([]));
}

/// Parts, text fields, and what the refusal says.
type Case<'a> = (Vec<Part<'a>>, Vec<(&'a str, &'a str)>, &'a str);

#[tokio::test]
async fn refuses_crops_sent_wrong() {
    let app = server(None, None);
    let wire = features(7);
    let near = near();
    let with = |rects: &[&'static str]| {
        let mut fs = fields(&near);
        for r in rects {
            fs.push(("crop_rect", r));
        }
        fs
    };
    let cases: Vec<Case> = vec![
        (
            vec![Part::crop(&wire)],
            with(&[]),
            "one crop_rect for each crop",
        ),
        (
            vec![],
            with(&["0,0,0.5,0.5"]),
            "one crop_rect for each crop",
        ),
        (
            vec![Part::crop(&wire), Part::features(&wire)],
            with(&["0,0,0.5,0.5"]),
            "on their own",
        ),
        (
            vec![Part::crop(&wire)],
            with(&["0.6,0,0.5,0.5"]),
            "crop_rect must be",
        ),
        (
            vec![Part::crop(&wire)],
            with(&["0,0,0.5"]),
            "crop_rect must be",
        ),
        (
            vec![Part::crop(&wire)],
            with(&["a,0,0.5,0.5"]),
            "crop_rect must be",
        ),
        (
            vec![Part::crop(&b"nope"[..])],
            with(&["0,0,0.5,0.5"]),
            "malformed",
        ),
        (
            (0..5).map(|_| Part::crop(&wire)).collect(),
            with(&["0,0,0.5,0.5"; 4]),
            "at most 4 crops",
        ),
        (
            vec![Part::crop(&wire)],
            with(&["0,0,0.5,0.5"; 5]),
            "at most 4 crops",
        ),
    ];
    for (parts, fs, why) in cases {
        let (s, _, v) = post(&app, &parts, &fs).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{why}: {v}");
        let msg = v["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains(why), "{why}: {v}");
    }
}

/// `good` with `edit` applied.
fn edited(good: &[u8], edit: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
    let mut b = good.to_vec();
    edit(&mut b);
    b
}

#[tokio::test]
async fn refuses_malformed_features() {
    let app = server(None, None);
    // The best 1,000 of the photo's features: room to be one byte over.
    let n = 1000;
    let mut good = features(7);
    assert!(u32::from_le_bytes(good[12..16].try_into().unwrap()) as usize > n);
    good[12..16].copy_from_slice(&(n as u32).to_le_bytes());
    good.truncate(FIRST + n * climbid_engine_extract::wire::FEATURE_BYTES);
    let (s, _, v) = post(&app, &[Part::features(&good)], &fields(&near())).await;
    assert_eq!(
        s,
        StatusCode::OK,
        "the trimmed features are well formed: {v}"
    );
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "bad magic",
            edited(&good, |b| b[..4].copy_from_slice(b"XFD2")),
            "not XFeat",
        ),
        ("a JPEG", jpeg(7), "not XFeat"),
        ("empty", vec![], "not XFeat"),
        (
            "one byte short",
            good[..good.len() - 1].to_vec(),
            "expected",
        ),
        ("one byte over", edited(&good, |b| b.push(0)), "expected"),
        (
            "count says fewer",
            edited(&good, |b| {
                b[12..16].copy_from_slice(&(n as u32 - 1).to_le_bytes());
            }),
            "expected",
        ),
        (
            "too many features",
            edited(&good, |b| b[12..16].copy_from_slice(&5000u32.to_le_bytes())),
            "over 4096",
        ),
        (
            "zero width",
            edited(&good, |b| b[4..6].copy_from_slice(&0u16.to_le_bytes())),
            "width 0",
        ),
        (
            "over the working size",
            edited(&good, |b| b[6..8].copy_from_slice(&1601u16.to_le_bytes())),
            "height 1601",
        ),
        (
            "keypoint outside the photo",
            edited(&good, |b| {
                b[FIRST..FIRST + 2].copy_from_slice(&u16::MAX.to_le_bytes());
            }),
            "outside",
        ),
        (
            "score not a number",
            edited(&good, |b| {
                b[FIRST + 4..FIRST + 8].copy_from_slice(&f32::NAN.to_le_bytes());
            }),
            "score",
        ),
        (
            "negative scale",
            edited(&good, |b| {
                b[FIRST + 8..FIRST + 12].copy_from_slice(&(-1.0f32).to_le_bytes());
            }),
            "scale",
        ),
        (
            "infinite scale",
            edited(&good, |b| {
                b[FIRST + 8..FIRST + 12].copy_from_slice(&f32::INFINITY.to_le_bytes());
            }),
            "scale",
        ),
    ];
    for (what, bytes, says) in cases {
        let (s, _, v) = post(&app, &[Part::features(&bytes)], &fields(&near())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {v}");
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "bad_request", "{what}");
        let m = v["error"]["message"].as_str().unwrap();
        assert!(
            m.contains("features are malformed") && m.contains(says),
            "{what}: {m}"
        );
    }
}

#[tokio::test]
async fn refuses_features_longer_than_the_most_there_can_be() {
    let app = server(None, None);
    let mut big = features(7);
    big.resize(climbid_engine_extract::wire::MAX_LEN + 1, 0);
    let (s, _, v) = post(&app, &[Part::features(&big)], &[]).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "{v}");
    assert_fits("Error", &v);
    assert_eq!(v["error"]["code"], "too_large");
    assert!(v["error"]["message"].as_str().unwrap().contains("4096"));
}

#[tokio::test]
async fn refuses_a_photo_and_features_together_or_neither() {
    let app = server(None, None);
    let (jpg, wire) = (jpeg(7), features(7));
    let (s, _, v) = post(
        &app,
        &[Part::photo(&jpg), Part::features(&wire)],
        &fields(&near()),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"]["message"].as_str().unwrap().contains("not both"));
    let (s, _, v) = post(&app, &[], &fields(&near())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
}

#[tokio::test]
async fn refuses_a_malformed_photo_fingerprint() {
    let app = server(None, None);
    let wire = features(7);
    for bad in ["abc", &"g".repeat(64), &"a".repeat(66), &"é".repeat(32)] {
        let (s, _, v) = post(&app, &[Part::features(&wire)], &[("photo_sha256", bad)]).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("photo_sha256")
        );
    }
    let ok = sha256_hex(b"x").to_uppercase();
    let (s, _, v) = post(&app, &[Part::features(&wire)], &[("photo_sha256", &ok)]).await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn features_keep_nothing_even_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(Some(dir.path().into()), None);
    let mut f = near();
    f.push(("keep_photo", "true".into()));
    let (s, _, v) = post(&app, &[Part::features(&features(7))], &fields(&f)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "match");
    assert_eq!(v["photo_kept"], false);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn features_draw_on_the_same_allowance_as_photos() {
    // A burst of 10, then 1 an hour: features and photos share it.
    let app = server(None, Some(1));
    let wire = features(1234);
    let jpg = jpeg(1234);
    for i in 0..10 {
        let part = if i % 2 == 0 {
            Part::features(&wire)
        } else {
            Part::photo(&jpg)
        };
        let (s, _, v) = post(&app, &[part], &fields(&near())).await;
        assert_eq!(s, StatusCode::OK, "{i}: {v}");
    }
    let (s, h, v) = post(&app, &[Part::features(&wire)], &fields(&near())).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert!(h.contains_key(header::RETRY_AFTER));
}

// ---- The web page ----

fn web(keep_dir: Option<PathBuf>) -> Router {
    build(Opts {
        references: true,
        keep_dir,
        ..Default::default()
    })
}

async fn web_identify(
    app: &Router,
    cookie: &str,
    parts: &[Part<'_>],
    fs: &[(&str, &str)],
) -> (StatusCode, serde_json::Value) {
    let (s, _, body) = send(
        app,
        identify_parts_req(Some(cookie), Some(ORIGIN), parts, fs),
    )
    .await;
    (s, json(&body))
}

async fn me(app: &Router, cookie: &str) -> serde_json::Value {
    let (s, _, body) = send(app, get("/web/me", Some(cookie))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
}

#[tokio::test]
async fn the_web_page_takes_features_from_everyone() {
    // No flag and no role check (issue 161): a super admin and a regular
    // climber both extract on the phone, and the photo still works for both.
    let wire = features(7);
    let near = near();
    let app = web(None);
    for who in [PERRY, FRIEND] {
        let c = signed_in(&app, who).await;
        // The page learns whether to extract from /web/me.
        let m = me(&app, &c).await;
        assert_eq!(m["phone_features"], true, "{who}: {m}");
        let (s, v) = web_identify(&app, &c, &[Part::features(&wire)], &fields(&near)).await;
        assert_eq!(s, StatusCode::OK, "{who}: {v}");
        assert_eq!(v["status"], "match");
        // The photo always works: it's the fallback.
        let (s, v) = web_identify(&app, &c, &[Part::photo(&jpeg(7))], &fields(&near)).await;
        assert_eq!(s, StatusCode::OK, "{who} photo: {v}");
        assert_eq!(v["status"], "match");
    }
}

// ---- Keeping the photo after a miss ----

fn keep_req(cookie: &str, photo: &[u8], rid: &str) -> Request<Body> {
    let lat = AT[0].to_string();
    let lng = AT[1].to_string();
    let (ct, body) = form_with(
        &[Part::photo(photo)],
        &[("request_id", rid), ("lat", &lat), ("lng", &lng)],
    );
    Request::post("/web/identify/keep")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn a_miss_from_features_can_keep_the_photo_they_came_from() {
    let dir = tempfile::tempdir().unwrap();
    let app = web(Some(dir.path().into()));
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99); // not the wall
    let sha = sha256_hex(&photo);
    let (s, v) = web_identify(
        &app,
        &c,
        &[Part::features(&features(99))],
        &[("photo_sha256", &sha)],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_ne!(v["status"], "match", "{v}");
    assert_eq!(v["keep_later_days"], 90);
    let rid = v["request_id"].as_str().unwrap();
    // Nothing kept until asked.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // Another photo than the one fingerprinted is refused...
    let (s, _, body) = send(&app, keep_req(&c, &jpeg(98), rid)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    // ...and the one the features came from is kept.
    let (s, _, body) = send(&app, keep_req(&c, &photo, rid)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["kept"], true);
    assert_eq!(
        std::fs::read(dir.path().join(format!("{rid}.jpg"))).unwrap(),
        photo
    );
}

#[tokio::test]
async fn a_miss_from_features_without_a_fingerprint_offers_no_keep() {
    let dir = tempfile::tempdir().unwrap();
    let app = web(Some(dir.path().into()));
    let c = signed_in(&app, FRIEND).await;
    let (s, v) = web_identify(&app, &c, &[Part::features(&features(99))], &[]).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_ne!(v["status"], "match");
    assert!(v.get("keep_later_days").is_none(), "{v}");
    let rid = v["request_id"].as_str().unwrap();
    let (s, _, _) = send(&app, keep_req(&c, &jpeg(99), rid)).await;
    assert_eq!(s, StatusCode::GONE);
}
