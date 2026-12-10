//! The waiting list and crag admin requests, end to end.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::{StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::auth::testing::{CLIENT_ID, id_token, verifier};
use climbid_engine_server::email_link::Outbox;
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::http::{
    FRIEND, ORIGIN, PERRY, get, json, send, session_cookie, signed_in,
};
use climbid_engine_server::waitlist::*;
use climbid_engine_server::web::WebConfig;
use climbid_engine_store::accounts::{Accounts, Role};
use std::sync::Arc;

const NEW: &str = "new@example.com";

const CRAG: &str = "crag@example.com";

const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";

fn accounts() -> Accounts {
    let a = Accounts::open(
        std::path::Path::new(":memory:"),
        &[PERRY.into(), FRIEND.into(), CRAG.into()],
        &[PERRY.into()],
    )
    .unwrap();
    a.set_role(a.by(PERRY), CRAG, Role::CragAdmin).unwrap();
    a
}

// ---- Routes ----

fn app(mail: bool) -> (Router, Arc<Outbox>) {
    let outbox = Arc::new(Outbox::default());
    let s = Server::new(
        Index { references: vec![] },
        &["k".into()],
        None,
        150.0,
        1,
        None,
        Some((verifier(), accounts())),
    )
    .unwrap()
    .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
    .unwrap();
    let s = if mail {
        s.with_mailer(outbox.clone()).unwrap()
    } else {
        s
    };
    (climbid_engine_server::serve::app(Arc::new(s)), outbox)
}

