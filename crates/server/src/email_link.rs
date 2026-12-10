//! Sign in with an emailed link, for people without a Google account (or who
//! would rather not use it). No passwords: the link is the proof that the
//! person reads that inbox.
//!
//! - `POST /web/email-link` `{"email", "invite"?}`: emails a sign-in link to an
//!   invited address, or to a new one when `invite` is the code of a link that
//!   still works. Any other address gets a link that confirms it and puts it on
//!   the waiting list (see `waitlist.rs`), at most [`STRANGER_LINKS_PER_DAY`] a
//!   day between them. The answer is the same whatever happens, so the form
//!   can't be used to learn who is invited.
//! - `GET /signin#<token>`: the page the emailed link opens. The token stays in
//!   the URL fragment, out of the server's logs; opening the page uses nothing,
//!   so a mail scanner that fetches the link doesn't spend it.
//! - `POST /web/session/email` `{"token"}`: the page trades the token for a
//!   session cookie, as Google sign-in does at `POST /web/session`.
//!
//! A token is 32 random bytes, kept only as its SHA-256, works once, and lasts
//! [`LINK_TTL_S`]. An address gets at most [`LINKS_PER_WINDOW`] links per
//! [`WINDOW_S`]. Invite-only rules hold: a removed person gets no link, and a
//! new address joins only through an invite link, which is used up only when
//! the emailed link is; without one it only reaches the waiting list.

use crate::auth::{Accounts, GoogleClaims, REMOVED, normalize_email, sha_hex};
use crate::clock::now_unix;
use crate::invites::{JoinError, Joining};
use crate::serve::{ApiError, Server};
use crate::web::{asset, page, web};
use anyhow::{Context, Result};
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

const SIGNIN_HTML: &str = include_str!("../web/app/signin.html");
const SIGNIN_JS: &str = include_str!("../web/app/signin.js");

/// How long an emailed link works.
pub const LINK_TTL_S: i64 = 15 * 60;
/// Links one address may be sent per window, so the form can't flood an inbox.
pub const LINKS_PER_WINDOW: i64 = 3;
pub const WINDOW_S: i64 = 15 * 60;
/// Links a day to addresses that aren't invited (they lead to the waiting list),
/// so strangers can't use up the sender's daily allowance.
pub const STRANGER_LINKS_PER_DAY: i64 = 40;
/// Of those, links a day asked for from one client network (an IPv4 address or
/// an IPv6 /64), after a burst of [`STRANGER_LINKS_BURST`].
pub const STRANGER_LINKS_PER_NETWORK_PER_DAY: u32 = 5;
pub const STRANGER_LINKS_BURST: u32 = 3;
const DAY_S: i64 = 24 * 3600;

/// What an emailed link will do, which decides what the email says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// An invited person signs in.
    SignIn,
    /// A new address joins through an invite link.
    Join,
    /// An address that isn't invited confirms itself for the waiting list.
    Waitlist,
}

pub(crate) fn create_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS email_links (
            token_sha256 TEXT PRIMARY KEY,
            email TEXT NOT NULL,
            invite_sha256 TEXT,
            created_unix INTEGER NOT NULL,
            expires_unix INTEGER NOT NULL,
            used_unix INTEGER
        );
        CREATE INDEX IF NOT EXISTS email_links_email ON email_links(email, created_unix);",
    )
}

/// Sends email. [`Resend`] in production; tests keep what would have gone out.
pub trait Mailer: Send + Sync {
    fn send<'a>(
        &'a self,
        email: &'a Email,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// Sends through Resend's HTTP API (<https://resend.com/docs/api-reference/emails/send-email>).
pub struct Resend {
    api_key: String,
    from: String,
    client: reqwest::Client,
}

impl Resend {
    /// `from`: e.g. `ClimbID <signin@climbid.app>`, on a domain verified at Resend.
    pub fn new(api_key: String, from: String) -> Result<Self> {
        anyhow::ensure!(!api_key.trim().is_empty(), "the mail API key is empty");
        anyhow::ensure!(from.contains('@'), "--mail-from needs an address");
        Ok(Self {
            api_key: api_key.trim().to_string(),
            from,
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()?,
        })
    }

    /// Reads the key from a file (first non-comment line), so it isn't in `ps`.
    pub fn from_key_file(path: &Path, from: String) -> Result<Self> {
        let keys = crate::serve::read_keys_file(path)?;
        let key = keys
            .into_iter()
            .next()
            .with_context(|| format!("no key in {}", path.display()))?;
        Self::new(key, from)
    }
}

impl Mailer for Resend {
    fn send<'a>(
        &'a self,
        email: &'a Email,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let r = self
                .client
                .post("https://api.resend.com/emails")
                .bearer_auth(&self.api_key)
                .json(&serde_json::json!({
                    "from": self.from,
                    "to": [email.to],
                    "subject": email.subject,
                    "text": email.text,
                    "html": email.html,
                }))
                .send()
                .await
                .context("sending to Resend")?;
            let status = r.status();
            if !status.is_success() {
                let body = r.text().await.unwrap_or_default();
                anyhow::bail!(
                    "Resend answered {status}: {}",
                    body.chars().take(300).collect::<String>()
                );
            }
            Ok(())
        })
    }
}

