//! "Ask what went wrong" after a miss, end to end: the offer, the photo check,
//! the caps, failures, and that nothing of the photo stays.

use axum::body::Body;
use axum::http::header;
use axum::http::{Request, StatusCode};
use climbid_engine_server::coach::Limits;
use climbid_engine_server::testing::coach::{Scripted, coach};
use climbid_engine_server::testing::http::{
    CRAG, EVIL, FRIEND, ORIGIN, Opts, build, json, send, signed_in,
};
use climbid_engine_server::testing::photos::{form, jpeg};
use std::sync::Arc;

const ADVICE: &str = "A tree covers most of the wall. Step left so it's out of the frame.";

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

fn app_with(
    advisor: &Arc<Scripted>,
    limits: Limits,
    keep: Option<&std::path::Path>,
) -> axum::Router {
    build(Opts {
        references: true,
        keep_dir: keep.map(std::path::Path::to_path_buf),
        coach: Some(coach(advisor.clone(), limits)),
        ..Default::default()
    })
}

fn app(advisor: &Arc<Scripted>) -> axum::Router {
    app_with(advisor, Limits::default(), None)
}

async fn identify(app: &axum::Router, cookie: &str, photo: &[u8]) -> serde_json::Value {
    let (s, _, body) = send(app, post("/web/identify", cookie, ORIGIN, photo, &[])).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    json(&body)
}

async fn ask(
    app: &axum::Router,
    cookie: &str,
    photo: &[u8],
    rid: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    send(
        app,
        post(
            "/web/identify/coach",
            cookie,
            ORIGIN,
            photo,
            &[("request_id", rid)],
        ),
    )
    .await
}

fn rid(r: &serde_json::Value) -> &str {
    r["request_id"].as_str().unwrap()
}

