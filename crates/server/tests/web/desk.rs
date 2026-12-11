//! Desk

use super::*;

/// On a one-thread runtime, as the one-CPU Droplet used to run: a desk save
/// stuck behind another sidecar change must not hold up other requests.
#[tokio::test(flavor = "current_thread")]
async fn a_desk_save_waiting_for_a_lock_does_not_hold_up_other_requests() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let body = sidecar_with_line(&d, &perry, "Left Crack").await;
    let desk = d.server.desk().cloned().unwrap();
    // Another change (say a redraw from another photo) holds the edits lock.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _edit = desk.lock_edits();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    locked_rx.recv().unwrap();
    let app = d.app.clone();
    let req = desk_put(Some(&perry), Some(ORIGIN), body);
    let save = tokio::spawn(async move { send(&app, req).await });
    tokio::task::yield_now().await;
    let me = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        send(&d.app, get("/web/me", Some(&perry))),
    )
    .await
    .expect("a waiting save held up another request");
    assert_eq!(me.0, StatusCode::OK);
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    let (s, _, b) = save.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{b}");
}

#[tokio::test]
async fn every_response_says_nosniff_and_same_origin_referrers() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let mut reqs = vec![
        ("health", get("/v1/health", None)),
        ("unknown page", get("/no-such-page", None)),
        ("signed-out me", get("/web/me", None)),
        ("page", get("/app", None)),
        ("desk list", get("/desk/api/photos", Some(&perry))),
        (
            "desk photo",
            get("/desk/api/photos/wall/image", Some(&perry)),
        ),
    ];
    reqs.push((
        "API without a key",
        Request::post("/v1/identify").body(Body::empty()).unwrap(),
    ));
    for (what, req) in reqs {
        let (_, h, _) = send(&d.app, req).await;
        assert_eq!(h["x-content-type-options"], "nosniff", "{what}");
        assert_eq!(h[header::REFERRER_POLICY], "same-origin", "{what}");
        assert_eq!(
            h.get_all("x-content-type-options").iter().count(),
            1,
            "{what}: set once"
        );
    }
}