/// Keeps what would have been sent. For tests.
#[derive(Default)]
pub struct Outbox(pub Mutex<Vec<Email>>);

impl Mailer for Outbox {
    fn send<'a>(
        &'a self,
        email: &'a Email,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        self.0.lock().unwrap().push(email.clone());
        Box::pin(async { Ok(()) })
    }
}

impl<T: Mailer> Mailer for Arc<T> {
    fn send<'a>(
        &'a self,
        email: &'a Email,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        (**self).send(email)
    }
}

/// Why an emailed link didn't sign anyone in.
#[derive(Debug, PartialEq, Eq)]
pub enum RedeemError {
    /// No such link, or it was already used.
    Unknown,
    Expired,
    /// The person was removed, or the invite stopped working, after the link went out.
    NotAllowed(String),
    /// Not invited: now on the waiting list, with a waiting-list token.
    Waitlisted {
        email: String,
        token: String,
    },
    Internal(String),
}

impl From<rusqlite::Error> for RedeemError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

impl Accounts {
    /// A new sign-in token for `email` and what it's for, or None when it
    /// mustn't get one: removed, or sent too many lately. An address that isn't
    /// invited (and has no working invite code) gets one for the waiting list,
    /// when `allow_stranger` says yes too. It is asked only when such a link
    /// would otherwise go out, so it can spend a per-address allowance.
    pub fn email_link(
        &self,
        email: &str,
        invite: Option<&str>,
        allow_stranger: impl FnOnce() -> bool,
    ) -> Result<Option<(String, LinkKind)>> {
        self.email_link_checked(email, invite, now_unix(), allow_stranger)
    }

    #[cfg(test)]
    pub(crate) fn email_link_at(
        &self,
        email: &str,
        invite: Option<&str>,
        now: i64,
    ) -> Result<Option<(String, LinkKind)>> {
        self.email_link_checked(email, invite, now, || true)
    }

