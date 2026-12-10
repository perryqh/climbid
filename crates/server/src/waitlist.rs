//! The waiting list, and requests to be a crag admin.
//!
//! `ClimbID` is invite-only. Someone who signs in without an invite (with Google,
//! or with an emailed link, so their address is verified either way) is put on
//! the waiting list instead of just being turned away, and told so. Their
//! sign-in answer carries a short-lived waiting-list token, so the page can let
//! them ask to be a crag admin (the crags they know, and a note) without an
//! account. Regular users ask the same from inside the app.
//!
//! - `GET /help-out`: the request page.
//! - `GET /web/crag-choices`: crags to pick from (session or waiting-list token).
//! - `POST /web/crag-admin-request` `{"crags": [uuid], "note", "token"?}`.
//! - `GET /web/admin/waitlist`: who is waiting and who asked (super admins).
//! - `POST /web/admin/waitlist/{email}/approve` `{"role": "regular" | "crag_admin"}`:
//!   invite them, as crag admin scoped to the crags they asked for, and email
//!   them that they're in when the server can send email.
//! - `DELETE /web/admin/waitlist/{email}`: take them off the list.
//!
//! Kept per person: email, the name Google gives (if any), how they tried, when
//! first and last, how many times, and a request's crags and note. Removed
//! people never join the list; they stay out.

use crate::serve::{ApiError, Server};
use crate::web::{asset, cookie_token, page, web, web_super_admin};
use anyhow::Result;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use climbid_engine_store::accounts::{Accounts, By, Role};
use climbid_engine_store::clock::now_unix;
use climbid_engine_store::waitlist::{ApproveError, Asker, RequestError, Waiting};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const HELP_HTML: &str = include_str!("../web/app/help-out.html");
const HELP_JS: &str = include_str!("../web/app/help-out.js");

/// The header the request page sends a waiting-list token in (kept out of URLs).
pub const TOKEN_HEADER: &str = "x-waitlist-token";

/// The answer to a sign-in from someone who isn't invited yet: 403, with a
/// token the page can use to ask to be a crag admin.
pub(crate) fn waitlisted(email: &str, token: &str) -> Response {
    let mut r = (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": {
                // The shared error codes stay as they are; `waitlisted` says why.
                "code": "not_allowed",
                "message": "you're on the waiting list; we'll email you when you're in",
            },
            "waitlisted": true,
            "email": email,
            "waitlist_token": token,
        })),
    )
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The email that tells someone they're in.
pub fn welcome_email(to: &str, origin: &str, role: Role) -> crate::email_link::Email {
    let app = format!("{origin}/app");
    let extra = if role == Role::CragAdmin {
        " You can also add reference photos and draw route lines at the crags you asked for."
    } else {
        ""
    };
    let text = format!(
        "You're in! Open {app} and sign in with Google or with this email address.{extra}\n"
    );
    let html = format!(
        r#"<!doctype html><html><body style="margin:0;background:#f3ece2;font-family:system-ui,-apple-system,'Segoe UI',sans-serif;color:#1c1915">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:28px 16px">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:440px;background:#fffdf9;border:1px solid #ddd4c8;border-radius:16px;overflow:hidden">
<tr><td style="background:#24382e;color:#f3ece2;padding:20px 22px;font-size:20px;font-weight:700">ClimbID</td></tr>
<tr><td style="padding:22px">
<p style="margin:0 0 18px;font-size:16px">You're in! Sign in with Google or with this email address.{extra}</p>
<p style="margin:0"><a href="{app}" style="display:inline-block;background:#c24e2f;color:#ffffff;text-decoration:none;font-weight:600;padding:12px 20px;border-radius:10px">Open ClimbID</a></p>
</td></tr></table></td></tr></table></body></html>"#
    );
    crate::email_link::Email {
        to: to.to_string(),
        subject: "You're in: welcome to ClimbID".into(),
        text,
        html,
    }
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/help-out", get(|s| page(s, HELP_HTML)))
        .route(
            "/web/help-out.js",
            get(|s| asset(s, "text/javascript", HELP_JS)),
        )
        .route("/web/crag-choices", get(crag_choices))
        .route("/web/crag-admin-request", post(request))
        .route("/web/admin/waitlist", get(list))
        .route("/web/admin/waitlist/{email}", delete(dismiss))
        .route("/web/admin/waitlist/{email}/approve", post(approve))
}

fn accounts(st: &Server) -> Result<&Accounts, ApiError> {
    st.sign_in
        .as_ref()
        .map(|(_, a)| a)
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))
}

/// Who may see the crag list and ask: a regular user, or a waiting-list token.
enum Caller {
    Member(String),
    Token(String),
}

fn caller(st: &Server, headers: &HeaderMap) -> Result<Caller, ApiError> {
    let a = accounts(st)?;
    if let Some(w) = cookie_token(headers).and_then(|t| a.who(t)) {
        return Ok(Caller::Member(w.email));
    }
    let token = headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(ApiError::unauthorized)?;
    match a.waitlist_token_email(token, now_unix()) {
        Ok(Some(_)) => Ok(Caller::Token(token.to_string())),
        Ok(None) => Err(ApiError::forbidden(
            "this page has expired; sign in again to ask",
        )),
        Err(e) => Err(ApiError::internal(e)),
    }
}

async fn crag_choices(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    caller(&st, &headers)?;
    let out = match st.desk.as_ref().and_then(|d| d.pack()) {
        Some(p) => crate::desk::area_choices(&p, &climbid_engine_store::accounts::Crags::All),
        None => vec![],
    };
    Ok(Json(out).into_response())
}

