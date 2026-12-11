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

use crate::serve::{ApiError, IdentifyResponse, Server, identify_as};
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_store::accounts::{SignInError, Who};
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

pub(crate) const LANDING_HTML: &str = include_str!("../web/app/landing.html");
pub(crate) const LANDING_CSS: &str = include_str!("../web/app/landing.css");
pub(crate) const LANDING_JS: &str = include_str!("../web/app/landing.js");
pub(crate) const INDEX_HTML: &str = include_str!("../web/app/index.html");
pub(crate) const IDENTIFY_HTML: &str = include_str!("../web/app/identify.html");
pub(crate) const APP_CSS: &str = include_str!("../web/app/app.css");
pub(crate) const COMMON_JS: &str = include_str!("../web/app/common.js");
pub(crate) const INDEX_JS: &str = include_str!("../web/app/index.js");
pub(crate) const IDENTIFY_JS: &str = include_str!("../web/app/identify.js");
pub(crate) const HISTORY_HTML: &str = include_str!("../web/app/history.html");
pub(crate) const HISTORY_JS: &str = include_str!("../web/app/history.js");
pub(crate) const STORE_JS: &str = include_str!("../web/app/store.js");
pub(crate) const REFERENCE_JS: &str = include_str!("../web/app/reference.js");
/// The route-line module (issue 166): its loader, wasm-bindgen's glue, and the
/// module itself, built by `scripts/build_lines_wasm.sh` and checked in.
pub(crate) const LINES_JS: &str = include_str!("../web/app/lines.js");
pub(crate) const LINES_GLUE_JS: &str = include_str!("../web/app/lines-glue.js");
pub(crate) const LINES_WASM: &[u8] = include_bytes!("../web/app/lines.wasm");
/// The desk's Follow tool runs the route-line module here, off the page's thread (issue 165).
pub(crate) const TRACE_WORKER_JS: &str = include_str!("../web/app/trace-worker.js");
pub(crate) const SENDS_HTML: &str = include_str!("../web/app/sends.html");
pub(crate) const SENDS_JS: &str = include_str!("../web/app/sends.js");
pub(crate) const SHARE_JS: &str = include_str!("../web/app/share.js");
pub(crate) const AUTOSHOOT_JS: &str = include_str!("../web/app/autoshoot.js");
pub(crate) const CAPTURE_HTML: &str = include_str!("../web/app/capture.html");
pub(crate) const CAPTURE_JS: &str = include_str!("../web/app/capture.js");
pub(crate) const SENSORS_JS: &str = include_str!("../web/app/sensors.js");
pub(crate) const PRETEND_JS: &str = include_str!("../web/app/pretend.js");
pub(crate) const EXTRACT_WORKER_JS: &str = include_str!("../web/app/extract-worker.js");
pub(crate) const PHONE_JS: &str = include_str!("../web/app/phone.js");
pub(crate) const OFFLINE_JS: &str = include_str!("../web/app/offline.js");
pub(crate) const PHOTO_CHECK_JS: &str = include_str!("../web/app/photo-check.js");
pub(crate) const SW_JS: &str = include_str!("../web/app/sw.js");
pub(crate) const MANIFEST: &str = include_str!("../web/app/manifest.webmanifest");
pub(crate) const ICON_192: &[u8] = include_bytes!("../web/app/icons/icon-192.png");
pub(crate) const ICON_512: &[u8] = include_bytes!("../web/app/icons/icon-512.png");
/// The landing page's How it works phone: a real photo of Pedestal Buttress,
/// 540x720, with no metadata.
pub(crate) const PEDESTAL_WEBP: &[u8] = include_bytes!("../web/app/pedestal-buttress.webp");