    fn email_link_checked(
        &self,
        email: &str,
        invite: Option<&str>,
        now: i64,
        allow_stranger: impl FnOnce() -> bool,
    ) -> Result<Option<(String, LinkKind)>> {
        let Some(email) = normalize_email(email) else {
            return Ok(None);
        };
        let role: Option<String> = self
            .conn()
            .query_row(
                "SELECT role FROM users WHERE email = ?1",
                params![email],
                |r| r.get(0),
            )
            .optional()?;
        // An invited person signs in as themselves; only a new address needs the invite.
        let (invite_sha, kind) = match role.as_deref() {
            Some(REMOVED) => return Ok(None),
            Some(_) => (None, LinkKind::SignIn),
            None => match invite
                .map(|c| self.active_invite_hash(c, now))
                .transpose()?
                .flatten()
            {
                Some(h) => (Some(h), LinkKind::Join),
                None => (None, LinkKind::Waitlist),
            },
        };
        let token = crate::auth::random_hex::<32>()?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM email_links WHERE created_unix < ?1",
            params![now - DAY_S],
        )?;
        let recent: i64 = tx.query_row(
            "SELECT COUNT(*) FROM email_links WHERE email = ?1 AND created_unix > ?2",
            params![email, now - WINDOW_S],
            |r| r.get(0),
        )?;
        if recent >= LINKS_PER_WINDOW {
            return Ok(None);
        }
        if kind == LinkKind::Waitlist {
            let strangers: i64 = tx.query_row(
                "SELECT COUNT(*) FROM email_links l WHERE l.invite_sha256 IS NULL AND l.created_unix > ?1 \
                 AND NOT EXISTS (SELECT 1 FROM users u WHERE u.email = l.email)",
                params![now - DAY_S],
                |r| r.get(0),
            )?;
            if strangers >= STRANGER_LINKS_PER_DAY {
                eprintln!("email sign-in: daily limit for addresses not invited reached");
                return Ok(None);
            }
            if !allow_stranger() {
                eprintln!(
                    "email sign-in: too many links to addresses not invited from one network"
                );
                return Ok(None);
            }
        }
        tx.execute(
            "INSERT INTO email_links (token_sha256, email, invite_sha256, created_unix, expires_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sha_hex(&token), email, invite_sha, now, now + LINK_TTL_S],
        )?;
        tx.commit()?;
        Ok(Some((token, kind)))
    }

    /// Spends an emailed link: joins through its invite if it came with one, then
    /// opens a session. Returns the session token and email, as Google sign-in does.
    pub fn redeem_email_link(&self, token: &str) -> Result<(String, String), RedeemError> {
        self.redeem_email_link_at(token, now_unix())
    }

    pub(crate) fn redeem_email_link_at(
        &self,
        token: &str,
        now: i64,
    ) -> Result<(String, String), RedeemError> {
        let token = token.trim().to_ascii_lowercase();
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RedeemError::Unknown);
        }
        let (email, invite_sha, expires) = {
            let mut conn = self.conn();
            // Immediate: the same link opened twice at once signs in only once.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, Option<String>, i64)> = tx
                .query_row(
                    "SELECT email, invite_sha256, expires_unix FROM email_links \
                     WHERE token_sha256 = ?1 AND used_unix IS NULL",
                    params![sha_hex(&token)],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let row = row.ok_or(RedeemError::Unknown)?;
            tx.execute(
                "UPDATE email_links SET used_unix = ?2 WHERE token_sha256 = ?1",
                params![sha_hex(&token), now],
            )?;
            tx.commit()?;
            row
        };
        if now >= expires {
            return Err(RedeemError::Expired);
        }
        if let Some(h) = invite_sha {
            match self.join_hashed_at(&email, &h, now) {
                Ok(Joining::Added(role)) => {
                    eprintln!("email sign-in: joined through an invite link as {role}");
                }
                Ok(Joining::AlreadyIn) => {}
                Err(JoinError::Removed) => {
                    return Err(RedeemError::NotAllowed(
                        "this account was removed from ClimbID; ask a super admin to invite it again".into(),
                    ));
                }
                Err(JoinError::Internal(m)) => return Err(RedeemError::Internal(m)),
                Err(_) => {
                    return Err(RedeemError::NotAllowed(
                        "the invite link this came from doesn't work any more; ask for a new one"
                            .into(),
                    ));
                }
            }
        }
        let waiting_email = email.clone();
        let claims = GoogleClaims {
            // Sessions name where a sign-in came from; this isn't a Google account.
            sub: format!("email:{email}"),
            email: Some(email),
            email_verified: Some(true),
            name: None,
        };
        match self.sign_in(&claims) {
            Ok(r) => Ok(r),
            Err(crate::auth::SignInError::Internal(m)) => Err(RedeemError::Internal(m)),
            Err(_) => {
                match self.add_to_waitlist_at(
                    &waiting_email,
                    None,
                    crate::waitlist::Via::Email,
                    now,
                ) {
                    Ok(Some(token)) => Err(RedeemError::Waitlisted {
                        email: waiting_email,
                        token,
                    }),
                    Ok(None) => Err(RedeemError::NotAllowed(
                        "this email isn't invited to ClimbID any more".into(),
                    )),
                    Err(e) => Err(RedeemError::Internal(e.to_string())),
                }
            }
        }
    }
}

/// The email itself: plain text and a small HTML version, both with the link.
pub fn sign_in_email(to: &str, link: &str) -> Email {
    link_email(to, link, LinkKind::SignIn)
}

/// The email for a link of `kind`.
pub fn link_email(to: &str, link: &str, kind: LinkKind) -> Email {
    let (lead, button, subject) = match kind {
        LinkKind::SignIn | LinkKind::Join => (
            "Tap the button to sign in to ClimbID.",
            "Sign in to ClimbID",
            "Your ClimbID sign-in link",
        ),
        LinkKind::Waitlist => (
            "ClimbID is invite-only for now. Tap the button to confirm this email and join the waiting list. We'll let you know when you're in.",
            "Join the waiting list",
            "Confirm your email for ClimbID",
        ),
    };
    let text = format!(
        "{lead}\n\n{link}\n\n\
         It works once, for the next 15 minutes. If you didn't ask for this, \
         you can ignore this email.\n"
    );
    let html = format!(
        r#"<!doctype html><html><body style="margin:0;background:#f3ece2;font-family:system-ui,-apple-system,'Segoe UI',sans-serif;color:#1c1915">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:28px 16px">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:440px;background:#fffdf9;border:1px solid #ddd4c8;border-radius:16px;overflow:hidden">
<tr><td style="background:#24382e;color:#f3ece2;padding:20px 22px;font-size:20px;font-weight:700">ClimbID</td></tr>
<tr><td style="padding:22px">
<p style="margin:0 0 18px;font-size:16px">{lead}</p>
<p style="margin:0 0 18px"><a href="{link}" style="display:inline-block;background:#c24e2f;color:#ffffff;text-decoration:none;font-weight:600;padding:12px 20px;border-radius:10px">{button}</a></p>
<p style="margin:0;color:#5c564e;font-size:14px">It works once, for the next 15 minutes. If you didn't ask for this, you can ignore this email.</p>
</td></tr></table></td></tr></table></body></html>"#
    );
    Email {
        to: to.to_string(),
        subject: subject.into(),
        text,
        html,
    }
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/signin", get(|s| page(s, SIGNIN_HTML)))
        .route(
            "/web/signin.js",
            get(|s| asset(s, "text/javascript", SIGNIN_JS)),
        )
        .route("/web/email-link", post(request_link))
        .route("/web/session/email", post(redeem))
}

