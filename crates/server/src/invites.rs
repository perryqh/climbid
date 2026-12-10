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

use crate::auth::{Accounts, GoogleClaims, REMOVED, Role, random_hex, sha_hex};
use crate::clock::now_unix;
use crate::serve::{ApiError, Server};
use crate::web::{asset, page, web, web_super_admin};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use climbid_engine_topo::db::{Person, UserId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const JOIN_HTML: &str = include_str!("../web/app/join.html");
const JOIN_JS: &str = include_str!("../web/app/join.js");

/// Longest note a link can carry ("For the Tuesday crew").
const MAX_NOTE_CHARS: usize = 80;
/// A link lasts at most a year, and may be used at most this many times.
const MAX_DAYS: u32 = 365;
const MAX_USES: u32 = 1000;
/// Codes we hand out are 32 hex characters; anything much longer isn't one.
const MAX_CODE_LEN: usize = 128;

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

pub(crate) fn create_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS invites (
            id INTEGER PRIMARY KEY,
            code_sha256 TEXT NOT NULL UNIQUE,
            role TEXT NOT NULL,
            note TEXT NOT NULL,
            created_by INTEGER NOT NULL REFERENCES users(id),
            created_unix INTEGER NOT NULL,
            expires_unix INTEGER,
            max_uses INTEGER,
            uses INTEGER NOT NULL DEFAULT 0,
            revoked_unix INTEGER,
            revoked_by INTEGER REFERENCES users(id)
        );
        CREATE TABLE IF NOT EXISTS invite_uses (
            invite_id INTEGER NOT NULL REFERENCES invites(id),
            user_id INTEGER NOT NULL REFERENCES users(id),
            used_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS invite_uses_invite ON invite_uses(invite_id);",
    )
}

/// What a super admin asks for when making a link.
#[derive(Debug, Clone, Deserialize)]
pub struct NewInvite {
    pub role: Role,
    #[serde(default)]
    pub note: Option<String>,
    /// None: never expires.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
    /// None: no limit.
    #[serde(default)]
    pub max_uses: Option<u32>,
}

/// An invite's role, expiry, use limit, uses and when it was turned off.
type InviteRow = (String, Option<i64>, Option<i64>, i64, Option<i64>);

/// Whether a link still works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Expired,
    UsedUp,
    TurnedOff,
}

/// Someone who joined through a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Joined {
    pub email: String,
    pub used_unix: i64,
}

/// One link, as the people page lists it. Never carries the code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Invite {
    pub id: i64,
    pub role: Role,
    pub note: String,
    pub created_by: String,
    pub created_unix: i64,
    pub expires_unix: Option<i64>,
    pub max_uses: Option<i64>,
    pub uses: i64,
    pub revoked_unix: Option<i64>,
    pub status: Status,
    pub joined: Vec<Joined>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InviteError {
    /// The request asked for something a link can't be.
    Bad(String),
    NotFound,
    Internal(String),
}

impl From<rusqlite::Error> for InviteError {
    fn from(e: rusqlite::Error) -> Self {
        InviteError::Internal(e.to_string())
    }
}

/// Why opening a link didn't let someone in.
#[derive(Debug, PartialEq, Eq)]
pub enum JoinError {
    /// Google hasn't verified the account's email.
    Unverified,
    /// A super admin removed this account; a link doesn't undo that.
    Removed,
    /// No such link, or it was turned off.
    Unknown,
    Expired,
    UsedUp,
    Internal(String),
}

impl From<rusqlite::Error> for JoinError {
    fn from(e: rusqlite::Error) -> Self {
        JoinError::Internal(e.to_string())
    }
}

/// What opening a link did.
#[derive(Debug, PartialEq, Eq)]
pub enum Joining {
    /// Added with this role; the link has one use fewer.
    Added(Role),
    /// Already invited: nothing changed, and the link wasn't used.
    AlreadyIn,
}

fn status(
    now: i64,
    expires: Option<i64>,
    max_uses: Option<i64>,
    uses: i64,
    revoked: Option<i64>,
) -> Status {
    if revoked.is_some() {
        Status::TurnedOff
    } else if expires.is_some_and(|e| now >= e) {
        Status::Expired
    } else if max_uses.is_some_and(|m| uses >= m) {
        Status::UsedUp
    } else {
        Status::Active
    }
}

