//! The people page at `/admin`: super admins invite people, give them a role,
//! and remove them. Every route checks the role on the server; the page only
//! hides what a role can't use.
//!
//! - `GET /web/admin/users`: everyone invited, with role and last sign-in use.
//! - `PUT /web/admin/users/{email}` `{"role": "crag_admin"}`: invite, or change a role.
//! - `DELETE /web/admin/users/{email}`: remove; their sessions end at once.
//!
//! Changes need our `Origin`, like every web write. The server refuses any change
//! that would leave nobody a super admin.

use crate::auth::{Role, User, UsersError};
use crate::serve::{ApiError, Server};
use crate::web::{asset, page, web, web_super_admin};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const ADMIN_HTML: &str = include_str!("../web/app/admin.html");
const ADMIN_JS: &str = include_str!("../web/app/admin.js");

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/admin", get(|s| page(s, ADMIN_HTML)))
        .route(
            "/web/admin.js",
            get(|s| asset(s, "text/javascript", ADMIN_JS)),
        )
        .route("/web/admin/users", get(list))
        .route("/web/admin/users/{email}", put(set_role).delete(remove))
}

fn accounts(st: &Server) -> Result<&crate::auth::Accounts, ApiError> {
    st.sign_in
        .as_ref()
        .map(|(_, a)| a)
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))
}

fn users_error(e: UsersError) -> ApiError {
    match e {
        UsersError::BadEmail => ApiError::bad_request(e.to_string()),
        UsersError::LastSuperAdmin => ApiError::conflict(e.to_string()),
        UsersError::NotFound => ApiError::not_found(e.to_string()),
        UsersError::Internal(m) => ApiError::internal(m),
    }
}

#[derive(Serialize)]
struct UsersOut {
    /// The signed-in super admin, so the page can mark their own row.
    me: String,
    users: Vec<User>,
}

async fn list(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let who = web_super_admin(&st, &headers, false)?;
    let users = accounts(&st)?.users().map_err(ApiError::internal)?;
    let mut r = Json(UsersOut {
        me: who.email,
        users,
    })
    .into_response();
    r.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(r)
}

#[derive(Deserialize)]
struct SetRole {
    role: Role,
}

async fn set_role(
    State(st): State<Arc<Server>>,
    Path(email): Path<String>,
    headers: HeaderMap,
    body: Result<Json<SetRole>, JsonRejection>,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let who = web_super_admin(&st, &headers, true)?;
    let Json(SetRole { role }) = body.map_err(|_| {
        ApiError::bad_request("send {\"role\": \"super_admin\" | \"crag_admin\" | \"regular\"}")
    })?;
    let email = accounts(&st)?
        .set_role(&who.email, &email, role)
        .map_err(users_error)?;
    eprintln!("admin: role set to {role}");
    Ok(Json(serde_json::json!({ "email": email, "role": role })).into_response())
}

async fn remove(
    State(st): State<Arc<Server>>,
    Path(email): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let who = web_super_admin(&st, &headers, true)?;
    accounts(&st)?
        .remove_user(&who.email, &email)
        .map_err(users_error)?;
    eprintln!("admin: removed a person");
    Ok(StatusCode::NO_CONTENT.into_response())
}
