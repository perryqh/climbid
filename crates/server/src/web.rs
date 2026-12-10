//! The web app served next to the API: the public landing page at `/`, and
//! behind it the sign-in page at `/app` ([`APP_HOME`]) and web identify.
//!
//! The browser signs in with the Google button and trades the ID token at
//! `POST /web/session` for one of our sessions, kept in an `HttpOnly`,
//! `SameSite=Strict` cookie so page scripts never hold it. Every request that
//! changes something must also carry an `Origin` from `--web-origin`.
//!
//! Super admins also get the people page at `/admin` (see `admin.rs`).
//!
//! Editors (crag admins and super admins) also get the capture page, which uploads reference photos to
//! `POST /web/captures` (see `capture.rs`) for the desk.
//!
//! None of these routes are part of the identify API contract: only the pages
//! served here call them. With no `--web-origin` they all answer 404.

use crate::auth::{SignInError, Who};
use crate::serve::{ApiError, IdentifyResponse, Server, identify_as};
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_topo::db::UserId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const COOKIE: &str = "climbid_session";
/// How long the browser keeps the session cookie.
const COOKIE_MAX_AGE_S: u32 = 30 * 24 * 3600;

/// Where the signed-in app starts: the sign-in page and its tiles. `/` is the
/// public landing page, so anything that sends a stranger to sign in goes here.
pub const APP_HOME: &str = "/app";

const LANDING_HTML: &str = include_str!("../web/app/landing.html");
const LANDING_CSS: &str = include_str!("../web/app/landing.css");
const LANDING_JS: &str = include_str!("../web/app/landing.js");
const INDEX_HTML: &str = include_str!("../web/app/index.html");
const IDENTIFY_HTML: &str = include_str!("../web/app/identify.html");
const APP_CSS: &str = include_str!("../web/app/app.css");
const COMMON_JS: &str = include_str!("../web/app/common.js");
const INDEX_JS: &str = include_str!("../web/app/index.js");
const IDENTIFY_JS: &str = include_str!("../web/app/identify.js");
const HISTORY_HTML: &str = include_str!("../web/app/history.html");
const HISTORY_JS: &str = include_str!("../web/app/history.js");
const STORE_JS: &str = include_str!("../web/app/store.js");
const REFERENCE_JS: &str = include_str!("../web/app/reference.js");
const SENDS_HTML: &str = include_str!("../web/app/sends.html");
const SENDS_JS: &str = include_str!("../web/app/sends.js");
const SHARE_JS: &str = include_str!("../web/app/share.js");
const AUTOSHOOT_JS: &str = include_str!("../web/app/autoshoot.js");
const CAPTURE_HTML: &str = include_str!("../web/app/capture.html");
const CAPTURE_JS: &str = include_str!("../web/app/capture.js");
const SENSORS_JS: &str = include_str!("../web/app/sensors.js");
const SW_JS: &str = include_str!("../web/app/sw.js");
const MANIFEST: &str = include_str!("../web/app/manifest.webmanifest");
const ICON_192: &[u8] = include_bytes!("../web/app/icons/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../web/app/icons/icon-512.png");
/// The landing page's How it works phone: a real photo of Pedestal Buttress,
/// 540x720, with no metadata.
const PEDESTAL_WEBP: &[u8] = include_bytes!("../web/app/pedestal-buttress.webp");

/// Pages may load Google's sign-in script and frame, and nothing else off-site.
const CSP: &str = "default-src 'self'; \
    script-src 'self' https://accounts.google.com/gsi/client; \
    style-src 'self' https://accounts.google.com/gsi/style; \
    frame-src https://accounts.google.com/gsi/; \
    connect-src 'self' https://accounts.google.com/gsi/; \
    img-src 'self' blob: data:; \
    media-src 'self' blob:; \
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

    pub(crate) fn origin_ok(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|o| self.origins.iter().any(|a| a == o))
    }
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/", get(landing))
        .route(
            "/web/landing.css",
            get(|s| asset(s, "text/css", LANDING_CSS)),
        )
        .route(
            "/web/landing.js",
            get(|s| asset(s, "text/javascript", LANDING_JS)),
        )
        .route(APP_HOME, get(|s| page(s, INDEX_HTML)))
        .route("/identify", get(|s| page(s, IDENTIFY_HTML)))
        .route("/history", get(|s| page(s, HISTORY_HTML)))
        .route(
            "/web/history.js",
            get(|s| asset(s, "text/javascript", HISTORY_JS)),
        )
        .route(
            "/web/store.js",
            get(|s| asset(s, "text/javascript", STORE_JS)),
        )
        .route(
            "/web/reference.js",
            get(|s| asset(s, "text/javascript", REFERENCE_JS)),
        )
        .route("/sends", get(|s| page(s, SENDS_HTML)))
        .route(
            "/web/sends.js",
            get(|s| asset(s, "text/javascript", SENDS_JS)),
        )
        .route(
            "/web/share.js",
            get(|s| asset(s, "text/javascript", SHARE_JS)),
        )
        .route(
            "/web/autoshoot.js",
            get(|s| asset(s, "text/javascript", AUTOSHOOT_JS)),
        )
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
        .route("/capture", get(|s| page(s, CAPTURE_HTML)))
        .route(
            "/web/capture.js",
            get(|s| asset(s, "text/javascript", CAPTURE_JS)),
        )
        .route(
            "/web/sensors.js",
            get(|s| asset(s, "text/javascript", SENSORS_JS)),
        )
        // The service worker must be served from the root to cover every page.
        .route("/sw.js", get(service_worker))
        .route(
            "/manifest.webmanifest",
            get(|s| asset(s, "application/manifest+json", MANIFEST)),
        )
        .route(
            "/web/icon-192.png",
            get(|s| image(s, "image/png", ICON_192)),
        )
        .route(
            "/web/icon-512.png",
            get(|s| image(s, "image/png", ICON_512)),
        )
        .route(
            "/web/pedestal-buttress.webp",
            get(|s| image(s, "image/webp", PEDESTAL_WEBP)),
        )
        .route("/web/captures", post(capture))
        .route("/web/config", get(config))
        .route("/web/session", post(sign_in).delete(sign_out))
        .route("/web/me", get(me).delete(delete_me))
        .route("/web/identify", post(identify))
        .merge(crate::kept::routes())
        .merge(crate::admin::routes())
        .merge(crate::invites::routes())
        .merge(crate::email_link::routes())
        .merge(crate::waitlist::routes())
        .merge(crate::reports::routes())
        .merge(crate::suggest::routes())
        .merge(crate::digest::routes())
        .merge(crate::health::routes())
        .merge(crate::coverage::routes())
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

async fn desk_guard(State(st): State<Arc<Server>>, mut req: Request, next: Next) -> Response {
    let read = req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
    let page = read && (req.uri().path() == "/desk/" || req.uri().path() == "/desk");
    let who = if read {
        web_user(&st, req.headers(), false)
    } else {
        web_editor(&st, req.headers())
    };
    match who {
        Ok(w) if w.can_edit() => {
            let crags = w.crags().unwrap_or(crate::auth::Crags::Within(vec![]));
            req.extensions_mut().insert(crate::desk::Scope(crags));
            req.extensions_mut().insert(crate::desk::Actor(w.person()));
        }
        Ok(_) => return ApiError::not_allowed().into_response(),
        Err(_) if page => return Redirect::to(APP_HOME).into_response(),
        Err(e) => return e.into_response(),
    }
    let image = req.uri().path().ends_with("/image");
    let mut r = next.run(req).await;
    let html = r
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/html"));
    let h = r.headers_mut();
    // nosniff and the referrer policy: `serve::security_headers`, on every response.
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

pub(crate) fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

pub(crate) fn web(st: &Server) -> Option<&WebConfig> {
    st.web.as_ref()
}

fn with_headers(mut r: Response, content_type: &'static str, html: bool) -> Response {
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    // nosniff and the referrer policy: `serve::security_headers`, on every response.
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

/// An HTML page built at request time, with the same headers as the static pages.
pub(crate) fn html_response(html: String) -> Response {
    with_headers(html.into_response(), "text/html; charset=utf-8", true)
}

pub(crate) async fn page(State(st): State<Arc<Server>>, html: &'static str) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    with_headers(html.into_response(), "text/html; charset=utf-8", true)
}

/// The landing page's sign-in buttons. A signed-in visitor gets
/// [`SIGNED_IN_LINK`] in their place, so the page never asks them to sign in again.
const SIGN_IN_LINK: &str = r#"href="/app">Sign in</a>"#;
const SIGNED_IN_LINK: &str = r#"href="/app">Open ClimbID</a>"#;

/// The landing page as a signed-in visitor sees it.
static LANDING_SIGNED_IN: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| LANDING_HTML.replace(SIGN_IN_LINK, SIGNED_IN_LINK));

/// `GET /`: the public landing page. The same page for everyone, except that a
/// visitor whose cookie holds a live session sees "Open ClimbID" where the
/// Sign in buttons are. Decided here, from the cookie, so the page's script
/// never asks the server who is visiting.
async fn landing(State(st): State<Arc<Server>>, headers: HeaderMap) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    let signed_in = st
        .sign_in
        .as_ref()
        .zip(cookie_token(&headers))
        .is_some_and(|((_, accounts), t)| accounts.who(t).is_some());
    let html: &str = if signed_in {
        &LANDING_SIGNED_IN
    } else {
        LANDING_HTML
    };
    let mut r = with_headers(
        html.to_owned().into_response(),
        "text/html; charset=utf-8",
        true,
    );
    // The page depends on the cookie: no shared cache may hand one visitor's
    // copy to another.
    let h = r.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    h.insert(header::VARY, HeaderValue::from_static("Cookie"));
    r
}

pub(crate) async fn asset(
    State(st): State<Arc<Server>>,
    content_type: &'static str,
    body: &'static str,
) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    let mut r = with_headers(body.into_response(), content_type, false);
    // Re-check on every load: a phone holding yesterday's script misses fixes
    // (and, before the service worker existed, never registered it).
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

async fn image(
    State(st): State<Arc<Server>>,
    content_type: &'static str,
    body: &'static [u8],
) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    let mut r = with_headers(body.into_response(), content_type, false);
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    r
}

/// Browsers check for a new worker on every visit; `no-cache` makes sure that
/// check reaches us, so a fix to the worker itself is never stuck behind a stale copy.
async fn service_worker(State(st): State<Arc<Server>>) -> Response {
    if web(&st).is_none() {
        return not_found();
    }
    let mut r = with_headers(SW_JS.into_response(), "text/javascript", false);
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

#[derive(Serialize)]
struct ConfigOut<'a> {
    google_client_id: &'a str,
    /// Whether the sign-in pages offer "Email me a sign-in link".
    email_sign_in: bool,
}

