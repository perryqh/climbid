//! Sign in with an emailed link, for people without a Google account (or who
//! would rather not use it). No passwords: the link is the proof that the
//! person reads that inbox.
//!
//! - `POST /web/email-link` `{"email", "invite"?}`: emails a sign-in link to an
//!   invited address, or to a new one when `invite` is the code of a link that
//!   still works. Any other address gets a link that confirms it and puts it on
//!   the waiting list (see `waitlist.rs`), at most [`STRANGER_LINKS_PER_DAY`](climbid_engine_store::email_links::STRANGER_LINKS_PER_DAY) a
//!   day between them. The answer is the same whatever happens, so the form
//!   can't be used to learn who is invited.
//! - `GET /signin#<token>`: the page the emailed link opens. The token stays in
//!   the URL fragment, out of the server's logs; opening the page uses nothing,
//!   so a mail scanner that fetches the link doesn't spend it.
//! - `POST /web/session/email` `{"token"}`: the page trades the token for a
//!   session cookie, as Google sign-in does at `POST /web/session`.
//!
//! A token is 32 random bytes, kept only as its SHA-256, works once, and lasts
//! [`LINK_TTL_S`](climbid_engine_store::email_links::LINK_TTL_S). An address gets at most [`LINKS_PER_WINDOW`](climbid_engine_store::email_links::LINKS_PER_WINDOW) links per
//! [`WINDOW_S`](climbid_engine_store::email_links::WINDOW_S). Invite-only rules hold: a removed person gets no link, and a
//! new address joins only through an invite link, which is used up only when
//! the emailed link is; without one it only reaches the waiting list.

use crate::serve::{ApiError, Server};
use crate::web::{asset, page, web};
use anyhow::{Context, Result};
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_store::accounts::normalize_email;
use climbid_engine_store::email_links::{LinkKind, RedeemError};
use serde::Deserialize;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

const SIGNIN_HTML: &str = include_str!("../web/app/signin.html");
const SIGNIN_JS: &str = include_str!("../web/app/signin.js");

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
    use crate::testing::http::{FRIEND, PERRY};
    use climbid_engine_matcher::identify::Index;
    use climbid_engine_store::accounts::Accounts;

    fn accounts() -> Accounts {
        Accounts::open(
            Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into()],
            &[PERRY.into()],
        )
        .unwrap()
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
