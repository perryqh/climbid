//! Suggested lines

use super::*;

#[tokio::test]
async fn suggestions_and_reports_from_a_pretend_location_go_to_staging_only() {
    let pretend = [("pretend", "1")];
    let report: Vec<(&str, &str)> = REPORT.iter().copied().chain(pretend).collect();

    // The real server: refused, and nothing kept.
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "pretend01", true, LINE, 31, &pretend),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("staging"), "{body}");
    assert_eq!(files_in(&kept), 0);
    let (s, _, body) = send(
        &d.app,
        report_req(Some(&friend), Some(ORIGIN), None, &report),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    let crag = signed_in(&d.app, PERRY).await;
    let (_, _, body) = send(&d.app, get("/web/reports", Some(&crag))).await;
    assert_eq!(json(&body)["reports"], serde_json::json!([]), "{body}");

    // A staging copy takes both.
    let (d, kept) = suggest_server(true);
    let d = staged(d);
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, body) = send(
        &d.app,
        suggest_req_with(&friend, ORIGIN, "pretend01", true, LINE, 31, &pretend),
    )
    .await;
    assert!(s.is_success(), "{body}");
    assert_eq!(files_in(&kept), 1);
    let (s, _, body) = send(
        &d.app,
        report_req(Some(&friend), Some(ORIGIN), None, &report),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn the_suggest_page_is_the_desk_cut_down_for_anyone_signed_in() {
    let (d, _) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, h, _) = send(&d.app, get("/suggest/", None)).await;
    assert!(s.is_redirection(), "{s}");
    assert_eq!(h[header::LOCATION], APP_HOME);
    let (s, h, body) = send(&d.app, get("/suggest/", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains(r#"<body data-mode="suggest">"#));
    assert!(
        h[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("blob:")
    );
    for asset in [
        "/suggest/desk/state.js",
        "/suggest/desk/main.js",
        "/suggest/desk.css",
        "/web/lines.js",
    ] {
        let (s, _, _) = send(&d.app, get(asset, Some(&friend))).await;
        assert_eq!(s, StatusCode::OK, "{asset}");
    }
    // The route-line module turns Identify's lines into editable ones; it loads
    // before the desk script that uses it.
    let lines = body
        .find(r#"<script src="/web/lines.js"></script>"#)
        .expect("loads lines.js");
    let desk = body.find(r#"<script src="desk/state.js"></script>"#);
    assert!(lines < desk.expect("loads the desk's scripts"));
    // The climb lists the editor needs, for a regular climber too.
    let (s, _, body) = send(&d.app, get("/suggest/api/climbs?q=crack", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, body) = send(
        &d.app,
        get(
            "/suggest/api/near?lat=43.41&lng=-89.71&on=local:x",
            Some(&friend),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(json(&body)["areas"].is_array());
    // ...but not the desk's own.
    let (s, _, _) = send(&d.app, get("/desk/api/photos", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&d.app, get("/desk/api/climbs/all", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_suggest_page_gets_the_whole_climb_list_for_searching_offline() {
    let (d, _) = suggest_server_full(true, &[("wall", 7)], true);
    let friend = signed_in(&d.app, FRIEND).await;
    let perry = signed_in(&d.app, PERRY).await;
    // Signed out: refused, like the page's other climb lists.
    let (s, _, _) = send(&d.app, get("/suggest/api/climbs/all", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A regular climber gets the same listing the desk gives editors, so the
    // page's Rust catalogue answers as the server's routes do.
    let (s, h, mine) = send(&d.app, get("/suggest/api/climbs/all", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK, "{mine}");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    let (s, _, desk) = send(&d.app, get("/desk/api/climbs/all", Some(&perry))).await;
    assert_eq!(s, StatusCode::OK, "{desk}");
    assert_eq!(json(&mine), json(&desk));
    let listing = json(&mine);
    let climbs = listing["climbs"].as_array().unwrap();
    assert!(climbs.iter().any(
        |c| c["uuid"] == climbid_engine_topo::pack::testing::PEDESTAL_CLIMB
            && c["area_uuid"].is_string()
    ));
    assert!(listing["areas"].as_array().is_some_and(|a| a.len() > 1));
    // Only what the pack holds: names, grades and places, nothing about photos.
    let keys: std::collections::BTreeSet<&str> = climbs
        .iter()
        .flat_map(|c| c.as_object().unwrap().keys().map(String::as_str))
        .collect();
    assert_eq!(
        keys,
        ["area_uuid", "grade", "left_right_index", "name", "uuid"].into()
    );
}

#[tokio::test]
async fn the_suggest_climb_list_is_empty_with_no_pack_and_absent_without_suggestions() {
    // No pack: an empty listing, and the page asks the server's routes instead.
    let (d, _) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, body) = send(&d.app, get("/suggest/api/climbs/all", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body), serde_json::json!({"climbs": [], "areas": []}));
    // A server without suggestions has no suggest page, nor its climb list.
    let d = desk_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let (s, _, _) = send(&d.app, get("/suggest/api/climbs/all", Some(&friend))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_climber_may_have_twenty_suggestions_waiting_and_no_more() {
    let (d, kept) = suggest_server(true);
    let friend = signed_in(&d.app, FRIEND).await;
    let max = climbid_engine_store::suggestions::MAX_PENDING_PER_ACCOUNT;
    for i in 0..max {
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, &format!("friend{i:04}"), true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{i}: {body}");
    }
    assert_eq!(files_in(&kept), max as usize);
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friendmore", true, LINE, 11),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(json(&body)["error"]["code"], "too_many_pending");
    assert!(
        json(&body)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("waiting for a crag admin")
    );
    assert_eq!(files_in(&kept), max as usize, "nothing written");
    // A retry of one already sent still answers as before.
    let (s, _, body) = send(
        &d.app,
        suggest_req(&friend, ORIGIN, "friend0000", true, LINE, 11),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["state"], "pending");
    // Another climber isn't held up by it.
    let other = signed_in(&d.app, PERRY).await;
    let (_, _, body) = send(&d.app, get("/web/me", Some(&other))).await;
    assert_eq!(json(&body)["role"], "super_admin");
}

#[tokio::test]
async fn suggestions_and_captures_are_refused_when_the_disk_is_nearly_full() {
    let (d, kept) = suggest_server(true);
    let d = with_storage(d, low_disk());
    let friend = signed_in(&d.app, FRIEND).await;
    let perry = signed_in(&d.app, PERRY).await;
    let before = captured(&d).len();
    for cookie in [&friend, &perry] {
        let (s, _, body) = send(
            &d.app,
            suggest_req(cookie, ORIGIN, "friend0001", true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{body}");
        assert_eq!(json(&body)["error"]["code"], "storage_full");
    }
    assert_eq!(files_in(&kept), 0);
    let (s, _, body) = send(
        &d.app,
        capture_req(
            Some(&perry),
            Some(ORIGIN),
            Some(&jpeg(21)),
            &capture_fields(now_ms() - 5_000),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(captured(&d).len(), before);
    // Refusals that come first still come first: no session, wrong site.
    let (s, _, _) = send(
        &d.app,
        capture_req(
            None,
            Some(ORIGIN),
            Some(&jpeg(21)),
            &capture_fields(now_ms()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = send(
        &d.app,
        suggest_req(&friend, EVIL, "friend0001", true, LINE, 11),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}
