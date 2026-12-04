//! Sign in with Google: verify a Google ID token, and keep the sessions it opens.
//!
//! The app gets an ID token from Google (audience: our web OAuth client ID) and
//! trades it at `POST /v1/session` for a session token of ours. Only emails on the
//! allowlist may sign in. Session tokens are random; only their SHA-256 is stored.
//! A session ends when it goes unused for [`SESSION_MAX_IDLE`], when its email
//! leaves the allowlist, or when it is revoked (`climbid-engine sessions revoke`).

use anyhow::{Context, Result};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

pub const GOOGLE_JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const ISSUERS: [&str; 2] = ["accounts.google.com", "https://accounts.google.com"];
/// Google rotates its signing keys every few days; refetch at least this often.
const JWKS_MAX_AGE: Duration = Duration::from_secs(3600);
/// A token with a key id we don't have makes us refetch, but at most this often:
/// otherwise anyone could make the server call Google on every request.
const JWKS_MIN_REFETCH: Duration = Duration::from_secs(60);
/// A session unused for this long ends; the app then signs in again.
pub const SESSION_MAX_IDLE: Duration = Duration::from_secs(90 * 24 * 3600);
/// A session's last use is written at most this often, not on every request.
const TOUCH_EVERY_S: i64 = 3600;

#[derive(Debug, Clone, Deserialize)]
pub struct GoogleClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SignInError {
    /// Not a valid Google ID token for us: bad signature, expired, wrong audience...
    InvalidToken(String),
    /// A real Google account that isn't on the allowlist (or has no verified email).
    NotAllowed,
    /// Google's keys couldn't be fetched, or the database failed.
    Internal(String),
}

enum Keys {
    /// Fetched from Google and cached.
    Remote {
        client: reqwest::Client,
        url: String,
        cache: RwLock<Option<(Instant, JwkSet)>>,
        min_refetch: Duration,
    },
    /// Fixed keys, for tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Fixed(JwkSet),
}

pub struct GoogleVerifier {
    client_ids: Vec<String>,
    keys: Keys,
}

impl GoogleVerifier {
    pub fn new(client_ids: Vec<String>) -> Result<Self> {
        Self::remote(client_ids, GOOGLE_JWKS_URL, JWKS_MIN_REFETCH)
    }

    fn remote(client_ids: Vec<String>, url: &str, min_refetch: Duration) -> Result<Self> {
        anyhow::ensure!(!client_ids.is_empty(), "no Google client ID");
        Ok(Self {
            client_ids,
            keys: Keys::Remote {
                client: reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()?,
                url: url.into(),
                cache: RwLock::new(None),
                min_refetch,
            },
        })
    }

    #[cfg(test)]
    pub fn fixed(client_ids: Vec<String>, jwks: JwkSet) -> Self {
        Self {
            client_ids,
            keys: Keys::Fixed(jwks),
        }
    }

    /// The JWK set, fetched again when older than an hour, or when it lacks `kid`
    /// and the last fetch is over a minute old. Concurrent requests share one fetch.
    async fn key_set(&self, kid: &str) -> Result<JwkSet, SignInError> {
        let (client, url, cache, min_refetch) = match &self.keys {
            Keys::Fixed(s) => return Ok(s.clone()),
            Keys::Remote {
                client,
                url,
                cache,
                min_refetch,
            } => (client, url, cache, *min_refetch),
        };
        let usable = |c: &Option<(Instant, JwkSet)>| match c {
            Some((at, set)) => {
                let age = at.elapsed();
                age < JWKS_MAX_AGE && (set.find(kid).is_some() || age < min_refetch)
            }
            None => false,
        };
        {
            let c = cache.read().await;
            if usable(&c) {
                return Ok(c.as_ref().expect("usable means cached").1.clone());
            }
        }
        let mut c = cache.write().await;
        // Another request may have fetched while this one waited for the lock.
        if usable(&c) {
            return Ok(c.as_ref().expect("usable means cached").1.clone());
        }
        let set: JwkSet = async {
            client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await
        }
        .await
        .map_err(|e| SignInError::Internal(format!("fetching Google's keys: {e}")))?;
        *c = Some((Instant::now(), set.clone()));
        Ok(set)
    }