#[tokio::test]
async fn no_desk_routes_without_the_desk() {
    let d = desk_server(false);
    let c = signed_in(&d.app, PERRY).await;
    for path in ["/desk", "/desk/", "/desk/api/photos"] {
        let (s, _, _) = send(&d.app, get(path, Some(&c))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn desk_is_for_editors_only() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let crag = signed_in(&d.app, CRAG).await;
    let friend = signed_in(&d.app, FRIEND).await;
    let reads = [
        "/desk/desk/state.js",
        "/desk/desk/main.js",
        "/desk/desk.css",
        "/desk/api/photos",
        "/desk/api/photos/wall/image",
        "/desk/api/photos/wall/annotation",
        "/desk/api/photos/wall/climbs",
        "/desk/api/climbs?q=left",
        "/desk/api/climbs/all",
        "/desk/api/trash",
    ];
    for path in reads {
        let (s, _, _) = send(&d.app, get(path, None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out: {path}");
        let (s, _, _) = send(&d.app, get(path, Some("climbid_session=made-up"))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "made-up session: {path}");
        let (s, _, _) = send(&d.app, get(path, Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "not an editor: {path}");
        let (s, _, _) = send(&d.app, get(path, Some(&perry))).await;
        assert_eq!(s, StatusCode::OK, "super admin: {path}");
        let (s, _, _) = send(&d.app, get(path, Some(&crag))).await;
        assert_eq!(s, StatusCode::OK, "crag admin: {path}");
    }
    // The app's API key is not a way in either.
    let req = Request::get("/desk/api/photos")
        .header(header::AUTHORIZATION, "Bearer app-key")
        .body(Body::empty())
        .unwrap();
    let (s, _, _) = send(&d.app, req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn desk_page_sends_strangers_to_sign_in_and_has_headers() {
    let d = desk_server(true);
    let (s, h, _) = send(&d.app, get("/desk/", None)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(h[header::LOCATION], APP_HOME);
    let perry = signed_in(&d.app, PERRY).await;
    let (s, h, _) = send(&d.app, get("/desk", Some(&perry))).await;
    assert_eq!(s, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(h[header::LOCATION], "/desk/");
    let (s, h, body) = send(&d.app, get("/desk/", Some(&perry))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains(r#"<script src="desk/main.js"></script>"#));
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"));
    // The desk compiles the route-line module (rock pieces to a mask, issue 183),
    // its own scripts only, and loads the module's loader before the desk's scripts.
    assert!(
        csp.contains("script-src 'self' 'wasm-unsafe-eval';"),
        "{csp}"
    );
    let lines = body
        .find(r#"<script src="lines.js"></script>"#)
        .expect("loads lines.js");
    let desk = body.find(r#"<script src="desk/state.js"></script>"#);
    assert!(lines < desk.expect("loads the desk's scripts"));
    // From beside the page, so a desk mounted anywhere has it.
    for (asset, ty) in [
        ("/desk/lines.js", "text/javascript"),
        ("/desk/lines-glue.js", "text/javascript"),
        ("/desk/lines.wasm", "application/wasm"),
        ("/desk/trace-worker.js", "text/javascript"),
    ] {
        let (s, h, body) = send(&d.app, get(asset, Some(&perry))).await;
        assert_eq!(s, StatusCode::OK, "{asset}");
        assert_eq!(h[header::CONTENT_TYPE], ty, "{asset}");
        assert!(!body.is_empty(), "{asset}");
    }
    let (_, _, wasm) = send(&d.app, get("/desk/lines.wasm", Some(&perry))).await;
    assert!(wasm.starts_with("\0asm"));
    assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(h[header::CACHE_CONTROL], "no-cache");
    // Photos may sit in the browser's cache only; lines never cached.
    let (_, h, _) = send(&d.app, get("/desk/api/photos/wall/image", Some(&perry))).await;
    assert_eq!(h[header::CACHE_CONTROL], "private, max-age=3600");
    let (_, h, _) = send(
        &d.app,
        get("/desk/api/photos/wall/annotation", Some(&perry)),
    )
    .await;
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn desk_save_needs_an_editor_and_our_origin() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let friend = signed_in(&d.app, FRIEND).await;
    let body = sidecar_with_line(&d, &perry, "Left Crack").await;
    let refused = [
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (
            Some("climbid_session=made-up"),
            Some(ORIGIN),
            StatusCode::UNAUTHORIZED,
        ),
        (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
        (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
        (
            Some(perry.as_str()),
            Some("https://api.climbid.app"),
            StatusCode::FORBIDDEN,
        ),
    ];
    for (cookie, origin, want) in refused {
        let (s, _, _) = send(&d.app, desk_put(cookie, origin, body.clone())).await;
        assert_eq!(s, want, "{cookie:?} from {origin:?}");
    }
    assert!(
        !climbid_engine_server::testing::db::has(&d.annotations, "wall"),
        "nothing written by a refused save"
    );
    let (s, _, out) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert!(climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
}

#[tokio::test]
async fn desk_save_updates_identify_and_keeps_history() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let left = index_lines(&d.server);
    assert!(left.is_empty(), "{left:?}");

    // Draw a line: the photo becomes a reference and identify finds it.
    let body = sidecar_with_line(&d, &perry, "Left Crack").await;
    let (s, _, out) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    wait_for_index(&d.server, &["Left Crack"]).await;
    let fix = near();
    let (s, _, body) = send(
        &d.app,
        identify_req(Some(&perry), Some(ORIGIN), Some(&jpeg(7)), &fields(&fix)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_eq!(v["status"], "match", "{v}");
    assert_eq!(v["climbs"][0]["name"], "Left Crack");

    // Rename it: identify uses the new name, and the old version is kept.
    let body = sidecar_with_line(&d, &perry, "Left Crack Direct").await;
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
    assert_eq!(s, StatusCode::OK);
    wait_for_index(&d.server, &["Left Crack Direct"]).await;
    let history = climbid_engine_server::testing::db::history(&d.annotations, "wall");
    assert_eq!(history.len(), 1);

    // Remove every line: the photo stops being a reference.
    let (_, _, got) = send(
        &d.app,
        get("/desk/api/photos/wall/annotation", Some(&perry)),
    )
    .await;
    let mut sc = json(&got)["sidecar"].clone();
    sc["lines"] = serde_json::json!([]);
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
    assert_eq!(s, StatusCode::OK);
    wait_for_index(&d.server, &[]).await;
}

#[tokio::test]
async fn an_invalid_desk_save_changes_nothing() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let mut sc = json(&sidecar_with_line(&d, &perry, "Left Crack").await);
    sc["lines"][0]["points"] = serde_json::json!([]); // not even a start
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), "{oops".into())).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
    climbid_engine_server::testing::settled(&d.server).await;
    let left = index_lines(&d.server);
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn a_photo_with_only_start_points_saves_but_is_not_matched_until_drawn() {
    let d = desk_server(true);
    let perry = signed_in(&d.app, PERRY).await;
    let mut sc = json(&sidecar_with_line(&d, &perry, "Left Crack").await);
    sc["lines"][0]["points"] = serde_json::json!([[0.3, 0.9]]); // a start only
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
    assert_eq!(s, StatusCode::OK);
    assert!(climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
    climbid_engine_server::testing::settled(&d.server).await;
    assert!(
        index_lines(&d.server).is_empty(),
        "a start alone isn't matched"
    );

    // Drawn up from the start: now it's a reference.
    let (_, _, got) = send(
        &d.app,
        get("/desk/api/photos/wall/annotation", Some(&perry)),
    )
    .await;
    let mut sc = json(&got)["sidecar"].clone();
    sc["lines"][0]["points"] = serde_json::json!([[0.3, 0.9], [0.35, 0.3]]);
    let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
    assert_eq!(s, StatusCode::OK);
    wait_for_index(&d.server, &["Left Crack"]).await;
}

#[tokio::test]
async fn capture_starts_need_an_editor_and_our_origin() {
    let d = desk_server(true);
    let body = serde_json::json!({"starts": [
        {"climb_uuid": "local:left-crack", "climb_name": "Left Crack", "at": [0.3, 0.9]}
    ]})
    .to_string();
    let put = |cookie: Option<&str>, origin: Option<&str>| {
        let mut b = Request::put("/desk/api/photos/wall/starts")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body.clone())).unwrap()
    };
    let (s, _, _) = send(&d.app, put(None, Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let perry = signed_in(&d.app, PERRY).await;
    let friend = signed_in(&d.app, FRIEND).await;
    for (cookie, origin) in [
        (friend.as_str(), Some(ORIGIN)), // signed in, but not an editor
        (perry.as_str(), None),
        (perry.as_str(), Some(EVIL)),
    ] {
        let (s, _, _) = send(&d.app, put(Some(cookie), origin)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{origin:?}");
    }
    assert!(!climbid_engine_server::testing::db::has(
        &d.annotations,
        "wall"
    ));
    let (s, _, out) = send(&d.app, put(Some(&perry), Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(
        json(&out)["placed"],
        serde_json::json!(["local:left-crack"])
    );
    climbid_engine_server::testing::settled(&d.server).await;
    let left = index_lines(&d.server);
    assert!(left.is_empty(), "{left:?}");
}
