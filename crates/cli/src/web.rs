//! The web app served next to the API: a sign-in page and web identify.
//!
//! The browser signs in with the Google button and trades the ID token at
//! `POST /web/session` for one of our sessions, kept in an `HttpOnly`,
//! `SameSite=Strict` cookie so page scripts never hold it. Every request that
//! changes something must also carry an `Origin` from `--web-origin`.
//!
//! None of these routes are part of the identify API contract: only the pages
//! served here call them. With no `--web-origin` they all answer 404.

use crate::auth::{SignInError, Who};
use crate::serve::{ApiError, IdentifyResponse, Server, SignInRequest, identify_as};
use axum::extract::State;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const COOKIE: &str = "climbid_session";
/// How long the browser keeps the session cookie.
const COOKIE_MAX_AGE_S: u32 = 30 * 24 * 3600;

const INDEX_HTML: &str = include_str!("../web/app/index.html");
const IDENTIFY_HTML: &str = include_str!("../web/app/identify.html");
const APP_CSS: &str = include_str!("../web/app/app.css");
const COMMON_JS: &str = include_str!("../web/app/common.js");
const INDEX_JS: &str = include_str!("../web/app/index.js");
const IDENTIFY_JS: &str = include_str!("../web/app/identify.js");

/// Pages may load Google's sign-in script and frame, and nothing else off-site.
const CSP: &str = "default-src 'self'; \
    script-src 'self' https://accounts.google.com/gsi/client; \
    style-src 'self' https://accounts.google.com/gsi/style; \
    frame-src https://accounts.google.com/gsi/; \
    connect-src 'self' https://accounts.google.com/gsi/; \
    img-src 'self' blob: data:; \
    base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

#[derive(Debug, Clone)]
pub struct WebConfig {
    /// Origins the pages are served from, e.g. `https://climbid.app`. Writes must
    /// carry one of these as their `Origin`.
    pub origins: Vec<String>,
    /// The Google web client ID the sign-in button uses.
    pub client_id: String,
}

impl WebConfig {
    pub fn new(origins: Vec<String>, client_id: String) -> Self {
        let origins = origins
            .into_iter()
            .map(|o| o.trim().trim_end_matches('/').to_string())
            .filter(|o| !o.is_empty())
            .collect();
        Self { origins, client_id }
    }

    /// `Secure` cookies unless every origin is plain-http localhost (local testing).
    fn secure(&self) -> bool {
        !self
            .origins
            .iter()
            .all(|o| o.starts_with("http://localhost") || o.starts_with("http://127.0.0.1"))
    }

    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|o| self.origins.iter().any(|a| a == o))
    }
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/", get(|s| page(s, INDEX_HTML)))
        .route("/identify", get(|s| page(s, IDENTIFY_HTML)))
        .route("/web/app.css", get(|s| asset(s, "text/css", APP_CSS)))
        .route(
            "/web/common.js",
            get(|s| asset(s, "text/javascript", COMMON_JS)),
        )
        .route(
            "/web/index.js",
            get(|s| asset(s, "text/javascript", INDEX_JS)),
        )
        .route(
            "/web/identify.js",
            get(|s| asset(s, "text/javascript", IDENTIFY_JS)),
        )
        .route("/web/config", get(config))
        .route("/web/session", post(sign_in).delete(sign_out))
        .route("/web/me", get(me))
        .route("/web/identify", post(identify))
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

fn web(st: &Server) -> Option<&WebConfig> {
    st.web.as_ref()
}

fn with_headers(mut r: Response, content_type: &'static str, html: bool) -> Response {
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    if html {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        // Google's sign-in popup needs to talk back to the page.
        h.insert(
            "cross-origin-opener-policy",
            HeaderValue::from_static("same-origin-allow-popups"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    r
}

async fn page(State(st): State<Arc<Server>>, html: &'static str) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    with_headers(html.into_response(), "text/html; charset=utf-8", true)
}

async fn asset(
    State(st): State<Arc<Server>>,
    content_type: &'static str,
    body: &'static str,
) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    with_headers(body.into_response(), content_type, false)
}

#[derive(Serialize)]
struct ConfigOut<'a> {
    google_client_id: &'a str,
}

async fn config(State(st): State<Arc<Server>>) -> Response {
    match web(&st) {
        Some(w) => Json(ConfigOut {
            google_client_id: &w.client_id,
        })
        .into_response(),
        None => not_found(),
    }
}

/// The session token in the request's cookie.
pub fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

/// The signed-in web user. `write`: the request changes something, so its
/// `Origin` must be one of ours too.
pub(crate) fn web_user(st: &Server, headers: &HeaderMap, write: bool) -> Result<Who, ApiError> {
    let w = web(st).ok_or_else(|| ApiError::bad_request("the web app is not set up"))?;
    if write && !w.origin_ok(headers) {
        return Err(ApiError::not_allowed());
    }
    let (_, accounts) = st
        .sign_in
        .as_ref()
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))?;
    cookie_token(headers)
        .and_then(|t| accounts.who(t))
        .ok_or_else(ApiError::unauthorized)
}

