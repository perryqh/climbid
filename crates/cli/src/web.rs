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
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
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

/// The desk at `/desk/`, when the server has one: editors only. Reads need an
/// editor's session; writes also need our `Origin`. A signed-out visit to the
/// page goes to the sign-in page.
pub fn desk_routes(st: &Arc<Server>) -> Router<Arc<Server>> {
    let Some(desk) = st.desk.clone() else {
        return Router::new();
    };
    crate::desk::app_at::<Arc<Server>>(desk, "/desk")
        .route("/desk", get(|| async { Redirect::permanent("/desk/") }))
        .route_layer(middleware::from_fn_with_state(st.clone(), desk_guard))
}

async fn desk_guard(State(st): State<Arc<Server>>, req: Request, next: Next) -> Response {
    let read = req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
    let page = read && (req.uri().path() == "/desk/" || req.uri().path() == "/desk");
    let who = if read {
        web_user(&st, req.headers(), false)
    } else {
        web_editor(&st, req.headers())
    };
    match who {
        Ok(w) if w.editor => {}
        Ok(_) => return ApiError::not_allowed().into_response(),
        Err(_) if page => return Redirect::to("/").into_response(),
        Err(e) => return e.into_response(),
    }
    let image = req.uri().path().ends_with("/image");
    let mut r = next.run(req).await;
    let html = r
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/html"));
    let h = r.headers_mut();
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
            HeaderValue::from_static(DESK_CSP),
        );
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    // Reference photos are private: only the browser may cache them. Lines change
    // with every save, so nothing else is cached at all.
    let cache = if image {
        "private, max-age=3600"
    } else if html {
        "no-cache"
    } else {
        "no-store"
    };
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    r
}