async fn config(State(st): State<Arc<Server>>) -> Response {
    match web(&st) {
        Some(w) => Json(ConfigOut {
            google_client_id: &w.client_id,
            email_sign_in: st.mailer.is_some(),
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

/// Like [`web_user`], for a request that changes the reference set: crag admins
/// and super admins only.
pub(crate) fn web_editor(st: &Server, headers: &HeaderMap) -> Result<Who, ApiError> {
    let who = web_user(st, headers, true)?;
    if who.can_edit() {
        Ok(who)
    } else {
        Err(ApiError::not_allowed())
    }
}

/// Like [`web_user`], for the people list: super admins only.
pub(crate) fn web_super_admin(
    st: &Server,
    headers: &HeaderMap,
    write: bool,
) -> Result<Who, ApiError> {
    let who = web_user(st, headers, write)?;
    if who.is_super_admin() {
        Ok(who)
    } else {
        Err(ApiError::forbidden("only super admins can manage people"))
    }
}

#[derive(Serialize)]
struct MeOut {
    email: String,
    role: crate::auth::Role,
    /// May change the reference set: the pages show the capture and desk tiles.
    editor: bool,
    /// A crag admin's crags, when they aren't given every crag. Empty: none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    crags: Option<Vec<climbid_engine_topo::folder::Tag>>,
}

impl MeOut {
    fn new(st: &Server, w: Who) -> Self {
        let pack = st.desk.as_ref().and_then(|d| d.pack());
        let crags = match w.crags() {
            Some(crate::auth::Crags::Within(v)) => Some(
                v.iter()
                    .map(|u| climbid_engine_topo::folder::Tag {
                        uuid: u.clone(),
                        name: pack
                            .and_then(|p| p.areas.get(u))
                            .map_or_else(|| u.clone(), |a| a.name.clone()),
                    })
                    .collect(),
            ),
            _ => None,
        };
        Self {
            editor: w.can_edit(),
            role: w.role,
            email: w.email,
            crags,
        }
    }
}

fn cookie(w: &WebConfig, value: &str, max_age: u32) -> HeaderValue {
    let secure = if w.secure() { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .expect("cookie is ASCII")
}

/// `POST /web/session`: a Google ID token, and the code of an invite link when
/// the sign-in comes from one (see `invites.rs`).
#[derive(Deserialize)]
struct WebSignIn {
    id_token: String,
    #[serde(default)]
    invite: Option<String>,
}

async fn sign_in(
    State(st): State<Arc<Server>>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    body: Result<Json<WebSignIn>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(w) = web(&st) else {
        return Ok(not_found());
    };
    if !w.origin_ok(&headers) {
        return Err(ApiError::not_allowed());
    }
    st.take_sign_in(
        crate::limit::client_ip(&headers, peer.map(|p| p.0.0)),
        std::time::Instant::now(),
    )?;
    let Json(req) = body.map_err(|_| ApiError::bad_request("send {\"id_token\": \"...\"}"))?;
    let (google, accounts) = st
        .sign_in
        .as_ref()
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))?;
    let mut verified = None;
    let result = match google.verify(&req.id_token).await {
        Ok(claims) => {
            if let Some(code) = req.invite.as_deref() {
                crate::invites::join(accounts, &claims, code)?;
            }
            let r = accounts.sign_in(&claims);
            verified = Some(claims);
            r
        }
        Err(e) => Err(e),
    };
    let token = match result {
        Ok((token, _)) => token,
        Err(SignInError::InvalidToken(m)) => {
            eprintln!("web session: refused token: {m}");
            return Err(ApiError::unauthorized());
        }
        Err(SignInError::NotAllowed) => {
            // A verified address that isn't invited goes on the waiting list;
            // removed people don't (add_to_waitlist says None).
            let c = verified.as_ref();
            let email = c
                .filter(|c| c.email_verified == Some(true))
                .and_then(|c| c.email.as_deref());
            if let Some(email) = email {
                let name = c.and_then(|c| c.name.as_deref());
                match accounts.add_to_waitlist(email, name, crate::waitlist::Via::Google) {
                    Ok(Some(t)) => {
                        eprintln!("web session: not invited; on the waiting list");
                        let email = crate::auth::normalize_email(email).unwrap_or_default();
                        return Ok(crate::waitlist::waitlisted(&email, &t));
                    }
                    Ok(None) => {}
                    Err(e) => return Err(ApiError::internal(e)),
                }
            }
            eprintln!("web session: account not invited");
            return Err(ApiError::not_allowed());
        }
        Err(SignInError::Internal(m)) => return Err(ApiError::internal(m)),
    };
    eprintln!("web session: signed in");
    session_response(&st, w, accounts, &token)
}

/// Who signed in, with the cookie that keeps their new session.
pub(crate) fn session_response(
    st: &Server,
    w: &WebConfig,
    accounts: &crate::auth::Accounts,
    token: &str,
) -> Result<Response, ApiError> {
    let who = accounts.who(token).ok_or_else(ApiError::unauthorized)?;
    let mut r = Json(MeOut::new(st, who)).into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, cookie(w, token, COOKIE_MAX_AGE_S));
    Ok(r)
}

#[derive(Deserialize, Default)]
struct SignOutQuery {
    /// End every session of this account, on every device.
    #[serde(default)]
    everywhere: bool,
}

async fn sign_out(
    State(st): State<Arc<Server>>,
    Query(q): Query<SignOutQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(w) = web(&st) else {
        return not_found();
    };
    if !w.origin_ok(&headers) {
        return ApiError::not_allowed().into_response();
    }
    if let (Some((_, accounts)), Some(t)) = (st.sign_in.as_ref(), cookie_token(&headers)) {
        if q.everywhere {
            match accounts.sign_out_everywhere(t) {
                Ok(n) => eprintln!("web: signed out everywhere ({n} session(s))"),
                Err(e) => return ApiError::internal(e).into_response(),
            }
        } else {
            accounts.sign_out(t);
        }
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
    Ok(Json(MeOut::new(&st, who)).into_response())
}

/// What "Delete my data" deleted.
#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Forgotten {
    /// Suggestions waiting for review, with their photos.
    pub suggestions: usize,
    /// Reports that lost the account's address, notes and location.
    pub reports: usize,
    /// Photos shared with those reports.
    pub report_photos: usize,
    /// Lines on reference photos that no longer name the account.
    pub lines: usize,
    /// Lines checked at the crag that no longer name the account.
    pub checks: usize,
    /// Reference photos that no longer name the account as their uploader.
    pub uploads: usize,
    /// Sessions ended, on every device.
    pub sessions: usize,
}

/// Deletes what the server keeps for `user`: its waiting suggestions, report
/// photos, notes and places go; then its users row is retired, which takes its
/// name off everything that stays (lines, checks, uploads, reports, approved
/// suggestions) in one step, because those point at the row and not at the
/// address. The account goes last, so a failure part way leaves the person
/// signed in to try again. Blocking: SQLite and files.
pub fn forget_account(st: &Server, user: UserId) -> anyhow::Result<Forgotten> {
    let mut f = Forgotten::default();
    if let Some(s) = &st.suggestions {
        f.suggestions = s.forget(user)?;
    }
    if let Some(r) = &st.reports {
        (f.reports, f.report_photos) = r.forget(user)?;
    }
    if let Some(d) = &st.desk {
        (f.lines, f.checks, f.uploads) = d.store().named(user)?;
    }
    if let Some((_, accounts)) = &st.sign_in {
        f.sessions = accounts.forget(user)?;
    }
    Ok(f)
}

/// `DELETE /web/me`: "Delete my data" for whoever is signed in. Answers with what
/// went, and clears the cookie: every session of the account has ended.
async fn delete_me(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(w) = web(&st) else {
        return Ok(not_found());
    };
    let who = web_user(&st, &headers, true)?;
    let st2 = st.clone();
    let f = tokio::task::spawn_blocking(move || forget_account(&st2, who.id))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    // No address in the log: that's the point.
    eprintln!(
        "web: deleted an account's data ({} suggestion(s), {} report(s), {} report photo(s), \
         {} line(s), {} check(s), {} upload(s), {} session(s))",
        f.suggestions, f.reports, f.report_photos, f.lines, f.checks, f.uploads, f.sessions
    );
    let mut r = Json(f).into_response();
    r.headers_mut().insert(header::SET_COOKIE, cookie(w, "", 0));
    Ok(r)
}

async fn identify(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Json<IdentifyResponse>, ApiError> {
    let who = web_user(&st, &headers, true)?;
    identify_as(st, account_key(&who), mp, true).await
}

/// An account's rate-limit bucket, the same as its app sessions'. Also whose a
/// no-match answer is, for keeping its photo afterwards (`kept.rs`).
pub(crate) fn account_key(who: &Who) -> [u8; 32] {
    Sha256::digest(format!("google:{}", who.sub).as_bytes()).into()
}

#[derive(Serialize)]
struct CaptureOut {
    id: String,
    /// False when this was a retry of a photo already saved.
    created: bool,
}

/// Saves a reference photo from the capture page and adds it to the desk.
/// Editors only. The page picks the id, so a retry is safe.
async fn capture(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Response {
    let (Some(store), Some(desk)) = (st.captures.clone(), st.desk.clone()) else {
        return not_found();
    };
    match save_capture(&st, &headers, mp, store, desk).await {
        Ok((status, out)) => {
            // Another angle of a wall with lines opens on the desk with them guessed.
            if out.created {
                tokio::spawn(crate::prefill::prefill(st.clone(), out.id.clone()));
            }
            (status, Json(out)).into_response()
        }
        Err(e) => e.into_response(),
    }
}

async fn save_capture(
    st: &Server,
    headers: &HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
    store: Arc<crate::capture::Store>,
    desk: Arc<crate::desk::State>,
) -> Result<(StatusCode, CaptureOut), ApiError> {
    use crate::capture::{NewCapture, SaveError, Saved, now_millis};
    let who = web_editor(st, headers)?;
    // Before reading the upload: the page keeps the photo and tries again later.
    if !st.storage.room(store.dir()) {
        return Err(ApiError::storage_full());
    }
    let mut mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let _upload = st.upload_permit().await?;
    let mut c = NewCapture::default();
    let mut photo: Option<Vec<u8>> = None;
    let mut captured_at = None;
    while let Some(field) = mp.next_field().await.map_err(ApiError::multipart)? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "photo" {
            let bytes = field.bytes().await.map_err(ApiError::multipart)?;
            if bytes.len() > crate::serve::MAX_PHOTO_BYTES {
                return Err(ApiError::too_large());
            }
            photo = Some(bytes.to_vec());
            continue;
        }
        let text = field.text().await.map_err(ApiError::multipart)?;
        let text = text.trim();
        let num = |what: &str| {
            text.parse::<f64>()
                .map_err(|_| ApiError::bad_request(format!("{what} is not a number")))
        };
        let int = |what: &str| {
            text.parse::<i64>()
                .map_err(|_| ApiError::bad_request(format!("{what} is not a whole number")))
        };
        match name.as_str() {
            "client_id" => c.client_id = text.to_string(),
            "captured_at_millis" => captured_at = Some(int("captured_at_millis")?),
            "lat" => c.lat = Some(num("lat")?),
            "lng" => c.lng = Some(num("lng")?),
            "accuracy_m" => c.accuracy_m = Some(num("accuracy_m")?),
            "fix_age_ms" => c.fix_age_ms = Some(int("fix_age_ms")?),
            "heading_deg" => c.heading_deg = Some(num("heading_deg")?),
            "pitch_deg" => c.pitch_deg = Some(num("pitch_deg")?),
            "roll_deg" => c.roll_deg = Some(num("roll_deg")?),
            "shot_type" if !text.is_empty() => c.shot_type = Some(text.to_string()),
            "targets" if !text.is_empty() => {
                c.targets = serde_json::from_str(text)
                    .map_err(|e| ApiError::bad_request(format!("targets: {e}")))?;
            }
            _ => {} // Unknown fields are ignored, so the page can send more later.
        }
    }
    c.captured_at_millis =
        captured_at.ok_or_else(|| ApiError::bad_request("no captured_at_millis"))?;
    c.check(now_millis()).map_err(ApiError::bad_request)?;
    // A crag admin adds photos to their own crags only.
    let area = desk.area_for(
        c.targets
            .iter()
            .find(|t| t.kind == "area")
            .map(|t| t.uuid.as_str()),
        &c.targets
            .iter()
            .filter(|t| t.kind == "climb")
            .map(|t| t.uuid.as_str())
            .collect::<Vec<_>>(),
        c.lat.zip(c.lng).map(|(a, b)| [a, b]),
    );
    if !who
        .crags()
        .is_some_and(|cr| cr.allows(desk.pack(), area.as_deref()))
    {
        return Err(ApiError::forbidden(
            "this photo isn't tagged with a wall in your crags; tag one of yours, \
             or ask a super admin to add this crag",
        ));
    }
    let photo = photo.ok_or_else(|| ApiError::bad_request("no photo part"))?;
    let facts = photo
        .starts_with(&[0xFF, 0xD8, 0xFF])
        .then(|| climbid_engine_topo::photo::PhotoFacts::from_bytes(&photo).ok())
        .flatten()
        .ok_or_else(|| ApiError::bad_request("the photo must be a readable JPEG"))?;
    climbid_engine_topo::photo::check_pixels(facts.raw_width, facts.raw_height)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let id = c.id();
    let saved = tokio::task::spawn_blocking(move || store.save(&c, &photo))
        .await
        .map_err(ApiError::internal)?;
    match saved {
        Ok(Saved::Created(entry)) => {
            eprintln!("capture: saved {id}");
            desk.add_photo(entry);
            // If this fails the page tries again, and the retry records it.
            record_uploader(&desk, &id, who.id).await?;
            Ok((StatusCode::CREATED, CaptureOut { id, created: true }))
        }
        Ok(Saved::Again(entry)) => {
            // Listed already unless the server restarted without it; either way, list it.
            if !desk.has_photo(&id) {
                desk.add_photo(entry);
            }
            record_uploader(&desk, &id, who.id).await?;
            Ok((StatusCode::OK, CaptureOut { id, created: false }))
        }
        Err(SaveError::Conflict) => Err(ApiError::conflict(format!(
            "{id} is already a different photo"
        ))),
        Err(SaveError::Internal(e)) => Err(ApiError::internal(e)),
    }
}

/// Records that `email` uploaded photo `id`, unless someone already did. The
/// desk shows it to that crag's desk users; "Delete my data" clears it.
pub(crate) async fn record_uploader(
    desk: &Arc<crate::desk::State>,
    id: &str,
    user: UserId,
) -> Result<(), ApiError> {
    let (desk, id) = (desk.clone(), id.to_string());
    tokio::task::spawn_blocking(move || desk.store().set_uploader(&id, user))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::Accounts;
    use crate::auth::testing::{CLIENT_ID, id_token, verifier};
    use crate::serve::tests::{AT, assert_fits, fields, form, jpeg, near, reference};
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_matcher::identify::Index;
    use climbid_engine_topo::photo::PhotoFacts;
    use http_body_util::BodyExt;
    use std::path::{Path, PathBuf};
    use tower::ServiceExt;

    pub(crate) const ORIGIN: &str = "https://climbid.app";
    pub(crate) const EVIL: &str = "https://evil.example";
    pub(crate) const PERRY: &str = "perry@example.com"; // super admin (the first editor)
    pub(crate) const CRAG: &str = "crag@example.com"; // crag admin: edits, can't manage people
    pub(crate) const FRIEND: &str = "friend@example.com"; // regular: identify only
    const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";

    pub(crate) struct Opts {
        pub(crate) web: bool,
        pub(crate) origins: Vec<&'static str>,
        pub(crate) keep_dir: Option<PathBuf>,
        pub(crate) rate_per_hour: Option<u32>,
        pub(crate) references: bool,
        pub(crate) storage: Option<crate::storage::Storage>,
    }

    impl Default for Opts {
        fn default() -> Self {
            Self {
                web: true,
                origins: vec!["https://climbid.app/"],
                keep_dir: None,
                rate_per_hour: None,
                references: false,
                storage: None,
            }
        }
    }

    pub(crate) fn build(o: Opts) -> Router {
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
        .unwrap();
        let s = match o.storage {
            Some(st) => s.with_storage(st, crate::storage::Retention::default()),
            None => s,
        };
        let s = if o.web {
            let origins = o.origins.iter().map(|x| x.to_string()).collect();
            let photos = o.keep_dir.as_ref().map(|k| k.join("reports"));
            let reports = crate::reports::Reports::open(&db, photos).unwrap();
            s.with_web(WebConfig::new(origins, CLIENT_ID.into()))
                .unwrap()
                .with_reports(reports)
                .unwrap()
        } else {
            s
        };
        crate::serve::app(Arc::new(s))
    }

    pub(crate) fn server() -> Router {
        build(Opts::default())
    }

    /// PERRY super admin, CRAG crag admin, FRIEND regular.
    fn test_accounts() -> Accounts {
        with_test_roles(Accounts::temp(
            &[PERRY.into(), CRAG.into(), FRIEND.into()],
            &[PERRY.into()],
        ))
    }

    /// As [`test_accounts`], in the database file at `db`, which the desk,
    /// suggestions and reports under test open too.
    fn test_accounts_at(db: &Path) -> Accounts {
        with_test_roles(
            Accounts::open(
                db,
                &[PERRY.into(), CRAG.into(), FRIEND.into()],
                &[PERRY.into()],
            )
            .unwrap(),
        )
    }

    fn with_test_roles(a: Accounts) -> Accounts {
        a.set_role(a.by(PERRY), CRAG, crate::auth::Role::CragAdmin)
            .unwrap();
        a.set_areas(a.by(PERRY), CRAG, &[crate::auth::ALL_CRAGS.into()])
            .unwrap();
        a
    }

    pub(crate) async fn send(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8_lossy(&body).into())
    }

    pub(crate) fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
        let mut b = Request::get(path);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        b.body(Body::empty()).unwrap()
    }

    pub(crate) fn sign_in_body(token: &str, origin: Option<&str>) -> Request<Body> {
        let mut b = Request::post("/web/session").header(header::CONTENT_TYPE, "application/json");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(
            serde_json::json!({ "id_token": token }).to_string(),
        ))
        .unwrap()
    }

    pub(crate) fn sign_in_req(email: &str, origin: Option<&str>) -> Request<Body> {
        sign_in_body(&id_token(email, |_| {}), origin)
    }

    /// Signs `email` in from our origin and returns its `name=value` cookie.
    pub(crate) async fn signed_in(app: &Router, email: &str) -> String {
        let (s, h, body) = send(app, sign_in_req(email, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        session_cookie(&h)
    }

    pub(crate) fn session_cookie(h: &HeaderMap) -> String {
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

    pub(crate) fn json(body: &str) -> serde_json::Value {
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
            "/web/landing.css",
            "/web/landing.js",
            "/web/pedestal-buttress.webp",
            APP_HOME,
            "/identify",
            "/web/app.css",
            "/web/common.js",
            "/web/index.js",
            "/web/identify.js",
            "/history",
            "/web/history.js",
            "/web/store.js",
            "/sends",
            "/web/sends.js",
            "/web/share.js",
            "/web/autoshoot.js",
            "/reports",
            "/web/reports.js",
            "/web/reports",
            "/capture",
            "/web/capture.js",
            "/web/sensors.js",
            "/sw.js",
            "/manifest.webmanifest",
            "/web/icon-192.png",
            "/web/icon-512.png",
            "/web/config",
            "/web/me",
            "/web/admin/areas",
            "/web/digest",
            "/digest/off?t=abc",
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
        for path in ["/", APP_HOME, "/identify", "/history", "/sends", "/capture"] {
            let (s, h, body) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::OK, "{path}");
            assert!(body.contains("ClimbID"), "{path}");
            assert_eq!(h[header::CONTENT_TYPE], "text/html; charset=utf-8");
            let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            assert!(csp.contains("default-src 'self'"));
            assert!(csp.contains("frame-ancestors 'none'"));
            assert!(csp.contains("script-src 'self' https://accounts.google.com/gsi/client;"));
            assert!(!csp.contains("unsafe-inline"), "no inline script or style");
            // The capture page plays back a voice clip it just recorded.
            assert!(csp.contains("media-src 'self' blob:;"));
            assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(h["x-content-type-options"], "nosniff");
            assert_eq!(h[header::REFERRER_POLICY], "same-origin");
            assert_eq!(h["cross-origin-opener-policy"], "same-origin-allow-popups");
        }
    }

    #[tokio::test]
    async fn pages_have_no_inline_scripts_or_handlers() {
        // The CSP forbids them; this catches one before a browser silently drops it.
        for html in [
            LANDING_HTML,
            INDEX_HTML,
            IDENTIFY_HTML,
            HISTORY_HTML,
            SENDS_HTML,
            include_str!("../web/app/reports.html"),
            CAPTURE_HTML,
        ] {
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

    // ---- Installable, and opens with no signal ----

    /// The quoted paths in the service worker's `name = [ ... ];` list.
    fn sw_list(name: &str) -> Vec<String> {
        let start = SW_JS.find(&format!("const {name} = [")).expect(name);
        let body = &SW_JS[start..start + SW_JS[start..].find("];").unwrap()];
        body.split('"')
            .skip(1)
            .step_by(2)
            .map(String::from)
            .collect()
    }

    fn png_size(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let n = |i: usize| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
        (n(16), n(20))
    }

    #[tokio::test]
    async fn the_app_is_installable() {
        let app = server();
        let (s, _, body) = send(&app, get("/manifest.webmanifest", None)).await;
        assert_eq!(s, StatusCode::OK);
        let m = json(&body);
        assert_eq!(m["name"], "ClimbID");
        assert_eq!(m["start_url"], APP_HOME);
        assert_eq!(m["scope"], "/");
        assert_eq!(m["display"], "standalone");
        let mut sizes = vec![];
        for icon in m["icons"].as_array().unwrap() {
            let src = icon["src"].as_str().unwrap();
            let (s, h, _) = send(&app, get(src, None)).await;
            assert_eq!(s, StatusCode::OK, "{src}");
            assert_eq!(h[header::CONTENT_TYPE], "image/png");
            let png = if src.ends_with("192.png") {
                ICON_192
            } else {
                ICON_512
            };
            let (w, ht) = png_size(png);
            assert_eq!(icon["sizes"], format!("{w}x{ht}"), "{src}");
            sizes.push(w);
        }
        assert!(sizes.contains(&192) && sizes.contains(&512));
        for html in [LANDING_HTML, INDEX_HTML, IDENTIFY_HTML, CAPTURE_HTML] {
            assert!(html.contains(r#"<link rel="manifest" href="/manifest.webmanifest">"#));
        }
        assert!(COMMON_JS.contains(r#"navigator.serviceWorker.register("/sw.js")"#));
    }

    #[tokio::test]
    async fn the_service_worker_keeps_the_pages_and_nothing_private_or_written() {
        let app = server();
        let (s, h, _) = send(&app, get("/sw.js", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            h[header::CACHE_CONTROL],
            "no-cache",
            "a fixed worker reaches phones"
        );
        let shell = sw_list("SHELL");
        for page in [APP_HOME, "/identify", "/history", "/sends", "/capture"] {
            assert!(shell.iter().any(|p| p == page), "{page}");
        }
        // Every file the pages load is kept, and every kept path exists.
        for html in [
            INDEX_HTML,
            IDENTIFY_HTML,
            HISTORY_HTML,
            SENDS_HTML,
            CAPTURE_HTML,
        ] {
            for part in html.split("=\"/").skip(1) {
                let path = format!("/{}", &part[..part.find('"').unwrap()]);
                if path.starts_with("/web/") || path.ends_with(".webmanifest") {
                    assert!(shell.contains(&path), "not kept offline: {path}");
                }
            }
        }
        for path in &shell {
            let (s, _, _) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::OK, "{path}");
        }
        // Answers kept: who is signed in and the climb list. Never photos, the
        // identify API, uploads or the desk's photos.
        assert_eq!(sw_list("DATA"), ["/web/me", "/desk/api/climbs/all"]);
        assert!(SW_JS.contains(r#"if (req.method !== "GET") return;"#));
        // The one write: capture photos the page queued, sent from the
        // Background Sync handler at the end, never cached.
        let (gets, sync) = SW_JS
            .split_once("// ---- Capture photos, uploaded in the background ----")
            .expect("the capture sync section");
        assert!(sync.contains(r#"self.addEventListener("sync""#));
        assert!(!sync.contains("caches."), "uploads are never cached");
        for never in [
            "/v1/",
            "/web/identify\"",
            "/web/captures",
            "/web/reports",
            "/desk/api/photos",
        ] {
            assert!(!gets.contains(never), "{never}");
        }
        for never in [
            "/v1/",
            "/web/identify\"",
            "/web/reports",
            "/desk/api/photos",
        ] {
            assert!(!sync.contains(never), "{never}");
        }
    }

    // ---- Landing page ----

    #[tokio::test]
    async fn landing_is_at_the_root_and_the_app_at_app_home() {
        let app = server();
        let (s, _, landing) = send(&app, get("/", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(landing.contains("Point your phone at the rock. See every climb."));
        assert!(
            !landing.contains("Android"),
            "the web app is the product now"
        );
        assert!(
            !landing.contains("google-button"),
            "no sign-in on the landing page"
        );
        let (s, _, home) = send(&app, get(APP_HOME, None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(home.contains(r#"<div id="google-button">"#));
        // Identify works on the home page itself: one tap to the camera.
        assert!(home.contains(r#"<label class="button primary" for="camera">"#));
        assert!(home.contains(r#"<script src="/web/identify.js" defer></script>"#));
        // A trailing slash is not a second copy of either page.
        let (s, _, _) = send(&app, get("/app/", None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn landing_offers_open_climbid_to_a_signed_in_visitor() {
        // Every Sign in button is one the signed-in copy replaces.
        assert_eq!(LANDING_HTML.matches(">Sign in</a>").count(), 3);
        assert_eq!(LANDING_HTML.matches(SIGN_IN_LINK).count(), 3);
        let app = server();
        let (_, h, out) = send(&app, get("/", None)).await;
        assert_eq!(out.matches(">Sign in</a>").count(), 3);
        assert!(!out.contains("Open ClimbID"));
        assert_eq!(h.get(header::VARY).unwrap(), "Cookie");
        assert!(
            h.get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("private")
        );
        // A cookie that is no one's session is a stranger.
        let (_, _, out) = send(&app, get("/", Some("climbid_session=nope"))).await;
        assert!(out.contains(">Sign in</a>") && !out.contains("Open ClimbID"));
        let c = signed_in(&app, FRIEND).await;
        let (s, _, out) = send(&app, get("/", Some(&c))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!out.contains(">Sign in</a>"), "signed in: no Sign in left");
        assert_eq!(out.matches(SIGNED_IN_LINK).count(), 3);
    }

    #[tokio::test]
    async fn landing_links_and_loads_only_things_we_serve() {
        let app = server();
        let mut paths = vec![];
        for attr in ["href=\"/", "src=\"/"] {
            for rest in LANDING_HTML.split(attr).skip(1) {
                paths.push(format!("/{}", &rest[..rest.find('"').unwrap()]));
            }
        }
        for p in [APP_HOME, "/web/landing.css", "/web/landing.js"] {
            assert!(paths.iter().any(|x| x == p), "landing should use {p}");
        }
        for p in &paths {
            let (s, _, _) = send(&app, get(p, None)).await;
            assert_eq!(s, StatusCode::OK, "{p}");
        }
        // Nothing off-site: the only URL is the SVG namespace in the favicon.
        let off_site = LANDING_HTML
            .replace("http://www.w3.org/2000/svg", "")
            .contains("http");
        assert!(
            !off_site,
            "the landing page loads or links something off-site"
        );
    }

    #[test]
    fn landing_collects_nothing() {
        // Invite-only: no mailing list, so no form and no field to type into.
        assert!(!LANDING_HTML.contains("<form"), "form");
        assert!(!LANDING_HTML.contains("<input"), "input");
        assert!(
            !LANDING_HTML.contains('@'),
            "an email address or placeholder"
        );
        assert!(LANDING_HTML.contains("Invite-only"));
        assert!(!LANDING_JS.contains("fetch(") && !LANDING_JS.contains("XMLHttpRequest"));
    }

    #[test]
    fn every_page_has_the_tab_icon() {
        // The desk, join and People pages once shipped without it (blank tab).
        let icon = LANDING_HTML
            .lines()
            .find(|l| l.contains("rel=\"icon\""))
            .expect("landing favicon")
            .trim();
        assert!(
            icon.contains("href=\"data:image/svg+xml,"),
            "favicon stays inline"
        );
        let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let mut pages = 0;
        for dir in [web.clone(), web.join("app")] {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|e| e == "html") {
                    let html = std::fs::read_to_string(&path).unwrap();
                    assert!(html.contains(icon), "{} has no tab icon", path.display());
                    pages += 1;
                }
            }
        }
        assert!(pages >= 14, "only found {pages} pages");
    }

    #[test]
    fn sign_in_copy_offers_google_and_email() {
        // Invites aren't tied to one Google account since email links (PR 57).
        let pages = [
            ("landing", LANDING_HTML),
            ("app", INDEX_HTML),
            ("join", include_str!("../web/app/join.html")),
            ("admin", include_str!("../web/app/admin.html")),
        ];
        for (name, html) in pages {
            for stale in [
                "Google account it was sent to",
                "Google account email",
                "signs in with Google joins",
                "Google account you were invited with",
            ] {
                assert!(!html.contains(stale), "{name} still says {stale:?}");
            }
        }
        assert!(LANDING_HTML.contains("sign in with Google or your email"));
        assert!(INDEX_HTML.contains("Sign in with Google or your email"));
    }

    #[test]
    fn landing_keeps_how_identify_works_to_itself() {
        // Engine internals stay in this repo (AGENTS.md). "GPS and image
        // matching" is as deep as the public page goes.
        let page = format!("{LANDING_HTML}{LANDING_CSS}{LANDING_JS}").to_lowercase();
        for word in [
            "descriptor",
            "keypoint",
            "feature",
            "shortlist",
            "homography",
            "geometric",
            "matcher",
            "index",
            "reference photo",
            "embedding",
            "neural",
            "model",
            "desk",
            "/capture",
            "/v1",
            "api",
            "digitalocean",
            "eval",
            "accuracy",
        ] {
            assert!(!page.contains(word), "landing page mentions {word:?}");
        }
    }

    #[test]
    fn landings_photo_promise_holds_for_web_identify() {
        // The landing page says photos aren't kept without opting in. The web
        // identify page never sends the opt-in, so the server never keeps them.
        assert!(LANDING_HTML.contains("Your photo isn't kept unless you choose to share it."));
        assert!(LANDING_HTML.contains("passes through Cloudflare"));
        assert!(!IDENTIFY_JS.contains("keep_photo"));
        assert!(!IDENTIFY_HTML.contains("keep_photo"));
    }

    /// The desk's drawing of these climbs on a real reference photo of
    /// Pedestal Buttress. The hero draws the same lines.
    const HERO_TOPO: &str = include_str!("testdata/pedestal-buttress-topo.json");

    #[test]
    fn landing_climbs_are_the_buttress_they_are_drawn_on() {
        // Names and grades from pack.db, 05: Pedestal Buttress, left to right.
        let mut at = 0;
        for (name, grade) in [
            ("Birch Tree Crack", "5.8"),
            ("The Stretcher", "5.9+"),
            ("Pete's Lament", "5.12a"),
            ("The Beginning", "5.7"),
        ] {
            let tag = format!(">{name}</text>");
            let i = at
                + LANDING_HTML[at..]
                    .find(&tag)
                    .unwrap_or_else(|| panic!("{name} out of order"));
            let next = &LANDING_HTML[i + tag.len()..];
            let g = next.split('>').nth(1).unwrap().split('<').next().unwrap();
            assert_eq!(g, grade, "{name}");
            at = i + tag.len();
        }
    }

    #[test]
    fn landing_route_lines_are_the_desks_lines() {
        // Each hero line passes through the desk's points for its climb, mapped
        // from the photo (normalized, 3064x4080) onto the drawn cliff at the
        // photo's own aspect ratio.
        let topo: serde_json::Value = serde_json::from_str(HERO_TOPO).unwrap();
        let (w, h) = (
            topo["photo"]["width"].as_f64().unwrap(),
            topo["photo"]["height"].as_f64().unwrap(),
        );
        let (sy, sx) = (655.0, 655.0 * w / h);
        assert!((sx - 492.0).abs() < 1.0, "x scale {sx}");
        let map = |p: &serde_json::Value| {
            let (x, y) = (p[0].as_f64().unwrap(), p[1].as_f64().unwrap());
            (
                (320.0 + (x - 0.2) * 492.0).round() as i64,
                (60.0 + (y - 0.08) * sy).round() as i64,
            )
        };
        for (route, name) in [
            ("a", "Birch Tree Crack"),
            ("b", "The Stretcher"),
            ("c", "Pete's Lament"),
            ("d", "The Beginning"),
        ] {
            let line = topo["lines"]
                .as_array()
                .unwrap()
                .iter()
                .find(|l| l["climb_name"] == name)
                .unwrap_or_else(|| panic!("{name} not drawn on the photo"));
            for class in [
                format!("route route-{route}"),
                format!("route-halo halo-{route}"),
            ] {
                let rest = &LANDING_HTML[LANDING_HTML.find(&class).expect(&class)..];
                let d = rest
                    .split(" d=\"")
                    .nth(1)
                    .unwrap()
                    .split('"')
                    .next()
                    .unwrap();
                let pts = line["points"].as_array().unwrap();
                let (x0, y0) = map(&pts[0]);
                assert!(
                    d.starts_with(&format!("M{x0} {y0}")),
                    "{name} starts at {d}"
                );
                for p in &pts[1..] {
                    let (x, y) = map(p);
                    assert!(
                        d.contains(&format!(" {x} {y}")) || d.contains(&format!("L{x} {y}")),
                        "{name}: {x} {y} not on {d}"
                    );
                }
            }
        }
    }

    #[test]
    fn landing_phone_draws_the_desks_lines_on_its_photo() {
        // How it works shows the real photo the desk drew these lines on
        // (540x720, the photo's own 3:4), with every climb in pack.db order of
        // its start, left to right, and the grade from pack.db.
        let topo: serde_json::Value = serde_json::from_str(HERO_TOPO).unwrap();
        assert_eq!(topo["photo"]["width"], 3064);
        assert_eq!(topo["photo"]["height"], 4080);
        let grades = [
            ("Hourglass", "5.11c"),
            ("Birch Tree Crack", "5.8"),
            ("The Stretcher", "5.9+"),
            ("Pete's Lament", "5.12a"),
            ("The Beginning", "5.7"),
            ("The End Of The End", "5.10b"),
            ("The End", "5.10a"),
            ("The Dog", "5.12a"),
            ("Dyslexia", "5.13b/c"),
        ];
        let lines = topo["lines"].as_array().unwrap();
        assert_eq!(lines.len(), grades.len(), "every drawn climb is shown");
        for (i, (name, grade)) in grades.iter().enumerate() {
            let n = i + 1;
            let row = format!(
                "<li class=\"d-row d-l{n}\"><span class=\"d-sw c{c}\"></span><span class=\"d-name\">{name}</span> <span class=\"d-grade\">{grade}</span></li>",
                c = i % 8 + 1
            );
            assert!(LANDING_HTML.contains(&row), "{row}");
            let line = lines
                .iter()
                .find(|l| l["climb_name"] == *name)
                .unwrap_or_else(|| panic!("{name} not drawn on the photo"));
            let d: Vec<String> = line["points"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    let (x, y) = (p[0].as_f64().unwrap(), p[1].as_f64().unwrap());
                    format!("{} {}", (x * 540.0).round(), (y * 720.0).round())
                })
                .collect();
            let d = format!("M{}", d.join("L"));
            for class in [
                format!("d-halo d-l{n}"),
                format!("d-line d-l{n} c{}", i % 8 + 1),
            ] {
                let path = format!("<path class=\"{class}\" pathLength=\"1\" d=\"{d}\"/>");
                assert!(LANDING_HTML.contains(&path), "{path}");
            }
        }
    }

    #[test]
    fn landing_phone_photo_is_small_and_carries_no_metadata() {
        // Phones on two bars of signal load this; and no GPS or camera EXIF.
        assert!(PEDESTAL_WEBP.len() < 100_000, "{}", PEDESTAL_WEBP.len());
        assert_eq!(&PEDESTAL_WEBP[..4], b"RIFF");
        assert_eq!(&PEDESTAL_WEBP[8..12], b"WEBP");
        let has = |tag: &[u8]| PEDESTAL_WEBP.windows(4).any(|w| w == tag);
        assert!(!has(b"EXIF") && !has(b"XMP "), "photo metadata in the webp");
    }

    #[test]
    fn landing_hero_names_the_wall_its_climbs_are_on() {
        assert!(LANDING_HTML.contains(">Pedestal Buttress</text>"));
        assert!(LANDING_HTML.contains(">Devil's Lake</text>"));
    }

    #[test]
    fn landing_animation_holds_still_for_reduced_motion() {
        // Every class the CSS animates must be pinned in the reduced-motion
        // block, or someone who asked for no motion still sees it move.
        let (motion, still) = LANDING_CSS
            .split_once("@media (prefers-reduced-motion: reduce)")
            .expect("a reduced-motion block");
        let mut animated = vec![];
        for rule in motion.split('}') {
            let Some((sel, body)) = rule.split_once('{') else {
                continue;
            };
            if !body.contains("animation-name:") {
                continue;
            }
            for class in sel.split(',') {
                let class = class.trim().trim_start_matches('.');
                if let Some(c) = class.split(':').next().filter(|c| !c.is_empty()) {
                    animated.push(c.to_string());
                }
            }
        }
        assert!(animated.len() > 10, "found {animated:?}");
        // A class is pinned when the block names it exactly (".route" doesn't
        // pin ".route-halo").
        let pinned = |c: &str| {
            still.match_indices(&format!(".{c}")).any(|(i, m)| {
                let next = still[i + m.len()..].chars().next();
                !next.is_some_and(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_')
            })
        };
        // Each animated element in the picture has a class the block pins:
        // `class="route route-a"` is held still by `.route`.
        let elements: Vec<Vec<&str>> = LANDING_HTML
            .split("class=\"")
            .skip(1)
            .map(|rest| rest[..rest.find('"').unwrap()].split(' ').collect())
            .collect();
        for c in &animated {
            let mine: Vec<_> = elements
                .iter()
                .filter(|e| e.contains(&c.as_str()))
                .collect();
            assert!(!mine.is_empty(), "{c} animates nothing");
            for e in mine {
                assert!(e.iter().any(|x| pinned(x)), "{e:?} still moves");
            }
        }
        assert!(still.contains("animation: none"));
    }

    #[test]
    fn app_pages_send_strangers_to_app_home_not_the_landing_page() {
        assert!(COMMON_JS.contains(&format!("location.href = \"{APP_HOME}\";")));
        assert!(!COMMON_JS.contains("location.href = \"/\""));
        for html in [INDEX_HTML, IDENTIFY_HTML, CAPTURE_HTML] {
            assert!(html.contains(&format!(r#"<a class="brand" href="{APP_HOME}">"#)));
        }
    }

    #[tokio::test]
    async fn assets_have_their_types() {
        let app = server();
        for (path, ty) in [
            ("/web/landing.css", "text/css"),
            ("/web/landing.js", "text/javascript"),
            ("/web/pedestal-buttress.webp", "image/webp"),
            ("/web/app.css", "text/css"),
            ("/web/common.js", "text/javascript"),
            ("/web/index.js", "text/javascript"),
            ("/web/identify.js", "text/javascript"),
            ("/web/reference.js", "text/javascript"),
            ("/sw.js", "text/javascript"),
            ("/manifest.webmanifest", "application/manifest+json"),
            ("/web/icon-192.png", "image/png"),
            ("/web/icon-512.png", "image/png"),
        ] {
            let (s, h, body) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::OK, "{path}");
            assert_eq!(h[header::CONTENT_TYPE], ty, "{path}");
            assert_eq!(h["x-content-type-options"], "nosniff");
            if !ty.starts_with("image/") {
                assert_eq!(h[header::CACHE_CONTROL], "no-cache", "{path}");
            }
            assert!(!body.is_empty());
        }
    }

    #[tokio::test]
    async fn config_gives_the_client_id_and_nothing_secret() {
        let (s, _, body) = send(&server(), get("/web/config", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            json(&body),
            serde_json::json!({ "google_client_id": CLIENT_ID, "email_sign_in": false })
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
            serde_json::json!({ "email": PERRY, "role": "super_admin", "editor": true })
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
            serde_json::json!({ "email": PERRY, "role": "super_admin", "editor": true })
        );
        let crag = signed_in(&app, CRAG).await;
        let (_, _, body) = send(&app, get("/web/me", Some(&crag))).await;
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": CRAG, "role": "crag_admin", "editor": true })
        );
        let friend = signed_in(&app, FRIEND).await;
        let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": FRIEND, "role": "regular", "editor": false })
        );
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
                name: None,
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
        // With no signal the photo waits on the phone and goes when signal is back.
        assert!(js.contains("await waitingQueue.add(item)"));
        assert!(js.contains("await waitingQueue.start()"));
        assert!(STORE_JS.contains(r#"indexedDB.open("climbid-identify", 3)"#));
        assert!(STORE_JS.contains(r#"window.addEventListener("online", () => this.flush())"#));
        assert!(html.contains(r#"<p id="waiting" class="muted" hidden></p>"#));
        // Originals stay under the server's photo limit, or get shrunk.
        let limit = format!(
            "MAX_ORIGINAL = {} * 1024 * 1024",
            crate::serve::MAX_PHOTO_BYTES >> 20
        );
        assert!(js.contains(&limit), "{limit}");
        // Uploads are shrunk to the size the matcher works at: bigger only costs signal.
        let edge = format!("const MAX_EDGE = {};", climbid_engine_matcher::WORK_SIZE);
        assert!(js.contains(&edge), "{edge}");
        // A library photo's own location survives the shrinking, sent beside it.
        assert!(js.contains("if (fromLibrary && own)"));
    }

    /// The strings in `js` that would send something off the phone.
    fn network_calls(js: &str) -> Vec<&'static str> {
        [
            "fetch(",
            "climbid.call(",
            "XMLHttpRequest",
            "sendBeacon",
            "WebSocket",
            "EventSource",
            "sendIdentify(",
        ]
        .into_iter()
        .filter(|n| js.contains(n))
        .collect()
    }

    #[tokio::test]
    async fn auto_shoot_share_and_sends_are_served_and_wired_in() {
        let app = server();
        for (path, body) in [
            ("/web/autoshoot.js", AUTOSHOOT_JS),
            ("/web/share.js", SHARE_JS),
            ("/web/sends.js", SENDS_JS),
        ] {
            let (s, h, got) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::OK, "{path}");
            assert_eq!(h[header::CONTENT_TYPE], "text/javascript", "{path}");
            assert_eq!(h[header::CACHE_CONTROL], "no-cache", "{path}");
            assert_eq!(got, body, "{path}");
        }
        // Both identify pages load the share and auto-shoot scripts before
        // identify.js, which uses them, and offer the button only once the
        // script finds a camera.
        for html in [INDEX_HTML, IDENTIFY_HTML] {
            let at = |src: &str| html.find(&format!("<script src=\"{src}\"")).expect(src);
            assert!(at("/web/store.js") < at("/web/share.js"));
            assert!(at("/web/share.js") < at("/web/identify.js"));
            assert!(at("/web/autoshoot.js") < at("/web/identify.js"));
            let button = html
                .split("<button id=\"autoshoot\"")
                .nth(1)
                .expect("auto-shoot button");
            assert!(button[..button.find('>').unwrap()].contains(" hidden"));
            assert!(html.contains("href=\"/sends\""), "a way to the sends");
        }
        assert!(IDENTIFY_JS.contains("autoshoot.available()"));
        assert!(IDENTIFY_JS.contains("onShot: (file) => identify(file, false)"));
        assert!(IDENTIFY_JS.contains("slot.append(shareButton(entry))"));
        assert!(IDENTIFY_JS.contains("addSendToggles(resp,"));
        assert!(HISTORY_HTML.contains("<script src=\"/web/share.js\""));
        assert!(HISTORY_JS.contains("shareButton(e)") && HISTORY_JS.contains("addSendToggles("));
        for src in ["/web/common.js", "/web/store.js", "/web/sends.js"] {
            assert!(
                SENDS_HTML.contains(&format!("<script src=\"{src}\" defer>")),
                "{src}"
            );
        }
        // Auto-shoot's darkness limit is the one identify.js warns at.
        let dark = IDENTIFY_JS
            .split("const TOO_DARK = ")
            .nth(1)
            .and_then(|r| r.split(';').next())
            .unwrap();
        assert!(AUTOSHOOT_JS.contains(&format!("DARK: {dark},")), "{dark}");
        // The camera isn't turned off for the page by a permissions policy.
        let (_, h, _) = send(&app, get("/identify", None)).await;
        if let Some(p) = h.get("permissions-policy") {
            assert!(!p.to_str().unwrap().contains("camera=()"));
        }
    }

    #[test]
    fn auto_shoot_share_and_sends_keep_everything_on_the_phone() {
        // Frames, the share image and the sends list never reach the server: the
        // only photo that leaves is the one auto-shoot hands to identify().
        for (name, js) in [
            ("autoshoot.js", AUTOSHOOT_JS),
            ("share.js", SHARE_JS),
            ("sends.js", SENDS_JS),
        ] {
            assert_eq!(network_calls(js), Vec::<&str>::new(), "{name}");
        }
        let store_sends = &STORE_JS[STORE_JS.find("const sends = {").unwrap()
            ..STORE_JS
                .find("/** The form the identify endpoint takes")
                .unwrap()];
        assert_eq!(network_calls(store_sends), Vec::<&str>::new());
        // A send is kept by climb, once, in its own store of the phone's database.
        assert!(STORE_JS.contains(r#"createObjectStore("sends", { keyPath: "climb_uuid" })"#));
        // The camera stops when the viewfinder closes or the page is hidden.
        assert!(AUTOSHOOT_JS.contains("for (const t of this.stream.getTracks()) t.stop();"));
        assert!(AUTOSHOOT_JS.contains("if (document.hidden) this.close();"));
        // The share image is drawn on a canvas, which writes no EXIF (so no location).
        assert!(SHARE_JS.contains("c.toBlob("));
        assert!(!SHARE_JS.contains(".lat") && !SHARE_JS.contains(".lng"));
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
        // Nor does a web session's token open the API as a bearer: it takes API keys only.
        let (ct, body) = form(Some(&jpeg(7)), &[]);
        let req = Request::post("/v1/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(body))
            .unwrap();
        let (s, _, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // The Android app's sign-in route is gone.
        let req = Request::post("/v1/session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"id_token":"x"}"#))
            .unwrap();
        let (s, _, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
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
        photos: PathBuf,
        annotations: PathBuf,
        captures: PathBuf,
        cache: PathBuf,
    }

    /// A server with the web app and the desk over one reference photo
    /// (`wall.jpg`, no lines yet), and an empty index.
    fn desk_server(with_desk: bool) -> Desk {
        desk_server_with(with_desk, false)
    }

    /// As [`desk_server`], with the capture page's store too when `with_captures`.
    fn desk_server_with(with_desk: bool, with_captures: bool) -> Desk {
        desk_server_photos(with_desk, with_captures, &[("wall", 7)])
    }

    /// As [`desk_server_with`], over these photos: (id, texture seed).
    fn desk_server_photos(with_desk: bool, with_captures: bool, files: &[(&str, u64)]) -> Desk {
        desk_server_full(with_desk, with_captures, files, false)
    }

    /// As [`desk_server_photos`]; `pack`: the desk has the test pack (East Bluff
    /// with its walls, and West Bluff).
    fn desk_server_full(
        with_desk: bool,
        with_captures: bool,
        files: &[(&str, u64)],
        pack: bool,
    ) -> Desk {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        // The one database: accounts, annotations, suggestions and reports.
        let annotations = dir.path().join("climbid.db");
        std::fs::create_dir_all(&photos).unwrap();
        for (id, seed) in files {
            std::fs::write(photos.join(format!("{id}.jpg")), jpeg(*seed)).unwrap();
        }
        let accounts = test_accounts_at(&annotations);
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
        let captures = dir.path().join("captures");
        let cache = dir.path().join("cache");
        let pack = pack.then(|| {
            let p = dir.path().join("pack.db");
            climbid_engine_topo::pack::testing::write(&p);
            p
        });
        let s = if with_desk {
            let desk = crate::desk::State::load(&photos, &annotations, pack.as_deref()).unwrap();
            s.with_desk(desk, cache.clone()).unwrap()
        } else {
            s
        };
        let s = if with_captures {
            s.with_captures(crate::capture::Store::open(&captures).unwrap())
                .unwrap()
        } else {
            s
        };
        let server = Arc::new(s);
        Desk {
            app: crate::serve::app(server.clone()),
            server,
            photos,
            annotations,
            captures,
            cache,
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

    /// How long a test waits for background work (index rebuilds, canonical
    /// lines). Feature extraction and matching run unoptimized in test builds,
    /// and CI runs the whole suite at once on two cores: one test there took over
    /// 60 s just waiting its turn for the identify slot.
    pub(crate) const BACKGROUND_DEADLINE: std::time::Duration = std::time::Duration::from_secs(300);

    async fn wait_for_index(server: &Server, want: &[&str]) {
        let start = std::time::Instant::now();
        while start.elapsed() < BACKGROUND_DEADLINE {
            if index_lines(server) == want {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("index has {:?}, wanted {want:?}", index_lines(server));
    }

    /// The ids in the live index, for a failure message.
    fn index_ids(server: &Server) -> Vec<String> {
        let ix = server.index.read().unwrap();
        ix.references.iter().map(|r| r.id.clone()).collect()
    }

    /// On a one-thread runtime, as the one-CPU Droplet used to run: a desk save
    /// stuck behind another sidecar change must not hold up other requests.
    #[tokio::test(flavor = "current_thread")]
    async fn a_desk_save_waiting_for_a_lock_does_not_hold_up_other_requests() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let body = sidecar_with_line(&d, &perry, "Left Crack").await;
        let desk = d.server.desk.clone().unwrap();
        // Another change (say a redraw from another photo) holds the edits lock.
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _edit = desk.lock_edits();
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();
        let app = d.app.clone();
        let req = desk_put(Some(&perry), Some(ORIGIN), body);
        let save = tokio::spawn(async move { send(&app, req).await });
        tokio::task::yield_now().await;
        let me = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            send(&d.app, get("/web/me", Some(&perry))),
        )
        .await
        .expect("a waiting save held up another request");
        assert_eq!(me.0, StatusCode::OK);
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        let (s, _, b) = save.await.unwrap();
        assert_eq!(s, StatusCode::OK, "{b}");
    }

    #[test]
    fn the_server_runtime_has_several_request_threads() {
        let rt = crate::serve::runtime().unwrap();
        assert!(rt.metrics().num_workers() >= crate::serve::MIN_WORKERS);
    }

    #[tokio::test]
    async fn every_response_says_nosniff_and_same_origin_referrers() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let mut reqs = vec![
            ("health", get("/v1/health", None)),
            ("unknown page", get("/no-such-page", None)),
            ("signed-out me", get("/web/me", None)),
            ("page", get("/app", None)),
            ("desk list", get("/desk/api/photos", Some(&perry))),
            (
                "desk photo",
                get("/desk/api/photos/wall/image", Some(&perry)),
            ),
        ];
        reqs.push((
            "API without a key",
            Request::post("/v1/identify").body(Body::empty()).unwrap(),
        ));
        for (what, req) in reqs {
            let (_, h, _) = send(&d.app, req).await;
            assert_eq!(h["x-content-type-options"], "nosniff", "{what}");
            assert_eq!(h[header::REFERRER_POLICY], "same-origin", "{what}");
            assert_eq!(
                h.get_all("x-content-type-options").iter().count(),
                1,
                "{what}: set once"
            );
        }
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
        let crag = signed_in(&d.app, CRAG).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let reads = [
            "/desk/desk.js",
            "/desk/desk.css",
            "/desk/api/photos",
            "/desk/api/photos/wall/image",
            "/desk/api/photos/wall/annotation",
            "/desk/api/photos/wall/climbs",
            "/desk/api/climbs?q=left",
            "/desk/api/climbs/all",
            "/desk/api/trash",
        ];
        for path in reads {
            let (s, _, _) = send(&d.app, get(path, None)).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out: {path}");
            let (s, _, _) = send(&d.app, get(path, Some("climbid_session=made-up"))).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "made-up session: {path}");
            let (s, _, _) = send(&d.app, get(path, Some(&friend))).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "not an editor: {path}");
            let (s, _, _) = send(&d.app, get(path, Some(&perry))).await;
            assert_eq!(s, StatusCode::OK, "super admin: {path}");
            let (s, _, _) = send(&d.app, get(path, Some(&crag))).await;
            assert_eq!(s, StatusCode::OK, "crag admin: {path}");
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
        assert_eq!(h[header::LOCATION], APP_HOME);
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
            !crate::desk::testdb::has(&d.annotations, "wall"),
            "nothing written by a refused save"
        );
        let (s, _, out) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert!(crate::desk::testdb::has(&d.annotations, "wall"));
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
        let history = crate::desk::testdb::history(&d.annotations, "wall");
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
        sc["lines"][0]["points"] = serde_json::json!([]); // not even a start
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), "{oops".into())).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!crate::desk::testdb::has(&d.annotations, "wall"));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(index_lines(&d.server).is_empty());
    }

    #[tokio::test]
    async fn a_photo_with_only_start_points_saves_but_is_not_matched_until_drawn() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let mut sc = json(&sidecar_with_line(&d, &perry, "Left Crack").await);
        sc["lines"][0]["points"] = serde_json::json!([[0.3, 0.9]]); // a start only
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
        assert_eq!(s, StatusCode::OK);
        assert!(crate::desk::testdb::has(&d.annotations, "wall"));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            index_lines(&d.server).is_empty(),
            "a start alone isn't matched"
        );

        // Drawn up from the start: now it's a reference.
        let (_, _, got) = send(
            &d.app,
            get("/desk/api/photos/wall/annotation", Some(&perry)),
        )
        .await;
        let mut sc = json(&got)["sidecar"].clone();
        sc["lines"][0]["points"] = serde_json::json!([[0.3, 0.9], [0.35, 0.3]]);
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), sc.to_string())).await;
        assert_eq!(s, StatusCode::OK);
        wait_for_index(&d.server, &["Left Crack"]).await;
    }

    #[tokio::test]
    async fn capture_starts_need_an_editor_and_our_origin() {
        let d = desk_server(true);
        let body = serde_json::json!({"starts": [
            {"climb_uuid": "local:left-crack", "climb_name": "Left Crack", "at": [0.3, 0.9]}
        ]})
        .to_string();
        let put = |cookie: Option<&str>, origin: Option<&str>| {
            let mut b = Request::put("/desk/api/photos/wall/starts")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            if let Some(o) = origin {
                b = b.header(header::ORIGIN, o);
            }
            b.body(Body::from(body.clone())).unwrap()
        };
        let (s, _, _) = send(&d.app, put(None, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        for (cookie, origin) in [
            (friend.as_str(), Some(ORIGIN)), // signed in, but not an editor
            (perry.as_str(), None),
            (perry.as_str(), Some(EVIL)),
        ] {
            let (s, _, _) = send(&d.app, put(Some(cookie), origin)).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{origin:?}");
        }
        assert!(!crate::desk::testdb::has(&d.annotations, "wall"));
        let (s, _, out) = send(&d.app, put(Some(&perry), Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(
            json(&out)["placed"],
            serde_json::json!(["local:left-crack"])
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(index_lines(&d.server).is_empty());
    }

    // ---- Naming, deleting and restoring desk photos ----

    fn desk_write(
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

    async fn desk_rows(d: &Desk, cookie: &str, path: &str) -> serde_json::Value {
        let (s, _, body) = send(&d.app, get(path, Some(cookie))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        json(&body)
    }

    #[tokio::test]
    async fn rename_delete_and_restore_need_a_crag_admin_and_our_origin() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        // Something in the trash, so a restore has a target.
        let (s, _, out) = send(
            &d.app,
            desk_write(
                "DELETE",
                "/desk/api/photos/wall",
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let (s, _, _) = send(
            &d.app,
            desk_write(
                "POST",
                "/desk/api/trash/wall/restore",
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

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
        ];
        for (cookie, origin, want) in refused {
            let calls = [
                (
                    "PUT",
                    "/desk/api/photos/wall/name",
                    Some(serde_json::json!({ "name": "Hacked" })),
                ),
                ("DELETE", "/desk/api/photos/wall", None),
                ("POST", "/desk/api/trash/wall/restore", None),
            ];
            for (method, path, body) in calls {
                let (s, _, _) = send(&d.app, desk_write(method, path, cookie, origin, body)).await;
                assert_eq!(s, want, "{method} {path} as {cookie:?} from {origin:?}");
            }
        }
        // Nothing changed: still listed, no name, nothing in the trash.
        let rows = desk_rows(&d, &perry, "/desk/api/photos").await;
        assert_eq!(rows[0]["id"], "wall");
        assert_eq!(rows[0]["name"], serde_json::Value::Null);
        assert_eq!(
            desk_rows(&d, &perry, "/desk/api/trash").await,
            serde_json::json!([])
        );
    }

    #[tokio::test]
    async fn a_crag_admin_names_a_photo_and_it_survives_a_restart() {
        let d = desk_server(true);
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, out) = send(
            &d.app,
            desk_write(
                "PUT",
                "/desk/api/photos/wall/name",
                Some(&crag),
                Some(ORIGIN),
                Some(serde_json::json!({ "name": "  East Rampart,   left " })),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(json(&out)["name"], "East Rampart, left");
        let rows = desk_rows(&d, &crag, "/desk/api/photos").await;
        assert_eq!(rows[0]["name"], "East Rampart, left");
        // The photo keeps its id, so its sidecar and the index are untouched.
        assert_eq!(rows[0]["id"], "wall");
        assert!(!crate::desk::testdb::has(&d.annotations, "wall"));
        let again = crate::desk::State::load(&d.photos, &d.annotations, None).unwrap();
        let app: Router = crate::desk::app(Arc::new(again));
        let (_, _, body) = send(&app, get("/api/photos", None)).await;
        assert_eq!(json(&body)[0]["name"], "East Rampart, left");
    }

    #[tokio::test]
    async fn deleting_a_photo_drops_it_from_identify_and_restoring_brings_it_back() {
        let d = desk_server(true);
        let crag = signed_in(&d.app, CRAG).await;
        let body = sidecar_with_line(&d, &crag, "Left Crack").await;
        let (s, _, _) = send(&d.app, desk_put(Some(&crag), Some(ORIGIN), body)).await;
        assert_eq!(s, StatusCode::OK);
        wait_for_index(&d.server, &["Left Crack"]).await;
        let saved = crate::desk::testdb::text(&d.annotations, "wall");

        let (s, _, out) = send(
            &d.app,
            desk_write(
                "DELETE",
                "/desk/api/photos/wall",
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        // Out of matching at once: identify skips it from the moment the delete
        // answers, and the index itself drops it in the background, without
        // waiting for an identify holding the index.
        assert_eq!(d.server.changes.deleted(), ["wall"]);
        wait_for_index(&d.server, &[]).await;
        let fix = near();
        let (s, _, body) = send(
            &d.app,
            identify_req(Some(&crag), Some(ORIGIN), Some(&jpeg(7)), &fields(&fix)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_ne!(json(&body)["status"], "match", "{body}");
        // Off the desk, in the trash with who and how many lines, and its file kept.
        assert_eq!(
            desk_rows(&d, &crag, "/desk/api/photos").await,
            serde_json::json!([])
        );
        let trash = desk_rows(&d, &crag, "/desk/api/trash").await;
        assert_eq!(trash[0]["id"], "wall");
        assert_eq!(trash[0]["deleted_by"], CRAG);
        assert_eq!(trash[0]["lines"], 1);
        assert!(!crate::desk::testdb::has(&d.annotations, "wall"));
        assert!(
            d.photos.join("wall.jpg").exists(),
            "the photo file stays for a restore"
        );
        for path in [
            "/desk/api/photos/wall/annotation",
            "/desk/api/photos/wall/image",
            "/desk/api/photos/wall/climbs",
        ] {
            let (s, _, _) = send(&d.app, get(path, Some(&crag))).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
        // A save from a page that still had it open can't bring it back.
        let stale = sidecar_from_trash(&d);
        let (s, _, _) = send(&d.app, desk_put(Some(&crag), Some(ORIGIN), stale)).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(!crate::desk::testdb::has(&d.annotations, "wall"));
        // Deleting it again finds nothing.
        let (s, _, _) = send(
            &d.app,
            desk_write(
                "DELETE",
                "/desk/api/photos/wall",
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // A restart keeps it deleted, and the start-up index leaves it out.
        let deleted = crate::desk::deleted_ids(&crate::desk::testdb::db(&d.annotations)).unwrap();
        assert!(deleted.contains("wall"));
        let again = crate::desk::State::load(&d.photos, &d.annotations, None).unwrap();
        assert_eq!(again.photo_count(), 0);
        assert!(again.is_deleted("wall"));

        // Restore: the same sidecar, byte for byte, and matching again.
        let (s, _, out) = send(
            &d.app,
            desk_write(
                "POST",
                "/desk/api/trash/wall/restore",
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(crate::desk::testdb::text(&d.annotations, "wall"), saved);
        wait_for_index(&d.server, &["Left Crack"]).await;
        assert_eq!(
            desk_rows(&d, &crag, "/desk/api/photos").await[0]["id"],
            "wall"
        );
        assert_eq!(
            desk_rows(&d, &crag, "/desk/api/trash").await,
            serde_json::json!([])
        );
        assert!(
            crate::desk::deleted_ids(&crate::desk::testdb::db(&d.annotations))
                .unwrap()
                .is_empty()
        );
        let (s, _, _) = send(
            &d.app,
            desk_write(
                "POST",
                "/desk/api/trash/wall/restore",
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "nothing left to restore");
    }

    /// The sidecar kept in the trash record for `wall`.
    fn sidecar_from_trash(d: &Desk) -> String {
        let trash = crate::desk::testdb::db(&d.annotations).trash().unwrap();
        let record = trash.iter().find(|t| t.id == "wall").expect("in the trash");
        record.sidecar.clone().expect("with its sidecar")
    }

    #[tokio::test]
    async fn a_delete_right_after_a_save_wins_over_the_index_rebuild() {
        let d = desk_server(true);
        let perry = signed_in(&d.app, PERRY).await;
        let body = sidecar_with_line(&d, &perry, "Left Crack").await;
        // Hold the identify slot, so the save's rebuild waits until after the delete.
        let busy = d
            .server
            .slots
            .sem
            .clone()
            .acquire_many_owned(1)
            .await
            .unwrap();
        let (s, _, _) = send(&d.app, desk_put(Some(&perry), Some(ORIGIN), body)).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = send(
            &d.app,
            desk_write(
                "DELETE",
                "/desk/api/photos/wall",
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // Let the rebuild queue for the slot ahead of us, then free it.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(d.server.slots.sem.available_permits(), 0);
        drop(busy);
        // Let the rebuild run to the end, then check it didn't put the photo back.
        let _done = d
            .server
            .slots
            .sem
            .clone()
            .acquire_many_owned(1)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            index_lines(&d.server).is_empty(),
            "{:?}",
            index_lines(&d.server)
        );
    }

    #[tokio::test]
    async fn a_retried_capture_of_a_deleted_photo_stays_deleted() {
        let d = desk_server_with(true, true);
        let perry = signed_in(&d.app, PERRY).await;
        let millis = now_ms() - 5_000;
        let id = format!("web_{millis}_{CLIENT}");
        let photo = jpeg(21);
        let upload = || {
            capture_req(
                Some(&perry),
                Some(ORIGIN),
                Some(&photo),
                &capture_fields(millis),
            )
        };
        let (s, _, out) = send(&d.app, upload()).await;
        assert_eq!(s, StatusCode::CREATED, "{out}");
        let (s, _, _) = send(
            &d.app,
            desk_write(
                "DELETE",
                &format!("/desk/api/photos/{id}"),
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // The phone retries the same upload: accepted, but not back on the desk.
        let (s, _, out) = send(&d.app, upload()).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(desk_photo_ids(&d, &perry).await, ["wall"]);
        assert_eq!(
            desk_rows(&d, &perry, "/desk/api/trash").await[0]["id"],
            id.as_str()
        );
    }

    // ---- Capture ----

    const CLIENT: &str = "k3x9q2m7";

    fn capture_fields(millis: i64) -> Vec<(&'static str, String)> {
        vec![
            ("client_id", CLIENT.to_string()),
            ("captured_at_millis", millis.to_string()),
            ("lat", AT[0].to_string()),
            ("lng", AT[1].to_string()),
            ("accuracy_m", "9".to_string()),
            ("fix_age_ms", "1200".to_string()),
            ("heading_deg", "250".to_string()),
            ("pitch_deg", "118.5".to_string()),
            ("roll_deg", "-4".to_string()),
            ("shot_type", "base".to_string()),
            (
                "targets",
                serde_json::json!([
                    {"uuid": AREA, "type": "area", "name": "East Rampart"},
                    {"uuid": "local:pedestal-crack", "type": "climb", "name": "Pedestal Crack"}
                ])
                .to_string(),
            ),
        ]
    }

    fn capture_req(
        cookie: Option<&str>,
        origin: Option<&str>,
        photo: Option<&[u8]>,
        fs: &[(&'static str, String)],
    ) -> Request<Body> {
        let (ct, body) = form(photo, &fields(fs));
        let mut b = Request::post("/web/captures").header(header::CONTENT_TYPE, ct);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body)).unwrap()
    }

    fn now_ms() -> i64 {
        crate::capture::now_millis()
    }

    fn captured(d: &Desk) -> Vec<String> {
        climbid_engine_topo::folder::Folder::open(&d.captures)
            .unwrap()
            .photos
            .into_keys()
            .collect()
    }

    async fn desk_photo_ids(d: &Desk, cookie: &str) -> Vec<String> {
        let (s, _, body) = send(&d.app, get("/desk/api/photos", Some(cookie))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        json(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect()
    }

    /// Who the desk says uploaded each photo, by id, as `cookie` sees the list.
    async fn desk_uploaders(d: &Desk, cookie: &str) -> Vec<(String, Option<String>)> {
        let (s, _, body) = send(&d.app, get("/desk/api/photos", Some(cookie))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        json(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p["id"].as_str().unwrap().to_string(),
                    p["uploaded_by"].as_str().map(str::to_string),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn capture_saves_a_photo_for_the_desk_and_a_retry_changes_nothing() {
        let d = desk_server_with(true, true);
        let c = signed_in(&d.app, PERRY).await;
        let millis = now_ms() - 5_000;
        let id = format!("web_{millis}_{CLIENT}");
        let photo = jpeg(21);
        let (s, _, body) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&photo),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body), serde_json::json!({"id": id, "created": true}));

        // On the desk straight away, with its image, at the top: newest first,
        // and the fixture photo has no time so it goes last.
        assert_eq!(
            desk_photo_ids(&d, &c).await,
            [id.clone(), "wall".to_string()]
        );
        let (s, _, img) = send(
            &d.app,
            get(&format!("/desk/api/photos/{id}/image"), Some(&c)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(img.len(), String::from_utf8_lossy(&photo).len());
        assert_eq!(captured(&d), std::slice::from_ref(&id));
        // The phone's tilt is kept beside its heading, as it can't be added later.
        let cap = climbid_engine_topo::folder::Folder::open(&d.captures)
            .unwrap()
            .photos[&id]
            .capture
            .clone()
            .unwrap();
        assert_eq!(cap.heading_deg, Some(250.0));
        assert_eq!((cap.pitch_deg, cap.roll_deg), (Some(118.5), Some(-4.0)));

        // The page retries after a dropped connection: same answer, nothing new.
        let (s, _, body) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&photo),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body), serde_json::json!({"id": id, "created": false}));
        assert_eq!(
            desk_photo_ids(&d, &c).await,
            [id.clone(), "wall".to_string()]
        );
        assert_eq!(captured(&d), std::slice::from_ref(&id));
    }

    #[tokio::test]
    async fn the_desk_shows_who_uploaded_a_capture_to_desk_users_only() {
        let d = desk_server_with(true, true);
        let c = signed_in(&d.app, PERRY).await;
        let millis = now_ms() - 5_000;
        let id = format!("web_{millis}_{CLIENT}");
        let photo = jpeg(21);
        let (s, _, body) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&photo),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        // The new photo names its uploader; the older fixture photo has none.
        assert_eq!(
            desk_uploaders(&d, &c).await,
            [(id.clone(), Some(PERRY.to_string())), ("wall".into(), None)]
        );
        let store = d.server.desk.as_ref().unwrap().store();
        assert_eq!(store.uploaders().unwrap()[&id], PERRY);

        // A retry keeps the first uploader.
        let (s, _, _) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&photo),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(store.uploaders().unwrap().len(), 1);

        // A regular climber can't read the desk list, so never sees who it was;
        // nor can anyone signed out.
        let friend = signed_in(&d.app, FRIEND).await;
        let (s, _, body) = send(&d.app, get("/desk/api/photos", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!body.contains(PERRY), "{body}");
        let (s, _, body) = send(&d.app, get("/desk/api/photos", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert!(!body.contains(PERRY), "{body}");
        // The uploader stays out of the photo's own record (the inventory that
        // field-export tools read and that backups copy as a folder).
        let inv = std::fs::read_to_string(d.captures.join("inventory.json")).unwrap();
        assert!(!inv.contains(PERRY), "{inv}");
    }

    #[tokio::test]
    async fn a_refused_capture_records_no_uploader() {
        let d = desk_server_with(true, true);
        let friend = signed_in(&d.app, FRIEND).await;
        let millis = now_ms() - 5_000;
        let (s, _, _) = send(
            &d.app,
            capture_req(
                Some(&friend),
                Some(ORIGIN),
                Some(&jpeg(21)),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let store = d.server.desk.as_ref().unwrap().store();
        assert!(store.uploaders().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_photo_shot_as_a_test_is_held_out_and_lends_no_lines() {
        let d = desk_server_with(true, true);
        let c = signed_in(&d.app, PERRY).await;
        let millis = now_ms() - 5_000;
        let id = format!("web_{millis}_{CLIENT}");
        let mut fs = capture_fields(millis);
        fs.retain(|(n, _)| *n != "shot_type");
        fs.push(("shot_type", "test".to_string()));
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(7)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        // The desk's template already says test.
        let path = format!("/desk/api/photos/{id}/annotation");
        let (_, _, body) = send(&d.app, get(&path, Some(&c))).await;
        let mut sc = json(&body)["sidecar"].clone();
        assert_eq!(sc["photo"]["role"], "test");
        // Drawn by hand and saved: it stays out of the index (Identify never
        // matches it), so it can score lines honestly.
        sc["lines"] = serde_json::json!([{
            "climb_uuid": "local:pedestal-crack", "climb_name": "Pedestal Crack",
            "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
        }]);
        let req = Request::put(path.as_str())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, &c)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(sc.to_string()))
            .unwrap();
        let (s, _, body) = send(&d.app, req).await;
        assert!(s.is_success(), "{s}: {body}");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let ids: Vec<String> = d
            .server
            .index
            .read()
            .unwrap()
            .references
            .iter()
            .map(|r| r.id.clone())
            .collect();
        assert!(!ids.contains(&id), "{ids:?}");
        // The gold summary counts it.
        let (s, _, body) = send(&d.app, get("/desk/api/gold", Some(&c))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let areas = json(&body)["areas"].clone();
        let mine = areas
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["area_uuid"] == AREA)
            .unwrap();
        assert_eq!(mine["gold_photos"], 1);
        assert_eq!(mine["gold_lines"], 1);
        // And the gold summary is for editors only.
        let friend = signed_in(&d.app, FRIEND).await;
        let (s, _, _) = send(&d.app, get("/desk/api/gold", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&d.app, get("/desk/api/gold", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_captured_photo_drawn_on_the_desk_joins_the_index_now_and_after_a_restart() {
        let d = desk_server_with(true, true);
        let c = signed_in(&d.app, PERRY).await;
        let millis = now_ms() - 5_000;
        let id = format!("web_{millis}_{CLIENT}");
        let (s, _, body) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&jpeg(7)),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");

        // The desk's template carries the phone's fix (the photo has no EXIF) and
        // the area tagged on the capture page.
        let path = format!("/desk/api/photos/{id}/annotation");
        let (s, _, body) = send(&d.app, get(&path, Some(&c))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let mut sc = json(&body)["sidecar"].clone();
        assert_eq!(sc["photo"]["gps"], serde_json::json!(AT));
        assert_eq!(sc["photo"]["area_uuid"], AREA);
        sc["lines"] = serde_json::json!([{
            "climb_uuid": "local:pedestal-crack", "climb_name": "Pedestal Crack",
            "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
        }]);
        let req = Request::put(path.as_str())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, &c)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(sc.to_string()))
            .unwrap();
        let (s, _, body) = send(&d.app, req).await;
        assert!(s.is_success(), "{s}: {body}");
        wait_for_index(&d.server, &["Pedestal Crack"]).await;

        // A restart reads the captures folder next to the photos.
        let folder =
            climbid_engine_topo::folder::Folder::open_all(&d.photos, &[d.captures.as_path()])
                .unwrap();
        assert!(folder.photos.contains_key(&id) && folder.photos.contains_key("wall"));
        let store = Arc::new(crate::desk::testdb::db(&d.annotations));
        let ix = Index::build_from(&folder, &store, &d.cache).unwrap();
        let ids: Vec<&str> = ix.references.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, [id.as_str()]);
        let desk = crate::desk::State::from_folder(folder, store, None).unwrap();
        assert_eq!(desk.photo_count(), 2);
    }

    #[tokio::test]
    async fn capture_is_for_editors_from_our_origin() {
        let d = desk_server_with(true, true);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let fs = capture_fields(now_ms());
        let cases = [
            (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (
                Some("climbid_session=made-up"),
                Some(ORIGIN),
                StatusCode::UNAUTHORIZED,
            ),
            (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
        ];
        for (cookie, origin, want) in cases {
            let (s, _, body) =
                send(&d.app, capture_req(cookie, origin, Some(&jpeg(21)), &fs)).await;
            assert_eq!(s, want, "{cookie:?} {origin:?}: {body}");
        }
        // The API key doesn't reach it either.
        let (ct, body) = form(Some(&jpeg(21)), &fields(&fs));
        let req = Request::post("/web/captures")
            .header(header::CONTENT_TYPE, ct)
            .header(header::ORIGIN, ORIGIN)
            .header(header::AUTHORIZATION, "Bearer app-key")
            .body(Body::from(body))
            .unwrap();
        assert_eq!(send(&d.app, req).await.0, StatusCode::UNAUTHORIZED);
        assert!(captured(&d).is_empty(), "nothing written");
        assert_eq!(desk_photo_ids(&d, &perry).await, ["wall"]);
        // A crag admin may add reference photos.
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&crag), Some(ORIGIN), Some(&jpeg(21)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }

    #[tokio::test]
    async fn capture_refuses_bad_uploads_and_writes_nothing() {
        let d = desk_server_with(true, true);
        let c = signed_in(&d.app, PERRY).await;
        let now = now_ms();
        let with = |k: &'static str, v: &str| {
            let mut fs = capture_fields(now);
            fs.retain(|(n, _)| *n != k);
            fs.push((k, v.to_string()));
            fs
        };
        let without = |k: &'static str| {
            let mut fs = capture_fields(now);
            fs.retain(|(n, _)| *n != k);
            fs
        };
        let good = Some(jpeg(21));
        type Case = (&'static str, Option<Vec<u8>>, Vec<(&'static str, String)>);
        let cases: Vec<Case> = vec![
            ("no photo", None, capture_fields(now)),
            ("not a jpeg", Some(b"GIF89a".to_vec()), capture_fields(now)),
            (
                "jpeg header only",
                Some(vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0]),
                capture_fields(now),
            ),
            (
                "over the pixel limit",
                Some(climbid_engine_topo::photo::testing::claim_size(
                    &jpeg(21),
                    20_000,
                    30_000,
                )),
                capture_fields(now),
            ),
            (
                "path in client id",
                good.clone(),
                with("client_id", "../../etc"),
            ),
            ("no client id", good.clone(), without("client_id")),
            ("no time", good.clone(), without("captured_at_millis")),
            (
                "time not a number",
                good.clone(),
                with("captured_at_millis", "soon"),
            ),
            (
                "time in 1970",
                good.clone(),
                with("captured_at_millis", "1000"),
            ),
            ("lat without lng", good.clone(), without("lng")),
            ("lat out of range", good.clone(), with("lat", "123")),
            (
                "heading out of range",
                good.clone(),
                with("heading_deg", "400"),
            ),
            ("pitch out of range", good.clone(), with("pitch_deg", "181")),
            ("pitch not a number", good.clone(), with("pitch_deg", "up")),
            ("pitch nan", good.clone(), with("pitch_deg", "NaN")),
            ("roll out of range", good.clone(), with("roll_deg", "-95")),
            ("roll not a number", good.clone(), with("roll_deg", "")),
            ("shot type", good.clone(), with("shot_type", "selfie")),
            ("targets not json", good.clone(), with("targets", "[{")),
            (
                "target type",
                good.clone(),
                with("targets", r#"[{"uuid":"x","type":"route","name":"y"}]"#),
            ),
        ];
        for (what, photo, fs) in cases {
            let (s, _, body) = send(
                &d.app,
                capture_req(Some(&c), Some(ORIGIN), photo.as_deref(), &fs),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {body}");
            assert_eq!(json(&body)["error"]["code"], "bad_request", "{what}");
        }
        assert!(captured(&d).is_empty());
        let files = std::fs::read_dir(d.captures.join("photos"))
            .unwrap()
            .count();
        assert_eq!(files, 0, "no stray files");

        // An empty shot type or target list is fine: both are optional.
        let mut fs = with("shot_type", "");
        fs.retain(|(n, _)| *n != "targets");
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), good.as_deref(), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");

        // So is no tilt: a phone with no orientation sensor, or a page cached
        // from before tilt was sent.
        let mut fs = capture_fields(now - 1_000);
        fs.retain(|(n, _)| *n != "pitch_deg" && *n != "roll_deg");
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), good.as_deref(), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let cap = climbid_engine_topo::folder::Folder::open(&d.captures)
            .unwrap()
            .photos[&id]
            .capture
            .clone()
            .unwrap();
        assert_eq!((cap.pitch_deg, cap.roll_deg), (None, None));
    }

    #[tokio::test]
    async fn a_different_photo_under_a_taken_id_is_a_conflict() {
        let d = desk_server_with(true, true);
        let c = signed_in(&d.app, PERRY).await;
        let fs = capture_fields(now_ms());
        let (s, _, _) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(21)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let (s, _, body) = send(
            &d.app,
            capture_req(Some(&c), Some(ORIGIN), Some(&jpeg(22)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        assert_eq!(json(&body)["error"]["code"], "conflict");
        assert_eq!(captured(&d).len(), 1);
    }

    #[tokio::test]
    async fn no_capture_uploads_without_the_store() {
        let d = desk_server_with(true, false);
        let c = signed_in(&d.app, PERRY).await;
        let (s, _, _) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&jpeg(21)),
                &capture_fields(now_ms()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(!d.captures.exists());
    }

    #[test]
    fn capture_needs_the_desk() {
        let Desk { server, app, .. } = desk_server(false);
        drop(app);
        let dir = tempfile::tempdir().unwrap();
        let server = Arc::try_unwrap(server).ok().unwrap();
        assert!(
            server
                .with_captures(crate::capture::Store::open(dir.path()).unwrap())
                .is_err()
        );
    }

    #[tokio::test]
    async fn capture_page_takes_photos_and_queues_them_with_the_servers_field_names() {
        let app = server();
        let (s, _, html) = send(&app, get("/capture", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains(r#"<input id="camera" type="file" accept="image/jpeg,image/*" capture="environment" hidden>"#));
        for script in ["/web/common.js", "/web/sensors.js", "/web/capture.js"] {
            assert!(
                html.contains(&format!(r#"<script src="{script}" defer></script>"#)),
                "{script}"
            );
            let (s, h, _) = send(&app, get(script, None)).await;
            assert_eq!(s, StatusCode::OK, "{script}");
            assert_eq!(h[header::CONTENT_TYPE], "text/javascript");
        }
        let (_, _, js) = send(&app, get("/web/capture.js", None)).await;
        assert!(js.contains(r#"climbid.call("/web/captures""#));
        assert!(
            js.contains(r#"climbid.call("/desk/api/climbs/all")"#),
            "searches a kept list, so it works with no signal"
        );
        // Walls near the fix come from the same list: climbs name their area.
        assert!(html.contains(r#"<div id="near" class="chips muted"></div>"#));
        assert!(js.contains("all.areas") && js.contains("c.area_uuid"));
        assert!(js.contains("requireSignIn({ editor: true })"));
        // Every field the page sends is one the server reads, and the id matches.
        for f in [
            "client_id",
            "captured_at_millis",
            "lat",
            "lng",
            "accuracy_m",
            "fix_age_ms",
            "heading_deg",
            "pitch_deg",
            "roll_deg",
            "shot_type",
            "targets",
        ] {
            assert!(
                js.contains(&format!("\"{f}\"")) || js.contains(&format!("{f}:")),
                "{f}"
            );
        }
        assert!(js.contains("id: `web_${now}_${client_id}`"));
        assert!(
            js.contains("/^[a-z0-9]{8,32}$/"),
            "same client id rule as the server"
        );
        assert!(
            js.contains("indexedDB.open"),
            "queued on the phone while offline"
        );
        let limit = format!(
            "MAX_ORIGINAL = {} * 1024 * 1024",
            crate::serve::MAX_PHOTO_BYTES >> 20
        );
        assert!(js.contains(&limit));
        // The shot types offered are ones the server takes.
        for v in ["wide", "base", "up", "test"] {
            assert!(html.contains(&format!(r#"value="{v}""#)), "{v}");
            assert!(crate::capture::SHOT_TYPES.contains(&v));
        }
        // Every shot type the server takes is offered, the gold-set "test" too.
        for v in crate::capture::SHOT_TYPES {
            assert!(html.contains(&format!(r#"value="{v}""#)), "{v}");
        }
        // The app's home page offers it to editors only, under Crag tools.
        let (_, _, index) = send(&app, get(APP_HOME, None)).await;
        let tools = &index[index
            .find(r#"<section class="editor-only" hidden>"#)
            .unwrap()..];
        assert!(tools[..tools.find("</section>").unwrap()].contains(r#"href="/capture""#));
    }

    // ---- People (super admins) ----

    pub(crate) fn admin_req(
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

    fn roles(body: &str) -> Vec<(String, String)> {
        json(body)["users"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| {
                (
                    u["email"].as_str().unwrap().to_string(),
                    u["role"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn only_super_admins_see_the_people_list() {
        let app = server();
        let (s, h, body) = send(&app, get("/admin", None)).await;
        assert_eq!(s, StatusCode::OK, "the page itself is static: {body}");
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("default-src 'self'")
        );
        let (s, _, _) = send(&app, get("/web/admin/users", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        for who in [CRAG, FRIEND] {
            let c = signed_in(&app, who).await;
            let (s, _, _) = send(&app, get("/web/admin/users", Some(&c))).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{who}");
        }
        let perry = signed_in(&app, PERRY).await;
        let (s, h, body) = send(&app, get("/web/admin/users", Some(&perry))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
        assert_eq!(json(&body)["me"], PERRY);
        assert_eq!(
            roles(&body),
            vec![
                (PERRY.into(), "super_admin".into()),
                (CRAG.into(), "crag_admin".into()),
                (FRIEND.into(), "regular".into()),
            ]
        );
    }

    #[tokio::test]
    async fn only_super_admins_change_roles_and_only_from_our_origin() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let crag = signed_in(&app, CRAG).await;
        let friend = signed_in(&app, FRIEND).await;
        let promote = || Some(serde_json::json!({ "role": "super_admin" }));
        let path = "/web/admin/users/friend%40example.com";
        let cases = [
            (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
            (Some(crag.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
        ];
        for (cookie, origin, want) in cases {
            let (s, _, body) = send(&app, admin_req("PUT", path, cookie, origin, promote())).await;
            assert_eq!(s, want, "{cookie:?} {origin:?}: {body}");
            let (s, _, body) = send(&app, admin_req("DELETE", path, cookie, origin, None)).await;
            assert_eq!(s, want, "delete {cookie:?} {origin:?}: {body}");
        }
        // Nothing changed: friend is still regular.
        let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
        assert_eq!(json(&body)["role"], "regular");

        // Perry makes friend a crag admin; it counts on friend's next request.
        let (s, _, body) = send(
            &app,
            admin_req(
                "PUT",
                path,
                Some(&perry),
                Some(ORIGIN),
                Some(serde_json::json!({ "role": "crag_admin" })),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": FRIEND, "role": "crag_admin" })
        );
        let (_, _, body) = send(&app, get("/web/me", Some(&friend))).await;
        assert_eq!(json(&body)["editor"], true);

        // A role that doesn't exist, or no body.
        let (s, _, _) = send(
            &app,
            admin_req(
                "PUT",
                path,
                Some(&perry),
                Some(ORIGIN),
                Some(serde_json::json!({ "role": "owner" })),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = send(
            &app,
            admin_req("PUT", path, Some(&perry), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_super_admin_invites_and_removes_people() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let (s, _, _) = send(&app, sign_in_req("new@example.com", Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "not invited yet");
        let path = "/web/admin/users/New%40Example.com";
        let (s, _, body) = send(
            &app,
            admin_req(
                "PUT",
                path,
                Some(&perry),
                Some(ORIGIN),
                Some(serde_json::json!({ "role": "regular" })),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let new = signed_in(&app, "new@example.com").await;
        let (s, _, _) = send(
            &app,
            admin_req("DELETE", path, Some(&perry), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, _) = send(&app, get("/web/me", Some(&new))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "signed out at once");
        let (s, _, _) = send(
            &app,
            admin_req("DELETE", path, Some(&perry), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = send(
            &app,
            admin_req(
                "PUT",
                "/web/admin/users/not-an-email",
                Some(&perry),
                Some(ORIGIN),
                Some(serde_json::json!({ "role": "regular" })),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn the_last_super_admin_cant_step_down() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let me = "/web/admin/users/perry%40example.com";
        let (s, _, body) = send(
            &app,
            admin_req(
                "PUT",
                me,
                Some(&perry),
                Some(ORIGIN),
                Some(serde_json::json!({ "role": "regular" })),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        let (s, _, _) = send(
            &app,
            admin_req("DELETE", me, Some(&perry), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        let (_, _, body) = send(&app, get("/web/me", Some(&perry))).await;
        assert_eq!(json(&body)["role"], "super_admin");
    }

    #[test]
    fn the_home_page_offers_people_to_super_admins_only() {
        let index = include_str!("../web/app/index.html");
        assert!(index.contains(r#"<a class="tool super-admin-only" href="/admin" hidden>"#));
        let js = include_str!("../web/app/admin.js");
        assert!(js.contains("requireSignIn({ superAdmin: true })"));
    }

    // ---- "This is wrong" reports ----

    fn report_req(
        cookie: Option<&str>,
        origin: Option<&str>,
        photo: Option<&[u8]>,
        fs: &[(&str, &str)],
    ) -> Request<Body> {
        let (ct, body) = form(photo, fs);
        let mut b = Request::post("/web/reports").header(header::CONTENT_TYPE, ct);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body)).unwrap()
    }

    const REPORT: &[(&str, &str)] = &[
        ("request_id", "3f9c2a7e61b04d0c"),
        ("status", "match"),
        ("what", "wrong_wall"),
        ("note", "It's the Pedestal"),
        ("area_uuid", AREA),
        (
            "climbs",
            "6c2d1e4a-9b3f-5a7e-8c1d-2e4f6a8b0c12,local:new-one",
        ),
        ("lat", "43.41"),
        ("lng", "-89.71"),
        ("accuracy_m", "12"),
    ];

    #[tokio::test]
    async fn anyone_signed_in_can_report_and_only_editors_review() {
        let app = server();
        let friend = signed_in(&app, FRIEND).await;
        let crag = signed_in(&app, CRAG).await;
        // Signed out, or from another site: refused.
        let (s, _, _) = send(&app, report_req(None, Some(ORIGIN), None, REPORT)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _, _) = send(&app, report_req(Some(&friend), Some(EVIL), None, REPORT)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, body) = send(&app, report_req(Some(&friend), Some(ORIGIN), None, REPORT)).await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        assert_eq!(json(&body)["photo_kept"], false);

        // A regular climber can't read reports.
        let (s, _, _) = send(&app, get("/web/reports", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&app, get("/reports", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK);
        let (s, h, body) = send(&app, get("/web/reports", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
        let r = &json(&body)["reports"][0];
        assert_eq!(r["id"], id.as_str());
        assert_eq!(r["reporter"], FRIEND);
        assert_eq!(r["what"], "wrong_wall");
        assert_eq!(r["climbs"][1]["climb_uuid"], "local:new-one");
        assert_eq!(r["has_photo"], false);

        // Resolving: editors only, from our origin.
        let path = format!("/web/reports/{id}");
        let done = serde_json::json!({"resolved": true});
        let (s, _, _) = send(
            &app,
            admin_req(
                "PUT",
                &path,
                Some(&friend),
                Some(ORIGIN),
                Some(done.clone()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(
            &app,
            admin_req("PUT", &path, Some(&crag), Some(EVIL), Some(done.clone())),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(
            &app,
            admin_req("PUT", &path, Some(&crag), Some(ORIGIN), Some(done.clone())),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, _) = send(
            &app,
            admin_req(
                "PUT",
                "/web/reports/nope",
                Some(&crag),
                Some(ORIGIN),
                Some(done),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (_, _, body) = send(&app, get("/web/reports", Some(&crag))).await;
        assert_eq!(json(&body)["reports"], serde_json::json!([]));
        let (_, _, body) = send(&app, get("/web/reports?all=true", Some(&crag))).await;
        assert_eq!(json(&body)["reports"][0]["resolved_by"], CRAG);
    }

    #[tokio::test]
    async fn reports_refuse_bad_fields() {
        let app = server();
        let friend = signed_in(&app, FRIEND).await;
        for (k, v) in [
            ("what", "rude"),
            ("status", "maybe"),
            ("request_id", "../../x"),
            ("area_uuid", "<b>"),
            ("lat", "123"),
        ] {
            let mut fs: Vec<(&str, &str)> =
                REPORT.iter().filter(|(n, _)| *n != k).copied().collect();
            fs.push((k, v));
            let (s, _, body) = send(&app, report_req(Some(&friend), Some(ORIGIN), None, &fs)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{k}={v}: {body}");
        }
    }

    #[tokio::test]
    async fn a_reports_photo_is_kept_only_when_the_climber_shares_it() {
        let dir = tempfile::tempdir().unwrap();
        let app = build(Opts {
            keep_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        });
        let friend = signed_in(&app, FRIEND).await;
        let crag = signed_in(&app, CRAG).await;
        let photo = jpeg(7);
        // Sent without the tick: dropped.
        let (s, _, body) = send(
            &app,
            report_req(Some(&friend), Some(ORIGIN), Some(&photo), REPORT),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["photo_kept"], false);
        let kept_dir = dir.path().join("reports");
        assert!(!kept_dir.exists() || std::fs::read_dir(&kept_dir).unwrap().count() == 0);
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let (s, _, _) = send(&app, get(&format!("/web/reports/{id}/photo"), Some(&crag))).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // With it: kept, and only editors see it.
        let mut fs = REPORT.to_vec();
        fs.push(("share_photo", "true"));
        let (s, _, body) = send(
            &app,
            report_req(Some(&friend), Some(ORIGIN), Some(&photo), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["photo_kept"], true);
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let path = format!("/web/reports/{id}/photo");
        let (s, _, _) = send(&app, get(&path, Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let res = app.clone().oneshot(get(&path, Some(&crag))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CONTENT_TYPE], "image/jpeg");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], &photo[..]);

        // A shared "photo" that isn't a JPEG is refused, and nothing is stored.
        let (s, _, _) = send(
            &app,
            report_req(Some(&friend), Some(ORIGIN), Some(b"not a jpeg"), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(std::fs::read_dir(&kept_dir).unwrap().count(), 1);
    }

    /// Storage that always reports 1 GB free against a 2 GB floor.
    fn low_disk() -> crate::storage::Storage {
        crate::storage::Storage::new(2 << 30).with_probe(|_| Ok(1 << 30))
    }

    #[tokio::test]
    async fn a_report_goes_in_without_its_photo_when_the_disk_is_nearly_full() {
        let dir = tempfile::tempdir().unwrap();
        let app = build(Opts {
            keep_dir: Some(dir.path().into()),
            storage: Some(low_disk()),
            ..Default::default()
        });
        let friend = signed_in(&app, FRIEND).await;
        let crag = signed_in(&app, CRAG).await;
        let mut fs = REPORT.to_vec();
        fs.push(("share_photo", "true"));
        let (s, _, body) = send(
            &app,
            report_req(Some(&friend), Some(ORIGIN), Some(&jpeg(7)), &fs),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["photo_kept"], false);
        let kept_dir = dir.path().join("reports");
        assert!(!kept_dir.exists() || std::fs::read_dir(&kept_dir).unwrap().count() == 0);
        // The report itself is there for the crag admin.
        let (_, _, body) = send(&app, get("/web/reports", Some(&crag))).await;
        let reports = json(&body)["reports"].as_array().unwrap().clone();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["has_photo"], false);
        assert_eq!(reports[0]["note"], "It's the Pedestal");
    }

    #[test]
    fn the_identify_page_flags_wrong_answers_without_the_photo_unless_ticked() {
        let store = STORE_JS;
        assert!(store.contains("\"/web/reports\""));
        // The photo is attached only inside the tick's branch.
        let tick = store.find("if (tick.checked && entry.blob) {").unwrap();
        let photo = store.rfind("form.append(\"photo\"").unwrap();
        let close = tick + store[tick..].find('}').unwrap();
        assert!(photo > tick && photo < close);
        assert_eq!(store.matches("form.append(\"photo\"").count(), 2); // identify + report
        for html in [IDENTIFY_HTML, HISTORY_HTML] {
            assert!(html.contains("/web/store.js"));
        }
    }

    // ---- Suggested lines ----

    /// A desk server with captures and suggestions; pending photos go to
    /// `<dir>/kept/suggestions` when `keep`.
    fn suggest_server(keep: bool) -> (Desk, PathBuf) {
        suggest_server_over(keep, &[("wall", 7)])
    }

    fn suggest_server_over(keep: bool, files: &[(&str, u64)]) -> (Desk, PathBuf) {
        suggest_server_full(keep, files, false)
    }

    fn suggest_server_full(keep: bool, files: &[(&str, u64)], pack: bool) -> (Desk, PathBuf) {
        let Desk {
            _dir,
            server,
            app,
            photos,
            annotations,
            captures,
            cache,
        } = desk_server_full(true, true, files, pack);
        let kept = _dir.path().join("kept").join("suggestions");
        let s =
            crate::suggest::Suggestions::open(&annotations, keep.then(|| kept.clone())).unwrap();
        // Rebuild the server around the same folders, now with suggestions.
        drop(app);
        let server = Arc::try_unwrap(server).ok().expect("one owner");
        let reports = crate::reports::Reports::open(&annotations, None).unwrap();
        let server = Arc::new(
            server
                .with_suggestions(s)
                .unwrap()
                .with_reports(reports)
                .unwrap(),
        );
        let d = Desk {
            app: crate::serve::app(server.clone()),
            server,
            photos,
            annotations,
            captures,
            cache,
            _dir,
        };
        (d, kept)
    }

    const LINE: &str = r#"[{"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
        "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]], "hidden": [[1, 2]]}]"#;

    fn suggest_req(
        cookie: &str,
        origin: &str,
        client: &str,
        consent: bool,
        lines: &str,
        seed: u64,
    ) -> Request<Body> {
        suggest_req_with(cookie, origin, client, consent, lines, seed, &[])
    }

    /// As [`suggest_req`], with more form fields.
    fn suggest_req_with(
        cookie: &str,
        origin: &str,
        client: &str,
        consent: bool,
        lines: &str,
        seed: u64,
        more: &[(&str, &str)],
    ) -> Request<Body> {
        // Each client id stands for one photo, taken at one time: the same id
        // gives the same time, as a retry from the page does.
        let at = (1_764_806_400_000 + i64::from(client.as_bytes()[client.len() - 1])).to_string();
        let mut fs = vec![
            ("client_id", client),
            ("captured_at_millis", at.as_str()),
            ("request_id", "3f9c2a7e61b04d0c"),
            ("answer", "no_match"),
            ("lines", lines),
            ("lat", "43.41"),
            ("lng", "-89.71"),
        ];
        if consent {
            fs.push(("consent", "true"));
            // The page sends the licence with the consent; a test that wants
            // it missing passes its own "licence" field.
            if !more.iter().any(|(k, _)| *k == "licence") {
                fs.push(("licence", crate::suggest::LICENCE_VERSION));
            }
        }
        fs.extend_from_slice(more);
        let photo = jpeg(seed);
        let (ct, body) = form(Some(&photo), &fs);
        Request::post("/web/suggestions")
            .header(header::CONTENT_TYPE, ct)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, origin)
            .body(Body::from(body))
            .unwrap()
    }

    fn files_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |d| d.count())
    }

    #[tokio::test]
    async fn the_suggest_page_is_the_desk_cut_down_for_anyone_signed_in() {
        let (d, _) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let (s, h, _) = send(&d.app, get("/suggest/", None)).await;
        assert!(s.is_redirection(), "{s}");
        assert_eq!(h[header::LOCATION], APP_HOME);
        let (s, h, body) = send(&d.app, get("/suggest/", Some(&friend))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"<body data-mode="suggest">"#));
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("blob:")
        );
        for asset in ["/suggest/desk.js", "/suggest/desk.css"] {
            let (s, _, _) = send(&d.app, get(asset, Some(&friend))).await;
            assert_eq!(s, StatusCode::OK, "{asset}");
        }
        // The climb lists the editor needs, for a regular climber too.
        let (s, _, body) = send(&d.app, get("/suggest/api/climbs?q=crack", Some(&friend))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (s, _, body) = send(
            &d.app,
            get(
                "/suggest/api/near?lat=43.41&lng=-89.71&on=local:x",
                Some(&friend),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(json(&body)["areas"].is_array());
        // ...but not the desk's own.
        let (s, _, _) = send(&d.app, get("/desk/api/photos", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    /// Rebuilds `d` around the same folders with `storage`'s free-space floor.
    fn with_storage(d: Desk, storage: crate::storage::Storage) -> Desk {
        let Desk {
            _dir,
            server,
            app,
            photos,
            annotations,
            captures,
            cache,
        } = d;
        drop(app);
        let server = Arc::try_unwrap(server).ok().expect("one owner");
        let server = Arc::new(server.with_storage(storage, crate::storage::Retention::default()));
        Desk {
            app: crate::serve::app(server.clone()),
            server,
            photos,
            annotations,
            captures,
            cache,
            _dir,
        }
    }

    #[tokio::test]
    async fn a_climber_may_have_twenty_suggestions_waiting_and_no_more() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let max = crate::suggest::MAX_PENDING_PER_ACCOUNT;
        for i in 0..max {
            let (s, _, body) = send(
                &d.app,
                suggest_req(&friend, ORIGIN, &format!("friend{i:04}"), true, LINE, 11),
            )
            .await;
            assert_eq!(s, StatusCode::CREATED, "{i}: {body}");
        }
        assert_eq!(files_in(&kept), max as usize);
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friendmore", true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
        assert_eq!(json(&body)["error"]["code"], "too_many_pending");
        assert!(
            json(&body)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("waiting for a crag admin")
        );
        assert_eq!(files_in(&kept), max as usize, "nothing written");
        // A retry of one already sent still answers as before.
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0000", true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["state"], "pending");
        // Another climber isn't held up by it.
        let other = signed_in(&d.app, PERRY).await;
        let (_, _, body) = send(&d.app, get("/web/me", Some(&other))).await;
        assert_eq!(json(&body)["role"], "super_admin");
    }

    #[tokio::test]
    async fn suggestions_and_captures_are_refused_when_the_disk_is_nearly_full() {
        let (d, kept) = suggest_server(true);
        let d = with_storage(d, low_disk());
        let friend = signed_in(&d.app, FRIEND).await;
        let perry = signed_in(&d.app, PERRY).await;
        let before = captured(&d).len();
        for cookie in [&friend, &perry] {
            let (s, _, body) = send(
                &d.app,
                suggest_req(cookie, ORIGIN, "friend0001", true, LINE, 11),
            )
            .await;
            assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{body}");
            assert_eq!(json(&body)["error"]["code"], "storage_full");
        }
        assert_eq!(files_in(&kept), 0);
        let (s, _, body) = send(
            &d.app,
            capture_req(
                Some(&perry),
                Some(ORIGIN),
                Some(&jpeg(21)),
                &capture_fields(now_ms() - 5_000),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{body}");
        assert_eq!(captured(&d).len(), before);
        // Refusals that come first still come first: no session, wrong site.
        let (s, _, _) = send(
            &d.app,
            capture_req(
                None,
                Some(ORIGIN),
                Some(&jpeg(21)),
                &capture_fields(now_ms()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _, _) = send(
            &d.app,
            suggest_req(&friend, EVIL, "friend0001", true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    // ---- Delete my data ----

    #[tokio::test]
    async fn delete_my_data_removes_a_climbers_photos_and_name_and_signs_them_out() {
        let (d, kept) = suggest_server(true);
        // Reports that keep shared photos, next to the suggestions.
        let report_photos = d._dir.path().join("kept").join("reports");
        let Desk {
            _dir,
            server,
            app,
            photos,
            annotations,
            captures,
            cache,
        } = d;
        drop(app);
        let mut server = Arc::try_unwrap(server).ok().expect("one owner");
        server.reports = Some(Arc::new(
            crate::reports::Reports::open(&annotations, Some(report_photos.clone())).unwrap(),
        ));
        let server = Arc::new(server);
        let d = Desk {
            app: crate::serve::app(server.clone()),
            server,
            photos,
            annotations,
            captures,
            cache,
            _dir,
        };

        let phone = signed_in(&d.app, FRIEND).await;
        let laptop = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        // One suggestion approved (now a reference photo), one still waiting.
        let (_, _, body) = send(
            &d.app,
            suggest_req(&phone, ORIGIN, "friend0001", true, LINE, 11),
        )
        .await;
        let approved = json(&body)["id"].as_str().unwrap().to_string();
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{approved}/approve"),
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (s, _, _) = send(
            &d.app,
            suggest_req(&phone, ORIGIN, "friend0002", true, LINE, 12),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(files_in(&kept), 1);
        // A report with the photo shared, and the crag admin's own report.
        let mut fs = REPORT.to_vec();
        fs.extend([("share_photo", "true"), ("lat", "43.41"), ("lng", "-89.71")]);
        for cookie in [&phone, &crag] {
            let (s, _, body) = send(
                &d.app,
                report_req(Some(cookie), Some(ORIGIN), Some(&jpeg(7)), &fs),
            )
            .await;
            assert_eq!(s, StatusCode::CREATED, "{body}");
            assert_eq!(json(&body)["photo_kept"], true);
        }
        assert_eq!(files_in(&report_photos), 2);
        let origins = || {
            d.server
                .desk
                .as_ref()
                .unwrap()
                .store()
                .origins_of_photo(&approved)
                .unwrap()
        };
        assert!(
            origins()
                .iter()
                .any(|o| climbid_engine_topo::db::email_of(&o.by) == Some(FRIEND))
        );
        // The approved photo names the climber who sent it, on the crag admin's desk.
        let uploader_of = |rows: Vec<(String, Option<String>)>| {
            rows.into_iter().find(|(id, _)| *id == approved).unwrap().1
        };
        assert_eq!(
            uploader_of(desk_uploaders(&d, &crag).await).as_deref(),
            Some(FRIEND)
        );

        // Refused without our origin or a session, and nothing changes.
        let del = |cookie: Option<&str>, origin: Option<&str>| {
            admin_req("DELETE", "/web/me", cookie, origin, None)
        };
        for (cookie, origin, want) in [
            (Some(phone.as_str()), None, StatusCode::FORBIDDEN),
            (Some(phone.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
            (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (
                Some("climbid_session=forged"),
                Some(ORIGIN),
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let (s, _, _) = send(&d.app, del(cookie, origin)).await;
            assert_eq!(s, want, "{cookie:?} {origin:?}");
        }
        assert_eq!(files_in(&kept), 1);
        assert_eq!(files_in(&report_photos), 2);
        let (s, _, _) = send(&d.app, get("/web/me", Some(&laptop))).await;
        assert_eq!(s, StatusCode::OK);

        let (s, h, body) = send(&d.app, del(Some(&phone), Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({
                "suggestions": 1, "reports": 1, "report_photos": 1,
                "lines": origins().len(), "checks": 0, "uploads": 1, "sessions": 2
            })
        );
        assert!(
            h[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        // Signed out on every device.
        for c in [&phone, &laptop] {
            let (s, _, _) = send(&d.app, get("/web/me", Some(c))).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED);
        }
        // Their address is left in one place only: the fresh users row that lets
        // them sign in again.
        assert_eq!(places_naming(&d.annotations, FRIEND), ["users.email"]);
        // The waiting photo is gone; the approved one stays a reference photo,
        // without the climber's name.
        assert_eq!(files_in(&kept), 0);
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        let list = json(&body)["suggestions"].as_array().unwrap().clone();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], approved.as_str());
        assert_eq!(list[0]["suggester"], crate::auth::DELETED_ACCOUNT);
        assert!(desk_photo_ids(&d, &crag).await.contains(&approved));
        assert_eq!(uploader_of(desk_uploaders(&d, &crag).await), None);
        assert!(
            origins()
                .iter()
                .all(|o| climbid_engine_topo::db::unnamed(&o.by))
        );
        assert!(
            origins()
                .iter()
                .all(|o| climbid_engine_topo::db::email_of(&o.approved_by) == Some(CRAG))
        );
        // Their report stays for the crag admin, without photo, name, note or place;
        // the crag admin's own report is untouched.
        assert_eq!(files_in(&report_photos), 1);
        let (_, _, body) = send(&d.app, get("/web/reports?all=true", Some(&crag))).await;
        let reports = json(&body)["reports"].as_array().unwrap().clone();
        assert_eq!(reports.len(), 2);
        let theirs = reports
            .iter()
            .find(|r| r["reporter"] == crate::auth::DELETED_ACCOUNT)
            .unwrap();
        assert_eq!(theirs["has_photo"], false);
        assert_eq!(theirs["note"], "");
        assert!(theirs["lat"].is_null() && theirs["lng"].is_null());
        assert_eq!(theirs["what"], "wrong_wall");
        let mine = reports.iter().find(|r| r["reporter"] == CRAG).unwrap();
        assert_eq!(mine["has_photo"], true);
        assert_eq!(mine["note"], "It's the Pedestal");
        // The crag admin is still signed in, and the climber can sign in again.
        let (s, _, _) = send(&d.app, get("/web/me", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK);
        let again = signed_in(&d.app, FRIEND).await;
        let (s, _, body) = send(&d.app, get("/web/me", Some(&again))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(json(&body)["role"], "regular");
        // Nothing left to delete the second time.
        let (_, _, body) = send(&d.app, del(Some(&again), Some(ORIGIN))).await;
        assert_eq!(
            json(&body),
            serde_json::json!({
                "suggestions": 0, "reports": 0, "report_photos": 0, "lines": 0, "checks": 0,
                "uploads": 0, "sessions": 1
            })
        );
    }

    /// Every `table.column` in the database with a value that holds `email`.
    fn places_naming(db: &Path, email: &str) -> Vec<String> {
        let c = rusqlite::Connection::open(db).unwrap();
        let tables: Vec<String> = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut out = Vec::new();
        for t in tables {
            let cols: Vec<String> = c
                .prepare("SELECT name FROM pragma_table_info(?1)")
                .unwrap()
                .query_map([&t], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            for col in cols {
                let n: i64 = c
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM \"{t}\" WHERE instr(CAST(\"{col}\" AS TEXT), ?1) > 0"
                        ),
                        [email],
                        |r| r.get(0),
                    )
                    .unwrap();
                // The test tokens' Google subject is made from the address; a
                // real one is a number.
                if n > 0 && (t.as_str(), col.as_str()) != ("sessions", "google_sub") {
                    out.push(format!("{t}.{col}"));
                }
            }
        }
        out
    }

    #[tokio::test]
    async fn an_admin_who_deletes_their_data_is_unnamed_everywhere_and_keeps_their_crags() {
        let (d, _kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let perry = signed_in(&d.app, PERRY).await;
        // The crag admin approves a climber's lines, and deletes a photo.
        let (_, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0001", true, LINE, 11),
        )
        .await;
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{id}/approve"),
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "DELETE",
                "/desk/api/photos/wall",
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let store = d.server.desk.as_ref().unwrap().store();
        assert!(
            store
                .origins_of_photo(&id)
                .unwrap()
                .iter()
                .all(|o| climbid_engine_topo::db::email_of(&o.approved_by) == Some(CRAG))
        );
        assert_eq!(
            climbid_engine_topo::db::email_of(&store.trash().unwrap()[0].deleted_by),
            Some(CRAG)
        );
        // However much they did, their address is in one place: the users table.
        assert_eq!(places_naming(&d.annotations, CRAG), ["users.email"]);
        assert_eq!(places_naming(&d.annotations, FRIEND), ["users.email"]);

        let (s, _, body) = send(
            &d.app,
            admin_req("DELETE", "/web/me", Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        // What they approved and deleted stays, and names nobody.
        let origins = store.origins_of_photo(&id).unwrap();
        assert!(!origins.is_empty());
        assert!(
            origins
                .iter()
                .all(|o| climbid_engine_topo::db::unnamed(&o.approved_by))
        );
        assert!(
            origins
                .iter()
                .any(|o| climbid_engine_topo::db::email_of(&o.by) == Some(FRIEND))
        );
        let trash = store.trash().unwrap();
        assert_eq!(trash.len(), 1);
        let by = trash[0].deleted_by.as_ref().expect("still their old row");
        assert_eq!(by.email, None);
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&perry))).await;
        let row = &json(&body)["suggestions"][0];
        assert_eq!(row["suggester"], FRIEND);
        assert_eq!(row["decided_by"], crate::auth::DELETED_ACCOUNT);
        assert_eq!(places_naming(&d.annotations, CRAG), ["users.email"]);
        // Signed out, but still a crag admin of the same crags on signing in again.
        let (s, _, _) = send(&d.app, get("/web/me", Some(&crag))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let crag = signed_in(&d.app, CRAG).await;
        let (_, _, body) = send(&d.app, get("/web/me", Some(&crag))).await;
        assert_eq!(json(&body)["role"], "crag_admin");
        assert!(desk_photo_ids(&d, &crag).await.contains(&id));
        // And the photo they deleted can still be restored by them.
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "POST",
                "/desk/api/trash/wall/restore",
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn delete_my_data_works_for_any_role_and_touches_only_that_account() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let friend = signed_in(&app, FRIEND).await;
        let (s, _, body) = send(
            &app,
            admin_req("DELETE", "/web/me", Some(&perry), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["sessions"], 1);
        let (s, _, _) = send(&app, get("/web/me", Some(&perry))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _, _) = send(&app, get("/web/me", Some(&friend))).await;
        assert_eq!(s, StatusCode::OK);
        // Still a super admin once signed in again: roles aren't data to delete.
        let perry = signed_in(&app, PERRY).await;
        let (_, _, body) = send(&app, get("/web/me", Some(&perry))).await;
        assert_eq!(json(&body)["role"], "super_admin");
    }

    #[test]
    fn the_home_page_offers_delete_my_data_and_clears_the_phone_on_sign_out() {
        assert!(INDEX_HTML.contains(r#"<button id="delete-data" class="link danger">"#));
        let js = INDEX_JS;
        assert!(js.contains(r#"climbid.call("/web/me", { method: "DELETE" })"#));
        // Both sign-outs and the delete clear what the phone keeps.
        assert_eq!(js.matches("await clearLocalData();").count(), 2);
        assert!(STORE_JS.contains(r#"indexedDB.deleteDatabase("climbid-identify")"#));
        assert!(
            STORE_JS.contains(r#"const PRIVATE_CACHED = ["/web/me", "/desk/api/climbs/all"];"#)
        );
        // What the service worker keeps per person is what sign-out clears.
        assert!(SW_JS.contains(r#"const DATA = ["/web/me", "/desk/api/climbs/all"];"#));
    }

    #[tokio::test]
    async fn a_climbers_lines_wait_for_review_and_join_identify_once_approved() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;

        // No consent: refused, and nothing is kept.
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0001", false, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(files_in(&kept), 0);
        // From another site: refused.
        let (s, _, _) = send(
            &d.app,
            suggest_req(&friend, EVIL, "friend0001", true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // Lines off the photo: refused before anything is written.
        let bad = LINE.replace("0.9]", "1.9]");
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0001", true, &bad, 11),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(files_in(&kept), 0);

        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0001", true, LINE, 11),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["state"], "pending");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        assert_eq!(files_in(&kept), 1);
        // Pending: not on the desk, not in identify.
        assert!(!desk_photo_ids(&d, &crag).await.contains(&id));
        assert!(index_lines(&d.server).is_empty());

        // Only editors review.
        let (s, _, _) = send(&d.app, get("/web/suggestions", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let approve = format!("/web/suggestions/{id}/approve");
        let (s, _, _) = send(
            &d.app,
            admin_req("POST", &approve, Some(&friend), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK);
        let row = &json(&body)["suggestions"][0];
        assert_eq!(row["id"], id.as_str());
        assert_eq!(row["suggester"], FRIEND);
        assert_eq!(row["lines"][0]["climb_name"], "Left Crack");
        let (s, h, _) = send(
            &d.app,
            get(&format!("/web/suggestions/{id}/photo"), Some(&crag)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");

        let (s, _, _) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(EVIL), None),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, body) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        wait_for_index(&d.server, &["Left Crack"]).await;
        assert!(desk_photo_ids(&d, &crag).await.contains(&id));
        assert!(
            d.captures
                .join("photos")
                .join(format!("{id}.jpg"))
                .is_file()
        );
        assert!(crate::desk::testdb::has(&d.annotations, &id));
        // The pending copy is gone, and it can't be approved twice.
        assert_eq!(files_in(&kept), 0);
        let (s, _, _) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"][0]["state"], "approved");
        assert_eq!(json(&body)["suggestions"][0]["decided_by"], CRAG);
    }

    // ---- New views offered as reference photos ----

    /// What the identify page sends when a climber offers a new view: a match,
    /// Identify's lines untouched.
    const NEW_VIEW: &[(&str, &str)] =
        &[("reason", "new_view"), ("answer", "match"), ("edited", "")];

    #[tokio::test]
    async fn a_new_view_is_refused_without_consent_or_a_match_and_nothing_is_kept() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let before = captured(&d).len();
        // No consent, from a regular climber or a crag admin: refused.
        for cookie in [&friend, &crag] {
            let (s, _, body) = send(
                &d.app,
                suggest_req_with(cookie, ORIGIN, "view0001", false, LINE, 11, NEW_VIEW),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
            assert!(body.contains("consent=true"), "{body}");
        }
        // consent=yes or 1 is not consent.
        for not_yes in ["yes", "1", "TRUE", ""] {
            let mut more = NEW_VIEW.to_vec();
            more.push(("consent", not_yes));
            let (s, _, _) = send(
                &d.app,
                suggest_req_with(&friend, ORIGIN, "view0001", false, LINE, 11, &more),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{not_yes:?}");
        }
        // A new view of a wall Identify didn't recognise isn't one.
        for answer in ["no_match", "no_coverage"] {
            let (s, _, body) = send(
                &d.app,
                suggest_req_with(
                    &friend,
                    ORIGIN,
                    "view0001",
                    true,
                    LINE,
                    11,
                    &[("reason", "new_view"), ("answer", answer)],
                ),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{answer}: {body}");
            assert!(body.contains("needs answer match"), "{body}");
        }
        // Reasons the server doesn't know are refused, not stored.
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(
                &friend,
                ORIGIN,
                "view0001",
                true,
                LINE,
                11,
                &[("reason", "<b>hi</b>"), ("answer", "match")],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        // From another site: refused.
        let (s, _, _) = send(
            &d.app,
            suggest_req_with(&friend, EVIL, "view0001", true, LINE, 11, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // Signed out: refused.
        let (s, _, _) = send(
            &d.app,
            suggest_req_with("", ORIGIN, "view0001", true, LINE, 11, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // Nothing kept anywhere: no pending photo, no reference photo, no row.
        assert_eq!(files_in(&kept), 0);
        assert_eq!(captured(&d).len(), before);
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn a_new_view_waits_for_review_and_its_guessed_lines_overwrite_nothing() {
        // The climber's photo shows the same rock as "wall".
        let (d, kept) = suggest_server_over(true, &[("wall", 7)]);
        let crag = signed_in(&d.app, CRAG).await;
        let friend = signed_in(&d.app, FRIEND).await;
        draw(&d, &crag, "wall", &[("Left Crack", 0.3)]).await;
        wait_until("wall in the index", || {
            d.server.index.read().unwrap().references.len() == 1
        })
        .await;

        // Identify's line, a little off, sent untouched with the photo.
        let guess = r#"[{"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
             "points": [[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]], "hidden": [[1, 2]]}]"#;
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, "view0002", true, guess, 7, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["state"], "pending");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        assert_eq!(files_in(&kept), 1);
        // A retry from the page changes nothing.
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, "view0002", true, guess, 7, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(files_in(&kept), 1);
        // Pending: not a reference photo yet.
        assert!(!desk_photo_ids(&d, &crag).await.contains(&id));

        // The review list says why it came, and that no line was the climber's.
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        let row = &json(&body)["suggestions"][0];
        assert_eq!(row["id"], id.as_str());
        assert_eq!(row["reason"], "new_view");
        assert_eq!(row["answer"], "match");
        assert_eq!(row["edited"], serde_json::json!([]));
        assert_eq!(row["lines"][0]["hidden"], serde_json::json!([[1, 2]]));

        let approve = format!("/web/suggestions/{id}/approve");
        let (s, _, body) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        wait_until("the new view on the desk", || {
            crate::desk::testdb::has(&d.annotations, &id)
        })
        .await;
        assert!(desk_photo_ids(&d, &crag).await.contains(&id));
        assert_eq!(files_in(&kept), 0, "the pending copy moved, not copied");
        // Give a wrong spread every chance to land, then check it didn't: a guess
        // never overwrites the wall's own line.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert_eq!(
            saved_lines(&d, "wall"),
            vec![(
                "Left Crack".to_string(),
                vec![[0.3, 0.9], [0.3 + 0.05, 0.5], [0.3 + 0.1, 0.1]]
            )]
        );
        // The new reference photo keeps Identify's line as sent.
        assert_eq!(
            saved_lines(&d, &id),
            vec![(
                "Left Crack".to_string(),
                vec![[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]]
            )]
        );
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        let row = &json(&body)["suggestions"][0];
        assert_eq!(row["state"], "approved");
        assert_eq!(row["reason"], "new_view");
    }

    #[tokio::test]
    async fn a_crag_admins_new_view_is_a_reference_photo_at_once() {
        let (d, kept) = suggest_server(true);
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&crag, ORIGIN, "view0003", true, LINE, 13, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["state"], "applied");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        wait_for_index(&d.server, &["Left Crack"]).await;
        assert!(desk_photo_ids(&d, &crag).await.contains(&id));
        // The crag admin who sent it is its uploader.
        assert!(
            desk_uploaders(&d, &crag)
                .await
                .contains(&(id.clone(), Some(CRAG.to_string())))
        );
        // Nothing waits for review, and no pending copy is kept.
        assert_eq!(files_in(&kept), 0);
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn new_views_count_toward_the_waiting_cap_and_stop_when_the_disk_is_nearly_full() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let max = crate::suggest::MAX_PENDING_PER_ACCOUNT;
        for i in 0..max {
            let (s, _, body) = send(
                &d.app,
                suggest_req_with(
                    &friend,
                    ORIGIN,
                    &format!("view{i:04}"),
                    true,
                    LINE,
                    11,
                    NEW_VIEW,
                ),
            )
            .await;
            assert_eq!(s, StatusCode::CREATED, "{i}: {body}");
        }
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, "viewmore", true, LINE, 11, NEW_VIEW),
        )
        .await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
        assert_eq!(json(&body)["error"]["code"], "too_many_pending");
        assert_eq!(files_in(&kept), max as usize, "nothing more written");

        // Nearly out of disk: refused before the photo is read, for anyone.
        let (d, kept) = suggest_server(true);
        let d = with_storage(d, low_disk());
        for who in [FRIEND, CRAG] {
            let cookie = signed_in(&d.app, who).await;
            let (s, _, body) = send(
                &d.app,
                suggest_req_with(&cookie, ORIGIN, "view0001", true, LINE, 11, NEW_VIEW),
            )
            .await;
            assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{who}: {body}");
        }
        assert_eq!(files_in(&kept), 0);
    }

    #[test]
    fn the_new_view_offer_sends_nothing_until_the_climber_ticks_the_box() {
        let js = REFERENCE_JS;
        // The only upload is inside Send's handler, after the tick is checked
        // there, and consent=true is set only in the form that handler sends.
        assert_eq!(js.matches("climbid.call(").count(), 1);
        assert_eq!(js.matches("\"/web/suggestions\"").count(), 1);
        assert_eq!(js.matches("form.append(\"consent\", \"true\")").count(), 1);
        assert_eq!(js.matches("form.append(\"photo\"").count(), 1);
        let handler = js.find("send.addEventListener(\"click\"").unwrap();
        let guard = js.find("if (!tick.checked) return;").unwrap();
        let call = js.find("climbid.call(").unwrap();
        assert!(handler < guard && guard < call);
        // Send starts disabled and every way back unticks the box.
        assert!(js.contains("send.disabled = true;\n  const cancel"));
        assert!(js.matches("tick.checked = false;").count() >= 2);
        // It is offered only for a new view of a wall Identify recognised.
        assert!(js.contains("resp.status === \"match\" && resp.new_view === true"));
        // The guesses stay guesses: nothing counts as drawn by the climber.
        assert!(js.contains("form.append(\"edited\", \"\");"));
        assert!(js.contains("form.append(\"reason\", \"new_view\");"));
        // Every page that can show an answer loads it before using it.
        for html in [IDENTIFY_HTML, HISTORY_HTML, INDEX_HTML] {
            let store = html.find("/web/store.js").unwrap();
            let reference = html.find("/web/reference.js").expect("loads reference.js");
            assert!(store < reference);
        }
        assert!(IDENTIFY_JS.contains("referenceOffer(entry) : null"));
        assert!(HISTORY_JS.contains("referenceOffer(e) : null"));
    }

    #[tokio::test]
    async fn a_suggestion_being_approved_cant_be_decided_again_and_a_failed_approval_waits_again() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0005", true, LINE, 15),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let approve = format!("/web/suggestions/{id}/approve");
        let reject = format!("/web/suggestions/{id}/reject");
        let store = d.server.suggestions.clone().unwrap();

        // Another admin's approval is under way: both decisions get a conflict,
        // and nothing is applied or deleted.
        assert!(store.claim(&id, store.uid("other@example.com")).unwrap());
        for path in [&approve, &reject] {
            let (s, _, body) = send(
                &d.app,
                admin_req("POST", path, Some(&crag), Some(ORIGIN), None),
            )
            .await;
            assert_eq!(s, StatusCode::CONFLICT, "{path}: {body}");
            assert!(body.contains("reload"), "{body}");
        }
        assert_eq!(files_in(&kept), 1);
        assert!(!desk_photo_ids(&d, &crag).await.contains(&id));
        // The photo still shows while it's applied.
        let (s, _, _) = send(
            &d.app,
            get(&format!("/web/suggestions/{id}/photo"), Some(&crag)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(store.release(&id).unwrap());

        // An approval that fails part way leaves it waiting, not stuck.
        let photo = kept.join(format!("{id}.jpg"));
        let bytes = std::fs::read(&photo).unwrap();
        std::fs::remove_file(&photo).unwrap();
        let (s, _, body) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        let row = &json(&body)["suggestions"][0];
        assert_eq!(row["id"], id.as_str());
        assert_eq!(row["state"], "pending");
        assert_eq!(row["decided_by"], serde_json::Value::Null);
        assert!(!desk_photo_ids(&d, &crag).await.contains(&id));

        // With the photo back, it approves once, and then nothing more.
        std::fs::write(&photo, bytes).unwrap();
        let (s, _, body) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(desk_photo_ids(&d, &crag).await.contains(&id));
        for path in [&approve, &reject] {
            let (s, _, _) = send(
                &d.app,
                admin_req("POST", path, Some(&crag), Some(ORIGIN), None),
            )
            .await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"][0]["state"], "approved");
        assert_eq!(json(&body)["suggestions"][0]["decided_by"], CRAG);
        assert!(!store.release(&id).unwrap());
    }

    #[tokio::test]
    async fn two_approvals_at_once_apply_the_suggestion_once() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0006", true, LINE, 16),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let approve = format!("/web/suggestions/{id}/approve");
        let reject = format!("/web/suggestions/{id}/reject");
        let (a, b) = tokio::join!(
            send(
                &d.app,
                admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None)
            ),
            send(
                &d.app,
                admin_req("POST", &reject, Some(&crag), Some(ORIGIN), None)
            ),
        );
        let ok = [a.0, b.0].iter().filter(|s| **s == StatusCode::OK).count();
        assert_eq!(ok, 1, "approve {} / reject {}", a.0, b.0);
        for s in [a.0, b.0] {
            assert!(
                [StatusCode::OK, StatusCode::CONFLICT, StatusCode::NOT_FOUND].contains(&s),
                "{s}"
            );
        }
        assert_eq!(files_in(&kept), 0);
        let (_, _, body) = send(&d.app, get("/web/suggestions?all=true", Some(&crag))).await;
        let state = json(&body)["suggestions"][0]["state"].clone();
        // Whichever won, the reference set agrees with the record.
        let on_desk = desk_photo_ids(&d, &crag).await.contains(&id);
        if a.0 == StatusCode::OK {
            assert_eq!(state, "approved");
            assert!(on_desk);
        } else {
            assert_eq!(state, "rejected");
            assert!(!on_desk);
        }
    }

    #[tokio::test]
    async fn a_rejected_suggestions_photo_is_deleted() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0002", true, LINE, 12),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        // A retry of the same photo changes nothing.
        let (s, _, _) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0002", true, LINE, 12),
        )
        .await;
        assert!(s.is_success());
        assert_eq!(files_in(&kept), 1);
        let reject = format!("/web/suggestions/{id}/reject");
        let (s, _, _) = send(
            &d.app,
            admin_req("POST", &reject, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(files_in(&kept), 0);
        assert!(!d.captures.join("photos").join(format!("{id}.jpg")).exists());
        let (s, _, _) = send(
            &d.app,
            get(&format!("/web/suggestions/{id}/photo"), Some(&crag)),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(index_lines(&d.server).is_empty());
    }

    #[tokio::test]
    async fn an_editors_lines_apply_at_once_even_without_a_keep_folder() {
        let (d, kept) = suggest_server(false);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        // Nowhere to keep a pending photo: regular climbers are turned away.
        let (s, _, _) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "friend0003", true, LINE, 13),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // An editor still needs to say yes to keeping the photo.
        let (s, _, _) = send(
            &d.app,
            suggest_req(&crag, ORIGIN, "crag00001", false, LINE, 13),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, body) = send(
            &d.app,
            suggest_req(&crag, ORIGIN, "crag00001", true, LINE, 13),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["state"], "applied");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        wait_for_index(&d.server, &["Left Crack"]).await;
        assert!(desk_photo_ids(&d, &crag).await.contains(&id));
        assert_eq!(files_in(&kept), 0);
    }

    /// Draws `lines` (name, x) on desk photo `id` and saves it.
    async fn draw(d: &Desk, cookie: &str, id: &str, lines: &[(&str, f64)]) {
        let (s, _, body) = send(
            &d.app,
            get(&format!("/desk/api/photos/{id}/annotation"), Some(cookie)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let mut sc = json(&body)["sidecar"].clone();
        sc["lines"] = lines
            .iter()
            .map(|(name, x)| {
                serde_json::json!({
                    "climb_uuid": format!("local:{}", name.to_lowercase().replace(' ', "-")),
                    "climb_name": name,
                    "points": [[x, 0.9], [x + 0.05, 0.5], [x + 0.1, 0.1]]
                })
            })
            .collect();
        let mut req = desk_put(Some(cookie), Some(ORIGIN), sc.to_string());
        *req.uri_mut() = format!("/desk/api/photos/{id}/annotation").parse().unwrap();
        let (s, _, body) = send(&d.app, req).await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }

    fn check_req(cookie: Option<&str>, origin: Option<&str>, method: &str) -> Request<Body> {
        let mut b = Request::builder()
            .method(method)
            .uri("/desk/api/photos/wall/checks/local:left-crack")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(r#"{"checked_on": "2026-12-01"}"#))
            .unwrap()
    }

    #[tokio::test]
    async fn only_editors_from_our_origin_check_lines_and_delete_my_data_drops_their_name() {
        let (d, _) = suggest_server(true);
        let crag = signed_in(&d.app, CRAG).await;
        let friend = signed_in(&d.app, FRIEND).await;
        draw(&d, &crag, "wall", &[("Left Crack", 0.3)]).await;
        let store = || d.server.desk.as_ref().unwrap().store();
        for (what, cookie, origin, want) in [
            ("signed out", None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (
                "a regular climber",
                Some(friend.as_str()),
                Some(ORIGIN),
                StatusCode::FORBIDDEN,
            ),
            (
                "no origin",
                Some(crag.as_str()),
                None,
                StatusCode::FORBIDDEN,
            ),
            (
                "another origin",
                Some(crag.as_str()),
                Some(EVIL),
                StatusCode::FORBIDDEN,
            ),
        ] {
            for m in ["PUT", "DELETE"] {
                let (s, _, body) = send(&d.app, check_req(cookie, origin, m)).await;
                assert_eq!(s, want, "{what} {m}: {body}");
            }
        }
        assert!(store().checks_of_photo("wall").unwrap().is_empty());

        // A crag admin at the crag checks it: recorded with their address.
        let (s, _, body) = send(&d.app, check_req(Some(&crag), Some(ORIGIN), "PUT")).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["by"], CRAG);
        let (_, _, body) = send(&d.app, get("/desk/api/photos/wall/origins", Some(&crag))).await;
        assert_eq!(json(&body)[0]["check"]["checked_on"], "2026-12-01");

        // "Delete my data": the check stays, without their name.
        let (s, _, body) = send(
            &d.app,
            admin_req("DELETE", "/web/me", Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["checks"], 1);
        let checks = store().checks_of_photo("wall").unwrap();
        let by = checks["local:left-crack"].by.as_ref();
        assert_eq!(by.map(|p| p.email.clone()), Some(None), "kept, unnamed");
        assert_eq!(checks["local:left-crack"].checked_on, "2026-12-01");
    }

    #[tokio::test]
    async fn only_editors_from_our_origin_link_local_climbs() {
        let (d, _) = suggest_server(true);
        let crag = signed_in(&d.app, CRAG).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let req = |cookie: Option<&str>, origin: Option<&str>, method: &str| {
            let mut b = Request::builder()
                .method(method)
                .uri("/desk/api/aliases/local:left-crack")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            if let Some(o) = origin {
                b = b.header(header::ORIGIN, o);
            }
            b.body(Body::from(r#"{"climb_uuid": "x"}"#)).unwrap()
        };
        for (what, cookie, origin, want) in [
            ("signed out", None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (
                "a regular climber",
                Some(friend.as_str()),
                Some(ORIGIN),
                StatusCode::FORBIDDEN,
            ),
            (
                "no origin",
                Some(crag.as_str()),
                None,
                StatusCode::FORBIDDEN,
            ),
            (
                "another origin",
                Some(crag.as_str()),
                Some(EVIL),
                StatusCode::FORBIDDEN,
            ),
        ] {
            for m in ["PUT", "DELETE"] {
                let (s, _, body) = send(&d.app, req(cookie, origin, m)).await;
                assert_eq!(s, want, "{what} {m}: {body}");
            }
        }
        let (s, _, _) = send(&d.app, get("/desk/api/aliases", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, body) = send(&d.app, get("/desk/api/aliases", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(
            d.server
                .desk
                .as_ref()
                .unwrap()
                .store()
                .aliases()
                .unwrap()
                .is_empty()
        );
    }

    fn saved_lines(d: &Desk, id: &str) -> Vec<(String, Vec<[f64; 2]>)> {
        let text = crate::desk::testdb::text(&d.annotations, id);
        climbid_engine_topo::format::Sidecar::from_json(&text)
            .unwrap()
            .lines
            .into_iter()
            .map(|l| (l.climb_name, l.points))
            .collect()
    }

    #[tokio::test]
    async fn an_approved_line_is_redrawn_on_the_walls_other_photos_or_set_aside() {
        // "wall" and the climber's photo show the same rock; "other" and "lonely" don't.
        let (d, _) = suggest_server_over(true, &[("wall", 7), ("other", 99), ("lonely", 55)]);
        let crag = signed_in(&d.app, CRAG).await;
        draw(
            &d,
            &crag,
            "wall",
            &[("Left Crack", 0.3), ("Right Face", 0.6)],
        )
        .await;
        draw(&d, &crag, "other", &[("Left Crack", 0.2), ("Pine", 0.7)]).await;
        draw(&d, &crag, "lonely", &[("Left Crack", 0.4)]).await;
        wait_until("all three photos in the index", || {
            d.server.index.read().unwrap().references.len() == 3
        })
        .await;
        assert_eq!(index_ids(&d.server).len(), 3, "{:?}", index_ids(&d.server));

        // A crag admin fixes Left Crack from Identify, on a photo of the same rock as "wall".
        let fixed = r#"[{"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
            "points": [[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]]}]"#;
        let (s, _, body) = send(
            &d.app,
            suggest_req(&crag, ORIGIN, "crag00002", true, fixed, 7),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let fix = json(&body)["id"].as_str().unwrap().to_string();

        // "wall": Left Crack now follows the fix; Right Face is untouched.
        let mut wall = vec![];
        let start = std::time::Instant::now();
        while start.elapsed() < BACKGROUND_DEADLINE {
            wall = saved_lines(&d, "wall");
            if wall[0].1[0][0] > 0.45 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let left = &wall.iter().find(|l| l.0 == "Left Crack").unwrap().1;
        let (a, b) = (left[0], left[left.len() - 1]);
        assert!(
            (a[0] - 0.5).abs() < 0.02 && (a[1] - 0.9).abs() < 0.02,
            "{left:?}"
        );
        assert!(
            (b[0] - 0.6).abs() < 0.02 && (b[1] - 0.1).abs() < 0.02,
            "{left:?}"
        );
        assert_eq!(
            wall.iter().find(|l| l.0 == "Right Face").unwrap().1,
            vec![[0.6, 0.9], [0.65, 0.5], [0.7, 0.1]]
        );
        // The version before is in the history.
        let history = crate::desk::testdb::history(&d.annotations, "wall").len();
        assert!(history >= 1);

        // "other" doesn't match: its Left Crack is set aside, Pine stays. The job
        // may reach it after "wall", so wait for it the same way.
        let mut other: Vec<String> = vec![];
        let start = std::time::Instant::now();
        while start.elapsed() < BACKGROUND_DEADLINE {
            other = saved_lines(&d, "other").into_iter().map(|l| l.0).collect();
            if other.len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(other, vec!["Pine".to_string()]);
        // "lonely" doesn't match either, but Left Crack is its only line: kept, so the
        // photo still helps matching.
        let lonely: Vec<String> = saved_lines(&d, "lonely").into_iter().map(|l| l.0).collect();
        assert_eq!(lonely, vec!["Left Crack".to_string()]);

        // Both are flagged for the crag admins. The background job carries the
        // fix onto one photo at a time, and "lonely" keeps its line unchanged,
        // so its flag (not its lines) is what shows the job reached it.
        let mut flags: Vec<(String, String)> = vec![];
        let start = std::time::Instant::now();
        while start.elapsed() < BACKGROUND_DEADLINE {
            let (_, _, body) = send(&d.app, get("/web/reports", Some(&crag))).await;
            flags = json(&body)["reports"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    assert_eq!(r["reporter"], crate::reports::CLIMBID);
                    (
                        r["request_id"].as_str().unwrap().to_string(),
                        r["what"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            if flags.len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        flags.sort();
        assert_eq!(
            flags,
            vec![
                ("lonely".into(), crate::reports::LINE_KEPT.into()),
                ("other".into(), crate::reports::LINE_SET_ASIDE.into()),
            ]
        );

        // The desk says where each photo's Left Crack came from.
        let mut statuses = vec![];
        for _ in 0..300 {
            let (s, _, body) =
                send(&d.app, get("/desk/api/lines/local:left-crack", Some(&crag))).await;
            assert_eq!(s, StatusCode::OK, "{body}");
            let v = json(&body);
            statuses = v["photos"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p["photo_id"].as_str().unwrap().to_string(),
                        p["status"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            if statuses.len() == 4 {
                let newest = &v["photos"][0];
                assert_eq!(newest["kind"], "suggested");
                assert_eq!(newest["by"], CRAG);
                assert_eq!(v["photos"][1]["from_photo"], fix.as_str());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let want: Vec<(String, String)> = [
            (fix.as_str(), "newest"),
            ("wall", "in_sync"),
            ("lonely", "kept"),
            ("other", "set_aside"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(statuses, want);
        // Right Face was drawn on "wall" itself, and nowhere else.
        let (_, _, body) = send(&d.app, get("/desk/api/photos/wall/origins", Some(&crag))).await;
        let right = json(&body)
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["climb_uuid"] == "local:right-face")
            .cloned()
            .unwrap();
        assert_eq!(right["status"], "newest");
        assert_eq!(right["kind"], "drawn");
        assert_eq!(right["by"], CRAG);
        // Finding the climb by name: three photos still have its line.
        let (_, _, body) = send(&d.app, get("/desk/api/lines?q=left", Some(&crag))).await;
        assert_eq!(
            json(&body),
            serde_json::json!([{"uuid": "local:left-crack", "name": "Left Crack", "photos": 3}])
        );
    }

    // ---- Crag admins' crags ----

    const EAST: &str = "east@example.com"; // crag admin of East Bluff only

    /// Invites `email` as a crag admin with these crags.
    fn crag_admin_of(server: &Server, email: &str, areas: &[&str]) {
        let (_, a) = server.sign_in.as_ref().unwrap();
        a.set_role(a.by(PERRY), email, crate::auth::Role::CragAdmin)
            .unwrap();
        let areas: Vec<String> = areas.iter().map(|a| a.to_string()).collect();
        a.set_areas(a.by(PERRY), email, &areas).unwrap();
    }

    /// A capture at `millis`, tagged with `area` and `climb`, taken at `at`.
    fn capture_at(
        millis: i64,
        area: Option<&str>,
        climb: Option<&str>,
        at: Option<[f64; 2]>,
    ) -> Vec<(&'static str, String)> {
        let mut targets = vec![];
        if let Some(a) = area {
            targets.push(serde_json::json!({"uuid": a, "type": "area", "name": "A wall"}));
        }
        if let Some(c) = climb {
            targets.push(serde_json::json!({"uuid": c, "type": "climb", "name": "A climb"}));
        }
        let mut fs = vec![
            ("client_id", CLIENT.to_string()),
            ("captured_at_millis", millis.to_string()),
            ("targets", serde_json::Value::from(targets).to_string()),
        ];
        if let Some([lat, lng]) = at {
            fs.push(("lat", lat.to_string()));
            fs.push(("lng", lng.to_string()));
        }
        fs
    }

    #[tokio::test]
    async fn a_crag_admin_adds_reference_photos_to_their_crags_only() {
        use climbid_engine_topo::pack::testing as pk;
        let d = desk_server_full(true, true, &[("wall", 7)], true);
        crag_admin_of(&d.server, EAST, &[pk::PARK]);
        crag_admin_of(&d.server, "new@example.com", &[]);
        let east = signed_in(&d.app, EAST).await;
        let new = signed_in(&d.app, "new@example.com").await;
        let perry = signed_in(&d.app, PERRY).await;
        let t = now_ms() - 60_000;
        let pedestal = Some([43.41372, -89.71205]);
        let far_away = Some([10.0, 10.0]);
        type Case<'a> = (&'a str, &'a str, Vec<(&'static str, String)>, StatusCode);
        let cases: Vec<Case> = vec![
            (
                "their wall",
                &east,
                capture_at(t, Some(pk::FLATIRON), None, None),
                StatusCode::CREATED,
            ),
            (
                "their crag itself",
                &east,
                capture_at(t + 1, Some(pk::PARK), None, None),
                StatusCode::CREATED,
            ),
            (
                "a climb on their crag",
                &east,
                capture_at(t + 2, None, Some(pk::PEDESTAL_CLIMB), None),
                StatusCode::CREATED,
            ),
            (
                "taken at their wall",
                &east,
                capture_at(t + 3, None, None, pedestal),
                StatusCode::CREATED,
            ),
            (
                "another crag",
                &east,
                capture_at(
                    t + 4,
                    Some(pk::WEST_BLUFF),
                    Some(pk::PEDESTAL_CLIMB),
                    pedestal,
                ),
                StatusCode::FORBIDDEN,
            ),
            (
                "a climb on another crag",
                &east,
                capture_at(t + 5, None, Some(pk::WEST_CLIMB), None),
                StatusCode::FORBIDDEN,
            ),
            (
                "nowhere known",
                &east,
                capture_at(t + 6, None, None, far_away),
                StatusCode::FORBIDDEN,
            ),
            (
                "no tags, no fix",
                &east,
                capture_at(t + 7, None, None, None),
                StatusCode::FORBIDDEN,
            ),
            (
                "no crags yet",
                &new,
                capture_at(t + 8, Some(pk::FLATIRON), None, None),
                StatusCode::FORBIDDEN,
            ),
            (
                "a super admin anywhere",
                &perry,
                capture_at(t + 9, Some(pk::WEST_BLUFF), None, None),
                StatusCode::CREATED,
            ),
            (
                "...even untagged",
                &perry,
                capture_at(t + 10, None, None, None),
                StatusCode::CREATED,
            ),
        ];
        for (what, cookie, fs, want) in &cases {
            let (s, _, body) = send(
                &d.app,
                capture_req(Some(cookie), Some(ORIGIN), Some(&jpeg(21)), fs),
            )
            .await;
            assert_eq!(s, *want, "{what}: {body}");
            if *want == StatusCode::FORBIDDEN {
                assert!(
                    json(&body)["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("crags"),
                    "{body}"
                );
            }
        }
        let id = |n: i64| format!("web_{}_{CLIENT}", t + n);
        assert_eq!(
            captured(&d),
            [0, 1, 2, 3, 9, 10].map(id),
            "refused ones aren't written"
        );
        // The desk lists East Bluff's photos to its admin, and everything to Perry.
        assert_eq!(desk_photo_ids(&d, &east).await, [0, 1, 2, 3].map(id));
        assert_eq!(desk_photo_ids(&d, &perry).await.len(), 7);
        assert_eq!(desk_photo_ids(&d, &new).await, Vec::<String>::new());
        // ...and won't open the others for them, even by id.
        for other in ["wall".to_string(), id(9)] {
            let (s, _, _) = send(
                &d.app,
                get(&format!("/desk/api/photos/{other}/annotation"), Some(&east)),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{other}");
        }
        let (s, _, _) = send(
            &d.app,
            get(&format!("/desk/api/photos/{}/image", id(0)), Some(&east)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        // The pages are told whose crags they are.
        let (_, _, body) = send(&d.app, get("/web/me", Some(&east))).await;
        assert_eq!(
            json(&body)["crags"],
            serde_json::json!([{"uuid": pk::PARK, "name": "East Bluff"}])
        );
        let (_, _, body) = send(&d.app, get("/web/me", Some(&new))).await;
        assert_eq!(json(&body)["crags"], serde_json::json!([]));
        let (_, _, body) = send(&d.app, get("/web/me", Some(&perry))).await;
        assert!(json(&body).get("crags").is_none(), "{body}");
    }

    #[tokio::test]
    async fn a_crag_admin_moves_a_photos_wall_only_within_their_crags() {
        use climbid_engine_topo::pack::testing as pk;
        let d = desk_server_full(true, true, &[("wall", 7)], true);
        crag_admin_of(&d.server, EAST, &[pk::PARK]);
        let east = signed_in(&d.app, EAST).await;
        let perry = signed_in(&d.app, PERRY).await;
        let put = |cookie: &str, id: &str, area: &str| {
            admin_req(
                "PUT",
                &format!("/desk/api/photos/{id}/area"),
                Some(cookie),
                Some(ORIGIN),
                Some(serde_json::json!({ "area_uuid": area })),
            )
        };
        // "wall" has no area: Perry gives it one on East Bluff, and then it's theirs.
        let (s, _, _) = send(&d.app, put(&east, "wall", pk::FLATIRON)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, body) = send(&d.app, put(&perry, "wall", pk::FLATIRON)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(desk_photo_ids(&d, &east).await, ["wall"]);
        let (s, _, body) = send(&d.app, put(&east, "wall", pk::PEDESTAL)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        // Off to West Bluff: not theirs to give away.
        let (s, _, _) = send(&d.app, put(&east, "wall", pk::WEST_BLUFF)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(desk_photo_ids(&d, &east).await, ["wall"]);
        // A write still needs our origin.
        let mut req = put(&east, "wall", pk::FLATIRON);
        req.headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static(EVIL));
        assert_eq!(send(&d.app, req).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn super_admins_give_crag_admins_their_crags() {
        use climbid_engine_topo::pack::testing as pk;
        let d = desk_server_full(true, true, &[("wall", 7)], true);
        let perry = signed_in(&d.app, PERRY).await;
        let crag = signed_in(&d.app, CRAG).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let path = format!("/web/admin/users/{CRAG}/crags");
        let set = |cookie: &str, origin: &str, body: serde_json::Value| {
            admin_req("PUT", &path, Some(cookie), Some(origin), Some(body))
        };
        let east = serde_json::json!({ "areas": [pk::PARK] });

        // Super admins only, from our origin.
        for (cookie, origin, want) in [
            (crag.as_str(), ORIGIN, StatusCode::FORBIDDEN),
            (friend.as_str(), ORIGIN, StatusCode::FORBIDDEN),
            (perry.as_str(), EVIL, StatusCode::FORBIDDEN),
        ] {
            let (s, _, body) = send(&d.app, set(cookie, origin, east.clone())).await;
            assert_eq!(s, want, "{body}");
        }
        assert_eq!(
            send(
                &d.app,
                admin_req("PUT", &path, None, Some(ORIGIN), Some(east.clone()))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        // Areas the pack doesn't have, a bad body, someone not invited.
        let (s, _, body) = send(
            &d.app,
            set(
                &perry,
                ORIGIN,
                serde_json::json!({ "areas": ["00000000-0000-4000-8000-00000000dead"] }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        let (s, _, _) = send(
            &d.app,
            set(&perry, ORIGIN, serde_json::json!({ "areas": pk::PARK })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = send(
            &d.app,
            admin_req(
                "PUT",
                "/web/admin/users/nobody@example.com/crags",
                Some(&perry),
                Some(ORIGIN),
                Some(east.clone()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // The crag admin still has every crag.
        let (_, _, body) = send(&d.app, get("/web/me", Some(&crag))).await;
        assert!(json(&body).get("crags").is_none(), "{body}");

        // East Bluff: counts on their next request, and the people list shows it.
        let (s, _, body) = send(&d.app, set(&perry, ORIGIN, east.clone())).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": CRAG, "areas": [pk::PARK] })
        );
        let (_, _, body) = send(&d.app, get("/web/me", Some(&crag))).await;
        assert_eq!(json(&body)["crags"][0]["name"], "East Bluff");
        let (_, _, body) = send(&d.app, get("/web/admin/users", Some(&perry))).await;
        let row = json(&body)["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["email"] == CRAG)
            .cloned()
            .unwrap();
        assert_eq!(row["areas"], serde_json::json!([pk::PARK]));
        let (s, _, _) = send(&d.app, get("/desk/api/photos/wall/annotation", Some(&crag))).await;
        assert_eq!(
            s,
            StatusCode::FORBIDDEN,
            "wall has no area, so isn't East Bluff's"
        );
        // Back to every crag.
        let (s, _, _) = send(
            &d.app,
            set(&perry, ORIGIN, serde_json::json!({ "areas": ["*"] })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = send(&d.app, get("/desk/api/photos/wall/annotation", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK);

        // The picker's list: areas with climbs, with their paths, for super admins.
        let (s, _, body) = send(&d.app, get("/web/admin/areas", Some(&perry))).await;
        assert_eq!(s, StatusCode::OK);
        let paths: Vec<String> = json(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["path"].as_str().unwrap().to_string())
            .collect();
        assert!(
            paths.contains(&"East Bluff › 4. Flatiron".to_string()),
            "{paths:?}"
        );
        assert!(paths.contains(&"West Bluff".to_string()));
        assert!(!paths.iter().any(|p| p.contains("Empty Wall")));
        let (s, _, _) = send(&d.app, get("/web/admin/areas", Some(&crag))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_people_page_offers_crags_for_crag_admins() {
        let app = server();
        let (s, _, html) = send(&app, get("/admin", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains(r#"<datalist id="area-list"></datalist>"#));
        let (_, _, js) = send(&app, get("/web/admin.js", None)).await;
        assert!(js.contains(r#"climbid.call("/web/admin/areas")"#));
        assert!(js.contains("`${path(email)}/crags`"));
        assert!(js.contains(r#"u.role === "crag_admin""#));
        // Without a pack (this server has no desk) the list is empty, not an error.
        let perry = signed_in(&app, PERRY).await;
        let (s, _, body) = send(&app, get("/web/admin/areas", Some(&perry))).await;
        assert_eq!((s, json(&body)), (StatusCode::OK, serde_json::json!([])));
    }

    /// A climber's (or admin's) lines for photo `client`, on `area`.
    fn suggest_on(cookie: &str, client: &str, area: &str, seed: u64) -> Request<Body> {
        let at = (1_764_806_400_000 + i64::from(client.as_bytes()[client.len() - 1])).to_string();
        let fs = [
            ("client_id", client),
            ("captured_at_millis", at.as_str()),
            ("request_id", "3f9c2a7e61b04d0c"),
            ("answer", "match"),
            ("lines", LINE),
            ("area_uuid", area),
            ("consent", "true"),
            ("licence", crate::suggest::LICENCE_VERSION),
        ];
        let photo = jpeg(seed);
        let (ct, body) = form(Some(&photo), &fs);
        Request::post("/web/suggestions")
            .header(header::CONTENT_TYPE, ct)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn a_crag_admin_reviews_suggestions_for_their_crags_only() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, kept) = suggest_server_full(true, &[("wall", 7)], true);
        crag_admin_of(&d.server, EAST, &[pk::PARK]);
        let east = signed_in(&d.app, EAST).await;
        let friend = signed_in(&d.app, FRIEND).await;
        let perry = signed_in(&d.app, PERRY).await;
        let mut ids = vec![];
        for (client, area, seed) in [
            ("friend0011", pk::FLATIRON, 31),
            ("friend0012", pk::WEST_BLUFF, 32),
        ] {
            let (s, _, body) = send(&d.app, suggest_on(&friend, client, area, seed)).await;
            assert_eq!(s, StatusCode::CREATED, "{body}");
            ids.push(json(&body)["id"].as_str().unwrap().to_string());
        }
        let (east_one, west_one) = (&ids[0], &ids[1]);
        let listed = |body: &str| -> Vec<String> {
            json(body)["suggestions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["id"].as_str().unwrap().to_string())
                .collect()
        };
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&east))).await;
        assert_eq!(listed(&body), std::slice::from_ref(east_one));
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&perry))).await;
        assert_eq!(listed(&body).len(), 2);
        // West Bluff's: not their photo to see or decide.
        let (s, _, _) = send(
            &d.app,
            get(&format!("/web/suggestions/{west_one}/photo"), Some(&east)),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        for verb in ["approve", "reject"] {
            let (s, _, body) = send(
                &d.app,
                admin_req(
                    "POST",
                    &format!("/web/suggestions/{west_one}/{verb}"),
                    Some(&east),
                    Some(ORIGIN),
                    None,
                ),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{verb}: {body}");
        }
        assert_eq!(files_in(&kept), 2, "still pending, photo kept");
        // East Bluff's they approve.
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{east_one}/approve"),
                Some(&east),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(desk_photo_ids(&d, &east).await.contains(east_one));
        // Their own lines go in at once on their crag, and wait elsewhere.
        let (s, _, body) = send(&d.app, suggest_on(&east, "east00021", pk::PEDESTAL, 33)).await;
        assert_eq!(
            (s, json(&body)["state"].clone()),
            (StatusCode::CREATED, "applied".into()),
            "{body}"
        );
        let (s, _, body) = send(&d.app, suggest_on(&east, "east00022", pk::WEST_BLUFF, 34)).await;
        assert_eq!(
            (s, json(&body)["state"].clone()),
            (StatusCode::CREATED, "pending".into()),
            "{body}"
        );
        // Perry decides West Bluff's.
        let (s, _, _) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{west_one}/reject"),
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }

    async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while start.elapsed() < BACKGROUND_DEADLINE {
            if ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Photo `id`'s saved lines (name, points), or None with no sidecar yet.
    fn lines_if_any(d: &Desk, id: &str) -> Option<Vec<(String, Vec<[f64; 2]>)>> {
        crate::desk::testdb::has(&d.annotations, id).then(|| saved_lines(d, id))
    }

    /// Where each line on photo `id` came from, as the desk shows it: climb name
    /// -> (status, kind, from_photo).
    async fn origins_of(
        d: &Desk,
        cookie: &str,
        id: &str,
    ) -> std::collections::BTreeMap<String, (String, String, String)> {
        let (s, _, body) = send(
            &d.app,
            get(&format!("/desk/api/photos/{id}/origins"), Some(cookie)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        json(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                let t = |k: &str| o[k].as_str().unwrap_or_default().to_string();
                (t("climb_uuid"), (t("status"), t("kind"), t("from_photo")))
            })
            .collect()
    }

    fn confirm_req(
        cookie: Option<&str>,
        origin: Option<&str>,
        id: &str,
        body: &str,
    ) -> Request<Body> {
        let mut b = Request::post(format!("/desk/api/photos/{id}/confirm"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body.to_string())).unwrap()
    }

    fn guessed(d: &Desk, photo: &str, climbs: &[&str]) {
        d.server.desk.as_ref().unwrap().record_origins(
            &climbs
                .iter()
                .map(|c| climbid_engine_topo::store::Origin {
                    photo_id: photo.into(),
                    climb_uuid: (*c).into(),
                    kind: "guess".into(),
                    from_photo: Some("somewhere".into()),
                    by: None,
                    approved_by: None,
                    at: climbid_engine_topo::folder::now_rfc3339(),
                    seq: 0,
                    method: Some("guess".into()),
                })
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn a_new_capture_of_an_annotated_wall_opens_with_its_lines_guessed() {
        // "wall" shows the capture's rock; "other" doesn't.
        let d = desk_server_photos(true, true, &[("wall", 7), ("other", 99)]);
        let c = signed_in(&d.app, PERRY).await;
        let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
        draw(&d, &c, "wall", &[("Left Crack", 0.3), ("Right Face", 0.6)]).await;
        draw(&d, &c, "other", &[("Pine", 0.5)]).await;
        wait_until("both photos in the index", || refs(&d) == 2).await;

        let millis = now_ms() - 5_000;
        let id = format!("web_{millis}_{CLIENT}");
        let (s, _, body) = send(
            &d.app,
            capture_req(
                Some(&c),
                Some(ORIGIN),
                Some(&jpeg(7)),
                &capture_fields(millis),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        wait_until("the capture's guessed lines", || {
            lines_if_any(&d, &id).is_some_and(|l| l.len() == 2)
        })
        .await;
        // The wall's two climbs, where the wall has them, simplified like any
        // carried line; nothing from the other rock.
        let got = saved_lines(&d, &id);
        assert_eq!(
            got.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(),
            ["Left Crack", "Right Face"]
        );
        for ((_, pts), x) in got.iter().zip([0.3, 0.6]) {
            let (a, b) = (pts[0], pts[pts.len() - 1]);
            assert!(
                (a[0] - x).abs() < 0.02 && (a[1] - 0.9).abs() < 0.02,
                "{got:?}"
            );
            assert!(
                (b[0] - x - 0.1).abs() < 0.02 && (b[1] - 0.1).abs() < 0.02,
                "{got:?}"
            );
        }
        // Marked as guesses from "wall", and the capture is a reference photo now.
        let o = origins_of(&d, &c, &id).await;
        let guess = |from: &str| ("guess".to_string(), "guess".to_string(), from.to_string());
        assert_eq!(o["local:left-crack"], guess("wall"));
        assert_eq!(o["local:right-face"], guess("wall"));
        wait_until("the capture in the index", || refs(&d) == 3).await;

        // Moving Right Face on the capture spreads that line only: the untouched
        // guess stays a guess and doesn't overwrite the wall's own Left Crack.
        let wall_left = saved_lines(&d, "wall")[0].1.clone();
        assert_eq!(wall_left.len(), 3, "the wall's line as drawn");
        let mut sc: climbid_engine_topo::format::Sidecar =
            climbid_engine_topo::format::Sidecar::from_json(&crate::desk::testdb::text(
                &d.annotations,
                &id,
            ))
            .unwrap();
        sc.lines[1].points = vec![[0.62, 0.9], [0.66, 0.5], [0.7, 0.1]];
        let mut req = desk_put(Some(&c), Some(ORIGIN), serde_json::to_string(&sc).unwrap());
        *req.uri_mut() = format!("/desk/api/photos/{id}/annotation").parse().unwrap();
        let (s, _, body) = send(&d.app, req).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        wait_until("the wall's Right Face to follow", || {
            saved_lines(&d, "wall")[1].1[0][0] > 0.61
        })
        .await;
        assert_eq!(
            saved_lines(&d, "wall")[0].1,
            wall_left,
            "Left Crack untouched"
        );
        let o = origins_of(&d, &c, &id).await;
        assert_eq!(o["local:left-crack"], guess("wall"));
        assert_eq!(o["local:right-face"].0, "newest");

        // Confirming the guess makes it count: it's the newest line and the wall follows it.
        let (s, _, body) = send(
            &d.app,
            confirm_req(
                Some(&c),
                Some(ORIGIN),
                &id,
                r#"{"climbs": ["local:left-crack"]}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body)["confirmed"],
            serde_json::json!(["local:left-crack"])
        );
        let o = origins_of(&d, &c, &id).await;
        assert_eq!(
            (
                o["local:left-crack"].0.as_str(),
                o["local:left-crack"].1.as_str()
            ),
            ("newest", "confirmed")
        );
        wait_until("the wall's Left Crack redrawn from the capture", || {
            saved_lines(&d, "wall")[0].1.len() == 2
        })
        .await;
        // The other rock was never touched.
        assert_eq!(saved_lines(&d, "other")[0].1.len(), 3);
    }

    #[tokio::test]
    async fn a_new_photo_gets_no_guesses_without_a_match_or_once_it_has_lines() {
        use crate::prefill::prefill;
        // "twin" and "late" show "wall"'s rock; "lonely" shows nothing on the desk.
        let d = desk_server_photos(
            true,
            false,
            &[
                ("wall", 7),
                ("twin", 7),
                ("late", 7),
                ("lonely", 55),
                ("gone", 7),
                ("gold", 7),
            ],
        );
        let c = signed_in(&d.app, PERRY).await;
        let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
        draw(&d, &c, "wall", &[("Left Crack", 0.3)]).await;
        wait_until("wall in the index", || refs(&d) == 1).await;
        let st = d.server.clone();

        // A held-out test photo (the gold set) of the same rock: never touched.
        let (_, _, body) = send(&d.app, get("/desk/api/photos/gold/annotation", Some(&c))).await;
        let mut sc = json(&body)["sidecar"].clone();
        sc["photo"]["role"] = "test".into();
        let mut req = desk_put(Some(&c), Some(ORIGIN), sc.to_string());
        *req.uri_mut() = "/desk/api/photos/gold/annotation".parse().unwrap();
        let (s, _, body) = send(&d.app, req).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(prefill(st.clone(), "gold".into()).await.is_empty());
        assert!(saved_lines(&d, "gold").is_empty());

        // No reference of its rock: nothing written, not even an empty sidecar.
        assert!(prefill(st.clone(), "lonely".into()).await.is_empty());
        assert!(lines_if_any(&d, "lonely").is_none());

        // A line that is itself a guess isn't carried on (a guess of a guess) ...
        guessed(&d, "wall", &["local:left-crack"]);
        assert!(prefill(st.clone(), "twin".into()).await.is_empty());
        assert!(lines_if_any(&d, "twin").is_none());
        // ... until someone checks it.
        let (s, _, body) = send(
            &d.app,
            confirm_req(
                Some(&c),
                Some(ORIGIN),
                "wall",
                r#"{"climbs": ["local:left-crack"]}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let got = prefill(st.clone(), "twin".into()).await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].from, "wall");
        assert_eq!(saved_lines(&d, "twin")[0].0, "Left Crack");
        // Running again (a retried upload) changes nothing: it has lines now.
        assert!(prefill(st.clone(), "twin".into()).await.is_empty());

        // Lines drawn on the desk first are left exactly as they are.
        draw(&d, &c, "late", &[("Pine", 0.7)]).await;
        assert!(prefill(st.clone(), "late".into()).await.is_empty());
        assert_eq!(
            saved_lines(&d, "late"),
            vec![(
                "Pine".to_string(),
                vec![[0.7, 0.9], [0.7 + 0.05, 0.5], [0.7 + 0.1, 0.1]]
            )]
        );

        // A photo deleted on the desk gets nothing.
        let del = Request::delete("/desk/api/photos/gone")
            .header(header::COOKIE, &c)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::empty())
            .unwrap();
        let (s, _, body) = send(&d.app, del).await;
        assert!(s.is_success(), "{s}: {body}");
        assert!(prefill(st.clone(), "gone".into()).await.is_empty());
        assert!(lines_if_any(&d, "gone").is_none());
    }

    #[tokio::test]
    async fn confirming_needs_an_editor_our_origin_and_a_guessed_line() {
        let d = desk_server_photos(true, false, &[("wall", 7)]);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        draw(
            &d,
            &perry,
            "wall",
            &[("Left Crack", 0.3), ("Right Face", 0.6)],
        )
        .await;
        guessed(&d, "wall", &["local:left-crack"]);
        let one = r#"{"climbs": ["local:left-crack"]}"#;
        let status = |r: (StatusCode, HeaderMap, String)| r.0;

        // Not signed in, a climber who doesn't edit, or another site: refused.
        assert_eq!(
            status(send(&d.app, confirm_req(None, Some(ORIGIN), "wall", one)).await),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(
                send(
                    &d.app,
                    confirm_req(Some(&friend), Some(ORIGIN), "wall", one)
                )
                .await
            ),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(send(&d.app, confirm_req(Some(&perry), None, "wall", one)).await),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(
                send(
                    &d.app,
                    confirm_req(Some(&perry), Some("https://evil.example"), "wall", one)
                )
                .await
            ),
            StatusCode::FORBIDDEN
        );
        // Bad bodies, no such photo, no such line, or a line that already counts.
        for body in [
            "",
            "{}",
            r#"{"climbs": []}"#,
            r#"{"climbs": "local:left-crack"}"#,
        ] {
            let (s, _, b) = send(
                &d.app,
                confirm_req(Some(&perry), Some(ORIGIN), "wall", body),
            )
            .await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {b}");
        }
        let many = serde_json::json!({"climbs": (0..201).map(|i| format!("local:c{i}")).collect::<Vec<_>>()});
        let (s, _, _) = send(
            &d.app,
            confirm_req(Some(&perry), Some(ORIGIN), "wall", &many.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _, _) = send(&d.app, confirm_req(Some(&perry), Some(ORIGIN), "nope", one)).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, b) = send(
            &d.app,
            confirm_req(
                Some(&perry),
                Some(ORIGIN),
                "wall",
                r#"{"climbs": ["local:pine"]}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        // One climb that isn't a guess refuses the lot: Left Crack stays a guess.
        let (s, _, b) = send(
            &d.app,
            confirm_req(
                Some(&perry),
                Some(ORIGIN),
                "wall",
                r#"{"climbs": ["local:left-crack", "local:right-face"]}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert!(b.contains("isn't a guess"), "{b}");
        let o = origins_of(&d, &perry, "wall").await;
        assert_eq!(o["local:left-crack"].0, "guess");

        // An editor from our origin: confirmed (a repeat is just the one climb).
        let (s, _, b) = send(
            &d.app,
            confirm_req(
                Some(&perry),
                Some(ORIGIN),
                "wall",
                r#"{"climbs": ["local:left-crack", "local:left-crack"]}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(
            json(&b)["confirmed"],
            serde_json::json!(["local:left-crack"])
        );
        let o = origins_of(&d, &perry, "wall").await;
        assert_eq!(
            (
                o["local:left-crack"].0.as_str(),
                o["local:left-crack"].1.as_str()
            ),
            ("newest", "confirmed")
        );
        // The lines themselves are unchanged.
        assert_eq!(
            saved_lines(&d, "wall")[0].1,
            vec![[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]
        );
        // Twice is refused: it counts already.
        let (s, _, _) = send(&d.app, confirm_req(Some(&perry), Some(ORIGIN), "wall", one)).await;
        assert_eq!(s, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn a_guess_that_cant_follow_a_new_line_stays_a_guess() {
        // "lonely" doesn't show "other"'s rock, so a new Left Crack on "other" can't
        // be carried there. Its guess stays a guess, not "its own line".
        let d = desk_server_photos(true, false, &[("other", 99), ("lonely", 55), ("mine", 33)]);
        let c = signed_in(&d.app, PERRY).await;
        let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
        draw(&d, &c, "lonely", &[("Left Crack", 0.4)]).await;
        draw(&d, &c, "mine", &[("Left Crack", 0.5)]).await;
        guessed(&d, "lonely", &["local:left-crack"]);
        wait_until("both in the index", || refs(&d) == 2).await;
        draw(&d, &c, "other", &[("Left Crack", 0.2)]).await;
        let spread = crate::suggest::spread(
            d.server.clone(),
            "other".into(),
            Some(vec!["local:left-crack".into()]),
            false,
        )
        .await;
        assert!(spread.is_empty(), "{spread:?}");
        let o = origins_of(&d, &c, "lonely").await;
        assert_eq!(o["local:left-crack"].0, "guess");
        // A drawn line in the same spot becomes its own line, as before.
        let o = origins_of(&d, &c, "mine").await;
        assert_eq!(o["local:left-crack"].0, "own_line");
        assert_eq!(
            saved_lines(&d, "lonely")[0].1,
            vec![[0.4, 0.9], [0.4 + 0.05, 0.5], [0.4 + 0.1, 0.1]]
        );
    }

    fn carry_req(
        cookie: Option<&str>,
        origin: Option<&str>,
        id: &str,
        body: &str,
    ) -> Request<Body> {
        let mut r = confirm_req(cookie, origin, id, body);
        *r.uri_mut() = format!("/desk/api/photos/{id}/carry").parse().unwrap();
        r
    }

    /// Four spots on "from" and where half size, moved right and down, puts them.
    fn picks_json(from: &str, climbs: Option<&[&str]>) -> String {
        let spots = [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]];
        let picks: Vec<serde_json::Value> = spots
            .iter()
            .map(|q: &[f64; 2]| serde_json::json!({"from": q, "to": [0.25 + q[0] / 2.0, 0.2 + q[1] / 2.0]}))
            .collect();
        let mut v = serde_json::json!({"from": from, "picks": picks});
        if let Some(c) = climbs {
            v["climbs"] = serde_json::json!(c);
        }
        v.to_string()
    }

    #[tokio::test]
    async fn lines_carry_by_spots_picked_by_hand_as_guesses() {
        // "steep" and "third" don't match "wall" by features: only the picked spots pair them.
        let d = desk_server_photos(true, false, &[("wall", 7), ("steep", 99), ("third", 55)]);
        let c = signed_in(&d.app, PERRY).await;
        draw(&d, &c, "wall", &[("Left Crack", 0.3), ("Right Face", 0.6)]).await;

        let (s, _, body) = send(
            &d.app,
            carry_req(Some(&c), Some(ORIGIN), "steep", &picks_json("wall", None)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({"carried": ["local:left-crack", "local:right-face"], "unplaced": [], "skipped": []})
        );
        let got = saved_lines(&d, "steep");
        for ((name, pts), (want, x)) in got.iter().zip([("Left Crack", 0.3), ("Right Face", 0.6)]) {
            assert_eq!(name, want);
            let (a, b) = (pts[0], pts[pts.len() - 1]);
            assert!(
                (a[0] - (0.25 + x / 2.0)).abs() < 0.01 && (a[1] - 0.65).abs() < 0.01,
                "{got:?}"
            );
            assert!(
                (b[0] - (0.25 + (x + 0.1) / 2.0)).abs() < 0.01 && (b[1] - 0.25).abs() < 0.01,
                "{got:?}"
            );
        }
        let o = origins_of(&d, &c, "steep").await;
        let guess = ("guess".to_string(), "guess".to_string(), "wall".to_string());
        assert_eq!(o["local:left-crack"], guess);
        assert_eq!(o["local:right-face"], guess);
        let (_, _, raw) = send(&d.app, get("/desk/api/photos/steep/origins", Some(&c))).await;
        assert_eq!(json(&raw)[0]["by"], PERRY, "who lined it up");
        assert_eq!(json(&raw)[0]["method"], "manual_aligned");
        // Guesses don't spread: the wall keeps its lines exactly.
        assert_eq!(
            saved_lines(&d, "wall")[0].1,
            vec![[0.3, 0.9], [0.3 + 0.05, 0.5], [0.3 + 0.1, 0.1]]
        );

        // Again: both climbs are there already, so nothing changes.
        let before = crate::desk::testdb::text(&d.annotations, "steep");
        let (s, _, body) = send(
            &d.app,
            carry_req(Some(&c), Some(ORIGIN), "steep", &picks_json("wall", None)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({"carried": [], "unplaced": [], "skipped": ["local:left-crack", "local:right-face"]})
        );
        assert_eq!(crate::desk::testdb::text(&d.annotations, "steep"), before);

        // Just the climbs asked for, next to a line drawn there already.
        draw(&d, &c, "third", &[("Pine", 0.8)]).await;
        let (s, _, body) = send(
            &d.app,
            carry_req(
                Some(&c),
                Some(ORIGIN),
                "third",
                &picks_json("wall", Some(&["local:right-face"])),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body)["carried"],
            serde_json::json!(["local:right-face"])
        );
        let names: Vec<String> = saved_lines(&d, "third").into_iter().map(|l| l.0).collect();
        assert_eq!(names, ["Pine", "Right Face"]);

        // Confirming a hand-carried guess makes it count, like any guess.
        let (s, _, body) = send(
            &d.app,
            confirm_req(
                Some(&c),
                Some(ORIGIN),
                "steep",
                r#"{"climbs": ["local:left-crack"]}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            origins_of(&d, &c, "steep").await["local:left-crack"].0,
            "newest"
        );
    }

    #[tokio::test]
    async fn carrying_by_spots_is_refused_without_an_editor_good_spots_or_lines() {
        let d = desk_server_photos(true, false, &[("wall", 7), ("steep", 99), ("blank", 33)]);
        let perry = signed_in(&d.app, PERRY).await;
        let friend = signed_in(&d.app, FRIEND).await;
        crag_admin_of(&d.server, "new@example.com", &[]);
        let new = signed_in(&d.app, "new@example.com").await;
        draw(&d, &perry, "wall", &[("Left Crack", 0.3)]).await;
        let ok = picks_json("wall", None);
        let go = |cookie: Option<&str>, origin: Option<&str>, id: &str, body: &str| {
            let r = carry_req(cookie, origin, id, body);
            let app = d.app.clone();
            async move {
                let (s, _, b) = send(&app, r).await;
                (
                    s,
                    json(&b)["error"].as_str().unwrap_or_default().to_string(),
                )
            }
        };

        assert_eq!(
            go(None, Some(ORIGIN), "steep", &ok).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            go(Some(&friend), Some(ORIGIN), "steep", &ok).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            go(Some(&perry), None, "steep", &ok).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            go(Some(&perry), Some("https://evil.example"), "steep", &ok)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        // A crag admin only carries within their crags (these photos have no area).
        let (s, e) = go(Some(&new), Some(ORIGIN), "steep", &ok).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{e}");

        for (body, why) in [
            ("", "body"),
            ("{}", "body"),
            (r#"{"from": "wall"}"#, "body"),
            (&picks_json("steep", None) as &str, "another photo"),
            (&picks_json("blank", None), "no lines to carry"),
            (
                &picks_json("wall", Some(&["local:pine"])),
                "no line for local:pine",
            ),
        ] {
            let (s, e) = go(Some(&perry), Some(ORIGIN), "steep", body).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {e}");
            assert!(e.contains(why), "{body}: {e}");
        }
        assert_eq!(
            go(Some(&perry), Some(ORIGIN), "nope", &ok).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            go(
                Some(&perry),
                Some(ORIGIN),
                "steep",
                &picks_json("nope", None)
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );

        // Spots that can't give a view change, each with its reason.
        let spots = |pairs: &[([f64; 2], [f64; 2])]| {
            serde_json::json!({"from": "wall", "picks": pairs.iter()
                .map(|(a, b)| serde_json::json!({"from": a, "to": b})).collect::<Vec<_>>()})
            .to_string()
        };
        let corners = [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]];
        let same: Vec<([f64; 2], [f64; 2])> = corners.iter().map(|&q| (q, q)).collect();
        let mirrored: Vec<([f64; 2], [f64; 2])> =
            corners.iter().map(|&q| (q, [1.0 - q[0], q[1]])).collect();
        let bunched: Vec<([f64; 2], [f64; 2])> =
            [[0.1, 0.1], [0.12, 0.1], [0.12, 0.12], [0.1, 0.12]]
                .iter()
                .map(|&q| (q, q))
                .collect();
        let mut off = same.clone();
        off[0].1 = [1.5, 0.2];
        for (pairs, why) in [
            (&same[..3], "at least 4"),
            (&bunched[..], "spread the spots out"),
            (&mirrored[..], "flip or fold"),
            (&off[..], "on its photo"),
        ] {
            let (s, e) = go(Some(&perry), Some(ORIGIN), "steep", &spots(pairs)).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
            assert!(e.contains(why), "{why}: {e}");
        }
        // Nothing was written by any of them.
        assert!(lines_if_any(&d, "steep").is_none());

        // Nor onto a held-out test photo (the gold set), however good the spots.
        let (_, _, body) = send(
            &d.app,
            get("/desk/api/photos/steep/annotation", Some(&perry)),
        )
        .await;
        let mut sc = json(&body)["sidecar"].clone();
        sc["photo"]["role"] = "test".into();
        let mut req = desk_put(Some(&perry), Some(ORIGIN), sc.to_string());
        *req.uri_mut() = "/desk/api/photos/steep/annotation".parse().unwrap();
        let (s, _, body) = send(&d.app, req).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (s, e) = go(Some(&perry), Some(ORIGIN), "steep", &ok).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
        assert!(e.contains("test photo"), "{e}");
        assert!(saved_lines(&d, "steep").is_empty());
    }

    #[tokio::test]
    async fn a_line_moved_on_the_desk_follows_onto_matching_photos_and_leaves_the_rest() {
        // "wall" and "twin" show the same rock; "other" doesn't.
        let (d, _) = suggest_server_over(true, &[("wall", 7), ("twin", 7), ("other", 99)]);
        let crag = signed_in(&d.app, CRAG).await;
        let refs = |d: &Desk| d.server.index.read().unwrap().references.len();
        draw(
            &d,
            &crag,
            "wall",
            &[("Left Crack", 0.3), ("Right Face", 0.6)],
        )
        .await;
        wait_until("wall in the index", || refs(&d) == 1).await;
        // Drawing Left Crack on "twin" already redraws it on "wall" (simplified to two points).
        draw(&d, &crag, "twin", &[("Left Crack", 0.3), ("Pine", 0.7)]).await;
        wait_until("wall's Left Crack redrawn from twin", || {
            saved_lines(&d, "wall")[0].1.len() == 2
        })
        .await;
        draw(&d, &crag, "other", &[("Left Crack", 0.2)]).await;
        wait_until("three references", || refs(&d) == 3).await;

        // Move Left Crack on "wall"; Right Face is saved again unchanged.
        draw(
            &d,
            &crag,
            "wall",
            &[("Left Crack", 0.5), ("Right Face", 0.6)],
        )
        .await;
        wait_until("twin's Left Crack to follow", || {
            saved_lines(&d, "twin")[0].1[0][0] > 0.45
        })
        .await;
        let twin = saved_lines(&d, "twin");
        let left = &twin[0].1;
        assert!(
            (left[0][0] - 0.5).abs() < 0.02 && (left[0][1] - 0.9).abs() < 0.02,
            "{left:?}"
        );
        assert_eq!(
            twin[1].1,
            vec![[0.7, 0.9], [0.7 + 0.05, 0.5], [0.7 + 0.1, 0.1]],
            "Pine untouched"
        );
        // The photo that doesn't match keeps its own line, and nothing is flagged.
        assert_eq!(
            saved_lines(&d, "other")[0].1,
            vec![[0.2, 0.9], [0.2 + 0.05, 0.5], [0.2 + 0.1, 0.1]]
        );
        let (_, _, body) = send(&d.app, get("/web/reports", Some(&crag))).await;
        assert_eq!(json(&body)["reports"], serde_json::json!([]));
        // The edited photo keeps exactly what was drawn on it.
        assert_eq!(
            saved_lines(&d, "wall")[0].1,
            vec![[0.5, 0.9], [0.5 + 0.05, 0.5], [0.5 + 0.1, 0.1]]
        );
    }

    #[tokio::test]
    async fn a_crag_admin_reviews_reports_for_their_crags_only() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, _) = suggest_server_full(true, &[("wall", 7)], true);
        crag_admin_of(&d.server, EAST, &[pk::PARK]);
        crag_admin_of(&d.server, "new@example.com", &[]);
        let east = signed_in(&d.app, EAST).await;
        let new = signed_in(&d.app, "new@example.com").await;
        let friend = signed_in(&d.app, FRIEND).await;
        let perry = signed_in(&d.app, PERRY).await;
        let file = |fs: Vec<(&'static str, &'static str)>| {
            let mut all = vec![
                ("request_id", "3f9c2a7e61b04d0c"),
                ("status", "match"),
                ("what", "wrong_lines"),
            ];
            all.extend(fs);
            all
        };
        let mut ids = std::collections::BTreeMap::new();
        for (what, fs) in [
            ("their wall", file(vec![("area_uuid", pk::FLATIRON)])),
            (
                "another crag",
                file(vec![
                    ("area_uuid", pk::WEST_BLUFF),
                    ("climbs", pk::PEDESTAL_CLIMB),
                ]),
            ),
            (
                "a climb on their crag",
                file(vec![("climbs", pk::PEDESTAL_CLIMB)]),
            ),
            (
                "taken at their wall",
                file(vec![("lat", "43.41372"), ("lng", "-89.71205")]),
            ),
            ("nowhere known", file(vec![])),
        ] {
            let (s, _, body) =
                send(&d.app, report_req(Some(&friend), Some(ORIGIN), None, &fs)).await;
            assert_eq!(s, StatusCode::CREATED, "{what}: {body}");
            ids.insert(what, json(&body)["id"].as_str().unwrap().to_string());
        }
        let listed = |body: &str| -> Vec<String> {
            let mut v: Vec<String> = json(body)["reports"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_string())
                .collect();
            v.sort();
            v
        };
        let mut theirs: Vec<String> =
            ["their wall", "a climb on their crag", "taken at their wall"]
                .iter()
                .map(|w| ids[w].clone())
                .collect();
        theirs.sort();
        let (s, _, body) = send(&d.app, get("/web/reports", Some(&east))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(listed(&body), theirs);
        let (_, _, body) = send(&d.app, get("/web/reports", Some(&perry))).await;
        assert_eq!(listed(&body).len(), 5, "super admins see every report");
        let (_, _, body) = send(&d.app, get("/web/reports", Some(&new))).await;
        assert_eq!(listed(&body), Vec::<String>::new());

        let resolve = |cookie: &str, id: &str| {
            admin_req(
                "PUT",
                &format!("/web/reports/{id}"),
                Some(cookie),
                Some(ORIGIN),
                Some(serde_json::json!({ "resolved": true })),
            )
        };
        // Outside their crags, or nowhere known: not theirs to close or look at.
        for what in ["another crag", "nowhere known"] {
            let (s, _, _) = send(&d.app, resolve(&east, &ids[what])).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{what}");
            let (s, _, _) = send(
                &d.app,
                get(&format!("/web/reports/{}/photo", ids[what]), Some(&east)),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{what}");
        }
        let (_, _, body) = send(&d.app, get("/web/reports", Some(&perry))).await;
        assert_eq!(listed(&body).len(), 5, "still open");
        // Their own they close; it has no photo.
        let (s, _, _) = send(&d.app, resolve(&east, &ids["their wall"])).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, _) = send(
            &d.app,
            get(
                &format!("/web/reports/{}/photo", ids["their wall"]),
                Some(&east),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = send(&d.app, resolve(&east, "0123456789abcdef")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Perry closes the rest.
        let (s, _, _) = send(&d.app, resolve(&perry, &ids["another crag"])).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, _, body) = send(&d.app, get("/web/reports?all=true", Some(&east))).await;
        assert_eq!(
            listed(&body),
            theirs,
            "resolved ones too, still only theirs"
        );
    }

    #[tokio::test]
    async fn only_the_lines_a_climber_changed_are_redrawn_on_other_photos() {
        // The climber's photo shows the same rock as "wall".
        let (d, _) = suggest_server_over(true, &[("wall", 7)]);
        let crag = signed_in(&d.app, CRAG).await;
        let friend = signed_in(&d.app, FRIEND).await;
        draw(
            &d,
            &crag,
            "wall",
            &[("Left Crack", 0.3), ("Right Face", 0.6)],
        )
        .await;
        wait_until("wall in the index", || {
            d.server.index.read().unwrap().references.len() == 1
        })
        .await;

        // Identify drew both climbs on the climber's photo, Right Face a little off.
        // The climber fixed Left Crack only and sent both.
        let both = r#"[
            {"climb_uuid": "local:left-crack", "climb_name": "Left Crack",
             "points": [[0.5, 0.9], [0.55, 0.5], [0.6, 0.1]]},
            {"climb_uuid": "local:right-face", "climb_name": "Right Face",
             "points": [[0.7, 0.9], [0.75, 0.5], [0.8, 0.1]]}]"#;
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(
                &friend,
                ORIGIN,
                "friend0009",
                true,
                both,
                7,
                &[
                    ("edited", "local:left-crack,local:not-on-the-photo"),
                    // Claims for a guess and a climb not on the photo don't count.
                    (
                        "methods",
                        r#"{"local:left-crack": "snapped", "local:right-face": "hand",
                            "local:not-on-the-photo": "named_by_order"}"#,
                    ),
                ],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        // The review list says which lines the climber changed, and how.
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        assert_eq!(
            json(&body)["suggestions"][0]["edited"],
            serde_json::json!(["local:left-crack"])
        );
        assert_eq!(
            json(&body)["suggestions"][0]["methods"],
            serde_json::json!({"local:left-crack": "snapped", "local:right-face": "hand"}),
            "kept while it waits; a climb not on the photo is dropped"
        );
        // Nothing recorded on the photo before approval.
        let methods = |photo: &str| -> Vec<(String, Option<String>, String)> {
            let mut v: Vec<_> = d
                .server
                .desk
                .as_ref()
                .unwrap()
                .store()
                .origins_of_photo(photo)
                .unwrap()
                .into_iter()
                .map(|o| (o.climb_uuid, o.method, o.kind))
                .collect();
            v.sort();
            v
        };
        assert!(methods(&id).is_empty());

        let approve = format!("/web/suggestions/{id}/approve");
        let (s, _, body) = send(
            &d.app,
            admin_req("POST", &approve, Some(&crag), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        wait_until("wall's Left Crack to follow the fix", || {
            saved_lines(&d, "wall")[0].1[0][0] > 0.45
        })
        .await;
        // Give a wrong spread of Right Face every chance to land, then check it didn't.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let wall = saved_lines(&d, "wall");
        assert_eq!(
            wall.iter().find(|l| l.0 == "Right Face").unwrap().1,
            vec![[0.6, 0.9], [0.6 + 0.05, 0.5], [0.6 + 0.1, 0.1]],
            "Identify's untouched guess must not overwrite the wall's own line"
        );
        // The new reference keeps both lines as sent.
        assert_eq!(saved_lines(&d, &id).len(), 2);

        // How each line was made: the climber's fix as they said, Identify's
        // guess as a guess (whatever the page claimed), the wall's Left Crack
        // carried by the matcher, and its own Right Face still by hand.
        let s = |x: &str| x.to_string();
        assert_eq!(
            methods(&id),
            [
                (s("local:left-crack"), Some(s("snapped")), s("suggested")),
                (s("local:right-face"), Some(s("guess")), s("identify")),
            ]
        );
        let wall = methods("wall");
        assert!(
            wall.contains(&(s("local:left-crack"), Some(s("carried")), s("redrawn"))),
            "{wall:?}"
        );
        assert!(
            wall.contains(&(s("local:right-face"), Some(s("hand")), s("drawn"))),
            "{wall:?}"
        );
    }

    // ---- The licence for contributed lines ----

    fn grants_of(d: &Desk, id: &str) -> Vec<(String, String)> {
        d.server.suggestions.clone().unwrap().grants(id).unwrap()
    }

    #[tokio::test]
    async fn lines_sent_without_the_licence_are_refused_and_nothing_is_kept() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let before = captured(&d).len();
        // Missing (an empty field is no field), an old or unknown version, or
        // a "yes": the climber didn't tick this licence's text.
        for (i, bad) in ["", "lines-v0", "lines-v2", "yes", "true", "LINES-V1"]
            .into_iter()
            .enumerate()
        {
            // A regular climber's waiting photo and a crag admin's applied
            // one both need it, and so do lines named in `edited`.
            for (who, cookie) in [("friend", &friend), ("crag", &crag)] {
                for edited in [None, Some("local:left-crack")] {
                    let client = format!("{who}lic{i:02}{}", u8::from(edited.is_some()));
                    let mut more = vec![("licence", bad)];
                    if let Some(e) = edited {
                        more.push(("edited", e));
                    }
                    let (s, _, body) = send(
                        &d.app,
                        suggest_req_with(cookie, ORIGIN, &client, true, LINE, 7, &more),
                    )
                    .await;
                    assert_eq!(s, StatusCode::BAD_REQUEST, "{bad:?} {who}: {body}");
                    assert!(body.contains("licence=lines-v1"), "{body}");
                }
            }
        }
        assert_eq!(files_in(&kept), 0, "no photo kept");
        assert_eq!(captured(&d).len(), before, "no reference photo added");
        assert!(index_lines(&d.server).is_empty());
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn a_licence_grant_is_kept_once_with_the_photo_it_came_with() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let crag = signed_in(&d.app, CRAG).await;
        let grant = |who: &str| vec![(who.to_string(), "lines-v1".to_string())];

        // Waiting for review: the grant is there from the start.
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "licgrant01", true, LINE, 21),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let waiting = json(&body)["id"].as_str().unwrap().to_string();
        assert_eq!(grants_of(&d, &waiting), grant(FRIEND));
        // A retry of the same photo records nothing new.
        let (s, _, _) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "licgrant01", true, LINE, 21),
        )
        .await;
        assert!(s.is_success());
        assert_eq!(grants_of(&d, &waiting), grant(FRIEND));

        // A crag admin's lines apply at once, with their grant.
        let (s, _, body) = send(
            &d.app,
            suggest_req(&crag, ORIGIN, "licgrant02", true, LINE, 22),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["state"], "applied");
        let applied = json(&body)["id"].as_str().unwrap().to_string();
        assert_eq!(grants_of(&d, &applied), grant(CRAG));

        // Approving keeps the climber's grant with the lines it covers.
        let (s, _, body) = send(
            &d.app,
            suggest_req(&friend, ORIGIN, "licgrant03", true, LINE, 23),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let approved = json(&body)["id"].as_str().unwrap().to_string();
        let (s, _, body) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{approved}/approve"),
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(grants_of(&d, &approved), grant(FRIEND));

        // Rejected lines are never used, so their grant goes with the photo.
        let (s, _, _) = send(
            &d.app,
            admin_req(
                "POST",
                &format!("/web/suggestions/{waiting}/reject"),
                Some(&crag),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(grants_of(&d, &waiting).is_empty());
        assert_eq!(files_in(&kept), 0);
    }

    #[tokio::test]
    async fn a_new_view_with_only_identifys_lines_needs_no_licence() {
        let (d, _) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let mut more = NEW_VIEW.to_vec();
        more.push(("licence", ""));
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, "licview01", true, LINE, 31, &more),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        assert!(grants_of(&d, &id).is_empty(), "nothing of theirs to grant");
        // A new view that does change a line is the climber's line again.
        let more = [
            ("reason", "new_view"),
            ("answer", "match"),
            ("edited", "local:left-crack"),
            ("licence", ""),
        ];
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(&friend, ORIGIN, "licview02", true, LINE, 32, &more),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    }

    #[tokio::test]
    async fn the_suggest_page_shows_the_licence_text_word_for_word() {
        let (d, _) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        let (s, _, body) = send(&d.app, get("/suggest/", Some(&friend))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            body.contains(crate::suggest::LICENCE_TEXT),
            "page text and LICENCE_TEXT differ"
        );
        assert!(body.contains(r#"id="licence-tick""#));
        let js = include_str!("../web/desk.js");
        assert!(js.contains(&format!(
            "const LICENCE_VERSION = '{}';",
            crate::suggest::LICENCE_VERSION
        )));
    }

    #[tokio::test]
    async fn a_suggestion_with_bad_line_methods_is_refused_and_keeps_nothing() {
        let (d, kept) = suggest_server(true);
        let friend = signed_in(&d.app, FRIEND).await;
        for (i, bad) in [
            "snapped",
            r#"{"local:left-crack": "carried"}"#,
            r#"{"local:left-crack": "guess"}"#,
            r#"{"local:left-crack": "magic"}"#,
            r#"["hand"]"#,
        ]
        .into_iter()
        .enumerate()
        {
            let client = format!("badmeth{i:03}");
            let (s, _, body) = send(
                &d.app,
                suggest_req_with(&friend, ORIGIN, &client, true, LINE, 7, &[("methods", bad)]),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {body}");
            assert!(
                json(&body)["error"]["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("methods:"),
                "{body}"
            );
        }
        assert_eq!(files_in(&kept), 0, "no photo kept");
        let crag = signed_in(&d.app, CRAG).await;
        let (_, _, body) = send(&d.app, get("/web/suggestions", Some(&crag))).await;
        assert_eq!(json(&body)["suggestions"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn a_crag_admins_own_lines_record_their_methods_at_once() {
        let (d, _) = suggest_server(true);
        let crag = signed_in(&d.app, CRAG).await;
        let (s, _, body) = send(
            &d.app,
            suggest_req_with(
                &crag,
                ORIGIN,
                "cragmeth01",
                true,
                LINE,
                7,
                &[("methods", r#"{"local:left-crack": "manual_aligned"}"#)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(json(&body)["state"], "applied");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let rows = d
            .server
            .desk
            .as_ref()
            .unwrap()
            .store()
            .origins_of_photo(&id)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].method.as_deref(), Some("manual_aligned"));
        // With no methods sent, a line the climber drew is by hand.
        let (s, _, body) = send(
            &d.app,
            suggest_req(&crag, ORIGIN, "cragmeth02", true, LINE, 8),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let id = json(&body)["id"].as_str().unwrap().to_string();
        let rows = d
            .server
            .desk
            .as_ref()
            .unwrap()
            .store()
            .origins_of_photo(&id)
            .unwrap();
        assert_eq!(rows[0].method.as_deref(), Some("hand"));
    }

    // ---- The daily digest ----

    /// Fails its first `fail` sends, then keeps what it sends.
    struct Flaky {
        fail: std::sync::atomic::AtomicUsize,
        sent: std::sync::Mutex<Vec<crate::email_link::Email>>,
    }

    impl crate::email_link::Mailer for Flaky {
        fn send<'a>(
            &'a self,
            email: &'a crate::email_link::Email,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>>
        {
            use std::sync::atomic::Ordering;
            let failing = self
                .fail
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            if !failing {
                self.sent.lock().unwrap().push(email.clone());
            }
            Box::pin(async move {
                if failing {
                    anyhow::bail!("Resend answered 503")
                }
                Ok(())
            })
        }
    }

    /// The suggest server with crags, a mailer that fails its first `fail`
    /// sends, and a digest at 14:00 UTC. EAST is crag admin of East Bluff.
    fn digest_server(fail: usize, digest: bool) -> (Desk, Arc<Flaky>) {
        use climbid_engine_topo::pack::testing as pk;
        let (d, _) = suggest_server_full(true, &[("wall", 7)], true);
        let Desk {
            _dir,
            server,
            app,
            photos,
            annotations,
            captures,
            cache,
        } = d;
        drop(app);
        let server = Arc::try_unwrap(server).ok().expect("one owner");
        let mail = Arc::new(Flaky {
            fail: fail.into(),
            sent: Default::default(),
        });
        let server = server.with_mailer(mail.clone()).unwrap();
        let server = Arc::new(if digest {
            server.with_digest(14).unwrap()
        } else {
            server
        });
        crag_admin_of(&server, EAST, &[pk::PARK]);
        let d = Desk {
            app: crate::serve::app(server.clone()),
            server,
            photos,
            annotations,
            captures,
            cache,
            _dir,
        };
        (d, mail)
    }

    fn sent_to(mail: &Flaky) -> Vec<String> {
        let mut v: Vec<String> = mail
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.to.clone())
            .collect();
        v.sort();
        v
    }

    fn take_sent(mail: &Flaky) -> Vec<crate::email_link::Email> {
        let mut v = std::mem::take(&mut *mail.sent.lock().unwrap());
        v.sort_by(|a, b| a.to.cmp(&b.to));
        v
    }

    /// Waits until the clock reaches `t`, so what is filed next is after a
    /// digest that ran at `t`.
    async fn until(t: i64) {
        while unix_now() - 1 < t {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    async fn report_on(d: &Desk, cookie: &str, area: &str) {
        let fs = [
            ("request_id", "3f9c2a7e61b04d0c"),
            ("status", "match"),
            ("what", "wrong_lines"),
            ("area_uuid", area),
        ];
        let (s, _, body) = send(&d.app, report_req(Some(cookie), Some(ORIGIN), None, &fs)).await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }

    /// A moment just after now: a digest covers what was filed before it runs.
    fn unix_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 1
    }

    #[tokio::test]
    async fn each_admin_gets_one_digest_a_day_about_new_things_in_their_own_crags() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, mail) = digest_server(0, true);
        let friend = signed_in(&d.app, FRIEND).await;
        for (client, area, seed) in [
            ("friend0031", pk::FLATIRON, 41),
            ("friend0032", pk::WEST_BLUFF, 42),
        ] {
            let (s, _, body) = send(&d.app, suggest_on(&friend, client, area, seed)).await;
            assert_eq!(s, StatusCode::CREATED, "{body}");
        }
        report_on(&d, &friend, pk::FLATIRON).await;
        let now = unix_now();

        assert_eq!(crate::digest::run_once(&d.server, now).await, 3);
        let sent = take_sent(&mail);
        // Admins only, each about their own crags: never the regular climber.
        let to: Vec<&str> = sent.iter().map(|e| e.to.as_str()).collect();
        assert_eq!(to, [CRAG, EAST, PERRY]);
        let east = &sent[1];
        assert_eq!(
            east.subject,
            "ClimbID: 1 new suggested line set and 1 new report in your crags"
        );
        assert!(
            east.text.contains("- 1 line near 4. Flatiron to review"),
            "{}",
            east.text
        );
        assert!(
            east.text.contains("- Report at 4. Flatiron: wrong lines"),
            "{}",
            east.text
        );
        assert!(
            !east.text.contains("West Bluff"),
            "not their crag: {}",
            east.text
        );
        assert!(
            east.text
                .contains("Waiting in all: 1 suggestion and 1 open report.")
        );
        assert!(east.text.contains(&format!("{ORIGIN}/reports")));
        assert!(east.text.contains(&format!("{ORIGIN}/digest/off?t=")));
        assert!(east.html.contains("Stop these emails"));
        let perry = &sent[2];
        assert_eq!(
            perry.subject,
            "ClimbID: 2 new suggested line sets and 1 new report in your crags"
        );
        assert!(perry.text.contains("West Bluff"), "{}", perry.text);
        // Each admin's link is their own.
        let token = |e: &crate::email_link::Email| {
            e.text.split("digest/off?t=").nth(1).unwrap()[..32].to_string()
        };
        assert_ne!(token(east), token(perry));

        // Later the same day: nothing more, even with something new.
        assert_eq!(crate::digest::run_once(&d.server, now).await, 0);
        until(now).await;
        report_on(&d, &friend, pk::FLATIRON).await;
        // An hour on, but never past the next 14:00 slot: run between 13:00 and
        // 14:00 UTC, a plain hour on is tomorrow's digest.
        let later = (now + 3600).min(crate::digest::slot_at(now, 14) + 86_400 - 1);
        assert_eq!(crate::digest::run_once(&d.server, later).await, 0);
        // Next day: only what's new since, with the running totals.
        let tomorrow = crate::digest::slot_at(now, 14) + 86_400 + 60;
        assert_eq!(crate::digest::run_once(&d.server, tomorrow).await, 3);
        let sent = take_sent(&mail);
        assert_eq!(sent[1].to, EAST);
        assert_eq!(sent[1].subject, "ClimbID: 1 new report in your crags");
        assert!(!sent[1].text.contains("to review"), "{}", sent[1].text);
        assert!(sent[1].text.contains("1 suggestion and 2 open reports"));
        // The day after, nothing new: no email at all.
        assert_eq!(
            crate::digest::run_once(&d.server, tomorrow + 86_400).await,
            0
        );
        assert!(mail.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_send_puts_its_news_in_the_next_days_digest() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, mail) = digest_server(3, true);
        let friend = signed_in(&d.app, FRIEND).await;
        report_on(&d, &friend, pk::FLATIRON).await;
        let now = unix_now();
        // Everyone's send fails: nothing is retried that day.
        assert_eq!(crate::digest::run_once(&d.server, now).await, 0);
        assert_eq!(crate::digest::run_once(&d.server, now + 600).await, 0);
        assert_eq!(mail.fail.load(std::sync::atomic::Ordering::SeqCst), 0);
        // Next day the same report is still news.
        let tomorrow = crate::digest::slot_at(now, 14) + 86_400;
        assert_eq!(crate::digest::run_once(&d.server, tomorrow).await, 3);
        let sent = take_sent(&mail);
        assert!(
            sent.iter()
                .all(|e| e.subject == "ClimbID: 1 new report in your crags")
        );
    }

    #[tokio::test]
    async fn the_email_link_turns_the_digest_off_only_by_pressing_the_button() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, mail) = digest_server(0, true);
        let friend = signed_in(&d.app, FRIEND).await;
        let east = signed_in(&d.app, EAST).await;
        report_on(&d, &friend, pk::FLATIRON).await;
        let now = unix_now();
        crate::digest::run_once(&d.server, now).await;
        let sent = take_sent(&mail);
        let to_east = sent.iter().find(|e| e.to == EAST).unwrap();
        let token = to_east.text.split("digest/off?t=").nth(1).unwrap()[..32].to_string();

        // Opening the link (a mail scanner does) changes nothing; it shows a button.
        let (s, h, body) = send(&d.app, get(&format!("/digest/off?t={token}"), None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("form-action 'self'")
        );
        assert!(
            body.contains(&format!(r#"name="t" value="{token}""#)),
            "{body}"
        );
        assert!(body.contains(r#"<form method="post" action="/digest/off">"#));
        // Whatever comes in the link is escaped, never markup.
        let (_, _, body) = send(&d.app, get("/digest/off?t=%22%3E%3Cscript%3E", None)).await;
        assert!(!body.contains("<script>") && body.contains("&quot;&gt;&lt;script&gt;"));
        let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
        assert_eq!(
            json(&body),
            serde_json::json!({"daily": true, "available": true})
        );

        let press = |origin: Option<&str>, t: &str| {
            let mut b = Request::post("/digest/off")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            if let Some(o) = origin {
                b = b.header(header::ORIGIN, o);
            }
            b.body(Body::from(format!("t={t}"))).unwrap()
        };
        // From another site, or with no origin: refused.
        for o in [Some(EVIL), None] {
            let (s, _, _) = send(&d.app, press(o, &token)).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{o:?}");
        }
        // A token nobody holds.
        let (s, _, body) = send(
            &d.app,
            press(Some(ORIGIN), "0123456789abcdef0123456789abcdef"),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(body.contains("That link doesn"), "{body}");
        let (s, _, _) = send(&d.app, press(Some(ORIGIN), "")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
        assert_eq!(json(&body)["daily"], true);

        let (s, _, body) = send(&d.app, press(Some(ORIGIN), &token)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(body.contains("Daily summaries off"));
        let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
        assert_eq!(json(&body)["daily"], false);
        // Pressing again is fine.
        let (s, _, _) = send(&d.app, press(Some(ORIGIN), &token)).await;
        assert_eq!(s, StatusCode::OK);

        // Tomorrow everyone else gets theirs; they don't.
        until(now).await;
        report_on(&d, &friend, pk::FLATIRON).await;
        let tomorrow = crate::digest::slot_at(now, 14) + 86_400;
        assert_eq!(crate::digest::run_once(&d.server, tomorrow).await, 2);
        assert_eq!(sent_to(&mail), [CRAG, PERRY]);
    }

    #[tokio::test]
    async fn the_reports_page_box_turns_the_digest_off_and_on_for_admins_only() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, mail) = digest_server(0, true);
        let friend = signed_in(&d.app, FRIEND).await;
        let east = signed_in(&d.app, EAST).await;
        let set = |cookie: &str, origin: Option<&str>, daily: bool| {
            admin_req(
                "PUT",
                "/web/digest",
                Some(cookie),
                origin,
                Some(serde_json::json!({ "daily": daily })),
            )
        };
        // Regular climbers have no digest.
        let (s, _, _) = send(&d.app, get("/web/digest", Some(&friend))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&d.app, set(&friend, Some(ORIGIN), true)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&d.app, get("/web/digest", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // A write needs our origin and a proper body.
        let (s, _, _) = send(&d.app, set(&east, Some(EVIL), false)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(
            &d.app,
            admin_req(
                "PUT",
                "/web/digest",
                Some(&east),
                Some(ORIGIN),
                Some(serde_json::json!({"daily": "no"})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
        assert_eq!(json(&body)["daily"], true);

        let (s, _, body) = send(&d.app, set(&east, Some(ORIGIN), false)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({"daily": false, "available": true})
        );
        report_on(&d, &friend, pk::FLATIRON).await;
        let now = unix_now();
        assert_eq!(crate::digest::run_once(&d.server, now).await, 2);
        assert_eq!(sent_to(&mail), [CRAG, PERRY]);
        take_sent(&mail);

        // On again: the next digest has what came since the last one they got
        // (none yet, so the last day).
        let (s, _, _) = send(&d.app, set(&east, Some(ORIGIN), true)).await;
        assert_eq!(s, StatusCode::OK);
        until(now).await;
        report_on(&d, &friend, pk::FLATIRON).await;
        let tomorrow = crate::digest::slot_at(now, 14) + 86_400;
        assert_eq!(crate::digest::run_once(&d.server, tomorrow).await, 3);
        let sent = take_sent(&mail);
        let to_east = sent.iter().find(|e| e.to == EAST).unwrap();
        assert!(to_east.text.contains("2 open reports"), "{}", to_east.text);
    }

    #[tokio::test]
    async fn without_a_digest_hour_nothing_is_sent_and_the_box_stays_hidden() {
        use climbid_engine_topo::pack::testing as pk;
        let (d, mail) = digest_server(0, false);
        let friend = signed_in(&d.app, FRIEND).await;
        let east = signed_in(&d.app, EAST).await;
        report_on(&d, &friend, pk::FLATIRON).await;
        assert_eq!(crate::digest::run_once(&d.server, unix_now()).await, 0);
        assert!(mail.sent.lock().unwrap().is_empty());
        let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
        assert_eq!(json(&body)["available"], false);
        // Nor without a mailer.
        let app = server();
        let crag = signed_in(&app, CRAG).await;
        let (s, _, body) = send(&app, get("/web/digest", Some(&crag))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["available"], false);
    }
}
