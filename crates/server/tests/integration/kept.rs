//! Keeping a photo Identify couldn't place, end to end, and the /kept page.

use axum::body::Body;
use axum::http::header;
use axum::http::{Request, StatusCode};
use climbid_engine_server::testing::http::{
    CRAG, EVIL, FRIEND, ORIGIN, Opts, PERRY, build, get, json, send, signed_in,
};
use climbid_engine_server::testing::photos::{AT, form, jpeg};
use std::sync::Arc;

// ---- Routes ----

fn post(
    path: &str,
    cookie: &str,
    origin: &str,
    photo: &[u8],
    fs: &[(&str, &str)],
) -> Request<Body> {
    let (ct, body) = form(Some(photo), fs);
    Request::post(path)
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, origin)
        .body(Body::from(body))
        .unwrap()
}

fn app(keep: Option<&std::path::Path>) -> axum::Router {
    build(Opts {
        references: true,
        keep_dir: keep.map(std::path::Path::to_path_buf),
        ..Default::default()
    })
}

/// Identifies `photo` on the web page as `cookie`; returns the answer.
async fn identify(app: &axum::Router, cookie: &str, photo: &[u8]) -> serde_json::Value {
    let (s, _, body) = send(app, post("/web/identify", cookie, ORIGIN, photo, &[])).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
}

fn files(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map_or_default(|d| {
        d.flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    });
    v.sort();
    v
}

#[tokio::test]
async fn a_no_match_answer_offers_to_keep_and_nothing_is_kept_until_asked() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Some(dir.path()));
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99); // not the reference wall
    let r = identify(&app, &c, &photo).await;
    assert_ne!(r["status"], "match", "{r}");
    assert_eq!(r["photo_kept"], false);
    assert_eq!(r["keep_later_days"], 90);
    // The answer alone keeps nothing.
    assert!(files(dir.path()).is_empty(), "{:?}", files(dir.path()));

    let rid = r["request_id"].as_str().unwrap();
    let lat = AT[0].to_string();
    let lng = AT[1].to_string();
    let fs = [
        ("request_id", rid),
        ("lat", lat.as_str()),
        ("lng", lng.as_str()),
        ("accuracy_m", "12"),
    ];
    let (s, _, body) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, &fs)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({ "kept": true, "keep_days": 90 })
    );
    assert_eq!(
        files(dir.path()),
        vec![format!("{rid}.jpg"), format!("{rid}.json")]
    );
    assert_eq!(
        std::fs::read(dir.path().join(format!("{rid}.jpg"))).unwrap(),
        photo
    );
    let rec = json(&std::fs::read_to_string(dir.path().join(format!("{rid}.json"))).unwrap());
    assert_eq!(rec["consent"], "keep_after_answer");
    assert_eq!(rec["status"], r["status"]);
    assert_eq!(rec["gps"], serde_json::json!(AT));
    assert_eq!(rec["accuracy_m"], 12.0);

    // Once only.
    let (s, _, body) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, &fs)).await;
    assert_eq!(s, StatusCode::GONE, "{body}");
}