fn normalize_code(code: &str) -> Option<String> {
    let c = code.trim().to_ascii_lowercase();
    (!c.is_empty() && c.len() <= MAX_CODE_LEN).then_some(c)
}

impl Accounts {
    /// Makes a link. Returns it and its code, which is never shown again.
    pub fn create_invite(
        &self,
        by: &Person,
        new: &NewInvite,
    ) -> Result<(Invite, String), InviteError> {
        self.create_invite_at(by, new, now_unix())
    }

    fn create_invite_at(
        &self,
        by: &Person,
        new: &NewInvite,
        now: i64,
    ) -> Result<(Invite, String), InviteError> {
        if new.role == Role::SuperAdmin {
            return Err(InviteError::Bad(
                "a link can't make someone a super admin; give that role by email".into(),
            ));
        }
        let note = new.note.as_deref().unwrap_or("").trim().to_string();
        if note.chars().count() > MAX_NOTE_CHARS || note.chars().any(char::is_control) {
            return Err(InviteError::Bad(format!(
                "the note must be one line of at most {MAX_NOTE_CHARS} characters"
            )));
        }
        let expires = match new.expires_in_days {
            None => None,
            Some(d) if (1..=MAX_DAYS).contains(&d) => Some(now + i64::from(d) * 86_400),
            Some(_) => {
                return Err(InviteError::Bad(format!(
                    "a link lasts from 1 to {MAX_DAYS} days, or leave it out for no end"
                )));
            }
        };
        let max_uses = match new.max_uses {
            None => None,
            Some(n) if (1..=MAX_USES).contains(&n) => Some(i64::from(n)),
            Some(_) => {
                return Err(InviteError::Bad(format!(
                    "a link can be used from 1 to {MAX_USES} times, or leave it out for no limit"
                )));
            }
        };
        let code = random_hex::<16>().map_err(|e| InviteError::Internal(e.to_string()))?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO invites (code_sha256, role, note, created_by, created_unix, expires_unix, max_uses) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![sha_hex(&code), new.role.as_str(), note, by.id, now, expires, max_uses],
        )?;
        let id = conn.last_insert_rowid();
        let invite = Invite {
            id,
            role: new.role,
            note,
            created_by: by.email.clone().unwrap_or_default(),
            created_unix: now,
            expires_unix: expires,
            max_uses,
            uses: 0,
            revoked_unix: None,
            status: Status::Active,
            joined: vec![],
        };
        Ok((invite, code))
    }

    /// Every link, newest first, with who joined through each.
    pub fn invites(&self) -> Result<Vec<Invite>, InviteError> {
        self.invites_at(now_unix())
    }

    fn invites_at(&self, now: i64) -> Result<Vec<Invite>, InviteError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT i.id, i.role, i.note, COALESCE(u.email, ?1), i.created_unix, i.expires_unix, \
                    i.max_uses, i.uses, i.revoked_unix \
             FROM invites i JOIN users u ON u.id = i.created_by ORDER BY i.id DESC",
        )?;
        let rows = stmt.query_map([crate::auth::DELETED_ACCOUNT], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        })?;
        let mut joined_stmt = conn.prepare(
            "SELECT COALESCE(u.email, ?2), x.used_unix FROM invite_uses x \
             JOIN users u ON u.id = x.user_id WHERE x.invite_id = ?1 ORDER BY x.used_unix, 1",
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (id, role, note, created_by, created_unix, expires_unix, max_uses, uses, revoked) =
                row?;
            let Ok(role) = role.parse::<Role>() else {
                continue; // a role from a newer version: leave it alone
            };
            let joined = joined_stmt
                .query_map(params![id, crate::auth::DELETED_ACCOUNT], |r| {
                    Ok(Joined {
                        email: r.get(0)?,
                        used_unix: r.get(1)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            out.push(Invite {
                id,
                role,
                note,
                created_by,
                created_unix,
                expires_unix,
                max_uses,
                uses,
                revoked_unix: revoked,
                status: status(now, expires_unix, max_uses, uses, revoked),
                joined,
            });
        }
        Ok(out)
    }

    /// Turns a link off for good. Turning off one already off is fine.
    pub fn turn_off_invite(&self, by: UserId, id: i64) -> Result<(), InviteError> {
        let conn = self.conn();
        let found: Option<Option<i64>> = conn
            .query_row(
                "SELECT revoked_unix FROM invites WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match found {
            None => Err(InviteError::NotFound),
            Some(Some(_)) => Ok(()),
            Some(None) => {
                conn.execute(
                    "UPDATE invites SET revoked_unix = ?2, \
                       revoked_by = ?3 WHERE id = ?1",
                    params![id, now_unix(), by],
                )?;
                Ok(())
            }
        }
    }

    /// Lets a verified Google account in through the link with `code`, if it
    /// isn't invited already. Signing in is still a separate step.
    pub fn join(&self, c: &GoogleClaims, code: &str) -> Result<Joining, JoinError> {
        self.join_at(c, code, now_unix())
    }

    fn join_at(&self, c: &GoogleClaims, code: &str, now: i64) -> Result<Joining, JoinError> {
        let email = c
            .email
            .as_deref()
            .filter(|_| c.email_verified == Some(true))
            .and_then(crate::auth::normalize_email)
            .ok_or(JoinError::Unverified)?;
        let code = normalize_code(code).ok_or(JoinError::Unknown)?;
        self.join_hashed_at(&email, &sha_hex(&code), now)
    }

    /// Whether the link with `code` would let someone new in right now, and if
    /// so its code's SHA-256, for joining later with [`Self::join_hashed_at`].
    pub(crate) fn active_invite_hash(
        &self,
        code: &str,
        now: i64,
    ) -> rusqlite::Result<Option<String>> {
        let Some(code) = normalize_code(code) else {
            return Ok(None);
        };
        let hash = sha_hex(&code);
        let row: Option<InviteRow> = self
            .conn()
            .query_row(
                "SELECT role, expires_unix, max_uses, uses, revoked_unix FROM invites \
                 WHERE code_sha256 = ?1",
                params![hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        Ok(row
            .filter(|(role, e, m, u, r)| {
                status(now, *e, *m, *u, *r) == Status::Active
                    && role.parse::<Role>().is_ok_and(|r| r != Role::SuperAdmin)
            })
            .map(|_| hash))
    }

    /// [`Self::join`] for an email we've checked ourselves (an email sign-in
    /// link), with the link's code already hashed.
    pub(crate) fn join_hashed_at(
        &self,
        email: &str,
        code_sha256: &str,
        now: i64,
    ) -> Result<Joining, JoinError> {
        let mut conn = self.conn();
        // Immediate: two people racing for a link's last use can't both get it.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let had: Option<String> = tx
            .query_row(
                "SELECT role FROM users WHERE email = ?1",
                params![email],
                |r| r.get(0),
            )
            .optional()?;
        match had.as_deref() {
            Some(REMOVED) => return Err(JoinError::Removed),
            Some(_) => return Ok(Joining::AlreadyIn),
            None => {}
        }
        let (id, role, expires, max_uses, uses, revoked): (
            i64,
            String,
            Option<i64>,
            Option<i64>,
            i64,
            Option<i64>,
        ) = tx
            .query_row(
                "SELECT id, role, expires_unix, max_uses, uses, revoked_unix FROM invites \
                 WHERE code_sha256 = ?1",
                params![code_sha256],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or(JoinError::Unknown)?;
        match status(now, expires, max_uses, uses, revoked) {
            Status::Active => {}
            Status::TurnedOff => return Err(JoinError::Unknown),
            Status::Expired => return Err(JoinError::Expired),
            Status::UsedUp => return Err(JoinError::UsedUp),
        }
        // Never super admin, even if a row somehow says so.
        let role = match role.parse::<Role>() {
            Ok(r) if r != Role::SuperAdmin => r,
            _ => return Err(JoinError::Unknown),
        };
        tx.execute(
            "UPDATE invites SET uses = uses + 1 WHERE id = ?1",
            params![id],
        )?;
        tx.execute(
            "INSERT INTO users (email, role, updated_unix, updated_via) VALUES (?1, ?2, ?3, ?4)",
            params![email, role.as_str(), now, format!("invite link #{id}")],
        )?;
        let user = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO invite_uses (invite_id, user_id, used_unix) VALUES (?1, ?2, ?3)",
            params![id, user, now],
        )?;
        tx.commit()?;
        Ok(Joining::Added(role))
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SignInError;
    use crate::auth::testing::id_token;
    use crate::testing::http::{
        CRAG, EVIL, FRIEND, ORIGIN, PERRY, admin_req, get, json, send, server, session_cookie,
        sign_in_body, sign_in_req, signed_in,
    };
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;

    // ---- Storage ----

    const T0: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;
    const NEW: &str = "new@example.com";

    fn accounts() -> Accounts {
        Accounts::open(
            std::path::Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap()
    }

    fn claims(email: &str) -> GoogleClaims {
        GoogleClaims {
            sub: format!("sub-{email}"),
            email: Some(email.into()),
            email_verified: Some(true),
            name: None,
        }
    }

    fn new(role: Role, days: Option<u32>, uses: Option<u32>) -> NewInvite {
        NewInvite {
            role,
            note: None,
            expires_in_days: days,
            max_uses: uses,
        }
    }

    fn role_of(a: &Accounts, email: &str) -> Option<Role> {
        a.users()
            .unwrap()
            .into_iter()
            .find(|u| u.email == email)
            .map(|u| u.role)
    }

    #[test]
    fn a_link_lets_a_new_person_in_with_its_role_and_counts_the_use() {
        let a = accounts();
        let (inv, code) = a
            .create_invite_at(
                &a.person(PERRY),
                &new(Role::CragAdmin, Some(7), Some(2)),
                T0,
            )
            .unwrap();
        assert_eq!(code.len(), 32);
        assert!(code.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(inv.expires_unix, Some(T0 + 7 * DAY));
        assert_eq!(a.sign_in(&claims(NEW)), Err(SignInError::NotAllowed));
        // Any case, and spaces a chat app added, still work.
        let got = a.join_at(
            &claims("New@Example.com"),
            &format!(" {} ", code.to_uppercase()),
            T0 + DAY,
        );
        assert_eq!(got, Ok(Joining::Added(Role::CragAdmin)));
        assert_eq!(role_of(&a, NEW), Some(Role::CragAdmin));
        let u = a.users().unwrap().into_iter().find(|u| u.email == NEW);
        assert_eq!(u.unwrap().updated_by, format!("invite link #{}", inv.id));
        let (t, _) = a.sign_in(&claims(NEW)).unwrap();
        assert_eq!(a.who(&t).unwrap().role, Role::CragAdmin);
        let listed = &a.invites_at(T0 + DAY).unwrap()[0];
        assert_eq!(listed.uses, 1);
        assert_eq!(listed.status, Status::Active);
        assert_eq!(
            listed.joined,
            vec![Joined {
                email: NEW.into(),
                used_unix: T0 + DAY
            }]
        );
    }

    #[test]
    fn only_the_hash_of_a_code_is_kept() {
        let a = accounts();
        let (_, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        let stored: String = a
            .conn()
            .query_row("SELECT code_sha256 FROM invites", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, sha_hex(&code));
        let dump: Vec<String> = a
            .conn()
            .prepare("SELECT * FROM invites")
            .unwrap()
            .query_map([], |r| {
                (0..11)
                    .map(|i| r.get::<_, rusqlite::types::Value>(i))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|v| format!("{v:?}"))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!dump.concat().contains(&code));
        let listed = serde_json::to_string(&a.invites().unwrap()).unwrap();
        assert!(!listed.contains(&code), "the list never carries the code");
    }

    #[test]
    fn each_new_link_gets_its_own_code() {
        let a = accounts();
        let codes: std::collections::HashSet<String> = (0..20)
            .map(|_| {
                a.create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
                    .unwrap()
                    .1
            })
            .collect();
        assert_eq!(codes.len(), 20);
    }

    #[test]
    fn a_link_stops_at_its_use_limit() {
        let a = accounts();
        let (_, code) = a
            .create_invite_at(&a.person(PERRY), &new(Role::Regular, None, Some(2)), T0)
            .unwrap();
        assert!(a.join_at(&claims("a@example.com"), &code, T0).is_ok());
        assert!(a.join_at(&claims("b@example.com"), &code, T0).is_ok());
        assert_eq!(
            a.join_at(&claims("c@example.com"), &code, T0),
            Err(JoinError::UsedUp)
        );
        assert_eq!(role_of(&a, "c@example.com"), None);
        assert_eq!(a.invites_at(T0).unwrap()[0].status, Status::UsedUp);
    }

    #[test]
    fn a_link_stops_when_it_expires() {
        let a = accounts();
        let (_, code) = a
            .create_invite_at(&a.person(PERRY), &new(Role::Regular, Some(1), None), T0)
            .unwrap();
        assert!(
            a.join_at(&claims("a@example.com"), &code, T0 + DAY - 1)
                .is_ok()
        );
        assert_eq!(
            a.join_at(&claims("b@example.com"), &code, T0 + DAY),
            Err(JoinError::Expired)
        );
        assert_eq!(a.invites_at(T0 + DAY).unwrap()[0].status, Status::Expired);
        let (_, forever) = a
            .create_invite_at(&a.person(PERRY), &new(Role::Regular, None, None), T0)
            .unwrap();
        assert!(
            a.join_at(&claims("c@example.com"), &forever, T0 + 3650 * DAY)
                .is_ok(),
            "no expiry means no expiry"
        );
    }

    #[test]
    fn a_turned_off_link_lets_nobody_else_in_but_keeps_who_joined() {
        let a = accounts();
        let (inv, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        a.join(&claims("a@example.com"), &code).unwrap();
        a.turn_off_invite(a.uid(PERRY), inv.id).unwrap();
        a.turn_off_invite(a.uid(PERRY), inv.id)
            .expect("turning off twice is fine");
        assert_eq!(
            a.join(&claims("b@example.com"), &code),
            Err(JoinError::Unknown)
        );
        let listed = &a.invites().unwrap()[0];
        assert_eq!(listed.status, Status::TurnedOff);
        assert_eq!(listed.joined.len(), 1);
        assert_eq!(
            role_of(&a, "a@example.com"),
            Some(Role::Regular),
            "people already in stay in"
        );
        assert_eq!(
            a.turn_off_invite(a.uid(PERRY), 999),
            Err(InviteError::NotFound)
        );
    }

    #[test]
    fn unknown_codes_and_unverified_emails_get_nobody_in() {
        let a = accounts();
        a.create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        let long = "a".repeat(500);
        for code in ["", "   ", "0123456789abcdef0123456789abcdef", long.as_str()] {
            assert_eq!(
                a.join(&claims(NEW), code),
                Err(JoinError::Unknown),
                "{code:?}"
            );
        }
        let (_, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        let mut c = claims(NEW);
        c.email_verified = Some(false);
        assert_eq!(a.join(&c, &code), Err(JoinError::Unverified));
        c.email_verified = None;
        assert_eq!(a.join(&c, &code), Err(JoinError::Unverified));
        c.email = None;
        c.email_verified = Some(true);
        assert_eq!(a.join(&c, &code), Err(JoinError::Unverified));
        assert_eq!(role_of(&a, NEW), None);
        assert_eq!(a.invites().unwrap()[0].uses, 0);
    }

    #[test]
    fn someone_already_in_keeps_their_role_and_doesnt_use_the_link() {
        let a = accounts();
        let (_, code) = a
            .create_invite(&a.person(PERRY), &new(Role::CragAdmin, None, Some(1)))
            .unwrap();
        assert_eq!(a.join(&claims(FRIEND), &code), Ok(Joining::AlreadyIn));
        assert_eq!(a.join(&claims(PERRY), &code), Ok(Joining::AlreadyIn));
        assert_eq!(role_of(&a, FRIEND), Some(Role::Regular));
        assert_eq!(role_of(&a, PERRY), Some(Role::SuperAdmin));
        assert_eq!(a.invites().unwrap()[0].uses, 0);
        // Even a used-up link doesn't stop someone already in.
        a.join(&claims(NEW), &code).unwrap();
        assert_eq!(a.join(&claims(FRIEND), &code), Ok(Joining::AlreadyIn));
    }

    #[test]
    fn a_removed_person_cant_come_back_through_a_link() {
        let a = accounts();
        a.remove_user(a.by(PERRY), FRIEND).unwrap();
        let (_, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        assert_eq!(a.join(&claims(FRIEND), &code), Err(JoinError::Removed));
        assert_eq!(a.sign_in(&claims(FRIEND)), Err(SignInError::NotAllowed));
        assert_eq!(a.invites().unwrap()[0].uses, 0);
    }

    #[test]
    fn links_never_make_super_admins_and_take_only_sane_limits() {
        let a = accounts();
        let bad = [
            new(Role::SuperAdmin, None, None),
            new(Role::Regular, Some(0), None),
            new(Role::Regular, Some(MAX_DAYS + 1), None),
            new(Role::Regular, None, Some(0)),
            new(Role::Regular, None, Some(MAX_USES + 1)),
            NewInvite {
                note: Some("x".repeat(MAX_NOTE_CHARS + 1)),
                ..new(Role::Regular, None, None)
            },
            NewInvite {
                note: Some("two\nlines".into()),
                ..new(Role::Regular, None, None)
            },
        ];
        for n in bad {
            assert!(
                matches!(
                    a.create_invite(&a.person(PERRY), &n),
                    Err(InviteError::Bad(_))
                ),
                "{n:?}"
            );
        }
        assert!(a.invites().unwrap().is_empty());
        // A row that somehow says super admin still lets nobody in as one.
        let (inv, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        a.conn()
            .execute(
                "UPDATE invites SET role = 'super_admin' WHERE id = ?1",
                params![inv.id],
            )
            .unwrap();
        assert_eq!(a.join(&claims(NEW), &code), Err(JoinError::Unknown));
        assert_eq!(role_of(&a, NEW), None);
    }

    #[test]
    fn notes_are_trimmed_and_links_listed_newest_first() {
        let a = accounts();
        let (first, _) = a
            .create_invite(
                &a.person(PERRY),
                &NewInvite {
                    note: Some("  Tuesday crew ".into()),
                    ..new(Role::Regular, None, None)
                },
            )
            .unwrap();
        assert_eq!(first.note, "Tuesday crew");
        let (second, _) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, None))
            .unwrap();
        let ids: Vec<i64> = a.invites().unwrap().iter().map(|i| i.id).collect();
        assert_eq!(ids, vec![second.id, first.id]);
    }

    #[test]
    fn links_and_who_joined_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        let invited = [PERRY.into()];
        let a = Accounts::open(&db, &invited, &invited).unwrap();
        let (_, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, Some(5)))
            .unwrap();
        a.join(&claims(NEW), &code).unwrap();
        drop(a);
        let a = Accounts::open(&db, &invited, &invited).unwrap();
        let listed = &a.invites().unwrap()[0];
        assert_eq!((listed.uses, listed.joined.len()), (1, 1));
        assert!(a.sign_in(&claims(NEW)).is_ok());
        assert!(a.join(&claims("b@example.com"), &code).is_ok());
    }

    #[test]
    fn racing_for_the_last_use_lets_exactly_one_in() {
        let dir = tempfile::tempdir().unwrap();
        let a = Arc::new(Accounts::open(&dir.path().join("a.db"), &[PERRY.into()], &[]).unwrap());
        let (_, code) = a
            .create_invite(&a.person(PERRY), &new(Role::Regular, None, Some(1)))
            .unwrap();
        let ok: usize = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|i| {
                    let (a, code) = (a.clone(), code.clone());
                    s.spawn(move || a.join(&claims(&format!("r{i}@example.com")), &code).is_ok())
                })
                .collect();
            hs.into_iter().map(|h| usize::from(h.join().unwrap())).sum()
        });
        assert_eq!(ok, 1);
        assert_eq!(a.invites().unwrap()[0].uses, 1);
    }

    // ---- HTTP ----

    fn invite_body(v: serde_json::Value) -> Option<serde_json::Value> {
        Some(v)
    }

    async fn make_link(app: &Router, cookie: &str, v: serde_json::Value) -> (i64, String) {
        let (s, h, body) = send(
            app,
            admin_req(
                "POST",
                "/web/admin/invites",
                Some(cookie),
                Some(ORIGIN),
                invite_body(v),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
        let j = json(&body);
        (
            j["invite"]["id"].as_i64().unwrap(),
            j["code"].as_str().unwrap().to_string(),
        )
    }

    fn join_req(email: &str, code: &str) -> Request<Body> {
        let token = id_token(email, |_| {});
        Request::post("/web/session")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(
                serde_json::json!({ "id_token": token, "invite": code }).to_string(),
            ))
            .unwrap()
    }

    #[tokio::test]
    async fn a_friend_joins_through_a_link_and_lands_signed_in() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let (id, code) = make_link(
            &app,
            &perry,
            serde_json::json!({ "role": "regular", "note": "Tuesday crew", "expires_in_days": 7, "max_uses": 3 }),
        )
        .await;
        // Without the link, still not invited.
        let (s, _, _) = send(&app, sign_in_req(NEW, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, h, body) = send(&app, join_req(NEW, &code)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({ "email": NEW, "role": "regular", "editor": false })
        );
        let c = session_cookie(&h);
        let (s, _, _) = send(&app, get("/web/me", Some(&c))).await;
        assert_eq!(s, StatusCode::OK);
        // From now on they sign in like anyone invited, no link needed.
        let (s, _, _) = send(&app, sign_in_req(NEW, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK);
        // Perry sees who joined, and they are on the people list.
        let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
        let inv = &json(&body)["invites"][0];
        assert_eq!(inv["id"], id);
        assert_eq!(inv["note"], "Tuesday crew");
        assert_eq!(inv["uses"], 1);
        assert_eq!(inv["max_uses"], 3);
        assert_eq!(inv["status"], "active");
        assert_eq!(inv["joined"][0]["email"], NEW);
        assert!(inv.get("code").is_none());
        let (_, _, body) = send(&app, get("/web/admin/users", Some(&perry))).await;
        assert!(body.contains(NEW));
    }

    #[tokio::test]
    async fn a_crag_admin_link_makes_crag_admins() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let (_, code) = make_link(&app, &perry, serde_json::json!({ "role": "crag_admin" })).await;
        let (s, _, body) = send(&app, join_req(NEW, &code)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["role"], "crag_admin");
        assert_eq!(json(&body)["editor"], true);
    }

    #[tokio::test]
    async fn bad_links_say_why_and_set_no_cookie() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let (id, used) = make_link(
            &app,
            &perry,
            serde_json::json!({ "role": "regular", "max_uses": 1 }),
        )
        .await;
        let (s, _, _) = send(&app, join_req("first@example.com", &used)).await;
        assert_eq!(s, StatusCode::OK);
        let (off_id, off) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
        let (s, _, _) = send(
            &app,
            admin_req(
                "DELETE",
                &format!("/web/admin/invites/{off_id}"),
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let cases = [
            (used.as_str(), "used up"),
            (off.as_str(), "doesn't work any more"),
            ("0123456789abcdef0123456789abcdef", "doesn't work any more"),
        ];
        for (code, says) in cases {
            let (s, h, body) = send(&app, join_req(NEW, code)).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{code}: {body}");
            assert!(h.get(header::SET_COOKIE).is_none());
            assert!(
                json(&body)["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(says),
                "{body}"
            );
        }
        // Someone removed can't use a good link to come back.
        let (_, good) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
        let (s, _, _) = send(
            &app,
            admin_req(
                "DELETE",
                "/web/admin/users/friend%40example.com",
                Some(&perry),
                Some(ORIGIN),
                None,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, body) = send(&app, join_req(FRIEND, &good)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(body.contains("removed"), "{body}");
        // A bad Google token is refused before the link is looked at.
        let token = id_token(NEW, |c| c["aud"] = "another-app".into());
        let req = Request::post("/web/session")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, ORIGIN)
            .body(Body::from(
                serde_json::json!({ "id_token": token, "invite": good }).to_string(),
            ))
            .unwrap();
        let (s, _, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
        let invites = json(&body)["invites"].clone();
        let by_id = |want: i64| {
            invites
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == want)
                .unwrap()
                .clone()
        };
        assert_eq!(by_id(id)["status"], "used_up");
        assert_eq!(by_id(off_id)["status"], "turned_off");
        assert_eq!(invites[0]["uses"], 0, "refusals didn't use the good link");
    }

    #[tokio::test]
    async fn a_link_from_another_origin_is_refused() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let (_, code) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
        let token = id_token(NEW, |_| {});
        let body = serde_json::json!({ "id_token": token, "invite": code }).to_string();
        for origin in [None, Some(EVIL)] {
            let mut b =
                Request::post("/web/session").header(header::CONTENT_TYPE, "application/json");
            if let Some(o) = origin {
                b = b.header(header::ORIGIN, o);
            }
            let (s, _, _) = send(&app, b.body(Body::from(body.clone())).unwrap()).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{origin:?}");
        }
        let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
        assert_eq!(json(&body)["invites"][0]["uses"], 0);
        let (s, _, _) = send(&app, sign_in_body(&id_token(NEW, |_| {}), Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "still not in");
    }

    #[tokio::test]
    async fn only_super_admins_make_list_and_turn_off_links_and_only_from_our_origin() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let crag = signed_in(&app, CRAG).await;
        let friend = signed_in(&app, FRIEND).await;
        let (id, _) = make_link(&app, &perry, serde_json::json!({ "role": "regular" })).await;
        let off = format!("/web/admin/invites/{id}");
        let make = || invite_body(serde_json::json!({ "role": "regular" }));
        let cases = [
            (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
            (Some(friend.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
            (Some(crag.as_str()), Some(ORIGIN), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), Some(EVIL), StatusCode::FORBIDDEN),
            (Some(perry.as_str()), None, StatusCode::FORBIDDEN),
        ];
        for (cookie, origin, want) in cases {
            let (s, _, body) = send(
                &app,
                admin_req("POST", "/web/admin/invites", cookie, origin, make()),
            )
            .await;
            assert_eq!(s, want, "make {cookie:?} {origin:?}: {body}");
            assert!(json(&body).get("code").is_none(), "no code on refusal");
            let (s, _, body) = send(&app, admin_req("DELETE", &off, cookie, origin, None)).await;
            assert_eq!(s, want, "turn off {cookie:?} {origin:?}: {body}");
        }
        for (cookie, want) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(friend.as_str()), StatusCode::FORBIDDEN),
            (Some(crag.as_str()), StatusCode::FORBIDDEN),
        ] {
            let (s, _, _) = send(&app, get("/web/admin/invites", cookie)).await;
            assert_eq!(s, want, "list {cookie:?}");
        }
        // Nothing changed: one link, still on.
        let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
        let invites = json(&body)["invites"].as_array().unwrap().clone();
        assert_eq!(invites.len(), 1);
        assert_eq!(invites[0]["status"], "active");
        // Unknown ids.
        for path in ["/web/admin/invites/999", "/web/admin/invites/abc"] {
            let (s, _, _) = send(
                &app,
                admin_req("DELETE", path, Some(&perry), Some(ORIGIN), None),
            )
            .await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn making_a_link_refuses_super_admin_and_bad_limits() {
        let app = server();
        let perry = signed_in(&app, PERRY).await;
        let bad = [
            Some(serde_json::json!({ "role": "super_admin" })),
            Some(serde_json::json!({ "role": "owner" })),
            Some(serde_json::json!({ "role": "regular", "expires_in_days": 0 })),
            Some(serde_json::json!({ "role": "regular", "expires_in_days": -1 })),
            Some(serde_json::json!({ "role": "regular", "max_uses": 0 })),
            Some(serde_json::json!({ "role": "regular", "note": "x".repeat(81) })),
            Some(serde_json::json!({})),
            None,
        ];
        for b in bad {
            let (s, _, body) = send(
                &app,
                admin_req(
                    "POST",
                    "/web/admin/invites",
                    Some(&perry),
                    Some(ORIGIN),
                    b.clone(),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{b:?}: {body}");
        }
        let (_, _, body) = send(&app, get("/web/admin/invites", Some(&perry))).await;
        assert_eq!(json(&body)["invites"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn the_join_page_is_public_and_locked_down() {
        let app = server();
        let (s, h, body) = send(&app, get("/join", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("default-src 'self'"), "{csp}");
        assert!(body.contains("/web/join.js"));
        // The CSP forbids inline scripts, handlers and styles.
        for tag in body.split("<script").skip(1) {
            assert!(
                tag.trim_start().starts_with("src="),
                "inline <script>: {tag}"
            );
        }
        assert!(!body.contains(" onclick=") && !body.contains("<style"));
        let (s, h, _) = send(&app, get("/web/join.js", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/javascript")
        );
        // The code is read from the fragment and only sent with the sign-in.
        let js = include_str!("../web/app/join.js");
        assert!(js.contains("location.hash"));
        assert!(js.contains("invite:"));
    }

    #[tokio::test]
    async fn invite_routes_are_404_when_the_web_app_is_off() {
        // Built like `server()`, without the web app.
        let accounts = Accounts::open(
            std::path::Path::new(":memory:"),
            &[PERRY.into()],
            &[PERRY.into()],
        )
        .unwrap();
        let s = Server::new(
            climbid_engine_matcher::identify::Index { references: vec![] },
            &["app-key".into()],
            None,
            150.0,
            1,
            None,
            Some((crate::auth::testing::verifier(), accounts)),
        )
        .unwrap();
        let app = crate::serve::app(Arc::new(s));
        for path in ["/join", "/web/join.js", "/web/admin/invites"] {
            let (s, _, _) = send(&app, get(path, None)).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
        let (s, _, _) = send(
            &app,
            admin_req(
                "POST",
                "/web/admin/invites",
                None,
                Some(ORIGIN),
                invite_body(serde_json::json!({"role": "regular"})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}