#[derive(Deserialize)]
struct LinkIn {
    email: String,
    #[serde(default)]
    invite: Option<String>,
}

async fn request_link(
    State(st): State<Arc<Server>>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    body: Result<Json<LinkIn>, JsonRejection>,
) -> Result<Response, ApiError> {
    let (Some(w), Some(mailer)) = (web(&st), st.mailer.clone()) else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    if !w.origin_ok(&headers) {
        return Err(ApiError::not_allowed());
    }
    let ip = crate::limit::client_ip(&headers, peer.map(|p| p.0.0));
    let now = std::time::Instant::now();
    st.take_sign_in(ip, now)?;
    let Json(req) = body.map_err(|_| ApiError::bad_request("send {\"email\": \"...\"}"))?;
    let email = normalize_email(&req.email)
        .ok_or_else(|| ApiError::bad_request("that doesn't look like an email address"))?;
    let accounts = &st
        .sign_in
        .as_ref()
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))?
        .1;
    let token = accounts
        .email_link(&email, req.invite.as_deref(), || {
            st.take_stranger_link(ip, now)
        })
        .map_err(ApiError::internal)?;
    if let Some((token, kind)) = token {
        let link = format!("{}/signin#{token}", w.origins[0]);
        // Sent after answering, so how long it takes doesn't say whether it was sent.
        st.background.spawn(async move {
            let m = link_email(&email, &link, kind);
            match mailer.send(&m).await {
                Ok(()) => eprintln!("email sign-in: link sent"),
                Err(e) => eprintln!("email sign-in: sending failed: {e:#}"),
            }
        });
    } else {
        eprintln!("email sign-in: no link (removed, or too many)");
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "sent": true })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct RedeemIn {
    token: String,
}