    pub async fn verify(&self, id_token: &str) -> Result<GoogleClaims, SignInError> {
        let bad = |m: String| SignInError::InvalidToken(m);
        let header = decode_header(id_token).map_err(|e| bad(e.to_string()))?;
        let kid = header
            .kid
            .ok_or_else(|| bad("token has no key id".into()))?;
        let set = self.key_set(&kid).await?;
        let jwk = set
            .find(&kid)
            .ok_or_else(|| bad("token signed with an unknown key".into()))?;
        let key = DecodingKey::from_jwk(jwk).map_err(|e| bad(e.to_string()))?;
        let mut v = Validation::new(Algorithm::RS256);
        v.set_audience(&self.client_ids);
        v.set_issuer(&ISSUERS);
        v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        decode::<GoogleClaims>(id_token, &key, &v)
            .map(|d| d.claims)
            .map_err(|e| bad(e.to_string()))
    }
}

/// Invited accounts and their sessions, in SQLite.
pub struct Accounts {
    db: Mutex<Connection>,
    /// Lower-cased emails allowed to sign in.
    allowed: HashSet<String>,
    /// Lower-cased emails that may also change the reference set (desk, capture).
    /// Each must be invited too.
    editors: HashSet<String>,
    /// Seconds a session may go unused.
    max_idle_s: i64,
}

/// One account's sessions, for `climbid-engine sessions list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub email: String,
    pub sessions: u32,
    pub last_used_unix: i64,
}

/// Who a session belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub sub: String,
    pub email: String,
    pub editor: bool,
}

fn email_set(emails: &[String]) -> HashSet<String> {
    emails
        .iter()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .collect()
}

