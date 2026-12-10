//! Identify counters and the health page, end to end.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_server::health::*;
use climbid_engine_server::serve::Server;
use climbid_engine_server::testing::health::*;
use climbid_engine_server::testing::http::*;
use climbid_engine_server::testing::photos::*;
use std::sync::Arc;

// ---- The route ----

#[tokio::test]
async fn only_super_admins_see_health() {
    let st = web_server(Index { references: vec![] }, &["*"], None, true);
    let app = climbid_engine_server::serve::app(st);
    let (s, _, _) = send(&app, get("/web/health", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out");
    for who in [FRIEND, CRAG] {
        let c = signed_in(&app, who).await;
        let (s, _, body) = send(&app, get("/web/health", Some(&c))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{who}: {body}");
        assert!(body.contains("only super admins"), "{body}");
    }
    let c = signed_in(&app, PERRY).await;
    let (s, h, body) = send(&app, get("/web/health", Some(&c))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    let v = json(&body);
    assert_eq!(v["last_day"]["requests"], 0);
    assert_eq!(v["days"].as_array().unwrap().len(), DAYS_SHOWN as usize);
    assert_eq!(v["reports"]["walls"], serde_json::json!([]));
    assert_eq!(v["live"]["references"], 0);
    assert_eq!(v["live"]["slots_free"], 1);
    // The page itself is static; it sends anyone else home.
    let (s, h, _) = send(&app, get("/health", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'self'")
    );
}

#[tokio::test]
async fn no_health_routes_without_the_web_app() {
    let st = Arc::new(
        Server::new(
            Index { references: vec![] },
            &["k".into()],
            None,
            150.0,
            1,
            None,
            None,
        )
        .unwrap(),
    );
    let app = climbid_engine_server::serve::app(st);
    for p in ["/health", "/web/health", "/web/health.js"] {
        let (s, _, _) = send(&app, get(p, None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{p}");
    }
}

fn web_identify(cookie: &str, photo: &[u8], fs: &[(&str, &str)]) -> Request<Body> {
    let (ct, body) = form(Some(photo), fs);
    Request::post("/web/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn identifies_are_counted_with_no_trace_of_who_or_where() {
    let wall = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";
    let st = web_server(
        Index {
            references: vec![reference("wall", 7, Some(wall))],
        },
        &["*"],
        None,
        true,
    );
    let app = climbid_engine_server::serve::app(st.clone());
    let friend = signed_in(&app, FRIEND).await;
    let fix = near();

    // An answer: counted with its time.
    let (s, _, body) = send(&app, web_identify(&friend, &jpeg(7), &fields(&fix))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let rid = json(&body)["request_id"].as_str().unwrap().to_string();
    // Not a JPEG: refused.
    let (s, _, _) = send(&app, web_identify(&friend, b"GIF89a", &[])).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Every slot taken: busy.
    {
        let _held = climbid_engine_server::testing::wait::hold_slots(&st).await;
        let (s, _, _) = send(&app, web_identify(&friend, &jpeg(7), &[])).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    }
    // Signed out never reaches identify, so isn't counted.
    let (ct, b) = form(Some(&jpeg(7)), &[]);
    let req = Request::post("/web/identify")
        .header(header::CONTENT_TYPE, ct)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(b))
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::UNAUTHORIZED);

    let perry = signed_in(&app, PERRY).await;
    let (s, _, body) = send(&app, get("/web/health", Some(&perry))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    let w = &v["last_hour"];
    assert_eq!(w["requests"], 3, "{w}");
    assert_eq!(w["matched"], 1);
    assert_eq!(w["refused"], 1);
    assert_eq!(w["busy"], 1);
    assert_eq!(w["match_rate"], 1.0);
    assert!(w["p50_ms"].as_u64().is_some(), "the answer was timed: {w}");
    assert_eq!(
        v["week_ms"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap())
            .sum::<u64>(),
        1
    );
    assert_eq!(v["live"]["references"], 1);
    // Counters only: nothing that leads back to the climber or the photo.
    for secret in [FRIEND, rid.as_str(), &fix[0].1, &fix[1].1, wall] {
        assert!(!body.contains(secret), "{secret} leaked: {body}");
    }
}

#[tokio::test]
async fn reports_per_wall_reach_the_page() {
    let st = web_server(Index { references: vec![] }, &["*"], None, true);
    let r = st.reports().unwrap();
    let area = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";
    for _ in 0..2 {
        r.add(
            &climbid_engine_server::reports::NewReport {
                reporter: Some(r.uid(FRIEND)),
                request_id: "3f9c2a7e61b04d0c".into(),
                what: "wrong_wall".into(),
                status: "match".into(),
                area_uuid: Some(area.into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    }
    let app = climbid_engine_server::serve::app(st);
    let c = signed_in(&app, PERRY).await;
    let (_, _, body) = send(&app, get("/web/health", Some(&c))).await;
    let v = json(&body);
    let walls = v["reports"]["walls"].as_array().unwrap();
    assert_eq!(walls.len(), 1, "{body}");
    assert_eq!(walls[0]["area_uuid"], area);
    assert_eq!(walls[0]["total"], 2);
    assert_eq!(
        walls[0]["weeks"].as_array().unwrap().last().unwrap(),
        2,
        "this week is last"
    );
    assert!(
        !body.contains(FRIEND),
        "who reported stays on the reports page"
    );
}
