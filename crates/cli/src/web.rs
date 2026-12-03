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
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_project::identify::Index;
    use http_body_util::BodyExt;
    use std::path::Path;
    use tower::ServiceExt;

    const ORIGIN: &str = "https://climbid.app";

    fn server(web_on: bool) -> Router {
        let accounts = Accounts::open(
            Path::new(":memory:"),
            &["perry@example.com".into(), "friend@example.com".into()],
            &["perry@example.com".into()],
        )
        .unwrap();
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
        let s = if web_on {
            s.with_web(WebConfig::new(vec![format!("{ORIGIN}/")], CLIENT_ID.into()))
                .unwrap()
        } else {
            s
        };
        crate::serve::app(Arc::new(s))
    }

    async fn send(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8_lossy(&body).into())
    }

    fn sign_in_req(email: &str, origin: Option<&str>) -> Request<Body> {
        let mut b = Request::post("/web/session").header(header::CONTENT_TYPE, "application/json");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(
            serde_json::json!({ "id_token": id_token(email, |_| {}) }).to_string(),
        ))
        .unwrap()
    }

    fn session_cookie(h: &HeaderMap) -> String {
        let c = h[header::SET_COOKIE].to_str().unwrap();
        assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.contains("Secure"));
        c.split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn pages_need_web_turned_on() {
        let off = server(false);
        let (s, _, _) = send(&off, Request::get("/").body(Body::empty()).unwrap()).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let on = server(true);
        let (s, h, body) = send(&on, Request::get("/").body(Body::empty()).unwrap()).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("ClimbID"));
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        let (_, _, body) = send(
            &on,
            Request::get("/web/config").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(body.contains(CLIENT_ID));
    }

    #[tokio::test]
    async fn sign_in_sets_a_cookie_that_me_reads_and_sign_out_clears() {
        let app = server(true);
        let (s, h, body) = send(&app, sign_in_req("Perry@example.com", Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(body.contains("\"editor\":true"));
        let c = session_cookie(&h);

        let (s, _, body) = send(
            &app,
            Request::get("/web/me")
                .header(header::COOKIE, &c)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("perry@example.com"));

        // Signing out from another site is refused; from ours it works.
        let out = |o: &str| {
            Request::delete("/web/session")
                .header(header::COOKIE, &c)
                .header(header::ORIGIN, o)
                .body(Body::empty())
                .unwrap()
        };
        let (s, _, _) = send(&app, out("https://evil.example")).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, h, _) = send(&app, out(ORIGIN)).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert!(
            h[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        let (s, _, _) = send(
            &app,
            Request::get("/web/me")
                .header(header::COOKIE, &c)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn sign_in_needs_our_origin() {
        let app = server(true);
        let (s, _, _) = send(&app, sign_in_req("perry@example.com", None)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(
            &app,
            sign_in_req("perry@example.com", Some("https://evil.example")),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&app, sign_in_req("stranger@example.com", Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn web_identify_needs_cookie_and_origin_and_editor_is_separate() {
        let app = server(true);
        let (_, h, _) = send(&app, sign_in_req("friend@example.com", Some(ORIGIN))).await;
        let c = session_cookie(&h);
        let ident = |cookie: Option<&str>, origin: Option<&str>| {
            let mut b = Request::post("/web/identify")
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=X");
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            if let Some(o) = origin {
                b = b.header(header::ORIGIN, o);
            }
            b.body(Body::from("--X--\r\n")).unwrap()
        };
        let (s, _, _) = send(&app, ident(None, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _, _) = send(&app, ident(Some(&c), Some("https://evil.example"))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // Signed in with our origin: past auth, refused only for the empty form.
        let (s, _, body) = send(&app, ident(Some(&c), Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");

        // friend is invited but not an editor.
        let (_, _, me) = send(
            &app,
            Request::get("/web/me")
                .header(header::COOKIE, &c)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert!(me.contains("\"editor\":false"));
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; climbid_session=abc ; b=2"),
        );
        assert_eq!(cookie_token(&h), Some("abc"));
        h.insert(header::COOKIE, HeaderValue::from_static("climbid_session="));
        assert_eq!(cookie_token(&h), None);
    }
}