#[derive(Deserialize)]
struct RequestIn {
    #[serde(default)]
    crags: Vec<String>,
    #[serde(default)]
    note: String,
}

async fn request(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    body: Result<Json<RequestIn>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(w) = web(&st) else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    if !w.origin_ok(&headers) {
        return Err(ApiError::not_allowed());
    }
    let who = caller(&st, &headers)?;
    let Json(req) =
        body.map_err(|_| ApiError::bad_request("send {\"crags\": [...], \"note\": \"...\"}"))?;
    let pack = st.desk.as_ref().and_then(|d| d.pack());
    let pack = pack.as_deref();
    for a in &req.crags {
        let known = match pack {
            Some(p) => p.areas.contains_key(a.trim()),
            None => climbid_engine_topo::validate::is_uuid(a.trim()),
        };
        if !known {
            return Err(ApiError::bad_request(format!("no crag {a}")));
        }
    }
    let asker = match &who {
        Caller::Member(e) => Asker::Member(e),
        Caller::Token(t) => Asker::Token(t),
    };
    match accounts(&st)?.request_crag_admin(asker, &req.crags, &req.note) {
        Ok(_) => {
            eprintln!("waitlist: crag admin request ({} crags)", req.crags.len());
            Ok((
                StatusCode::ACCEPTED,
                Json(serde_json::json!({ "requested": true })),
            )
                .into_response())
        }
        Err(RequestError::Unknown) => Err(ApiError::forbidden(
            "this page has expired; sign in again to ask",
        )),
        Err(RequestError::AlreadyEditor) => Err(ApiError::conflict("you're already a crag admin")),
        Err(RequestError::Bad(m)) => Err(ApiError::bad_request(m)),
        Err(RequestError::Internal(m)) => Err(ApiError::internal(m)),
    }
}

#[derive(Serialize)]
struct ListOut {
    waiting: Vec<Waiting>,
    /// uuid -> path, for the crags people asked for.
    crag_names: std::collections::BTreeMap<String, String>,
}

async fn list(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    web_super_admin(&st, &headers, false)?;
    let waiting = accounts(&st)?.waitlist().map_err(ApiError::internal)?;
    let mut crag_names = std::collections::BTreeMap::new();
    if let Some(p) = st.desk.as_ref().and_then(|d| d.pack()) {
        let choices = crate::desk::area_choices(&p, &climbid_engine_store::accounts::Crags::All);
        for w in &waiting {
            for c in w.request.iter().flat_map(|r| &r.crags) {
                if let Some(a) = choices.iter().find(|a| &a.uuid == c) {
                    crag_names.insert(c.clone(), a.path.clone());
                }
            }
        }
    }
    let mut r = Json(ListOut {
        waiting,
        crag_names,
    })
    .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

#[derive(Deserialize)]
struct ApproveIn {
    role: Role,
}

async fn approve(
    State(st): State<Arc<Server>>,
    Path(email): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ApproveIn>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(w) = web(&st) else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let who = web_super_admin(&st, &headers, true)?;
    let Json(ApproveIn { role }) =
        body.map_err(|_| ApiError::bad_request("send {\"role\": \"regular\" | \"crag_admin\"}"))?;
    if role == Role::SuperAdmin {
        return Err(ApiError::bad_request(
            "super admin is given on the People list, not from here",
        ));
    }
    let email = match accounts(&st)?.approve(By::from(&who), &email, role) {
        Ok(e) => e,
        Err(ApproveError::NotWaiting) => {
            return Err(ApiError::not_found("not on the waiting list"));
        }
        Err(ApproveError::Removed) => {
            return Err(ApiError::conflict(
                "they were removed; add them on the People list instead",
            ));
        }
        Err(ApproveError::NoCragsAsked) => {
            return Err(ApiError::bad_request(
                "they didn't pick a crag: invite them as regular, then give crags on the People list",
            ));
        }
        Err(ApproveError::Internal(m)) => return Err(ApiError::internal(m)),
    };
    eprintln!("waitlist: approved as {role}");
    let emailed = if let Some(mailer) = st.mailer.clone() {
        let m = welcome_email(&email, &w.origins[0], role);
        st.background.spawn(async move {
            if let Err(e) = mailer.send(&m).await {
                eprintln!("waitlist: welcome email failed: {e:#}");
            }
        });
        true
    } else {
        false
    };
    Ok(
        Json(serde_json::json!({ "email": email, "role": role, "emailed": emailed }))
            .into_response(),
    )
}

async fn dismiss(
    State(st): State<Arc<Server>>,
    Path(email): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    web_super_admin(&st, &headers, true)?;
    if accounts(&st)?.dismiss(&email).map_err(ApiError::internal)? {
        eprintln!("waitlist: dismissed one");
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(ApiError::not_found("not on the waiting list"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::http::ORIGIN;

    const NEW: &str = "new@example.com";

    #[test]
    fn the_welcome_email_says_how_to_sign_in() {
        let m = welcome_email(NEW, ORIGIN, Role::CragAdmin);
        assert_eq!(m.to, NEW);
        assert!(m.text.contains("https://climbid.app/app"));
        assert!(m.text.contains("Google or with this email"));
        assert!(m.text.contains("draw route lines"));
        assert!(
            !welcome_email(NEW, ORIGIN, Role::Regular)
                .text
                .contains("route lines")
        );
    }
}