fn post(
    path: &str,
    origin: Option<&str>,
    extra: &[(&str, &str)],
    body: serde_json::Value,
) -> Request<Body> {
    let mut b = Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    for (k, v) in extra {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn google(email: &str, name: Option<&str>) -> Request<Body> {
    let token = id_token(email, |c| {
        if let Some(n) = name {
            c["name"] = n.into();
        }
    });
    post(
        "/web/session",
        Some(ORIGIN),
        &[],
        serde_json::json!({ "id_token": token }),
    )
}

async fn waitlist_as(app: &Router, cookie: &str) -> (StatusCode, serde_json::Value) {
    let (s, _, body) = send(app, get("/web/admin/waitlist", Some(cookie))).await;
    (s, serde_json::from_str(&body).unwrap_or_default())
}

#[tokio::test]
async fn a_google_stranger_is_told_and_listed() {
    let (app, _) = app(false);
    let (s, h, body) = send(&app, google("New@Example.com", Some("Sam Climber"))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(h.get(header::SET_COOKIE).is_none());
    let v = json(&body);
    assert_eq!(v["error"]["code"], "not_allowed");
    assert_eq!(v["waitlisted"], true);
    climbid_engine_server::testing::photos::assert_fits("Error", &v);
    assert_eq!(v["email"], NEW);
    let perry = signed_in(&app, PERRY).await;
    let (s, list) = waitlist_as(&app, &perry).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["waiting"][0]["email"], NEW);
    assert_eq!(list["waiting"][0]["name"], "Sam Climber");
    assert_eq!(list["waiting"][0]["via"], "google");
    // Not for anyone but super admins.
    let crag = signed_in(&app, CRAG).await;
    assert_eq!(waitlist_as(&app, &crag).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_removed_person_gets_the_plain_refusal() {
    let (app, _) = app(false);
    let perry = signed_in(&app, PERRY).await;
    let mut del = Request::delete(format!("/web/admin/users/{FRIEND}"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &perry)
        .body(Body::empty())
        .unwrap();
    del.headers_mut()
        .insert(header::ORIGIN, ORIGIN.parse().unwrap());
    assert_eq!(send(&app, del).await.0, StatusCode::NO_CONTENT);
    let (s, _, body) = send(&app, google(FRIEND, None)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(json(&body)["error"]["code"], "not_allowed");
    assert!(
        waitlist_as(&app, &perry).await.1["waiting"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_waitlist_token_asks_and_perry_makes_them_crag_admin() {
    let (app, outbox) = app(true);
    let (_, _, body) = send(&app, google(NEW, None)).await;
    let token = json(&body)["waitlist_token"].as_str().unwrap().to_string();
    // The crag list needs the token (or a session).
    let (s, _, _) = send(&app, get("/web/crag-choices", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let mut req = get("/web/crag-choices", None);
    req.headers_mut()
        .insert(TOKEN_HEADER, token.parse().unwrap());
    assert_eq!(send(&app, req).await.0, StatusCode::OK);
    // Asking needs our Origin.
    let ask = serde_json::json!({ "crags": [AREA], "note": "Weekends at the bluff" });
    let (s, _, _) = send(
        &app,
        post(
            "/web/crag-admin-request",
            Some("https://evil.example"),
            &[(TOKEN_HEADER, &token)],
            ask.clone(),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(
        &app,
        post(
            "/web/crag-admin-request",
            Some(ORIGIN),
            &[(TOKEN_HEADER, &"0".repeat(64))],
            ask.clone(),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = send(
        &app,
        post(
            "/web/crag-admin-request",
            Some(ORIGIN),
            &[(TOKEN_HEADER, &token)],
            serde_json::json!({ "crags": ["not-a-crag"] }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    let (s, _, body) = send(
        &app,
        post(
            "/web/crag-admin-request",
            Some(ORIGIN),
            &[(TOKEN_HEADER, &token)],
            ask,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let perry = signed_in(&app, PERRY).await;
    let (_, list) = waitlist_as(&app, &perry).await;
    assert_eq!(
        list["waiting"][0]["request"]["crags"],
        serde_json::json!([AREA])
    );
    assert_eq!(
        list["waiting"][0]["request"]["note"],
        "Weekends at the bluff"
    );
    // One tap: crag admin of the crags they asked for, and an email saying so.
    let approve = |c: &str| {
        let mut r = post(
            &format!("/web/admin/waitlist/{NEW}/approve"),
            Some(ORIGIN),
            &[],
            serde_json::json!({ "role": "crag_admin" }),
        );
        r.headers_mut().insert(header::COOKIE, c.parse().unwrap());
        r
    };
    let crag = signed_in(&app, CRAG).await;
    assert_eq!(send(&app, approve(&crag)).await.0, StatusCode::FORBIDDEN);
    let (s, _, body) = send(&app, approve(&perry)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["emailed"], true);
    climbid_engine_server::testing::wait_until("the welcome email", || {
        !outbox.0.lock().unwrap().is_empty()
    })
    .await;
    let mail = outbox.0.lock().unwrap().clone();
    assert_eq!(mail.len(), 1);
    assert_eq!(
        (mail[0].to.as_str(), mail[0].subject.as_str()),
        (NEW, "You're in: welcome to ClimbID")
    );
    // They're in now, scoped to that crag.
    let (s, h, body) = send(&app, google(NEW, None)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (_, _, me) = send(&app, get("/web/me", Some(&session_cookie(&h)))).await;
    let me = json(&me);
    assert_eq!(me["role"], "crag_admin");
    assert_eq!(me["crags"][0]["uuid"], AREA);
}

#[tokio::test]
async fn a_regular_user_asks_with_their_session_and_editors_cannot() {
    let (app, _) = app(false);
    let friend = signed_in(&app, FRIEND).await;
    let ask = serde_json::json!({ "crags": [AREA] });
    let mut req = post("/web/crag-admin-request", Some(ORIGIN), &[], ask.clone());
    req.headers_mut()
        .insert(header::COOKIE, friend.parse().unwrap());
    assert_eq!(send(&app, req).await.0, StatusCode::ACCEPTED);
    let crag = signed_in(&app, CRAG).await;
    let mut req = post("/web/crag-admin-request", Some(ORIGIN), &[], ask);
    req.headers_mut()
        .insert(header::COOKIE, crag.parse().unwrap());
    assert_eq!(send(&app, req).await.0, StatusCode::CONFLICT);
    let perry = signed_in(&app, PERRY).await;
    let (_, list) = waitlist_as(&app, &perry).await;
    assert_eq!(list["waiting"][0]["email"], FRIEND);
    assert_eq!(list["waiting"][0]["role"], "regular");
    // Dismissing drops the request.
    let del = Request::delete(format!("/web/admin/waitlist/{FRIEND}"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &perry)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, del).await.0, StatusCode::NO_CONTENT);
    assert!(
        waitlist_as(&app, &perry).await.1["waiting"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let (s, _, _) = send(&app, get("/help-out", None)).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn approving_as_super_admin_is_refused() {
    let (app, _) = app(false);
    send(&app, google(NEW, None)).await;
    let perry = signed_in(&app, PERRY).await;
    let mut r = post(
        &format!("/web/admin/waitlist/{NEW}/approve"),
        Some(ORIGIN),
        &[],
        serde_json::json!({ "role": "super_admin" }),
    );
    r.headers_mut()
        .insert(header::COOKIE, perry.parse().unwrap());
    assert_eq!(send(&app, r).await.0, StatusCode::BAD_REQUEST);
}
