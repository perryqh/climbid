//! Session and roles

use super::*;

#[tokio::test]
async fn me_reports_who_and_whether_they_edit() {
    let app = server();
    let (s, _, _) = send(&app, get("/web/me", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = send(&app, get("/web/me", Some("climbid_session=made-up"))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let perry = signed_in(&app, PERRY).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&perry))).await;
    assert_eq!(json(&body), me_out(PERRY, "super_admin", true));
    let crag = signed_in(&app, CRAG).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&crag))).await;
    assert_eq!(json(&body), me_out(CRAG, "crag_admin", true));
    let friend = signed_in(&app, FRIEND).await;
    let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
    assert_eq!(json(&body), me_out(FRIEND, "regular", false));
}

#[tokio::test]
async fn web_sign_in_shares_the_per_address_limit() {
    let app = server();
    let from = |ip: &str| {
        let mut req = sign_in_req(PERRY, Some(ORIGIN));
        req.headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_str(ip).unwrap());
        let proxy: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(proxy));
        req
    };
    for i in 0..10 {
        let (s, _, body) = send(&app, from("198.51.100.7")).await;
        assert_eq!(s, StatusCode::OK, "attempt {i}: {body}");
    }
    let (s, h, body) = send(&app, from("198.51.100.7")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(json(&body)["error"]["code"], "busy");
    assert!(h.contains_key(header::RETRY_AFTER));
    let (s, _, _) = send(&app, from("203.0.113.20")).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn web_sign_in_limits_an_ipv6_network_not_each_address() {
    let app = server();
    let from = |ip: String| {
        let mut req = sign_in_req(PERRY, Some(ORIGIN));
        req.headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_str(&ip).unwrap());
        let proxy: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(proxy));
        req
    };
    // A new address in the same /64 each time still runs out.
    for i in 0..10 {
        let (s, _, body) = send(&app, from(format!("2001:db8:7:7::{:x}", i + 1))).await;
        assert_eq!(s, StatusCode::OK, "attempt {i}: {body}");
    }
    let (s, _, body) = send(&app, from("2001:db8:7:7:dead:beef:0:1".into())).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    // The next /64 over is someone else.
    let (s, _, _) = send(&app, from("2001:db8:7:8::1".into())).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn sign_out_ends_the_session_and_clears_the_cookie() {
    let app = server();
    let c = signed_in(&app, PERRY).await;
    let other_device = signed_in(&app, PERRY).await;
    let req = Request::delete("/web/session")
        .header(header::COOKIE, &c)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::empty())
        .unwrap();
    let (s, h, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let cleared = h[header::SET_COOKIE].to_str().unwrap();
    assert!(cleared.starts_with("climbid_session=;") && cleared.contains("Max-Age=0"));
    let (s, _, _) = send(&app, get("/web/me", Some(&c))).await;
    assert_eq!(
        s,
        StatusCode::UNAUTHORIZED,
        "replaying the old cookie fails"
    );
    let (s, _, _) = send(&app, get("/web/me", Some(&other_device))).await;
    assert_eq!(s, StatusCode::OK, "other sessions stay signed in");
    // Signing out with no session is harmless.
    let req = Request::delete("/web/session")
        .header(header::ORIGIN, ORIGIN)
        .body(Body::empty())
        .unwrap();
    let (s, _, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn sign_out_everywhere_ends_every_session_of_the_account() {
    let app = server();
    let c = signed_in(&app, PERRY).await;
    let other_device = signed_in(&app, PERRY).await;
    let friend = signed_in(&app, FRIEND).await;
    let req = |cookie: &str, origin: &str| {
        Request::delete("/web/session?everywhere=true")
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap()
    };
    // Not from our origin: refused, nothing ends.
    let (s, _, _) = send(&app, req(&c, EVIL)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&app, get("/web/me", Some(&other_device))).await;
    assert_eq!(s, StatusCode::OK);

    let (s, h, _) = send(&app, req(&c, ORIGIN)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(
        h[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    for (what, cookie) in [("this device", &c), ("other device", &other_device)] {
        let (s, _, _) = send(&app, get("/web/me", Some(cookie))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{what}");
    }
    let (s, _, _) = send(&app, get("/web/me", Some(&friend))).await;
    assert_eq!(s, StatusCode::OK, "other accounts stay signed in");
}