impl Accounts {
    pub fn open(db: &Path, allowed_emails: &[String], editor_emails: &[String]) -> Result<Self> {
        let conn = Connection::open(db).with_context(|| format!("opening {}", db.display()))?;
        // `sessions revoke` writes from another process while the server runs.
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                token_sha256 TEXT PRIMARY KEY,
                google_sub TEXT NOT NULL,
                email TEXT NOT NULL,
                created_unix INTEGER NOT NULL,
                last_used_unix INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS sessions_sub ON sessions(google_sub);",
        )?;
        migrate_last_used(&conn)?;
        let allowed = email_set(allowed_emails);
        let editors = email_set(editor_emails)
            .into_iter()
            .filter(|e| allowed.contains(e))
            .collect();
        Ok(Self {
            db: Mutex::new(conn),
            allowed,
            editors,
            max_idle_s: SESSION_MAX_IDLE.as_secs() as i64,
        })
    }

    /// Ends sessions unused for `max_idle` instead of [`SESSION_MAX_IDLE`].
    pub fn with_max_idle(mut self, max_idle: Duration) -> Self {
        self.max_idle_s = max_idle.as_secs().min(i64::MAX as u64) as i64;
        self
    }

    pub fn allowed_count(&self) -> usize {
        self.allowed.len()
    }

    pub fn editor_count(&self) -> usize {
        self.editors.len()
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens a session for a verified Google account, if it's invited.
    /// Returns the new session token and the account's email.
    pub fn sign_in(&self, c: &GoogleClaims) -> Result<(String, String), SignInError> {
        self.sign_in_at(c, now_unix())
    }

    fn sign_in_at(&self, c: &GoogleClaims, now: i64) -> Result<(String, String), SignInError> {
        let email = c
            .email
            .as_deref()
            .filter(|_| c.email_verified == Some(true))
            .map(str::to_lowercase)
            .ok_or(SignInError::NotAllowed)?;
        if !self.allowed.contains(&email) {
            return Err(SignInError::NotAllowed);
        }
        let token = random_token().map_err(|e| SignInError::Internal(e.to_string()))?;
        let conn = self.conn();
        // Sign-ins are rare, so this is where expired sessions are cleared out.
        conn.execute(
            "DELETE FROM sessions WHERE last_used_unix < ?1",
            params![now.saturating_sub(self.max_idle_s)],
        )
        .map_err(|e| SignInError::Internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO sessions (token_sha256, google_sub, email, created_unix, last_used_unix) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![sha_hex(&token), c.sub, email, now],
        )
        .map_err(|e| SignInError::Internal(e.to_string()))?;
        Ok((token, email))
    }

    /// The Google account behind a session token, while its email is still invited.
    pub fn session(&self, token: &str) -> Option<String> {
        self.who(token).map(|w| w.sub)
    }

    /// The account behind a session token and whether it may edit, while its email
    /// is still invited and the session has been used within the idle limit.
    /// Using a session keeps it alive.
    pub fn who(&self, token: &str) -> Option<Who> {
        self.who_at(token, now_unix())
    }

    fn who_at(&self, token: &str, now: i64) -> Option<Who> {
        let key = sha_hex(token);
        let conn = self.conn();
        let (sub, email, last_used): (String, String, i64) = conn
            .query_row(
                "SELECT google_sub, email, last_used_unix FROM sessions WHERE token_sha256 = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten()?;
        let idle = now.saturating_sub(last_used);
        if idle > self.max_idle_s {
            let _ = conn.execute("DELETE FROM sessions WHERE token_sha256 = ?1", params![key]);
            return None;
        }
        if idle >= TOUCH_EVERY_S {
            let _ = conn.execute(
                "UPDATE sessions SET last_used_unix = ?2 WHERE token_sha256 = ?1",
                params![key, now],
            );
        }
        drop(conn);
        Some((sub, email))
            .filter(|(_, email)| self.allowed.contains(email))
            .map(|(sub, email)| Who {
                sub,
                editor: self.editors.contains(&email),
                email,
            })
    }

    pub fn sign_out(&self, token: &str) {
        let _ = self.conn().execute(
            "DELETE FROM sessions WHERE token_sha256 = ?1",
            params![sha_hex(token)],
        );
    }

    /// Ends every session of the Google account behind `token`, on every device.
    /// Returns how many ended.
    pub fn sign_out_everywhere(&self, token: &str) -> Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM sessions WHERE google_sub = \
             (SELECT google_sub FROM sessions WHERE token_sha256 = ?1)",
            params![sha_hex(token)],
        )?)
    }

    /// Ends every session signed in with `email` (any case). Returns how many ended.
    pub fn revoke_email(&self, email: &str) -> Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM sessions WHERE email = ?1",
            params![email.trim().to_lowercase()],
        )?)
    }

    /// Live sessions per email, most recently used first. Expired ones are left out.
    pub fn summaries(&self) -> Result<Vec<SessionSummary>> {
        self.summaries_at(now_unix())
    }

    fn summaries_at(&self, now: i64) -> Result<Vec<SessionSummary>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT email, COUNT(*), MAX(last_used_unix) FROM sessions \
             WHERE last_used_unix >= ?1 GROUP BY email ORDER BY 3 DESC, 1",
        )?;
        let rows = stmt.query_map(params![now.saturating_sub(self.max_idle_s)], |r| {
            Ok(SessionSummary {
                email: r.get(0)?,
                sessions: r.get(1)?,
                last_used_unix: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// Databases from before session expiry have no `last_used_unix`: add it, counting
/// each session as last used when it was created.
fn migrate_last_used(conn: &Connection) -> Result<()> {
    let has: bool = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'last_used_unix'",
        [],
        |r| r.get::<_, i64>(0).map(|n| n > 0),
    )?;
    if !has {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE sessions ADD COLUMN last_used_unix INTEGER NOT NULL DEFAULT 0;
             UPDATE sessions SET last_used_unix = created_unix;
             COMMIT;",
        )?;
    }
    Ok(())
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn sha_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 32 random bytes from the OS, hex.
fn random_token() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Reads an allowlist file: one email per line, `#` starts a comment.
pub fn read_emails_file(path: &Path) -> Result<Vec<String>> {
    crate::serve::read_keys_file(path)
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};

    pub const CLIENT_ID: &str = "test-web-client.apps.googleusercontent.com";

    pub fn verifier() -> GoogleVerifier {
        let jwks: JwkSet =
            serde_json::from_str(include_str!("testdata/google-test-jwks.json")).unwrap();
        GoogleVerifier::fixed(vec![CLIENT_ID.into()], jwks)
    }

    /// A Google-style ID token signed with the test key. `tweak` edits its claims.
    pub fn id_token(email: &str, tweak: impl FnOnce(&mut serde_json::Value)) -> String {
        sign(email, "test-kid", tweak)
    }

    /// A good token whose header names `kid` instead of the test key's id.
    pub fn id_token_with_kid(email: &str, kid: &str) -> String {
        sign(email, kid, |_| {})
    }

    fn sign(email: &str, kid: &str, tweak: impl FnOnce(&mut serde_json::Value)) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut claims = serde_json::json!({
            "iss": "https://accounts.google.com",
            "aud": CLIENT_ID,
            "sub": format!("sub-{email}"),
            "email": email,
            "email_verified": true,
            "iat": now,
            "exp": now + 3600,
        });
        tweak(&mut claims);
        let mut h = Header::new(Algorithm::RS256);
        h.kid = Some(kid.into());
        let key =
            EncodingKey::from_rsa_pem(include_bytes!("testdata/google-test-key.pem")).unwrap();
        encode(&h, &claims, &key).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn accounts() -> Accounts {
        Accounts::open(
            Path::new(":memory:"),
            &["Perry@Example.com".into(), "friend@example.com".into()],
            &["perry@example.com".into(), "uninvited@example.com".into()],
        )
        .unwrap()
    }

    #[tokio::test]
    async fn verifies_a_good_token_and_opens_a_session_for_invited_emails() {
        let v = verifier();
        let a = accounts();
        let c = v
            .verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        let (token, email) = a.sign_in(&c).unwrap();
        assert_eq!(email, "perry@example.com");
        assert_eq!(token.len(), 64);
        assert_eq!(a.session(&token).as_deref(), Some("sub-perry@example.com"));
        a.sign_out(&token);
        assert_eq!(a.session(&token), None);
    }

    /// Serves the test JWKS on a local port and counts the fetches.
    async fn jwks_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let app = axum::Router::new().route(
            "/certs",
            axum::routing::get(move || {
                h.fetch_add(1, Ordering::SeqCst);
                async { include_str!("testdata/google-test-jwks.json") }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/certs"), hits)
    }

    fn token_with_kid(kid: &str) -> String {
        id_token_with_kid("perry@example.com", kid)
    }

    #[tokio::test]
    async fn unknown_key_ids_refetch_google_keys_at_most_once_a_minute() {
        use std::sync::atomic::Ordering;
        let (url, hits) = jwks_server().await;
        let v = GoogleVerifier::remote(vec![CLIENT_ID.into()], &url, JWKS_MIN_REFETCH).unwrap();
        // The first sign-in fetches; a good token then verifies from the cache.
        v.verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        for i in 0..20 {
            let r = v.verify(&token_with_kid(&format!("made-up-{i}"))).await;
            assert!(matches!(r, Err(SignInError::InvalidToken(_))), "{r:?}");
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "unknown kids didn't refetch"
        );
        v.verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_unknown_key_id_refetches_once_the_minute_is_up() {
        use std::sync::atomic::Ordering;
        let (url, hits) = jwks_server().await;
        // A zero wait stands in for a minute passing.
        let v = GoogleVerifier::remote(vec![CLIENT_ID.into()], &url, Duration::ZERO).unwrap();
        v.verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        let _ = v.verify(&token_with_kid("rotated-in")).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "a new kid may be a real key rotation"
        );
    }

    #[tokio::test]
    async fn concurrent_sign_ins_share_one_fetch() {
        use std::sync::atomic::Ordering;
        let (url, hits) = jwks_server().await;
        let v = std::sync::Arc::new(
            GoogleVerifier::remote(vec![CLIENT_ID.into()], &url, JWKS_MIN_REFETCH).unwrap(),
        );
        let tasks: Vec<_> = (0..10)
            .map(|_| {
                let v = v.clone();
                tokio::spawn(async move { v.verify(&id_token("perry@example.com", |_| {})).await })
            })
            .collect();
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refuses_bad_tokens() {
        let v = verifier();
        let cases: Vec<String> = vec![
            id_token("perry@example.com", |c| c["aud"] = "someone-else".into()),
            id_token("perry@example.com", |c| {
                c["iss"] = "https://evil.example".into()
            }),
            id_token("perry@example.com", |c| c["exp"] = 1_000_000.into()),
            "not.a.jwt".into(),
        ];
        for t in cases {
            assert!(
                matches!(v.verify(&t).await, Err(SignInError::InvalidToken(_))),
                "{t}"
            );
        }
        // A good token with one signature byte changed.
        let mut t = id_token("perry@example.com", |_| {});
        let last = t.pop().unwrap();
        t.push(if last == 'A' { 'B' } else { 'A' });
        assert!(matches!(
            v.verify(&t).await,
            Err(SignInError::InvalidToken(_))
        ));
    }

    #[tokio::test]
    async fn only_invited_verified_emails_get_in() {
        let v = verifier();
        let a = accounts();
        let c = v
            .verify(&id_token("stranger@example.com", |_| {}))
            .await
            .unwrap();
        assert_eq!(a.sign_in(&c), Err(SignInError::NotAllowed));
        let c = v
            .verify(&id_token("perry@example.com", |c| {
                c["email_verified"] = false.into()
            }))
            .await
            .unwrap();
        assert_eq!(a.sign_in(&c), Err(SignInError::NotAllowed));
    }

    #[tokio::test]
    async fn only_listed_invited_emails_are_editors() {
        let v = verifier();
        let a = accounts();
        assert_eq!(
            a.editor_count(),
            1,
            "an editor who isn't invited doesn't count"
        );
        let perry = v
            .verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        let (t, _) = a.sign_in(&perry).unwrap();
        assert!(a.who(&t).unwrap().editor);
        let friend = v
            .verify(&id_token("friend@example.com", |_| {}))
            .await
            .unwrap();
        let (t, _) = a.sign_in(&friend).unwrap();
        let w = a.who(&t).unwrap();
        assert_eq!(w.email, "friend@example.com");
        assert!(!w.editor);
    }

    fn claims(sub: &str, email: &str) -> GoogleClaims {
        GoogleClaims {
            sub: sub.into(),
            email: Some(email.into()),
            email_verified: Some(true),
        }
    }

    const DAY: i64 = 24 * 3600;
    const T0: i64 = 1_800_000_000;

    #[test]
    fn a_session_unused_past_the_idle_limit_ends() {
        let a = accounts();
        let (t, _) = a.sign_in_at(&claims("s", "perry@example.com"), T0).unwrap();
        let max = SESSION_MAX_IDLE.as_secs() as i64;
        assert!(a.who_at(&t, T0 + max).is_some(), "still in at the limit");
        // That use moved the clock on: a full idle period from there is fine too.
        assert!(a.who_at(&t, T0 + 2 * max).is_some());
        assert!(
            a.who_at(&t, T0 + 3 * max + 1).is_none(),
            "out after the limit"
        );
        // And the row is gone, not just refused.
        assert!(a.who_at(&t, T0 + 2 * max).is_none());
    }

    #[test]
    fn use_is_written_at_most_hourly() {
        let a = accounts().with_max_idle(Duration::from_secs(2 * 3600));
        let (t, _) = a.sign_in_at(&claims("s", "perry@example.com"), T0).unwrap();
        let last_used = || -> i64 {
            a.conn()
                .query_row("SELECT last_used_unix FROM sessions", [], |r| r.get(0))
                .unwrap()
        };
        assert!(a.who_at(&t, T0 + 1800).is_some());
        assert_eq!(last_used(), T0, "not written within the hour");
        assert!(a.who_at(&t, T0 + 3600).is_some());
        assert_eq!(last_used(), T0 + 3600);
        // Used every hour, a two-hour limit never runs out.
        for h in 2..10 {
            assert!(a.who_at(&t, T0 + h * 3600).is_some(), "hour {h}");
        }
    }

    #[test]
    fn signing_in_clears_out_expired_sessions() {
        let a = accounts().with_max_idle(Duration::from_secs(30 * DAY as u64));
        a.sign_in_at(&claims("old", "friend@example.com"), T0)
            .unwrap();
        a.sign_in_at(&claims("s", "perry@example.com"), T0 + 31 * DAY)
            .unwrap();
        let rows: i64 = a
            .conn()
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn sign_out_everywhere_ends_only_that_accounts_sessions() {
        let a = accounts();
        let (phone, _) = a.sign_in(&claims("p", "perry@example.com")).unwrap();
        let (laptop, _) = a.sign_in(&claims("p", "perry@example.com")).unwrap();
        let (friend, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        assert_eq!(a.sign_out_everywhere(&phone).unwrap(), 2);
        assert!(a.who(&phone).is_none() && a.who(&laptop).is_none());
        assert!(a.who(&friend).is_some());
        assert_eq!(a.sign_out_everywhere("unknown").unwrap(), 0);
    }

    #[test]
    fn revoking_an_email_ends_its_sessions_in_any_case() {
        let a = accounts();
        let (t1, _) = a.sign_in(&claims("p", "perry@example.com")).unwrap();
        let (t2, _) = a.sign_in(&claims("p", "perry@example.com")).unwrap();
        let (friend, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        assert_eq!(a.revoke_email(" Perry@Example.COM ").unwrap(), 2);
        assert!(a.who(&t1).is_none() && a.who(&t2).is_none());
        assert!(a.who(&friend).is_some());
        assert_eq!(a.revoke_email("nobody@example.com").unwrap(), 0);
    }

    #[test]
    fn summaries_list_live_sessions_per_email() {
        let a = accounts().with_max_idle(Duration::from_secs(30 * DAY as u64));
        a.sign_in_at(&claims("p", "perry@example.com"), T0).unwrap();
        a.sign_in_at(&claims("p", "perry@example.com"), T0 + 5 * DAY)
            .unwrap();
        a.sign_in_at(&claims("f", "friend@example.com"), T0 + 2 * DAY)
            .unwrap();
        let s = a.summaries_at(T0 + 31 * DAY).unwrap();
        // Perry's first session (day 0) has expired by day 31; friend's (day 2) has not.
        assert_eq!(
            s,
            vec![
                SessionSummary {
                    email: "perry@example.com".into(),
                    sessions: 1,
                    last_used_unix: T0 + 5 * DAY,
                },
                SessionSummary {
                    email: "friend@example.com".into(),
                    sessions: 1,
                    last_used_unix: T0 + 2 * DAY,
                },
            ]
        );
    }

    #[test]
    fn an_old_database_gains_last_used_from_created() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        let token = "a".repeat(64);
        {
            let c = Connection::open(&db).unwrap();
            c.execute_batch(
                "CREATE TABLE sessions (
                    token_sha256 TEXT PRIMARY KEY,
                    google_sub TEXT NOT NULL,
                    email TEXT NOT NULL,
                    created_unix INTEGER NOT NULL
                );",
            )
            .unwrap();
            c.execute(
                "INSERT INTO sessions VALUES (?1, 's', 'perry@example.com', ?2)",
                params![sha_hex(&token), T0],
            )
            .unwrap();
        }
        let a = Accounts::open(&db, &["perry@example.com".into()], &[]).unwrap();
        let max = SESSION_MAX_IDLE.as_secs() as i64;
        assert!(a.who_at(&token, T0 + max).is_some());
        drop(a);
        // Opening again doesn't migrate twice.
        let a = Accounts::open(&db, &["perry@example.com".into()], &[]).unwrap();
        assert!(a.who_at(&token, T0 + 2 * max + 1).is_none());
    }

    #[test]
    fn removing_an_email_from_the_list_ends_its_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        let a = Accounts::open(&db, &["perry@example.com".into()], &[]).unwrap();
        let claims = GoogleClaims {
            sub: "s".into(),
            email: Some("perry@example.com".into()),
            email_verified: Some(true),
        };
        let (token, _) = a.sign_in(&claims).unwrap();
        drop(a);
        // Restarted with the same list: still signed in.
        let a = Accounts::open(&db, &["perry@example.com".into()], &[]).unwrap();
        assert!(a.session(&token).is_some());
        drop(a);
        // Restarted without them: out.
        let a = Accounts::open(&db, &["other@example.com".into()], &[]).unwrap();
        assert!(a.session(&token).is_none());
    }
}
