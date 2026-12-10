//! Invite links: a super admin makes a link, sends it to friends, and whoever
//! opens it and signs in with Google joins, without anyone typing their email.
//!
//! - `GET /join#<code>`: the page a link opens. The code stays in the URL
//!   fragment, so it never reaches the server's logs; the page sends it only
//!   with the sign-in, as `invite` in `POST /web/session`.
//! - `GET /web/admin/invites`: every link (never its code), with who joined.
//! - `POST /web/admin/invites` `{"role", "note", "expires_in_days", "max_uses"}`:
//!   make a link. The answer carries the code, once: only its SHA-256 is kept.
//! - `DELETE /web/admin/invites/{id}`: turn a link off. It stays listed.
//!
//! Super admins only, and writes need our `Origin`, like the people page. A link
//! gives regular or crag admin, never super admin: a link can be forwarded, so
//! super admin is given only by email. Someone already invited who opens a link
//! keeps the role they have and doesn't use it up; someone removed can't come
//! back through a link.

use crate::serve::{ApiError, Server};
use crate::web::{asset, page, web, web_super_admin};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use climbid_engine_store::accounts::{Accounts, GoogleClaims};
use climbid_engine_store::invites::{Invite, InviteError, JoinError, Joining, NewInvite};
use serde::Serialize;
use std::sync::Arc;

const JOIN_HTML: &str = include_str!("../web/app/join.html");
const JOIN_JS: &str = include_str!("../web/app/join.js");

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/join", get(|s| page(s, JOIN_HTML)))
        .route(
            "/web/join.js",
            get(|s| asset(s, "text/javascript", JOIN_JS)),
        )
        .route("/web/admin/invites", get(list).post(create))
        .route("/web/admin/invites/{id}", delete(turn_off))
}

/// For `POST /web/session`: lets the account in through the link, or says why not.
pub(crate) fn join(accounts: &Accounts, c: &GoogleClaims, code: &str) -> Result<(), ApiError> {
    match accounts.join(c, code) {
        Ok(Joining::Added(role)) => {
            eprintln!("web session: joined through an invite link as {role}");
            Ok(())
        }
        Ok(Joining::AlreadyIn) => Ok(()),
        Err(JoinError::Unverified) => Err(ApiError::not_allowed()),
        Err(JoinError::Removed) => Err(ApiError::forbidden(
            "this account was removed from ClimbID; ask a super admin to invite it again",
        )),
        Err(JoinError::Unknown) => Err(ApiError::forbidden(
            "this invite link doesn't work any more; ask for a new one",
        )),
        Err(JoinError::Expired) => Err(ApiError::forbidden(
            "this invite link has expired; ask for a new one",
        )),
        Err(JoinError::UsedUp) => Err(ApiError::forbidden(
            "this invite link has been used up; ask for a new one",
        )),
        Err(JoinError::Internal(m)) => Err(ApiError::internal(m)),
    }
}

fn accounts(st: &Server) -> Result<&Accounts, ApiError> {
    st.sign_in
        .as_ref()
        .map(|(_, a)| a)
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))
}

fn invite_error(e: InviteError) -> ApiError {
    match e {
        InviteError::Bad(m) => ApiError::bad_request(m),
        InviteError::NotFound => ApiError::not_found("no invite link with that id"),
        InviteError::Internal(m) => ApiError::internal(m),
    }
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[derive(Serialize)]
struct InvitesOut {
    invites: Vec<Invite>,
}

async fn list(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    web_super_admin(&st, &headers, false)?;
    let invites = accounts(&st)?.invites().map_err(invite_error)?;
    Ok(no_store(Json(InvitesOut { invites }).into_response()))
}

#[derive(Serialize)]
struct CreatedOut {
    invite: Invite,
    /// Goes after `/join#`. Shown this once.
    code: String,
}

async fn create(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    body: Result<Json<NewInvite>, JsonRejection>,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let who = web_super_admin(&st, &headers, true)?;
    let Json(new) = body.map_err(|_| {
        ApiError::bad_request(
            "send {\"role\": \"regular\" | \"crag_admin\", \"note\", \"expires_in_days\", \"max_uses\"}",
        )
    })?;
    let (invite, code) = accounts(&st)?
        .create_invite(&who.person(), &new)
        .map_err(invite_error)?;
    eprintln!("admin: made invite link #{} ({})", invite.id, invite.role);
    Ok(no_store(
        (StatusCode::CREATED, Json(CreatedOut { invite, code })).into_response(),
    ))
}

async fn turn_off(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let who = web_super_admin(&st, &headers, true)?;
    let id: i64 = id
        .parse()
        .map_err(|_| ApiError::not_found("no invite link with that id"))?;
    accounts(&st)?
        .turn_off_invite(who.id, id)
        .map_err(invite_error)?;
    eprintln!("admin: turned off invite link #{id}");
    Ok(StatusCode::NO_CONTENT.into_response())
}
