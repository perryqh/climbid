//! Invite links end to end: making, listing, joining and refusing them.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::{StatusCode, header};
use climbid_engine_server::auth::testing::id_token;
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::http::{
    CRAG, EVIL, FRIEND, ORIGIN, PERRY, admin_req, get, json, send, server, session_cookie,
    sign_in_body, sign_in_req, signed_in,
};
use climbid_engine_store::accounts::Accounts;
use std::sync::Arc;

const NEW: &str = "new@example.com";

// ---- HTTP ----

fn invite_body(v: serde_json::Value) -> Option<serde_json::Value> {
    Some(v)
}

async fn make_link(app: &Router, cookie: &str, v: serde_json::Value) -> (i64, String) {
    let (s, h, body) = send(
        app,
        admin_req(
            "POST",
            "/web/admin/invites",
            Some(cookie),
            Some(ORIGIN),
            invite_body(v),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    let j = json(&body);
    (
        j["invite"]["id"].as_i64().unwrap(),
        j["code"].as_str().unwrap().to_string(),
    )
}

fn join_req(email: &str, code: &str) -> Request<Body> {
    let token = id_token(email, |_| {});
    Request::post("/web/session")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(
            serde_json::json!({ "id_token": token, "invite": code }).to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn a_friend_joins_through_a_link_and_lands_signed_in() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let (id, code) = make_link(
        &app,
        &perry,
        serde_json::json!({ "role": "regular", "note": "Tuesday crew", "expires_in_days": 7, "max_uses": 3 }),
    )
    .await;
    // Without the link, still not invited.
    let (s, _, _) = send(&app, sign_in_req(NEW, Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, h, body) = send(&app, join_req(NEW, &code)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let m = json(&body);
    assert_eq!(
        (&m["email"], &m["role"], &m["editor"]),
        (
            &serde_json::json!(NEW),
            &serde_json::json!("regular"),
            &serde_json::json!(false)
        ),
        "{m}"
    );
    // A newcomer extracts on the phone like everyone else (issue 161).
    assert_eq!(m["phone_features"], true, "{m}");
    let c = session_cookie(&h);
    let (s, _, _) = send(&app, get("/web/me", Some(&c))).await;
    assert_eq!(s, StatusCode::OK);
    // From now on they sign in like anyone invited, no link needed.
    let (s, _, _) = send(&app, sign_in_req(NEW, Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::OK);
    // Perry sees who joined, and they are on the people list.
    let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
    let inv = &json(&body)["invites"][0];
    assert_eq!(inv["id"], id);
    assert_eq!(inv["note"], "Tuesday crew");
    assert_eq!(inv["uses"], 1);
    assert_eq!(inv["max_uses"], 3);
    assert_eq!(inv["status"], "active");
    assert_eq!(inv["joined"][0]["email"], NEW);
    assert!(inv.get("code").is_none());
    let (_, _, body) = send(&app, get("/web/admin/users", Some(&perry))).await;
    assert!(body.contains(NEW));
}

#[tokio::test]
async fn a_crag_admin_link_makes_crag_admins() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let (_, code) = make_link(&app, &perry, serde_json::json!({ "role": "crag_admin" })).await;
    let (s, _, body) = send(&app, join_req(NEW, &code)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["role"], "crag_admin");
    assert_eq!(json(&body)["editor"], true);
}

#[tokio::test]
async fn bad_links_say_why_and_set_no_cookie() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let (id, used) = make_link(
        &app,
        &perry,
        serde_json::json!({ "role": "regular", "max_uses": 1 }),
    )
    .await;
    let (s, _, _) = send(&app, join_req("first@example.com", &used)).await;
    assert_eq!(s, StatusCode::OK);
    let (off_id, off) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
    let (s, _, _) = send(
        &app,
        admin_req(
            "DELETE",
            &format!("/web/admin/invites/{off_id}"),
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let cases = [
        (used.as_str(), "used up"),
        (off.as_str(), "doesn't work any more"),
        ("0123456789abcdef0123456789abcdef", "doesn't work any more"),
    ];
    for (code, says) in cases {
        let (s, h, body) = send(&app, join_req(NEW, code)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{code}: {body}");
        assert!(h.get(header::SET_COOKIE).is_none());
        assert!(
            json(&body)["error"]["message"]
                .as_str()
                .unwrap()
                .contains(says),
            "{body}"
        );
    }
    // Someone removed can't use a good link to come back.
    let (_, good) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
    let (s, _, _) = send(
        &app,
        admin_req(
            "DELETE",
            "/web/admin/users/friend%40example.com",
            Some(&perry),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, body) = send(&app, join_req(FRIEND, &good)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(body.contains("removed"), "{body}");
    // A bad Google token is refused before the link is looked at.
    let token = id_token(NEW, |c| c["aud"] = "another-app".into());
    let req = Request::post("/web/session")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(
            serde_json::json!({ "id_token": token, "invite": good }).to_string(),
        ))
        .unwrap();
    let (s, _, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
    let invites = json(&body)["invites"].clone();
    let by_id = |want: i64| {
        invites
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == want)
            .unwrap()
            .clone()
    };
    assert_eq!(by_id(id)["status"], "used_up");
    assert_eq!(by_id(off_id)["status"], "turned_off");
    assert_eq!(invites[0]["uses"], 0, "refusals didn't use the good link");
}

#[tokio::test]
async fn a_link_from_another_origin_is_refused() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let (_, code) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
    let token = id_token(NEW, |_| {});
    let body = serde_json::json!({ "id_token": token, "invite": code }).to_string();
    for origin in [None, Some(EVIL)] {
        let mut b = Request::post("/web/session").header(header::CONTENT_TYPE, "application/json");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        let (s, _, _) = send(&app, b.body(Body::from(body.clone())).unwrap()).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{origin:?}");
    }
    let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
    assert_eq!(json(&body)["invites"][0]["uses"], 0);
    let (s, _, _) = send(&app, sign_in_body(&id_token(NEW, |_| {}), Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "still not in");
}

#[tokio::test]
async fn only_super_admins_make_list_and_turn_off_links_and_only_from_our_origin() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let crag = signed_in(&app, CRAG).await;
    let friend = signed_in(&app, FRIEND).await;
    let (id, _) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
    let off = format!("/web/admin/invites/{id}");
    let make = || invite_body(serde_json::json!({ "role": "regular" }));
    let cases = [
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(crag.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
        (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
    ];
    for (cookie, origin, want) in cases {
        let (s, _, body) = send(
            &app,
            admin_req("POST", "/web/admin/invites", cookie, origin, make()),
        )
        .await;
        assert_eq!(s, want, "make {cookie:?} {origin:?}: {body}");
        assert!(json(&body).get("code").is_none(), "no code on refusal");
        let (s, _, body) = send(&app, admin_req("DELETE", &off, cookie, origin, None)).await;
        assert_eq!(s, want, "turn off {cookie:?} {origin:?}: {body}");
    }
    for (cookie, want) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(friend.as_str()), StatusCode::FORBIDDEN),
        (Some(crag.as_str()), StatusCode::FORBIDDEN),
    ] {
        let (s, _, _) = send(&app, get("/web/admin/invites", cookie)).await;
        assert_eq!(s, want, "list {cookie:?}");
    }
    // Nothing changed: one link, still on.
    let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
    let invites = json(&body)["invites"].as_array().unwrap().clone();
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0]["status"], "active");
    // Unknown ids.
    for path in ["/web/admin/invites/999", "/web/admin/invites/abc"] {
        let (s, _, _) = send(
            &app,
            admin_req("DELETE", path, Some(&perry), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn making_a_link_refuses_super_admin_and_bad_limits() {
    let app = server();
    let perry = signed_in(&app, PERRY).await;
    let bad = [
        Some(serde_json::json!({ "role": "super_admin" })),
        Some(serde_json::json!({ "role": "owner" })),
        Some(serde_json::json!({ "role": "regular", "expires_in_days": 0 })),
        Some(serde_json::json!({ "role": "regular", "expires_in_days": -1 })),
        Some(serde_json::json!({ "role": "regular", "max_uses": 0 })),
        Some(serde_json::json!({ "role": "regular", "note": "x".repeat(81) })),
        Some(serde_json::json!({})),
        None,
    ];
    for b in bad {
        let (s, _, body) = send(
            &app,
            admin_req(
                "POST",
                "/web/admin/invites",
                Some(&perry),
                Some(ORIGIN),
                b.clone(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b:?}: {body}");
    }
    let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
    assert_eq!(json(&body)["invites"], serde_json::json!([]));
}

#[tokio::test]
async fn the_join_page_is_public_and_locked_down() {
    let app = server();
    let (s, h, body) = send(&app, get("/join", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("default-src 'self'"), "{csp}");
    assert!(body.contains("/web/join.js"));
    // The CSP forbids inline scripts, handlers and styles.
    for tag in body.split("<script").skip(1) {
        assert!(
            tag.trim_start().starts_with("src="),
            "inline <script>: {tag}"
        );
    }
    assert!(!body.contains(" onclick=") && !body.contains("<style"));
    let (s, h, _) = send(&app, get("/web/join.js", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    // The code is read from the fragment and only sent with the sign-in.
    let js = include_str!("../../web/app/join.js");
    assert!(js.contains("location.hash"));
    assert!(js.contains("invite:"));
}

#[tokio::test]
async fn invite_routes_are_404_when_the_web_app_is_off() {
    // Built like `server()`, without the web app.
    let accounts = Accounts::open(
        std::path::Path::new(":memory:"),
        &[PERRY.into()],
        &[PERRY.into()],
    )
    .unwrap();
    let s = Server::new(
        climbid_engine_matcher::identify::Index { references: vec![] },
        &["app-key".into()],
        None,
        150.0,
        1,
        None,
        Some((climbid_engine_server::auth::testing::verifier(), accounts)),
    )
    .unwrap();
    let app = climbid_engine_server::serve::app(Arc::new(s));
    for path in ["/join", "/web/join.js", "/web/admin/invites"] {
        let (s, _, _) = send(&app, get(path, None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    let (s, _, _) = send(
        &app,
        admin_req(
            "POST",
            "/web/admin/invites",
            None,
            Some(ORIGIN),
            invite_body(serde_json::json!({"role": "regular"})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