/// The desk page loads nothing from other sites.
const DESK_CSP: &str = "default-src 'self'; img-src 'self' blob: data:; \
    base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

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
    use crate::serve::tests::{AT, assert_fits, fields, form, jpeg, near, reference};
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_project::identify::Index;
    use climbid_engine_topo::photo::PhotoFacts;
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

    /// `photo` with an EXIF APP1 segment holding only a GPS position, the way a
    /// phone's camera app writes it.
    fn with_exif_gps(photo: &[u8], [lat, lng]: [f64; 2]) -> Vec<u8> {
        let rationals = |v: f64| {
            let v = v.abs();
            let (d, m) = (v.trunc(), (v.fract() * 60.0).trunc());
            let s = ((v * 3600.0 - d * 3600.0 - m * 60.0) * 10_000.0).round() as u32;
            [(d as u32, 1u32), (m as u32, 1), (s, 10_000)]
        };
        let entry = |tag: u16, kind: u16, count: u32, value: [u8; 4]| {
            let mut e = tag.to_be_bytes().to_vec();
            e.extend_from_slice(&kind.to_be_bytes());
            e.extend_from_slice(&count.to_be_bytes());
            e.extend_from_slice(&value);
            e
        };
        let ascii = |c: u8| [c, 0, 0, 0];
        // Big-endian TIFF: IFD0 at 8 (one entry pointing at the GPS IFD at 26), the
        // GPS IFD (four entries), then latitude at 80 and longitude at 104.
        let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
        tiff.extend_from_slice(&1u16.to_be_bytes());
        tiff.extend(entry(0x8825, 4, 1, 26u32.to_be_bytes()));
        tiff.extend_from_slice(&[0; 4]);
        tiff.extend_from_slice(&4u16.to_be_bytes());
        tiff.extend(entry(1, 2, 2, ascii(if lat < 0.0 { b'S' } else { b'N' })));
        tiff.extend(entry(2, 5, 3, 80u32.to_be_bytes()));
        tiff.extend(entry(3, 2, 2, ascii(if lng < 0.0 { b'W' } else { b'E' })));
        tiff.extend(entry(4, 5, 3, 104u32.to_be_bytes()));
        tiff.extend_from_slice(&[0; 4]);
        assert_eq!(tiff.len(), 80);
        for v in [lat, lng] {
            for (n, d) in rationals(v) {
                tiff.extend_from_slice(&n.to_be_bytes());
                tiff.extend_from_slice(&d.to_be_bytes());
            }
        }
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = photo[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        out.extend(app1);
        out.extend_from_slice(&photo[2..]);
        out
    }

    #[test]
    fn the_exif_helper_writes_a_position_the_server_reads() {
        for at in [AT, [-33.8568, 151.2153]] {
            let facts = PhotoFacts::from_bytes(&with_exif_gps(&jpeg(7), at)).unwrap();
            assert_eq!(facts.gps, Some(at));
        }
        assert_eq!(PhotoFacts::from_bytes(&jpeg(7)).unwrap().gps, None);
    }

    /// A photo chosen from the library goes up with its own EXIF and no fix from the
    /// browser, because where the phone is now says nothing about where it was taken.
    #[tokio::test]
    async fn web_identify_uses_a_chosen_photos_own_location() {
        let app = build(Opts {
            references: true,
            ..Default::default()
        });
        let c = signed_in(&app, FRIEND).await;
        let far = [-33.8568, 151.2153]; // nowhere near any reference
        let status = |photo: Vec<u8>, fs: Vec<(&'static str, String)>| {
            let (app, c) = (app.clone(), c.clone());
            async move {
                let fs: Vec<(&str, &str)> = fs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let (s, _, body) = send(
                    &app,
                    identify_req(Some(&c), Some(ORIGIN), Some(&photo), &fs),
                )
                .await;
                assert_eq!(s, StatusCode::OK, "{body}");
                let v = json(&body);
                assert_fits("IdentifyResponse", &v);
                assert_eq!(v["photo_kept"], false);
                v["status"].as_str().unwrap().to_string()
            }
        };
        let fix = |at: [f64; 2]| {
            vec![
                ("lat", at[0].to_string()),
                ("lng", at[1].to_string()),
                ("accuracy_m", "10".to_string()),
            ]
        };

        // The wall, taken at the wall, chosen from home: no fix sent, still a match.
        assert_eq!(status(with_exif_gps(&jpeg(7), AT), vec![]).await, "match");
        // Another rock with no location at all: compared against everything.
        assert_eq!(status(jpeg(1234), vec![]).await, "no_match");
        // Another rock whose EXIF says it was taken far away: the server believes
        // the photo, so it says there's no coverage there, not "no match".
        assert_eq!(
            status(with_exif_gps(&jpeg(1234), far), vec![]).await,
            "no_coverage"
        );
        // A fix in the form wins over the EXIF, as the camera flow relies on.
        assert_eq!(
            status(with_exif_gps(&jpeg(1234), far), fix(AT)).await,
            "no_match"
        );
        assert_eq!(
            status(with_exif_gps(&jpeg(1234), AT), fix(far)).await,
            "no_coverage"
        );
    }

    #[tokio::test]
    async fn identify_page_offers_the_camera_and_the_library() {
        let (s, _, html) = send(&server(), get("/identify", None)).await;
        assert_eq!(s, StatusCode::OK);
        let input = |id: &str| {
            let at = html
                .find(&format!("<input id=\"{id}\""))
                .unwrap_or_else(|| panic!("no #{id} input"));
            html[at..at + html[at..].find('>').unwrap()].to_string()
        };
        let (camera, library) = (input("camera"), input("library"));
        // capture="environment" opens the camera and skips the library, which was the bug.
        assert!(camera.contains("capture=\"environment\""), "{camera}");
        assert!(!library.contains("capture"), "{library}");
        for i in [&camera, &library] {
            assert!(
                i.contains("type=\"file\"") && i.contains("accept=\"image/jpeg,image/*\""),
                "{i}"
            );
        }
        assert!(html.contains("for=\"camera\"") && html.contains("for=\"library\""));
        assert!(
            !html.contains("for=\"photo\""),
            "the old single picker is gone"
        );

        // The script wires both, and keeps the browser's fix off a library photo.
        let (_, _, js) = send(&server(), get("/web/identify.js", None)).await;
        assert!(js.contains("[\"camera\", \"library\"]"));
        assert!(js.contains("if (!fromLibrary && fix)"));
        assert!(js.contains("if (!fromLibrary && heading != null)"));
        // Originals stay under the server's photo limit, or get shrunk.
        let limit = format!(
            "MAX_ORIGINAL = {} * 1024 * 1024",
            crate::serve::MAX_PHOTO_BYTES >> 20
        );
        assert!(js.contains(&limit), "{limit}");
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

    // ---- Desk ----

    struct Desk {
        _dir: tempfile::TempDir,
        server: Arc<Server>,
        app: Router,
        annotations: PathBuf,
    }

    /// A server with the web app and the desk over one reference photo
    /// (`wall.jpg`, no lines yet), and an empty index.
    fn desk_server(with_desk: bool) -> Desk {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        let annotations = dir.path().join("annotations");
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::write(photos.join("wall.jpg"), jpeg(7)).unwrap();
        let accounts = Accounts::open(
            Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap();
        let s = Server::new(
            Index { references: vec![] },
            &["app-key".into()],
            None,
            150.0,
            1,
            None,
            Some((verifier(), accounts)),
        )
        .unwrap()
        .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
        .unwrap();
        let s = if with_desk {
            let desk = crate::desk::State::load(&photos, &annotations, None).unwrap();
            s.with_desk(desk, dir.path().join("cache")).unwrap()
        } else {
            s
        };
        let server = Arc::new(s);
        Desk {
            app: crate::serve::app(server.clone()),
            server,
            annotations,
            _dir: dir,
        }
    }

    fn desk_put(cookie: Option<&str>, origin: Option<&str>, body: String) -> Request<Body> {
        let mut b = Request::put("/desk/api/photos/wall/annotation")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body)).unwrap()
    }

    /// The desk's template for wall.jpg with one line drawn.
    async fn sidecar_with_line(d: &Desk, cookie: &str, name: &str) -> String {
        let (s, _, body) = send(
            &d.app,
            get("/desk/api/photos/wall/annotation", Some(cookie)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let mut sc = json(&body)["sidecar"].clone();
        sc["lines"] = serde_json::json!([{
            "climb_uuid": "local:left-crack", "climb_name": name,
            "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
        }]);
        sc.to_string()
    }

    fn index_lines(server: &Server) -> Vec<String> {
        let ix = server.index.read().unwrap();
        ix.references
            .iter()
            .flat_map(|r| r.sidecar.lines.iter().map(|l| l.climb_name.clone()))
            .collect()
    }

    async fn wait_for_index(server: &Server, want: &[&str]) {
        for _ in 0..600 {
            if index_lines(server) == want {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("index has {:?}, wanted {want:?}", index_lines(server));
    }

    #[tokio::test]
    async fn no_desk_routes_without_the_desk() {
        let d = desk_server(false);
        let c = signed_in(&d.app, PERRY).await;
        for path in ["/desk", "/desk/", "/desk/api/photos"] {
            let (s, _, _) = send(&d.app, get(path, Some(&c))).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[test]
    fn the_desk_needs_the_web_app() {
        let accounts = Accounts::open(Path::new(":memory:"), &[PERRY.into()], &[]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.jpg"), jpeg(1)).unwrap();
        let desk = crate::desk::State::load(dir.path(), &dir.path().join("ann"), None).unwrap();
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
        assert!(s.with_desk(desk, dir.path().join("cache")).is_err());
    }

    #[tokio::test]
    async fn desk_is_for_editors_only() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let reads = [
            "/desk/desk.js",
            "/desk/desk.css",
            "/desk/api/photos",
            "/desk/api/photos/wall/image",
            "/desk/api/photos/wall/annotation",
            "/desk/api/photos/wall/climbs",
            "/desk/api/climbs?q=left",
        ];
        for path in reads {
            let (s, _, _) = send(&d.app, get(path, None)).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out: {path}");
            let (s, _, _) = send(&d.app, get(path, Some("climbid_session=made-up"))).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "made-up session: {path}");
            let (s, _, _) = send(&d.app, get(path, Some(&friend))).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "not an editor: {path}");
            let (s, _, _) = send(&d.app, get(path, Some(&perry))).await;
            assert_eq!(s, StatusCode::OK, "editor: {path}");
        }
        // The app's API key is not a way in either.
        let req = Request::get("/desk/api/photos")
            .header(header::AUTHORIZATION, "Bearer app-key")
            .body(Body::empty())
            .unwrap();
        let (s, _, _) = send(&d.app, req).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn desk_page_sends_strangers_to_sign_in_and_has_headers() {
        let d = desk_server(true);
        let (s, h, _) = send(&d.app, get("/desk/", None)).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h[header::LOCATION], "/");
        let perry = signed_in(&d.app, PERRY).await;
        let (s, h, _) = send(&d.app, get("/desk", Some(&perry))).await;
        assert_eq!(s, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(h[header::LOCATION], "/desk/");
        let (s, h, body) = send(&d.app, get("/desk/", Some(&perry))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("desk.js"));
        let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"));
        assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(h[header::CACHE_CONTROL], "no-cache");
        // Photos may sit in the browser's cache only; lines never cached.
        let (_, h, _) = send(&d.app, get("/desk/api/photos/wall/image", Some(&perry))).await;
        assert_eq!(h[header::CACHE_CONTROL], "private, max-age=3600");
        let (_, h, _) = send(
            &d.app,
            get("/desk/api/photos/wall/annotation", Some(&perry)),
        )
        .await;
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
    }

    #[tokio::test]
    async fn desk_save_needs_an_editor_and_our_origin() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let body = sidecar_with_line(&d, &perry, "Left Crack").await;
        let refused = [
            (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (
                Some("climbid_session=made-up"),
                Some(ORIGIN),
                StatusCode::UNAUTHORIZED,
            ),
            (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
            (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
            (
                Some(perry.as_str()),
                Some("https://api.climbid.app"),
                StatusCode::FORBIDDEN,
            ),
        ];
        for (cookie, origin, want) in refused {
            let (s, _, _) = send(&d.app, desk_put(cookie, origin, body.clone())).await;
            assert_eq!(s, want, "{cookie:?} from {origin:?}");
        }
        assert!(
            !d.annotations.join("wall.json").exists(),
            "nothing written by a refused save"
        );
        let (s, _, out) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert!(d.annotations.join("wall.json").exists());
    }

    #[tokio::test]
    async fn desk_save_updates_identify_and_keeps_history() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        assert!(index_lines(&d.server).is_empty());

        // Draw a line: the photo becomes a reference and identify finds it.
        let body = sidecar_with_line(&d, &perry, "Left Crack").await;
        let (s, _, out) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        wait_for_index(&d.server, &["Left Crack"]).await;
        let fix = near();
        let (s, _, body) = send(
            &d.app,
            identify_req(Some(&perry), Some(ORIGIN), Some(&jpeg(7)), &fields(&fix)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v = json(&body);
        assert_eq!(v["status"], "match", "{v}");
        assert_eq!(v["climbs"][0]["name"], "Left Crack");

        // Rename it: identify uses the new name, and the old version is kept.
        let body = sidecar_with_line(&d, &perry, "Left Crack Direct").await;
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
        assert_eq!(s, StatusCode::OK);
        wait_for_index(&d.server, &["Left Crack Direct"]).await;
        let history: Vec<_> = std::fs::read_dir(d.annotations.join(crate::desk::HISTORY_DIR))
            .unwrap()
            .collect();
        assert_eq!(history.len(), 1);

        // Remove every line: the photo stops being a reference.
        let (_, _, got) = send(
            &d.app,
            get("/desk/api/photos/wall/annotation", Some(&perry)),
        )
        .await;
        let mut sc = json(&got)["sidecar"].clone();
        sc["lines"] = serde_json::json!([]);
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
        assert_eq!(s, StatusCode::OK);
        wait_for_index(&d.server, &[]).await;
    }

    #[tokio::test]
    async fn an_invalid_desk_save_changes_nothing() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let mut sc = json(&sidecar_with_line(&d, &perry, "Left Crack").await);
        sc["lines"][0]["points"] = serde_json::json!([[0.3, 0.9]]); // one point is not a line
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), "{oops".into())).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!d.annotations.join("wall.json").exists());
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(index_lines(&d.server).is_empty());
    }
}