/// Pages may load Google's sign-in script and frame, and nothing else off-site,
/// and may compile WebAssembly (`wasm-unsafe-eval`): the extraction module Identify and
/// Field Mode run, and the route-line module (`lines.wasm`).
const CSP: &str = "default-src 'self'; \
    script-src 'self' 'wasm-unsafe-eval' https://accounts.google.com/gsi/client; \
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
            "/web/lines.js",
            get(|s| asset(s, "text/javascript", LINES_JS)),
        )
        .route(
            "/web/lines-glue.js",
            get(|s| asset(s, "text/javascript", LINES_GLUE_JS)),
        )
        .route("/web/lines.wasm", get(lines_wasm))
        .route(
            "/web/trace-worker.js",
            get(|s| asset(s, "text/javascript", TRACE_WORKER_JS)),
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
        .route(
            "/web/pretend.js",
            get(|s| asset(s, "text/javascript", PRETEND_JS)),
        )
        .route(
            "/web/extract-worker.js",
            get(|s| asset(s, "text/javascript", EXTRACT_WORKER_JS)),
        )
        .route(
            "/web/phone.js",
            get(|s| asset(s, "text/javascript", PHONE_JS)),
        )
        .route(
            "/web/offline.js",
            get(|s| asset(s, "text/javascript", OFFLINE_JS)),
        )
        .route(
            "/web/photo-check.js",
            get(|s| asset(s, "text/javascript", PHOTO_CHECK_JS)),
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
        .merge(crate::extract_module::routes())
        .merge(crate::admin::routes())
        .merge(crate::pack_update::routes())
        .merge(crate::invites::routes())
        .merge(crate::email_link::routes())
        .merge(crate::waitlist::routes())
        .merge(crate::reports::routes())
        .merge(crate::suggest::routes())
        .merge(crate::digest::routes())
        .merge(crate::health::routes())
        .merge(crate::coverage::routes())
        .merge(crate::offline::routes())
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
            let crags = w
                .crags()
                .unwrap_or(climbid_engine_store::accounts::Crags::Within(vec![]));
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

/// The desk page loads nothing from other sites. It may compile WebAssembly
/// (`wasm-unsafe-eval`): the route-line module (`lines.wasm`), which outlines
/// rock pieces and turns Identify's lines into editable ones.
const DESK_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
    img-src 'self' blob: data:; \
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
pub(crate) const SIGN_IN_LINK: &str = r#"href="/app">Sign in</a>"#;
pub(crate) const SIGNED_IN_LINK: &str = r#"href="/app">Open ClimbID</a>"#;

/// The landing page as a signed-in visitor sees it.
static LANDING_SIGNED_IN: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| LANDING_HTML.replace(SIGN_IN_LINK, SIGNED_IN_LINK));

/// `GET /`: the public landing page. The same page for everyone, except that a
/// visitor whose cookie holds a live session sees "Open `ClimbID`" where the
/// Sign in buttons are. Decided here, from the cookie, so the page's script
/// never asks the server who is visiting.
/// The landing page as a staging copy serves it: `class="staging"` on `<html>`
/// (landing.css shows a Staging badge by the logo) and "Staging · " in the title.
fn mark_staging(html: &str) -> String {
    html.replacen(
        "<html lang=\"en\">",
        "<html lang=\"en\" class=\"staging\">",
        1,
    )
    .replacen("<title>", "<title>Staging · ", 1)
}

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
    // A staging copy says so here too (common.js does it on the app's pages).
    // Marked by the server, so the landing page still makes no requests.
    let html = if st.staging {
        mark_staging(html)
    } else {
        html.to_owned()
    };
    let mut r = with_headers(html.into_response(), "text/html; charset=utf-8", true);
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

/// The route-line module. Re-checked on every load like the scripts, since its
/// glue (`lines-glue.js`) must match it; the service worker keeps a copy.
async fn lines_wasm(st: State<Arc<Server>>) -> Response {
    let mut r = image(st, "application/wasm", LINES_WASM).await;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

// Async so the routes can hand it straight to `get`.
#[allow(clippy::unused_async)]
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
    /// A staging copy: pages show a badge, and Field Mode may pretend to be
    /// at a wall.
    staging: bool,
}

async fn config(State(st): State<Arc<Server>>) -> Response {
    match web(&st) {
        Some(w) => Json(ConfigOut {
            google_client_id: &w.client_id,
            email_sign_in: st.mailer.is_some(),
            staging: st.staging,
        })
        .into_response(),
        None => not_found(),
    }
}

/// Whether a form's `pretend` field says the location was made up with
/// "Pretend I'm at…" (anything but empty or "0").
pub(crate) fn pretend_on(text: &str) -> bool {
    !text.is_empty() && text != "0"
}

/// Refuses an upload sent from a pretend location, unless this is a staging
/// copy: a photo, suggestion or report would be kept with a wall's position it
/// wasn't taken at, and on the real server that would mislead identify and
/// crag admins.
pub(crate) fn refuse_pretend(st: &Server, pretend: bool) -> Result<(), ApiError> {
    if pretend && !st.staging {
        return Err(ApiError::bad_request(
            "this was sent from a pretend location, which only the staging server \
             takes; turn off \"Pretend I'm at\" to send real photos and reports",
        ));
    }
    Ok(())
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
    role: climbid_engine_store::accounts::Role,
    /// May change the reference set: the pages show the capture and desk tiles.
    editor: bool,
    /// A crag admin's crags, when they aren't given every crag. Empty: none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    crags: Option<Vec<climbid_engine_topo::folder::Tag>>,
    /// The identify page extracts features on the phone and sends those
    /// instead of the photo (issue 151). Left out when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    phone_features: bool,
    /// With `phone_features`: where to import the module's JS from, and where
    /// to fetch the module. Both change with each new module.
    #[serde(skip_serializing_if = "Option::is_none")]
    extract_js: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extract_wasm: Option<String>,
    /// May download crags and identify on the phone with no signal (issue
    /// 167, `/web/offline/crags`). Left out when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    offline_identify: bool,
}

impl MeOut {
    fn new(st: &Server, w: Who) -> Self {
        let pack = st.desk.as_ref().and_then(|d| d.pack());
        let pack = pack.as_deref();
        let crags = match w.crags() {
            Some(climbid_engine_store::accounts::Crags::Within(v)) => Some(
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
        let phone_features = st.phone_features();
        let offline_identify = st.offline_identify_for(w.role);
        // The module reads features for both.
        let module = st.extract.filter(|_| phone_features || offline_identify);
        Self {
            editor: w.can_edit(),
            phone_features,
            offline_identify,
            extract_js: module.map(|m| m.js_path()),
            extract_wasm: module.map(|m| m.wasm_path()),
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
                match accounts.add_to_waitlist(
                    email,
                    name,
                    climbid_engine_store::waitlist::Via::Google,
                ) {
                    Ok(Some(t)) => {
                        eprintln!("web session: not invited; on the waiting list");
                        let email = climbid_engine_store::accounts::normalize_email(email)
                            .unwrap_or_default();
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
    accounts: &climbid_engine_store::accounts::Accounts,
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
    let features_ok = st.phone_features();
    identify_as(st, account_key(&who), mp, true, features_ok).await
}

/// An account's rate-limit bucket, the same as its app sessions'. Also whose a
/// no-match answer is, for keeping its photo afterwards (`kept.rs`).
pub fn account_key(who: &Who) -> [u8; 32] {
    Sha256::digest(format!("google:{}", who.sub).as_bytes()).into()
}

#[derive(Serialize)]
struct CaptureOut {
    id: String,
    /// False when this was a retry of a photo already saved.
    created: bool,
    /// The face this photo joined (docs/faces.md), as its key or an angle.
    #[serde(skip_serializing_if = "Option::is_none")]
    face: Option<String>,
    /// Whether it joined as an angle: its lines come from the key, not pre-fill.
    #[serde(skip)]
    angle: bool,
}

/// The longest photo id a capture may name as its face's key.
const MAX_FACE_KEY: usize = 120;

/// Puts capture `id` in a face (docs/faces.md): `face_key` is the key photo's
/// id, its own for a key photo. The face is made if it isn't there yet (an
/// angle can arrive before its key when the queue sends them out of order; the
/// key joins it on arrival). An angle is carried onto at once. Returns the
/// face's id. A failure here doesn't lose the photo: it's logged, and the photo
/// stays on the desk to be added by hand.
fn join_face(
    desk: &crate::desk::State,
    id: &str,
    face_key: &str,
    name: &str,
    by: UserId,
) -> Option<String> {
    if face_key.is_empty() {
        return None;
    }
    let store = desk.store();
    let want = crate::faces::face_id(face_key);
    let face = match store.create_face(&want, face_key, name, Some(by)) {
        Ok(Ok(f)) => f.id,
        // The key photo leads another face already (the desk swapped keys): join that one.
        Ok(Err(climbid_engine_topo::store::FaceError::KeyOfAnother(other))) => other,
        Ok(Err(e)) => {
            eprintln!("capture: {id} can't join face {want}: {e}");
            return None;
        }
        Err(e) => {
            eprintln!("capture: {id} can't join face {want}: {e:#}");
            return None;
        }
    };
    if face_key != id {
        match store.add_face_angle(&face, id) {
            Ok(Ok(())) => {
                desk.face_changed(&face, None, false);
            }
            Ok(Err(e)) => {
                eprintln!("capture: {id} can't join face {face}: {e}");
                return None;
            }
            Err(e) => {
                eprintln!("capture: {id} can't join face {face}: {e:#}");
                return None;
            }
        }
    }
    Some(face)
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
            // Another angle of a wall with lines opens on the desk with them
            // guessed. A face's angle gets its key's lines instead.
            if out.created && !out.angle {
                st.background
                    .spawn(crate::prefill::prefill(st.clone(), out.id.clone()));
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
    store: Arc<climbid_engine_store::capture::Store>,
    desk: Arc<crate::desk::State>,
) -> Result<(StatusCode, CaptureOut), ApiError> {
    use climbid_engine_store::capture::{NewCapture, SaveError, Saved};
    use climbid_engine_store::clock::now_millis;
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
    let mut pretend = false;
    let mut face_key = String::new();
    let mut face_name = String::new();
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
            "pretend" => pretend = pretend_on(text),
            "face_key" => face_key = text.to_string(),
            "face_name" => face_name = text.to_string(),
            _ => {} // Unknown fields are ignored, so the page can send more later.
        }
    }
    refuse_pretend(st, pretend)?;
    if face_key.len() > MAX_FACE_KEY
        || !face_key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(ApiError::bad_request(
            "face_key must be a photo id (letters, digits, - and _)",
        ));
    }
    if face_name.chars().count() > climbid_engine_topo::store::MAX_FACE_NAME {
        return Err(ApiError::bad_request(format!(
            "face_name is at most {} characters",
            climbid_engine_topo::store::MAX_FACE_NAME
        )));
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
        .is_some_and(|cr| cr.allows(desk.pack().as_deref(), area.as_deref()))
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
    // A held-out test photo keeps only lines drawn by hand: it never joins a face.
    if c.shot_type.as_deref() == Some("test") {
        face_key.clear();
    }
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
            let face = join_face(&desk, &id, &face_key, &face_name, who.id);
            let angle = face.is_some() && face_key != id;
            Ok((
                StatusCode::CREATED,
                CaptureOut {
                    id,
                    created: true,
                    face,
                    angle,
                },
            ))
        }
        Ok(Saved::Again(entry)) => {
            // Listed already unless the server restarted without it; either way, list it.
            if !desk.has_photo(&id) {
                desk.add_photo(entry);
            }
            record_uploader(&desk, &id, who.id).await?;
            // A retry joins the face too, in case the first try stopped short.
            let face = join_face(&desk, &id, &face_key, &face_name, who.id);
            let angle = face.is_some() && face_key != id;
            Ok((
                StatusCode::OK,
                CaptureOut {
                    id,
                    created: false,
                    face,
                    angle,
                },
            ))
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
mod tests {
    use super::*;
    use crate::auth::testing::{CLIENT_ID, verifier};
    use crate::testing::http::*;
    use crate::testing::photos::{AT, jpeg};
    use climbid_engine_matcher::identify::Index;
    use climbid_engine_store::accounts::Accounts;
    use climbid_engine_topo::photo::PhotoFacts;
    use std::path::Path;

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
    async fn editor_check_needs_an_editor_and_our_origin() {
        let app_server = |(): ()| {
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
            let claims = climbid_engine_store::accounts::GoogleClaims {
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

    #[test]
    fn the_server_runtime_has_several_request_threads() {
        let rt = crate::serve::runtime().unwrap();
        assert!(rt.metrics().num_workers() >= crate::serve::MIN_WORKERS);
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

    #[test]
    fn the_home_page_offers_people_to_super_admins_only() {
        let index = include_str!("../web/app/index.html");
        assert!(index.contains(r#"<a class="tool super-admin-only" href="/admin" hidden>"#));
        let js = include_str!("../web/app/admin.js");
        assert!(js.contains("requireSignIn({ superAdmin: true })"));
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
}
