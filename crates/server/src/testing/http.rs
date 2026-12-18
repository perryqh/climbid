//! A test server and the requests a browser sends it: sign-in, cookies, JSON.

use crate::auth::testing::{CLIENT_ID, id_token, verifier};
use crate::serve::Server;
use crate::testing::photos::{Part, form_with, reference};
use crate::web::WebConfig;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use climbid_engine_matcher::identify::Index;
use climbid_engine_store::accounts::Accounts;
use http_body_util::BodyExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

pub const ORIGIN: &str = "https://climbid.app";
pub const EVIL: &str = "https://evil.example";
pub const PERRY: &str = "perry@example.com"; // super admin (the first editor)
pub const CRAG: &str = "crag@example.com"; // crag admin: edits, can't manage people
pub const FRIEND: &str = "friend@example.com"; // regular: identify only
pub const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";

pub struct Opts {
    pub web: bool,
    pub origins: Vec<&'static str>,
    pub keep_dir: Option<PathBuf>,
    pub rate_per_hour: Option<u32>,
    pub references: bool,
    pub storage: Option<climbid_engine_store::storage::Storage>,
    /// The extraction module served: [`TEST_MODULE`] unless set.
    pub extract: Option<crate::extract_module::ExtractModule>,
    /// Photo coaching after a miss (see `testing::coach`); needs `web`.
    pub coach: Option<crate::coach::Coach>,
}

/// A stand-in extraction module: empty JS glue and the smallest valid wasm,
/// gzipped, as the real one is served.
pub const TEST_MODULE: crate::extract_module::ExtractModule = crate::extract_module::ExtractModule {
    version: "0123456789abcdef",
    js: b"export default async function init() {}\n",
    wasm_gz: b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\x63\x48\x2c\xce\x65\x64\x60\x60\x00\x00\xce\x33\x4b\x1c\x08\x00\x00\x00",
};

impl Default for Opts {
    fn default() -> Self {
        Self {
            web: true,
            origins: vec!["https://climbid.app/"],
            keep_dir: None,
            rate_per_hour: None,
            references: false,
            storage: None,
            extract: Some(TEST_MODULE),
            coach: None,
        }
    }
}

pub fn build(o: Opts) -> Router {
    let accounts = test_accounts();
    let db = accounts.path().to_path_buf();
    let references = if o.references {
        vec![reference("wall", 7, Some(AREA))]
    } else {
        vec![]
    };
    let s = Server::new(
        Index { references },
        &["app-key".into()],
        o.keep_dir.clone(),
        150.0,
        1,
        o.rate_per_hour,
        Some((verifier(), accounts)),
    )
    .unwrap()
    .with_extract_module(o.extract);
    let s = match o.storage {
        Some(st) => s.with_storage(st, climbid_engine_store::storage::Retention::default()),
        None => s,
    };
    let s = if o.web {
        let origins = o
            .origins
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        let photos = o.keep_dir.as_ref().map(|k| k.join("reports"));
        let reports = climbid_engine_store::reports::Reports::open(&db, photos).unwrap();
        s.with_web(WebConfig::new(origins, CLIENT_ID.into()))
            .unwrap()
            .with_reports(reports)
            .unwrap()
    } else {
        s
    };
    let s = match o.coach {
        Some(c) => s.with_coach(c).unwrap(),
        None => s,
    };
    crate::serve::app(Arc::new(s))
}

pub fn server() -> Router {
    build(Opts::default())
}

/// PERRY super admin, CRAG crag admin, FRIEND regular.
pub fn test_accounts() -> Accounts {
    with_test_roles(Accounts::temp(
        &[PERRY.into(), CRAG.into(), FRIEND.into()],
        &[PERRY.into()],
    ))
}

/// As [`test_accounts`], in the database file at `db`, which the desk,
/// suggestions and reports under test open too.
pub fn test_accounts_at(db: &Path) -> Accounts {
    with_test_roles(
        Accounts::open(
            db,
            &[PERRY.into(), CRAG.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap(),
    )
}

pub fn with_test_roles(a: Accounts) -> Accounts {
    a.set_role(
        a.by(PERRY),
        CRAG,
        climbid_engine_store::accounts::Role::CragAdmin,
    )
    .unwrap();
    a.set_areas(
        a.by(PERRY),
        CRAG,
        &[climbid_engine_store::accounts::ALL_CRAGS.into()],
    )
    .unwrap();
    a
}

pub async fn send(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into())
}

pub fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::empty()).unwrap()
}

pub fn sign_in_body(token: &str, origin: Option<&str>) -> Request<Body> {
    let mut b = Request::post("/web/session").header(header::CONTENT_TYPE, "application/json");
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(
        serde_json::json!({ "id_token": token }).to_string(),
    ))
    .unwrap()
}

pub fn sign_in_req(email: &str, origin: Option<&str>) -> Request<Body> {
    sign_in_body(&id_token(email, |_| {}), origin)
}

/// Signs `email` in from our origin and returns its `name=value` cookie.
pub async fn signed_in(app: &Router, email: &str) -> String {
    let (s, h, body) = send(app, sign_in_req(email, Some(ORIGIN))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    session_cookie(&h)
}

pub fn session_cookie(h: &HeaderMap) -> String {
    h[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

pub fn identify_req(
    cookie: Option<&str>,
    origin: Option<&str>,
    photo: Option<&[u8]>,
    fs: &[(&str, &str)],
) -> Request<Body> {
    let parts: Vec<Part> = photo.map(Part::photo).into_iter().collect();
    identify_parts_req(cookie, origin, &parts, fs)
}

/// [`identify_req`] with any file parts, such as features instead of the photo.
pub fn identify_parts_req(
    cookie: Option<&str>,
    origin: Option<&str>,
    parts: &[Part],
    fs: &[(&str, &str)],
) -> Request<Body> {
    let (ct, body) = form_with(parts, fs);
    let mut b = Request::post("/web/identify").header(header::CONTENT_TYPE, ct);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body)).unwrap()
}

pub fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

pub fn admin_req(
    method: &str,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    body: Option<serde_json::Value>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}