/// Like [`web_user`], for a request that changes the reference set: editors only.
#[allow(dead_code)] // used by the desk and capture routes
pub(crate) fn web_editor(st: &Server, headers: &HeaderMap) -> Result<Who, ApiError> {
    let who = web_user(st, headers, true)?;
    if who.editor {
        Ok(who)
    } else {
        Err(ApiError::not_allowed())
    }
}

#[derive(Serialize)]
struct MeOut {
    email: String,
    editor: bool,
}

fn cookie(w: &WebConfig, value: &str, max_age: u32) -> HeaderValue {
    let secure = if w.secure() { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .expect("cookie is ASCII")
}

async fn sign_in(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    body: Result<Json<SignInRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(w) = web(&st) else {
        return Ok(not_found());
    };
    if !w.origin_ok(&headers) {
        return Err(ApiError::not_allowed());
    }
    let Json(req) = body.map_err(|_| ApiError::bad_request("send {\"id_token\": \"...\"}"))?;
    let (google, accounts) = st
        .sign_in
        .as_ref()
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))?;
    let result = match google.verify(&req.id_token).await {
        Ok(claims) => accounts.sign_in(&claims),
        Err(e) => Err(e),
    };
    let token = match result {
        Ok((token, _)) => token,
        Err(SignInError::InvalidToken(m)) => {
            eprintln!("web session: refused token: {m}");
            return Err(ApiError::unauthorized());
        }
        Err(SignInError::NotAllowed) => {
            eprintln!("web session: account not invited");
            return Err(ApiError::not_allowed());
        }
        Err(SignInError::Internal(m)) => return Err(ApiError::internal(m)),
    };
    let who = accounts.who(&token).ok_or_else(ApiError::unauthorized)?;
    eprintln!("web session: signed in");
    let mut r = Json(MeOut {
        email: who.email,
        editor: who.editor,
    })
    .into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, cookie(w, &token, COOKIE_MAX_AGE_S));
    Ok(r)
}

async fn sign_out(State(st): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let Some(w) = web(&st) else {
        return not_found();
    };
    if !w.origin_ok(&headers) {
        return ApiError::not_allowed().into_response();
    }
    if let (Some((_, accounts)), Some(t)) = (st.sign_in.as_ref(), cookie_token(&headers)) {
        accounts.sign_out(t);
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut().insert(header::SET_COOKIE, cookie(w, "", 0));
    r
}

async fn me(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(not_found());
    }
    let who = web_user(&st, &headers, false)?;
    Ok(Json(MeOut {
        email: who.email,
        editor: who.editor,
    })
    .into_response())
}