#[tokio::test]
async fn a_match_offers_nothing_and_cant_be_kept_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Some(dir.path()));
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(7); // the reference wall
    let r = identify(&app, &c, &photo).await;
    assert_eq!(r["status"], "match", "{r}");
    assert!(r.get("keep_later_days").is_none(), "{r}");
    let rid = r["request_id"].as_str().unwrap();
    let (s, _, _) = send(
        &app,
        post(
            "/web/identify/keep",
            &c,
            ORIGIN,
            &photo,
            &[("request_id", rid)],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::GONE);
    let left = files(dir.path());
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn without_a_keep_dir_nothing_is_offered_or_kept() {
    let app = app(None);
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &c, &photo).await;
    assert_ne!(r["status"], "match");
    assert!(r.get("keep_later_days").is_none(), "{r}");
    let rid = r["request_id"].as_str().unwrap();
    let (s, _, _) = send(
        &app,
        post(
            "/web/identify/keep",
            &c,
            ORIGIN,
            &photo,
            &[("request_id", rid)],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_api_never_offers_to_keep_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Some(dir.path()));
    let (ct, body) = form(Some(&jpeg(99)), &[]);
    let req = Request::post("/v1/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::AUTHORIZATION, "Bearer app-key")
        .body(Body::from(body))
        .unwrap();
    let (s, _, body) = send(&app, req).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let r = json(&body);
    assert_ne!(r["status"], "match");
    assert!(r.get("keep_later_days").is_none(), "{r}");
}

#[tokio::test]
async fn keeping_is_refused_to_others_other_photos_other_sites_and_the_signed_out() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Some(dir.path()));
    let c = signed_in(&app, FRIEND).await;
    let other = signed_in(&app, CRAG).await;
    let photo = jpeg(99);
    let r = identify(&app, &c, &photo).await;
    let rid = r["request_id"].as_str().unwrap();
    let fs = [("request_id", rid)];
    let keep =
        |cookie: &str, origin: &str, p: &[u8]| post("/web/identify/keep", cookie, origin, p, &fs);

    // Another account can't keep someone else's photo.
    let (s, _, _) = send(&app, keep(&other, ORIGIN, &photo)).await;
    assert_eq!(s, StatusCode::GONE);
    // Not the photo that was identified.
    let (s, _, _) = send(&app, keep(&c, ORIGIN, &jpeg(98))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Another site riding the cookie.
    let (s, _, _) = send(&app, keep(&c, EVIL, &photo)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Signed out.
    let (s, _, _) = send(&app, keep("climbid_session=nope", ORIGIN, &photo)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A request id that isn't one, or none.
    for fs in [&[("request_id", "../../x")][..], &[]] {
        let (s, _, _) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, fs)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
    let left = files(dir.path());
    assert!(left.is_empty(), "{left:?}");
    // After all that, the owner still can.
    let (s, _, body) = send(&app, keep(&c, ORIGIN, &photo)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn keeping_draws_on_the_identify_allowance() {
    let dir = tempfile::tempdir().unwrap();
    let app = build(Opts {
        references: true,
        keep_dir: Some(dir.path().to_path_buf()),
        rate_per_hour: Some(1),
        ..Default::default()
    });
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &c, &photo).await; // 1 of the burst of 10
    let rid = r["request_id"].as_str().unwrap();
    let fs = [("request_id", rid)];
    // A loop of wrong photos uses up the rest...
    for i in 0..9 {
        let (s, _, _) = send(&app, post("/web/identify/keep", &c, ORIGIN, &jpeg(98), &fs)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "attempt {i}");
    }
    // ...and then even the right one waits.
    let (s, h, body) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, &fs)).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(h.contains_key(header::RETRY_AFTER));
    let left = files(dir.path());
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn an_account_with_nothing_to_keep_spends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = build(Opts {
        references: true,
        keep_dir: Some(dir.path().to_path_buf()),
        rate_per_hour: Some(1),
        ..Default::default()
    });
    let c = signed_in(&app, FRIEND).await;
    let fs = [("request_id", "0123456789abcdef")];
    // Turned away before the upload is read or the allowance touched.
    for _ in 0..15 {
        let (s, _, _) = send(&app, post("/web/identify/keep", &c, ORIGIN, &jpeg(99), &fs)).await;
        assert_eq!(s, StatusCode::GONE);
    }
    identify(&app, &c, &jpeg(99)).await;
}

#[tokio::test]
async fn a_nearly_full_disk_keeps_nothing_and_the_answer_can_be_kept_later() {
    let dir = tempfile::tempdir().unwrap();
    let full = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = full.clone();
    let storage = climbid_engine_store::storage::Storage::new(1 << 30).with_probe(move |_| {
        Ok(if f2.load(std::sync::atomic::Ordering::SeqCst) {
            0
        } else {
            u64::MAX
        })
    });
    let app = build(Opts {
        references: true,
        keep_dir: Some(dir.path().to_path_buf()),
        storage: Some(storage),
        ..Default::default()
    });
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &c, &photo).await;
    let rid = r["request_id"].as_str().unwrap();
    full.store(true, std::sync::atomic::Ordering::SeqCst);
    let (s, _, _) = send(
        &app,
        post(
            "/web/identify/keep",
            &c,
            ORIGIN,
            &photo,
            &[("request_id", rid)],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE);
    let left = files(dir.path());
    assert!(left.is_empty(), "{left:?}");
    full.store(false, std::sync::atomic::Ordering::SeqCst);
    let (s, _, _) = send(
        &app,
        post(
            "/web/identify/keep",
            &c,
            ORIGIN,
            &photo,
            &[("request_id", rid)],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn super_admins_list_see_and_delete_kept_photos_and_no_one_else_can() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Some(dir.path()));
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &c, &photo).await;
    let rid = r["request_id"].as_str().unwrap().to_string();
    let (s, _, _) = send(
        &app,
        post(
            "/web/identify/keep",
            &c,
            ORIGIN,
            &photo,
            &[("request_id", &rid)],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // A stray file in the folder isn't listed.
    std::fs::write(dir.path().join("notes.json"), "{}").unwrap();

    let perry = signed_in(&app, PERRY).await;
    let crag = signed_in(&app, CRAG).await;
    let photo_path = format!("/web/kept/{rid}/photo");
    for (who, ok) in [(&perry, true), (&crag, false), (&c, false)] {
        let want = if ok {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        let (s, _, body) = send(&app, get("/web/kept", Some(who))).await;
        assert_eq!(s, want, "{body}");
        let (s, h, _) = send(&app, get(&photo_path, Some(who))).await;
        assert_eq!(s, want);
        if ok {
            let list = json(&body);
            assert_eq!(list["keep_days"], 90);
            assert_eq!(list["more"], false);
            let photos = list["photos"].as_array().unwrap();
            assert_eq!(photos.len(), 1, "{list}");
            assert_eq!(photos[0]["id"], rid.as_str());
            assert_eq!(photos[0]["consent"], "keep_after_answer");
            assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");
            assert_eq!(h[header::CACHE_CONTROL], "private, no-store");
        }
    }
    let (s, _, _) = send(&app, get("/web/kept", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    for bad in [
        "/web/kept/..%2F..%2Fx/photo",
        "/web/kept/0123456789abcdef/photo",
    ] {
        let (s, _, _) = send(&app, get(bad, Some(&perry))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }

    let del = |cookie: &str, origin: &str| {
        Request::delete(format!("/web/kept/{rid}"))
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap()
    };
    let (s, _, _) = send(&app, del(&crag, ORIGIN)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&app, del(&perry, EVIL)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(dir.path().join(format!("{rid}.jpg")).exists());
    let (s, _, _) = send(&app, del(&perry, ORIGIN)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(files(dir.path()), vec!["notes.json".to_string()]);
    let (s, _, _) = send(&app, del(&perry, ORIGIN)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_kept_page_and_its_script_are_served() {
    let app = app(None);
    let (s, _, html) = send(&app, get("/kept", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("/web/kept.js"));
    let (s, h, js) = send(&app, get("/web/kept.js", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::CONTENT_TYPE], "text/javascript");
    // What the page does with them: kept_page.cjs.
    assert_eq!(js, include_str!("../../web/app/kept.js"));
}