#[tokio::test]
async fn a_miss_offers_coaching_and_the_photo_goes_out_only_when_asked() {
    let advisor = Scripted::new(Some(ADVICE));
    let keep = tempfile::tempdir().unwrap();
    let app = app_with(&advisor, Limits::default(), Some(keep.path()));
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99); // not the reference wall
    let r = identify(&app, &c, &photo).await;
    assert_ne!(r["status"], "match", "{r}");
    assert_eq!(r["coach_left"], 5, "{r}");
    // The answer alone sends nothing anywhere.
    assert!(advisor.asks().is_empty());

    let (s, _, body) = ask(&app, &c, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({ "advice": ADVICE, "left_today": 4 })
    );
    let asks = advisor.asks();
    assert_eq!(asks.len(), 1);
    // The answer's own hint goes along, and the photo is sent small.
    assert_eq!(asks[0].retake, r["retake"].as_str());
    let shown = image::load_from_memory(&asks[0].jpeg).unwrap();
    assert!(shown.width().max(shown.height()) <= 1024);
    // Once per answer.
    let (s, _, body) = ask(&app, &c, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::GONE, "{body}");
    assert_eq!(advisor.asks().len(), 1);
    // Nothing of the photo or the advice was written.
    assert_eq!(std::fs::read_dir(keep.path()).unwrap().count(), 0);
    // Coaching didn't use up "keep this photo".
    let (s, _, body) = send(
        &app,
        post(
            "/web/identify/keep",
            &c,
            ORIGIN,
            &photo,
            &[("request_id", rid(&r))],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_server_without_a_coach_offers_none_and_refuses_the_route() {
    let app = build(Opts {
        references: true,
        ..Default::default()
    });
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &c, &photo).await;
    assert!(r.get("coach_left").is_none(), "{r}");
    let (s, _, body) = ask(&app, &c, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn a_match_offers_no_coaching_and_cant_be_coached() {
    let advisor = Scripted::new(Some(ADVICE));
    let app = app(&advisor);
    let c = signed_in(&app, FRIEND).await;
    let photo = jpeg(7); // the reference wall
    let r = identify(&app, &c, &photo).await;
    assert_eq!(r["status"], "match", "{r}");
    assert!(r.get("coach_left").is_none(), "{r}");
    let (s, _, body) = ask(&app, &c, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::GONE, "{body}");
    assert!(advisor.asks().is_empty());
}

#[tokio::test]
async fn only_the_same_account_with_the_same_photo_from_the_page_may_ask() {
    let advisor = Scripted::new(Some(ADVICE));
    let app = app(&advisor);
    let me = signed_in(&app, FRIEND).await;
    let them = signed_in(&app, CRAG).await;
    let photo = jpeg(99);
    let r = identify(&app, &me, &photo).await;
    identify(&app, &them, &jpeg(98)).await;
    // Someone else's answer looks like none at all.
    let (s, _, body) = ask(&app, &them, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::GONE, "{body}");
    // Another photo.
    let (s, _, body) = ask(&app, &me, &jpeg(98), rid(&r)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    // Not an id identify gives.
    let (s, _, body) = ask(&app, &me, &photo, "../../etc").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    // Another site's page.
    let (s, _, _) = send(
        &app,
        post(
            "/web/identify/coach",
            &me,
            EVIL,
            &photo,
            &[("request_id", rid(&r))],
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Not signed in.
    let (s, _, _) = ask(&app, "", &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(advisor.asks().is_empty());
    // And the right ask still works after all that.
    let (s, _, body) = ask(&app, &me, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_daily_allowance_is_per_account() {
    let advisor = Scripted::new(Some(ADVICE));
    let limits = Limits {
        per_day: 1,
        monthly_usd: 2.0,
    };
    let app = app_with(&advisor, limits, None);
    let me = signed_in(&app, FRIEND).await;
    let (a, b) = (jpeg(99), jpeg(98));
    let first = identify(&app, &me, &a).await;
    let second = identify(&app, &me, &b).await;
    assert_eq!(second["coach_left"], 1);
    let (s, _, body) = ask(&app, &me, &a, rid(&first)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["left_today"], 0);
    // Used up for today: refused before the model is asked, with when to retry.
    let (s, headers, body) = ask(&app, &me, &b, rid(&second)).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(json(&body)["error"]["code"], "limit");
    let wait: u32 = headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((86_000..=86_400).contains(&wait), "{wait}");
    assert_eq!(advisor.asks().len(), 1);
    // A new answer says so up front.
    assert_eq!(identify(&app, &me, &b).await["coach_left"], 0);
    // Someone else still has theirs.
    let them = signed_in(&app, CRAG).await;
    let r = identify(&app, &them, &a).await;
    assert_eq!(r["coach_left"], 1);
    let (s, _, body) = ask(&app, &them, &a, rid(&r)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_monthly_cap_rests_coaching_for_everyone_before_spending() {
    let advisor = Scripted::new(Some(ADVICE));
    // Each answer here bills 1,600 + 150 tokens: 235 millionths of a dollar on
    // Haiku. The worst case for the next is 812, so $0.0011 allows one.
    let limits = Limits {
        per_day: 5,
        monthly_usd: 0.0011,
    };
    let app = app_with(&advisor, limits, None);
    let me = signed_in(&app, FRIEND).await;
    let them = signed_in(&app, CRAG).await;
    let r = identify(&app, &me, &jpeg(99)).await;
    assert_eq!(r["coach_left"], 5);
    let (s, _, body) = ask(&app, &me, &jpeg(99), rid(&r)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // 235 spent; 235 + 812 is under 1,100, so one more fits.
    let r = identify(&app, &them, &jpeg(98)).await;
    let (s, _, body) = ask(&app, &them, &jpeg(98), rid(&r)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // 470 + 812 is over: rested, for everyone, without asking the model.
    let r = identify(&app, &me, &jpeg(97)).await;
    assert_eq!(r["coach_left"], 0, "{r}");
    let (s, headers, body) = ask(&app, &me, &jpeg(97), rid(&r)).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(json(&body)["error"]["code"], "resting");
    assert!(headers.contains_key(header::RETRY_AFTER));
    assert_eq!(advisor.asks().len(), 2);
}

#[tokio::test]
async fn a_failed_answer_costs_nothing_and_can_be_asked_again() {
    let advisor = Scripted::new(None);
    let app = app(&advisor);
    let me = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &me, &photo).await;
    let (s, _, body) = ask(&app, &me, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(json(&body)["error"]["code"], "upstream");
    // Nothing used up: the allowance and the answer are both still there.
    *advisor.advice.lock().unwrap() = Some(ADVICE.into());
    let (s, _, body) = ask(&app, &me, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["left_today"], 4);
}

#[tokio::test]
async fn empty_advice_is_a_failure_not_a_blank_answer() {
    let advisor = Scripted::new(Some("  \n "));
    let app = app(&advisor);
    let me = signed_in(&app, FRIEND).await;
    let photo = jpeg(99);
    let r = identify(&app, &me, &photo).await;
    let (s, _, body) = ask(&app, &me, &photo, rid(&r)).await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{body}");
}
