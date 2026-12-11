//! Sign-in

use super::*;

#[tokio::test]
async fn sign_in_sets_a_locked_down_cookie() {
    let app = server();
    let (s, h, body) = send(&app, sign_in_req("Perry@Example.com", Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body), me_out(PERRY, "super_admin", true));
    let c = h[header::SET_COOKIE].to_str().unwrap();
    assert!(c.starts_with("climbid_session="), "{c}");
    for flag in [
        "Path=/",
        "HttpOnly",
        "SameSite=Strict",
        "Secure",
        "Max-Age=2592000",
    ] {
        assert!(c.contains(flag), "{flag} missing from {c}");
    }
    // The token is ours (64 hex), not Google's ID token.
    let value = session_cookie(&h);
    let token = value.trim_start_matches("climbid_session=");
    assert_eq!(token.len(), 64);
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    // The response body never carries the session token.
    assert!(!body.contains(token));
}

#[tokio::test]
async fn local_http_origins_get_a_cookie_without_secure() {
    let app = build(Opts {
        origins: vec!["http://localhost:8080"],
        ..Default::default()
    });
    let (s, h, _) = send(&app, sign_in_req(PERRY, Some("http://localhost:8080"))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!h[header::SET_COOKIE].to_str().unwrap().contains("Secure"));
}

#[tokio::test]
async fn sign_in_refuses_strangers_and_bad_tokens() {
    let app = server();
    let cases: Vec<(String, StatusCode)> = vec![
        (
            id_token("stranger@example.com", |_| {}),
            StatusCode::FORBIDDEN,
        ),
        (
            id_token(PERRY, |c| c["email_verified"] = false.into()),
            StatusCode::FORBIDDEN,
        ),
        (
            id_token(PERRY, |c| c["aud"] = "another-app".into()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            id_token(PERRY, |c| c["iss"] = "https://evil.example".into()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            id_token(PERRY, |c| c["exp"] = 1_000_000.into()),
            StatusCode::UNAUTHORIZED,
        ),
        ("not.a.jwt".into(), StatusCode::UNAUTHORIZED),
    ];
    for (token, want) in cases {
        let (s, h, body) = send(&app, sign_in_body(&token, Some(ORIGIN))).await;
        assert_eq!(s, want, "{body}");
        assert!(h.get(header::SET_COOKIE).is_none(), "no cookie on refusal");
        assert_fits("Error", &json(&body));
    }
    // Not JSON, or JSON without a token.
    for body in ["", "{}", "id_token=x"] {
        let req = Request::post("/web/session")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(body))
            .unwrap();
        let (s, _, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body:?}");
    }
}

#[tokio::test]
async fn every_write_needs_exactly_our_origin() {
    let app = server();
    // The config's trailing slash is ignored; anything else must match exactly.
    for bad in [
        None,
        Some(EVIL),
        Some("null"),
        Some("http://climbid.app"),
        Some("https://climbid.app.evil.example"),
        Some("https://api.climbid.app"),
        Some("https://climbid.app/"),
    ] {
        let (s, h, _) = send(&app, sign_in_req(PERRY, bad)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "sign-in from {bad:?}");
        assert!(h.get(header::SET_COOKIE).is_none());
    }
    let c = signed_in(&app, PERRY).await;
    for bad in [None, Some(EVIL)] {
        let (s, _, _) = send(&app, identify_req(Some(&c), bad, Some(&jpeg(7)), &[])).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "identify from {bad:?}");
        let mut req = Request::delete("/web/session").header(header::COOKIE, &c);
        if let Some(o) = bad {
            req = req.header(header::ORIGIN, o);
        }
        let (s, _, _) = send(&app, req.body(Body::empty()).unwrap()).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "sign-out from {bad:?}");
    }
    // Still signed in after the refused sign-outs.
    let (s, _, _) = send(&app, get("/web/me", Some(&c))).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn more_than_one_origin_can_be_allowed() {
    let app = build(Opts {
        origins: vec!["https://climbid.app", "https://staging.climbid.app"],
        ..Default::default()
    });
    for o in ["https://climbid.app", "https://staging.climbid.app"] {
        let (s, _, _) = send(&app, sign_in_req(PERRY, Some(o))).await;
        assert_eq!(s, StatusCode::OK, "{o}");
    }
}

#[tokio::test]
async fn no_cors_headers_are_ever_sent() {
    let app = server();
    let preflight = Request::builder()
        .method("OPTIONS")
        .uri("/web/session")
        .header(header::ORIGIN, EVIL)
        .header("access-control-request-method", "POST")
        .body(Body::empty())
        .unwrap();
    let (_, h, _) = send(&app, preflight).await;
    assert!(h.get("access-control-allow-origin").is_none());
    let (_, h, _) = send(&app, sign_in_req(PERRY, Some(ORIGIN))).await;
    assert!(h.get("access-control-allow-origin").is_none());
    assert!(h.get("access-control-allow-credentials").is_none());
}