async fn identify(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Json<IdentifyResponse>, ApiError> {
    let who = web_user(&st, &headers, true)?;
    // Same rate-limit bucket as the account's app sessions.
    let key: [u8; 32] = Sha256::digest(format!("google:{}", who.sub).as_bytes()).into();
    identify_as(st, key, mp).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Accounts;
    use crate::auth::testing::{CLIENT_ID, id_token, verifier};
    use crate::serve::tests::{assert_fits, fields, form, jpeg, near, reference};
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_project::identify::Index;
    use http_body_util::BodyExt;
    use std::path::{Path, PathBuf};
    use tower::ServiceExt;

    const ORIGIN: &str = "https://climbid.app";
    const EVIL: &str = "https://evil.example";
    const PERRY: &str = "perry@example.com"; // invited editor
    const FRIEND: &str = "friend@example.com"; // invited, not an editor
    const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";

    struct Opts {
        web: bool,
        origins: Vec<&'static str>,
        keep_dir: Option<PathBuf>,
        rate_per_hour: Option<u32>,
        references: bool,
    }

    impl Default for Opts {
        fn default() -> Self {
            Self {
                web: true,
                origins: vec!["https://climbid.app/"],
                keep_dir: None,
                rate_per_hour: None,
                references: false,
            }
        }
    }

    fn build(o: Opts) -> Router {
        let accounts = Accounts::open(
            Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap();
        let references = if o.references {
            vec![reference("wall", 7, Some(AREA))]
        } else {
            vec![]
        };
        let s = Server::new(
            Index { references },
            &["app-key".into()],
            o.keep_dir,
            150.0,
            1,
            o.rate_per_hour,
            Some((verifier(), accounts)),
        )
        .unwrap();
        let s = if o.web {
            let origins = o.origins.iter().map(|x| x.to_string()).collect();
            s.with_web(WebConfig::new(origins, CLIENT_ID.into()))
                .unwrap()
        } else {
            s
        };
        crate::serve::app(Arc::new(s))
    }

    fn server() -> Router {
        build(Opts::default())
    }

    async fn send(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8_lossy(&body).into())
    }

    fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
        let mut b = Request::get(path);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        b.body(Body::empty()).unwrap()
    }

    fn sign_in_body(token: &str, origin: Option<&str>) -> Request<Body> {
        let mut b = Request::post("/web/session").header(header::CONTENT_TYPE, "application/json");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(
            serde_json::json!({ "id_token": token }).to_string(),
        ))
        .unwrap()
    }

    fn sign_in_req(email: &str, origin: Option<&str>) -> Request<Body> {
        sign_in_body(&id_token(email, |_| {}), origin)
    }

    /// Signs `email` in from our origin and returns its `name=value` cookie.
    async fn signed_in(app: &Router, email: &str) -> String {
        let (s, h, body) = send(app, sign_in_req(email, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        session_cookie(&h)
    }

    fn session_cookie(h: &HeaderMap) -> String {
        h[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    fn identify_req(
        cookie: Option<&str>,
        origin: Option<&str>,
        photo: Option<&[u8]>,
        fs: &[(&str, &str)],
    ) -> Request<Body> {
        let (ct, body) = form(photo, fs);
        let mut b = Request::post("/web/identify").header(header::CONTENT_TYPE, ct);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body)).unwrap()
    }

    fn json(body: &str) -> serde_json::Value {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
    }

    // ---- Turned off ----

    #[tokio::test]
    async fn every_web_route_is_404_when_the_web_app_is_off() {
        let app = build(Opts {
            web: false,
            ..Default::default()
        });
        for path in [
            "/",
            "/identify",
            "/web/app.css",
            "/web/common.js",
            "/web/index.js",
            "/web/identify.js",
            "/web/config",
            "/web/me",
        ] {
            let (s, _, _) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
        let (s, _, _) = send(&app, sign_in_req(PERRY, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // The API itself is unaffected.
        let (s, _, _) = send(&app, get("/v1/health", None)).await;
        assert_eq!(s, StatusCode::OK);
    }

    #[test]
    fn web_needs_sign_in_and_an_origin() {
        let bare = || {
            Server::new(
                Index { references: vec![] },
                &["k".into()],
                None,
                150.0,
                1,
                None,
                None,
            )
            .unwrap()
        };
        assert!(
            bare()
                .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
                .is_err(),
            "no sign-in"
        );
        let accounts = Accounts::open(Path::new(":memory:"), &[PERRY.into()], &[]).unwrap();
        let s = Server::new(
            Index { references: vec![] },
            &[],
            None,
            150.0,
            1,
            None,
            Some((verifier(), accounts)),
        )
        .unwrap();
        assert!(
            s.with_web(WebConfig::new(vec![" ".into()], CLIENT_ID.into()))
                .is_err(),
            "blank origin"
        );
    }

    // ---- Pages and assets ----

    #[tokio::test]
    async fn pages_carry_security_headers() {
        let app = server();
        for path in ["/", "/identify"] {
            let (s, h, body) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::OK, "{path}");
            assert!(body.contains("ClimbID"), "{path}");
            assert_eq!(h[header::CONTENT_TYPE], "text/html; charset=utf-8");
            let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            assert!(csp.contains("default-src 'self'"));
            assert!(csp.contains("frame-ancestors 'none'"));
            assert!(csp.contains("script-src 'self' https://accounts.google.com/gsi/client;"));
            assert!(!csp.contains("unsafe-inline"), "no inline script or style");
            assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(h["x-content-type-options"], "nosniff");
            assert_eq!(h[header::REFERRER_POLICY], "same-origin");
            assert_eq!(h["cross-origin-opener-policy"], "same-origin-allow-popups");
        }
    }

    #[tokio::test]
    async fn pages_have_no_inline_scripts_or_handlers() {
        // The CSP forbids them; this catches one before a browser silently drops it.
        for html in [INDEX_HTML, IDENTIFY_HTML] {
            for tag in html.split("<script").skip(1) {
                assert!(
                    tag.trim_start().starts_with("src="),
                    "inline <script>: {tag}"
                );
            }
            assert!(!html.contains(" onclick="), "inline handler");
            assert!(!html.contains("<style"), "inline style block");
        }
    }

    #[tokio::test]
    async fn assets_have_their_types() {
        let app = server();
        for (path, ty) in [
            ("/web/app.css", "text/css"),
            ("/web/common.js", "text/javascript"),
            ("/web/index.js", "text/javascript"),
            ("/web/identify.js", "text/javascript"),
        ] {
            let (s, h, body) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::OK, "{path}");
            assert_eq!(h[header::CONTENT_TYPE], ty, "{path}");
            assert_eq!(h["x-content-type-options"], "nosniff");
            assert!(!body.is_empty());
        }
    }

    #[tokio::test]
    async fn config_gives_the_client_id_and_nothing_secret() {
        let (s, _, body) = send(&server(), get("/web/config", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            json(&body),
            serde_json::json!({ "google_client_id": CLIENT_ID })
        );
    }

    // ---- Sign-in ----

    #[tokio::test]
    async fn sign_in_sets_a_locked_down_cookie() {
        let app = server();
        let (s, h, body) = send(&app, sign_in_req("Perry@Example.com", Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": PERRY, "editor": true })
        );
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

    // ---- Session and roles ----

    #[tokio::test]
    async fn me_reports_who_and_whether_they_edit() {
        let app = server();
        let (s, _, _) = send(&app, get("/web/me", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _, _) = send(&app, get("/web/me", Some("climbid_session=made-up"))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let perry = signed_in(&app, PERRY).await;
        let (_, _, body) = send(&app, get("/web/me", Some(&perry))).await;
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": PERRY, "editor": true })
        );
        let friend = signed_in(&app, FRIEND).await;
        let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": FRIEND, "editor": false })
        );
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
    async fn editor_check_needs_an_editor_and_our_origin() {
        let app_server = |_: ()| {
            let accounts = Accounts::open(
                Path::new(":memory:"),
                &[PERRY.into(), FRIEND.into()],
                &[PERRY.into()],
            )
            .unwrap();
            Server::new(
                Index { references: vec![] },
                &[],
                None,
                150.0,
                1,
                None,
                Some((verifier(), accounts)),
            )
            .unwrap()
            .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
            .unwrap()
        };
        let st = app_server(());
        let (_, accounts) = st.sign_in.as_ref().unwrap();
        let open = |email: &str| {
            let claims = crate::auth::GoogleClaims {
                sub: format!("sub-{email}"),
                email: Some(email.into()),
                email_verified: Some(true),
            };
            accounts.sign_in(&claims).unwrap().0
        };
        let headers = |token: &str, origin: &str| {
            let mut h = HeaderMap::new();
            h.insert(
                header::COOKIE,
                HeaderValue::from_str(&format!("{COOKIE}={token}")).unwrap(),
            );
            h.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            h
        };
        let perry = open(PERRY);
        let friend = open(FRIEND);
        assert_eq!(
            web_editor(&st, &headers(&perry, ORIGIN)).unwrap().email,
            PERRY
        );
        assert_eq!(
            web_editor(&st, &headers(&friend, ORIGIN))
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            web_editor(&st, &headers(&perry, EVIL)).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            web_editor(&st, &headers("made-up", ORIGIN))
                .unwrap_err()
                .status,
            StatusCode::UNAUTHORIZED
        );
        // A read doesn't need the origin; a write does.
        assert!(web_user(&st, &headers(&friend, EVIL), false).is_ok());
        assert!(web_user(&st, &headers(&friend, EVIL), true).is_err());
    }

    // ---- Web identify ----

    #[tokio::test]
    async fn web_identify_finds_the_wall_and_its_lines() {
        let app = build(Opts {
            references: true,
            ..Default::default()
        });
        let c = signed_in(&app, FRIEND).await; // identify needs no editor
        let fix = near();
        let (s, _, body) = send(
            &app,
            identify_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &fields(&fix)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v = json(&body);
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["status"], "match");
        assert_eq!(v["area_uuid"], AREA);
        assert!(!v["climbs"].as_array().unwrap().is_empty());
        assert_eq!(v["photo_kept"], false);
    }

    #[tokio::test]
    async fn web_identify_takes_only_the_cookie_and_the_api_only_the_bearer() {
        let app = build(Opts {
            references: true,
            ..Default::default()
        });
        let c = signed_in(&app, PERRY).await;
        let token = c.trim_start_matches("climbid_session=").to_string();

        // No session at all.
        let (s, _, _) = send(&app, identify_req(None, Some(ORIGIN), Some(&jpeg(7)), &[])).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // The app's API key or a bearer session isn't a web session.
        for bearer in ["app-key", token.as_str()] {
            let (ct, body) = form(Some(&jpeg(7)), &[]);
            let req = Request::post("/web/identify")
                .header(header::CONTENT_TYPE, ct)
                .header(header::ORIGIN, ORIGIN)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::from(body))
                .unwrap();
            let (s, _, _) = send(&app, req).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED);
        }
        // And the API ignores the cookie, so another site can't ride it there.
        let (ct, body) = form(Some(&jpeg(7)), &[]);
        let req = Request::post("/v1/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::COOKIE, &c)
            .body(Body::from(body))
            .unwrap();
        let (s, _, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn web_identify_refuses_bad_uploads() {
        let app = build(Opts {
            references: true,
            ..Default::default()
        });
        let c = signed_in(&app, PERRY).await;
        type Case = (Option<Vec<u8>>, Vec<(&'static str, &'static str)>);
        let cases: Vec<Case> = vec![
            (None, vec![]),                                       // no photo
            (Some(b"not a jpeg".to_vec()), vec![]),               // not a JPEG
            (Some(jpeg(7)), vec![("lat", "43.4")]),               // lat without lng
            (Some(jpeg(7)), vec![("lat", "91"), ("lng", "-89")]), // out of range
            (Some(jpeg(7)), vec![("lat", "x"), ("lng", "-89")]),  // not a number
        ];
        for (photo, fs) in cases {
            let (s, _, body) = send(
                &app,
                identify_req(Some(&c), Some(ORIGIN), photo.as_deref(), &fs),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{fs:?}: {body}");
            assert_fits("Error", &json(&body));
        }
    }

    #[tokio::test]
    async fn web_identify_never_keeps_the_photo_unless_opted_in() {
        let dir = tempfile::tempdir().unwrap();
        let app = build(Opts {
            references: true,
            keep_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        });
        let c = signed_in(&app, PERRY).await;
        let fix = near();
        for extra in [
            vec![],
            vec![("keep_photo", "false")],
            vec![("keep_photo", "yes")],
        ] {
            let mut fs = fields(&fix);
            fs.extend(extra);
            let (s, _, body) = send(
                &app,
                identify_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &fs),
            )
            .await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(json(&body)["photo_kept"], false);
        }
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "nothing written without opt-in"
        );
    }

    #[tokio::test]
    async fn web_identify_counts_against_the_account_rate_limit() {
        let app = build(Opts {
            rate_per_hour: Some(1),
            ..Default::default()
        });
        let c = signed_in(&app, PERRY).await;
        // A burst of 10, then busy with a long wait.
        let mut last = (StatusCode::OK, HeaderMap::new(), String::new());
        for _ in 0..11 {
            last = send(
                &app,
                identify_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &[]),
            )
            .await;
        }
        assert_eq!(last.0, StatusCode::SERVICE_UNAVAILABLE, "{}", last.2);
        assert!(
            last.1[header::RETRY_AFTER]
                .to_str()
                .unwrap()
                .parse::<u32>()
                .unwrap()
                > 3000
        );
        // A second browser session for the same account shares the bucket.
        let c2 = signed_in(&app, PERRY).await;
        let (s, _, _) = send(
            &app,
            identify_req(Some(&c2), Some(ORIGIN), Some(&jpeg(7)), &[]),
        )
        .await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        // Another account has its own.
        let f = signed_in(&app, FRIEND).await;
        let (s, _, _) = send(
            &app,
            identify_req(Some(&f), Some(ORIGIN), Some(&jpeg(7)), &[]),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }

    // ---- Cookies ----

    #[test]
    fn cookie_parsing() {
        let h = |v: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(header::COOKIE, HeaderValue::from_static(v));
            h
        };
        assert_eq!(
            cookie_token(&h("a=1; climbid_session=abc ; b=2")),
            Some("abc")
        );
        assert_eq!(cookie_token(&h("climbid_session=abc")), Some("abc"));
        assert_eq!(cookie_token(&h("climbid_session=")), None);
        assert_eq!(cookie_token(&h("other_climbid_session=abc")), None);
        assert_eq!(cookie_token(&h("climbid_sessionx=abc")), None);
        assert_eq!(cookie_token(&HeaderMap::new()), None);
        // Two Cookie headers (HTTP/2 splits them).
        let mut two = HeaderMap::new();
        two.append(header::COOKIE, HeaderValue::from_static("a=1"));
        two.append(
            header::COOKIE,
            HeaderValue::from_static("climbid_session=xyz"),
        );
        assert_eq!(cookie_token(&two), Some("xyz"));
    }
}
