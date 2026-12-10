//! Sign-in by emailed link, end to end: sending, limits and redeeming.

use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use axum::http::{Request, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::auth::testing::CLIENT_ID;
use climbid_engine_server::auth::testing::verifier;
use climbid_engine_server::email_link::*;
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::http::{
    FRIEND, ORIGIN, PERRY, get, json, send, session_cookie,
};
use climbid_engine_server::web::WebConfig;
use climbid_engine_store::accounts::Accounts;
use climbid_engine_store::email_links::*;
use std::path::Path;
use std::sync::Arc;

const NEW: &str = "new@example.com";

fn accounts() -> Accounts {
    Accounts::open(
        Path::new(":memory:"),
        &[PERRY.into(), FRIEND.into()],
        &[PERRY.into()],
    )
    .unwrap()
}

// ---- Routes ----

fn app(mail: bool) -> (Router, Arc<Outbox>) {
    let (app, outbox, _) = app_and_server(mail);
    (app, outbox)
}

/// As [`app`], plus the server, to wait for its background jobs.
fn app_and_server(mail: bool) -> (Router, Arc<Outbox>, Arc<Server>) {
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
    let s = Arc::new(s);
    (climbid_engine_server::serve::app(s.clone()), outbox, s)
}

fn post(path: &str, origin: Option<&str>, body: &serde_json::Value) -> Request<Body> {
    let mut b = Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn sent(outbox: &Outbox, n: usize) -> Vec<Email> {
    let what = format!("{n} email(s)");
    climbid_engine_server::testing::wait_until(&what, || outbox.0.lock().unwrap().len() >= n).await;
    outbox.0.lock().unwrap().clone()
}

fn token_in(m: &Email) -> String {
    let at = m.text.find("/signin#").unwrap() + "/signin#".len();
    m.text[at..at + 64].to_string()
}

#[tokio::test]
async fn emailed_link_signs_in_from_the_page() {
    let (app, outbox) = app(true);
    let (s, _, body) = send(&app, get("/web/config", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json(&body)["email_sign_in"], true);
    let (s, _, body) = send(
        &app,
        post(
            "/web/email-link",
            Some(ORIGIN),
            &serde_json::json!({ "email": FRIEND }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let mail = sent(&outbox, 1).await;
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0].to, FRIEND);
    assert!(mail[0].text.contains(&format!("{ORIGIN}/signin#")));
    let (s, _, page) = send(&app, get("/signin", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(page.contains("/web/signin.js"));
    let token = token_in(&mail[0]);
    let (s, h, body) = send(
        &app,
        post(
            "/web/session/email",
            Some(ORIGIN),
            &serde_json::json!({ "token": token }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["email"], FRIEND);
    let set = h[header::SET_COOKIE].to_str().unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Secure"));
    let (s, _, me) = send(&app, get("/web/me", Some(&session_cookie(&h)))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json(&me)["email"], FRIEND);
    let (s, _, body) = send(
        &app,
        post(
            "/web/session/email",
            Some(ORIGIN),
            &serde_json::json!({ "token": token }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(body.contains("already been used"), "{body}");
}

#[tokio::test]
async fn strangers_get_the_same_answer_and_a_waitlist_email() {
    let (app, outbox) = app(true);
    let (s, _, body) = send(
        &app,
        post(
            "/web/email-link",
            Some(ORIGIN),
            &serde_json::json!({ "email": NEW }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(json(&body), serde_json::json!({ "sent": true }));
    let mail = sent(&outbox, 1).await;
    assert_eq!(mail[0].subject, "Confirm your email for ClimbID");
    assert!(mail[0].text.contains("waiting list"));
    let (s, h, body) = send(
        &app,
        post(
            "/web/session/email",
            Some(ORIGIN),
            &serde_json::json!({ "token": token_in(&mail[0]) }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(h.get(header::SET_COOKIE).is_none(), "no session");
    let v = json(&body);
    assert_eq!(v["waitlisted"], true);
    assert_eq!(v["email"], NEW);
    assert_eq!(v["waitlist_token"].as_str().unwrap().len(), 64);
}

fn post_from(ip: &str, email: &str) -> Request<Body> {
    let mut req = post(
        "/web/email-link",
        Some(ORIGIN),
        &serde_json::json!({ "email": email }),
    );
    req.headers_mut()
        .insert("x-forwarded-for", ip.parse().unwrap());
    let proxy: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(proxy));
    req
}

#[tokio::test]
async fn one_network_gets_a_few_stranger_links_and_invited_people_still_get_theirs() {
    let (app, outbox, server) = app_and_server(true);
    let burst = STRANGER_LINKS_BURST as usize;
    for i in 0..burst {
        let (s, _, _) = send(
            &app,
            post_from("2001:db8:5:5::1", &format!("s{i}@example.com")),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED);
    }
    assert_eq!(sent(&outbox, burst).await.len(), burst);
    // Another address in the same /64: same answer, but no email.
    let (s, _, body) = send(&app, post_from("2001:db8:5:5::99", "late@example.com")).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(
        json(&body),
        serde_json::json!({ "sent": true }),
        "nothing said"
    );
    // An invited person on that network still gets a sign-in link.
    let (s, _, _) = send(&app, post_from("2001:db8:5:5::1", FRIEND)).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    // And a stranger on another network gets theirs.
    let (s, _, _) = send(&app, post_from("198.51.100.20", "other@example.com")).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    sent(&outbox, burst + 2).await;
    climbid_engine_server::testing::settled(&server).await; // any stray send lands
    let to: Vec<String> = sent(&outbox, 0).await.into_iter().map(|m| m.to).collect();
    assert_eq!(to.len(), burst + 2, "{to:?}");
    assert!(!to.iter().any(|t| t == "late@example.com"));
    assert!(to.iter().any(|t| t == FRIEND));
    assert!(to.iter().any(|t| t == "other@example.com"));
}

#[tokio::test]
async fn writes_need_our_origin_and_a_real_address() {
    let (app, outbox, server) = app_and_server(true);
    for origin in [None, Some("https://evil.example")] {
        let (s, _, _) = send(
            &app,
            post(
                "/web/email-link",
                origin,
                &serde_json::json!({ "email": FRIEND }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(
            &app,
            post(
                "/web/session/email",
                origin,
                &serde_json::json!({ "token": "a".repeat(64) }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    let (s, _, _) = send(
        &app,
        post(
            "/web/email-link",
            Some(ORIGIN),
            &serde_json::json!({ "email": "not an email" }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = send(
        &app,
        post(
            "/web/email-link",
            Some(ORIGIN),
            &serde_json::json!({ "nope": 1 }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    climbid_engine_server::testing::settled(&server).await;
    assert!(outbox.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn invite_page_lets_a_new_address_join_by_email() {
    let (app, outbox) = app(true);
    // Make an invite link the way the people page does.
    let (s, h, body) = send(
        &app,
        climbid_engine_server::testing::http::sign_in_req(PERRY, Some(ORIGIN)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let perry = session_cookie(&h);
    let mut req = post(
        "/web/admin/invites",
        Some(ORIGIN),
        &serde_json::json!({ "role": "regular", "max_uses": 5 }),
    );
    req.headers_mut()
        .insert(header::COOKIE, perry.parse().unwrap());
    let (s, _, body) = send(&app, req).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let code = json(&body)["code"].as_str().unwrap().to_string();
    let (s, _, _) = send(
        &app,
        post(
            "/web/email-link",
            Some(ORIGIN),
            &serde_json::json!({ "email": NEW, "invite": code }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let mail = sent(&outbox, 1).await;
    assert_eq!(
        mail.len(),
        1,
        "a new address with a working invite gets a link"
    );
    let (s, _, body) = send(
        &app,
        post(
            "/web/session/email",
            Some(ORIGIN),
            &serde_json::json!({ "token": token_in(&mail[0]) }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["email"], NEW);
    assert_eq!(json(&body)["role"], "regular");
}

#[tokio::test]
async fn without_a_mailer_there_is_no_email_sign_in() {
    let (app, _) = app(false);
    let (_, _, body) = send(&app, get("/web/config", None)).await;
    assert_eq!(json(&body)["email_sign_in"], false);
    let (s, _, _) = send(
        &app,
        post(
            "/web/email-link",
            Some(ORIGIN),
            &serde_json::json!({ "email": FRIEND }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = send(
        &app,
        post(
            "/web/session/email",
            Some(ORIGIN),
            &serde_json::json!({ "token": "a".repeat(64) }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