async fn redeem(
    State(st): State<Arc<Server>>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    body: Result<Json<RedeemIn>, JsonRejection>,
) -> Result<Response, ApiError> {
    let (Some(w), Some(_)) = (web(&st), st.mailer.as_ref()) else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    if !w.origin_ok(&headers) {
        return Err(ApiError::not_allowed());
    }
    st.take_sign_in(
        crate::limit::client_ip(&headers, peer.map(|p| p.0.0)),
        std::time::Instant::now(),
    )?;
    let Json(req) = body.map_err(|_| ApiError::bad_request("send {\"token\": \"...\"}"))?;
    let accounts = &st
        .sign_in
        .as_ref()
        .ok_or_else(|| ApiError::bad_request("sign-in is not set up on this server"))?
        .1;
    let token = match accounts.redeem_email_link(&req.token) {
        Ok((token, _)) => token,
        Err(RedeemError::Unknown) => {
            return Err(ApiError::forbidden(
                "this sign-in link has already been used or doesn't work; ask for a new one",
            ));
        }
        Err(RedeemError::Expired) => {
            return Err(ApiError::forbidden(
                "this sign-in link has expired; ask for a new one",
            ));
        }
        Err(RedeemError::NotAllowed(m)) => return Err(ApiError::forbidden(m)),
        Err(RedeemError::Waitlisted { email, token }) => {
            eprintln!("web session: emailed link from an address not invited; on the waiting list");
            return Ok(crate::waitlist::waitlisted(&email, &token));
        }
        Err(RedeemError::Internal(m)) => return Err(ApiError::internal(m)),
    };
    eprintln!("web session: signed in with an emailed link");
    crate::web::session_response(&st, w, accounts, &token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::verifier;
    use crate::auth::{Role, testing::CLIENT_ID};
    use crate::invites::NewInvite;
    use crate::testing::http::{FRIEND, ORIGIN, PERRY, get, json, send, session_cookie};
    use crate::web::WebConfig;
    use axum::body::Body;
    use axum::http::{Request, header};
    use climbid_engine_matcher::identify::Index;

    const NEW: &str = "new@example.com";
    const T0: i64 = 1_800_000_000;

    fn accounts() -> Accounts {
        Accounts::open(
            Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap()
    }

    fn invite(a: &Accounts) -> String {
        let new = NewInvite {
            role: Role::Regular,
            note: None,
            expires_in_days: None,
            max_uses: Some(1),
        };
        a.create_invite(&a.person(PERRY), &new).unwrap().1
    }

    fn role(a: &Accounts, email: &str) -> Option<String> {
        a.conn()
            .query_row(
                "SELECT role FROM users WHERE email = ?1",
                params![email],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    // ---- Accounts ----

    #[test]
    fn an_invited_address_gets_a_link_that_signs_in_once() {
        let a = accounts();
        let t = a
            .email_link_at(" Friend@Example.com ", None, T0)
            .unwrap()
            .expect("invited");
        assert_eq!(t.1, LinkKind::SignIn);
        let t = t.0;
        assert_eq!(t.len(), 64);
        let stored: String = a
            .conn()
            .query_row("SELECT token_sha256 FROM email_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, sha_hex(&t), "only the hash is kept");
        let (session, email) = a.redeem_email_link_at(&t, T0 + 60).unwrap();
        assert_eq!(email, FRIEND);
        let who = a.who(&session).unwrap();
        assert_eq!((who.email.as_str(), who.role), (FRIEND, Role::Regular));
        assert_eq!(who.sub, format!("email:{FRIEND}"));
        assert_eq!(
            a.redeem_email_link_at(&t, T0 + 61),
            Err(RedeemError::Unknown),
            "works once"
        );
    }

    #[test]
    fn links_expire_after_fifteen_minutes() {
        let a = accounts();
        let t = a.email_link_at(FRIEND, None, T0).unwrap().unwrap().0;
        assert_eq!(
            a.redeem_email_link_at(&t, T0 + LINK_TTL_S),
            Err(RedeemError::Expired)
        );
        assert_eq!(
            a.redeem_email_link_at(&t, T0 + 1),
            Err(RedeemError::Unknown),
            "spent by the try"
        );
    }

    #[test]
    fn removed_people_get_no_link_and_strangers_get_a_waitlist_link() {
        let a = accounts();
        let (t, kind) = a.email_link_at(NEW, None, T0).unwrap().expect("stranger");
        assert_eq!(kind, LinkKind::Waitlist);
        assert_eq!(
            a.email_link_at(NEW, Some("not-a-code"), T0 + 1)
                .unwrap()
                .unwrap()
                .1,
            LinkKind::Waitlist
        );
        assert_eq!(a.email_link_at("nope", None, T0).unwrap(), None);
        // Opening it confirms the address and puts it on the waiting list.
        match a.redeem_email_link_at(&t, T0 + 2) {
            Err(RedeemError::Waitlisted { email, token }) => {
                assert_eq!(email, NEW);
                assert_eq!(
                    a.waitlist_token_email(&token, T0 + 3).unwrap().as_deref(),
                    Some(NEW)
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(a.waitlist().unwrap()[0].via, "email");
        assert_eq!(role(&a, NEW), None, "still not in");
        a.remove_user(a.by(PERRY), FRIEND).unwrap();
        assert_eq!(a.email_link_at(FRIEND, None, T0).unwrap(), None);
        // Even with a working invite: removed people can't come back through one.
        let code = invite(&a);
        assert_eq!(a.email_link_at(FRIEND, Some(&code), T0).unwrap(), None);
    }

    #[test]
    fn strangers_get_at_most_forty_links_a_day_between_them() {
        let a = accounts();
        for i in 0..STRANGER_LINKS_PER_DAY {
            assert!(
                a.email_link_at(&format!("s{i}@example.com"), None, T0)
                    .unwrap()
                    .is_some()
            );
        }
        assert_eq!(a.email_link_at("late@example.com", None, T0).unwrap(), None);
        assert!(
            a.email_link_at(FRIEND, None, T0).unwrap().is_some(),
            "invited people aren't held up"
        );
        assert!(
            a.email_link_at("late@example.com", None, T0 + DAY_S + 1)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_new_address_joins_through_an_invite_only_when_the_link_is_used() {
        let a = accounts();
        let code = invite(&a);
        let (t, kind) = a
            .email_link_at(NEW, Some(&code.to_uppercase()), T0)
            .unwrap()
            .expect("invite works");
        assert_eq!(kind, LinkKind::Join);
        assert_eq!(
            role(&a, NEW),
            None,
            "not in until the emailed link is opened"
        );
        let uses: i64 = a
            .conn()
            .query_row("SELECT uses FROM invites", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uses, 0, "asking for a link doesn't use up the invite");
        let (session, _) = a.redeem_email_link_at(&t, T0 + 30).unwrap();
        assert_eq!(a.who(&session).unwrap().role, Role::Regular);
        assert_eq!(role(&a, NEW).as_deref(), Some("regular"));
        let uses: i64 = a
            .conn()
            .query_row("SELECT uses FROM invites", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uses, 1);
    }

    #[test]
    fn an_invite_used_up_meanwhile_stops_the_link() {
        let a = accounts();
        let code = invite(&a); // one use
        let t1 = a.email_link_at(NEW, Some(&code), T0).unwrap().unwrap().0;
        let t2 = a
            .email_link_at("other@example.com", Some(&code), T0)
            .unwrap()
            .unwrap();
        a.redeem_email_link_at(&t2.0, T0 + 5).unwrap();
        assert!(matches!(
            a.redeem_email_link_at(&t1, T0 + 6),
            Err(RedeemError::NotAllowed(_))
        ));
        assert_eq!(role(&a, NEW), None);
    }

    #[test]
    fn someone_removed_after_the_link_went_out_stays_out() {
        let a = accounts();
        let t = a.email_link_at(FRIEND, None, T0).unwrap().unwrap().0;
        a.remove_user(a.by(PERRY), FRIEND).unwrap();
        assert!(matches!(
            a.redeem_email_link_at(&t, T0 + 5),
            Err(RedeemError::NotAllowed(_))
        ));
    }

    #[test]
    fn an_address_gets_three_links_per_fifteen_minutes() {
        let a = accounts();
        for i in 0..LINKS_PER_WINDOW {
            assert!(a.email_link_at(FRIEND, None, T0 + i).unwrap().is_some());
        }
        assert_eq!(a.email_link_at(FRIEND, None, T0 + 10).unwrap(), None);
        assert!(
            a.email_link_at(PERRY, None, T0 + 10).unwrap().is_some(),
            "per address"
        );
        assert!(
            a.email_link_at(FRIEND, None, T0 + WINDOW_S + 3)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn malformed_tokens_are_refused_before_the_database() {
        let a = accounts();
        for t in ["", "abc", &"g".repeat(64), &"a".repeat(65)] {
            assert_eq!(a.redeem_email_link_at(t, T0), Err(RedeemError::Unknown));
        }
    }

    #[test]
    fn the_email_carries_the_link_in_both_parts() {
        let m = sign_in_email(FRIEND, "https://climbid.app/signin#abc");
        assert_eq!(m.subject, "Your ClimbID sign-in link");
        assert_eq!(m.to, FRIEND);
        assert!(m.text.contains("https://climbid.app/signin#abc"));
        assert!(m.html.contains(r#"href="https://climbid.app/signin#abc""#));
        assert!(m.text.contains("15 minutes"));
    }

    // ---- Routes ----

    fn app(mail: bool) -> (Router, Arc<Outbox>) {
        let (app, outbox, _) = app_and_server(mail);
        (app, outbox)
    }

    /// As [`app`], plus the server, to wait for its background jobs.
    fn app_and_server(mail: bool) -> (Router, Arc<Outbox>, Arc<Server>) {
        let outbox = Arc::new(Outbox::default());
        let s = Server::new(
            Index { references: vec![] },
            &["k".into()],
            None,
            150.0,
            1,
            None,
            Some((verifier(), accounts())),
        )
        .unwrap()
        .with_web(WebConfig::new(vec![ORIGIN.into()], CLIENT_ID.into()))
        .unwrap();
        let s = if mail {
            s.with_mailer(outbox.clone()).unwrap()
        } else {
            s
        };
        let s = Arc::new(s);
        (crate::serve::app(s.clone()), outbox, s)
    }

    fn post(path: &str, origin: Option<&str>, body: serde_json::Value) -> Request<Body> {
        let mut b = Request::post(path).header(header::CONTENT_TYPE, "application/json");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body.to_string())).unwrap()
    }

    async fn sent(outbox: &Outbox, n: usize) -> Vec<Email> {
        let what = format!("{n} email(s)");
        crate::testing::wait_until(&what, || outbox.0.lock().unwrap().len() >= n).await;
        outbox.0.lock().unwrap().clone()
    }

    fn token_in(m: &Email) -> String {
        let at = m.text.find("/signin#").unwrap() + "/signin#".len();
        m.text[at..at + 64].to_string()
    }

    #[tokio::test]
    async fn emailed_link_signs_in_from_the_page() {
        let (app, outbox) = app(true);
        let (s, _, body) = send(&app, get("/web/config", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(json(&body)["email_sign_in"], true);
        let (s, _, body) = send(
            &app,
            post(
                "/web/email-link",
                Some(ORIGIN),
                serde_json::json!({ "email": FRIEND }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{body}");
        let mail = sent(&outbox, 1).await;
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].to, FRIEND);
        assert!(mail[0].text.contains(&format!("{ORIGIN}/signin#")));
        let (s, _, page) = send(&app, get("/signin", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(page.contains("/web/signin.js"));
        let token = token_in(&mail[0]);
        let (s, h, body) = send(
            &app,
            post(
                "/web/session/email",
                Some(ORIGIN),
                serde_json::json!({ "token": token }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["email"], FRIEND);
        let set = h[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Secure")
        );
        let (s, _, me) = send(&app, get("/web/me", Some(&session_cookie(&h)))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(json(&me)["email"], FRIEND);
        let (s, _, body) = send(
            &app,
            post(
                "/web/session/email",
                Some(ORIGIN),
                serde_json::json!({ "token": token }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(body.contains("already been used"), "{body}");
    }

    #[tokio::test]
    async fn strangers_get_the_same_answer_and_a_waitlist_email() {
        let (app, outbox) = app(true);
        let (s, _, body) = send(
            &app,
            post(
                "/web/email-link",
                Some(ORIGIN),
                serde_json::json!({ "email": NEW }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED);
        assert_eq!(json(&body), serde_json::json!({ "sent": true }));
        let mail = sent(&outbox, 1).await;
        assert_eq!(mail[0].subject, "Confirm your email for ClimbID");
        assert!(mail[0].text.contains("waiting list"));
        let (s, h, body) = send(
            &app,
            post(
                "/web/session/email",
                Some(ORIGIN),
                serde_json::json!({ "token": token_in(&mail[0]) }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(h.get(header::SET_COOKIE).is_none(), "no session");
        let v = json(&body);
        assert_eq!(v["waitlisted"], true);
        assert_eq!(v["email"], NEW);
        assert_eq!(v["waitlist_token"].as_str().unwrap().len(), 64);
    }

    fn post_from(ip: &str, email: &str) -> Request<Body> {
        let mut req = post(
            "/web/email-link",
            Some(ORIGIN),
            serde_json::json!({ "email": email }),
        );
        req.headers_mut()
            .insert("x-forwarded-for", ip.parse().unwrap());
        let proxy: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(proxy));
        req
    }

    #[tokio::test]
    async fn one_network_gets_a_few_stranger_links_and_invited_people_still_get_theirs() {
        let (app, outbox, server) = app_and_server(true);
        let burst = STRANGER_LINKS_BURST as usize;
        for i in 0..burst {
            let (s, _, _) = send(
                &app,
                post_from("2001:db8:5:5::1", &format!("s{i}@example.com")),
            )
            .await;
            assert_eq!(s, StatusCode::ACCEPTED);
        }
        assert_eq!(sent(&outbox, burst).await.len(), burst);
        // Another address in the same /64: same answer, but no email.
        let (s, _, body) = send(&app, post_from("2001:db8:5:5::99", "late@example.com")).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        assert_eq!(
            json(&body),
            serde_json::json!({ "sent": true }),
            "nothing said"
        );
        // An invited person on that network still gets a sign-in link.
        let (s, _, _) = send(&app, post_from("2001:db8:5:5::1", FRIEND)).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        // And a stranger on another network gets theirs.
        let (s, _, _) = send(&app, post_from("198.51.100.20", "other@example.com")).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        sent(&outbox, burst + 2).await;
        crate::testing::settled(&server).await; // any stray send lands
        let to: Vec<String> = sent(&outbox, 0).await.into_iter().map(|m| m.to).collect();
        assert_eq!(to.len(), burst + 2, "{to:?}");
        assert!(!to.iter().any(|t| t == "late@example.com"));
        assert!(to.iter().any(|t| t == FRIEND));
        assert!(to.iter().any(|t| t == "other@example.com"));
    }

    #[test]
    fn forgetting_an_account_voids_its_unused_links_and_ends_its_sessions() {
        let a = accounts();
        let (link, _) = a.email_link_at(FRIEND, None, T0).unwrap().unwrap();
        let (session, _) = a
            .redeem_email_link_at(
                &a.email_link_at(FRIEND, None, T0).unwrap().unwrap().0,
                T0 + 1,
            )
            .unwrap();
        let (perry_link, _) = a.email_link_at(PERRY, None, T0).unwrap().unwrap();
        assert!(a.who_at_for_tests(&session, T0 + 2));
        assert_eq!(a.forget(a.uid(FRIEND)).unwrap(), 1);
        assert!(!a.who_at_for_tests(&session, T0 + 3));
        assert_eq!(
            a.redeem_email_link_at(&link, T0 + 4),
            Err(RedeemError::Unknown)
        );
        // Someone else's link still works.
        assert!(a.redeem_email_link_at(&perry_link, T0 + 5).is_ok());
    }

    #[test]
    fn the_per_network_check_is_asked_only_for_a_stranger_link_that_would_go_out() {
        let a = accounts();
        let asked = std::cell::Cell::new(0);
        let no = || {
            asked.set(asked.get() + 1);
            false
        };
        // Invited: never asked, always a link.
        assert!(a.email_link(FRIEND, None, no).unwrap().is_some());
        assert_eq!(asked.get(), 0);
        // A stranger: asked, and refused.
        assert_eq!(a.email_link(NEW, None, no).unwrap(), None);
        assert_eq!(asked.get(), 1);
        // Too many to this address already: refused before asking, so no
        // per-network allowance is spent on it.
        for _ in 0..LINKS_PER_WINDOW {
            assert!(a.email_link(NEW, None, || true).unwrap().is_some());
        }
        assert_eq!(a.email_link(NEW, None, no).unwrap(), None);
        assert_eq!(asked.get(), 1);
    }

    #[tokio::test]
    async fn writes_need_our_origin_and_a_real_address() {
        let (app, outbox, server) = app_and_server(true);
        for origin in [None, Some("https://evil.example")] {
            let (s, _, _) = send(
                &app,
                post(
                    "/web/email-link",
                    origin,
                    serde_json::json!({ "email": FRIEND }),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN);
            let (s, _, _) = send(
                &app,
                post(
                    "/web/session/email",
                    origin,
                    serde_json::json!({ "token": "a".repeat(64) }),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN);
        }
        let (s, _, _) = send(
            &app,
            post(
                "/web/email-link",
                Some(ORIGIN),
                serde_json::json!({ "email": "not an email" }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = send(
            &app,
            post(
                "/web/email-link",
                Some(ORIGIN),
                serde_json::json!({ "nope": 1 }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        crate::testing::settled(&server).await;
        assert!(outbox.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn invite_page_lets_a_new_address_join_by_email() {
        let (app, outbox) = app(true);
        // Make an invite link the way the people page does.
        let (s, h, body) = send(&app, crate::testing::http::sign_in_req(PERRY, Some(ORIGIN))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let perry = session_cookie(&h);
        let mut req = post(
            "/web/admin/invites",
            Some(ORIGIN),
            serde_json::json!({ "role": "regular", "max_uses": 5 }),
        );
        req.headers_mut()
            .insert(header::COOKIE, perry.parse().unwrap());
        let (s, _, body) = send(&app, req).await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let code = json(&body)["code"].as_str().unwrap().to_string();
        let (s, _, _) = send(
            &app,
            post(
                "/web/email-link",
                Some(ORIGIN),
                serde_json::json!({ "email": NEW, "invite": code }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED);
        let mail = sent(&outbox, 1).await;
        assert_eq!(
            mail.len(),
            1,
            "a new address with a working invite gets a link"
        );
        let (s, _, body) = send(
            &app,
            post(
                "/web/session/email",
                Some(ORIGIN),
                serde_json::json!({ "token": token_in(&mail[0]) }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["email"], NEW);
        assert_eq!(json(&body)["role"], "regular");
    }

    #[tokio::test]
    async fn without_a_mailer_there_is_no_email_sign_in() {
        let (app, _) = app(false);
        let (_, _, body) = send(&app, get("/web/config", None)).await;
        assert_eq!(json(&body)["email_sign_in"], false);
        let (s, _, _) = send(
            &app,
            post(
                "/web/email-link",
                Some(ORIGIN),
                serde_json::json!({ "email": FRIEND }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = send(
            &app,
            post(
                "/web/session/email",
                Some(ORIGIN),
                serde_json::json!({ "token": "a".repeat(64) }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[test]
    fn the_mailer_needs_the_web_pages() {
        let s = Server::new(
            Index { references: vec![] },
            &["k".into()],
            None,
            150.0,
            1,
            None,
            Some((verifier(), accounts())),
        )
        .unwrap();
        assert!(s.with_mailer(Arc::new(Outbox::default())).is_err());
    }
}
