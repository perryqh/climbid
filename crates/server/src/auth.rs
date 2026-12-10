//! Sign in with Google: verify a Google ID token, and keep the sessions it opens.
//!
//! The web app gets an ID token from Google (audience: our web OAuth client ID)
//! and trades it at `POST /web/session` for a session cookie. Only people in the
//! `users` table may sign in, and each has a [`Role`]. Session tokens are random;
//! only their SHA-256 is stored. A session ends when it goes unused for
//! [`SESSION_MAX_IDLE`], when its person is removed, or when it is revoked
//! (`climbid-engine sessions revoke`).
//!
//! The `users` table is the list of who is invited and what they may do. Super
//! admins change it on the web (`/admin`); `climbid-engine users` changes it on
//! the server. The `--allowed-emails` and `--editors` files only add people who
//! aren't in it yet, so a role changed or a person removed on the web stays that
//! way across restarts. While nobody is a super admin, the editors in the files
//! become super admins: that is how the first one is made.

use anyhow::Result;
use climbid_engine_topo::db::{Person, UserId};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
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
/// A session ends this long after sign-in however often it's used, so a stolen
/// or forgotten one can't live forever. Signing in again takes a tap.
pub const SESSION_MAX_AGE: Duration = Duration::from_secs(90 * 24 * 3600);
/// A session's last use is written at most this often, not on every request.
const TOUCH_EVERY_S: i64 = 3600;

#[derive(Debug, Clone, Deserialize)]
pub struct GoogleClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: Option<bool>,
    /// The account's display name, for the waiting list.
    #[serde(default)]
    pub name: Option<String>,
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

    #[cfg(any(test, feature = "testing"))]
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

/// What a signed-in person may do. Each role may do everything the ones below it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Identify climbs.
    Regular,
    /// Also change the reference set, in the crags a super admin gave them: add
    /// reference photos (capture), draw route lines (desk), and approve lines
    /// climbers suggest. See [`Crags`].
    CragAdmin,
    /// Also invite and remove people and give anyone any role.
    SuperAdmin,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::SuperAdmin, Role::CragAdmin, Role::Regular];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Regular => "regular",
            Role::CragAdmin => "crag_admin",
            Role::SuperAdmin => "super_admin",
        }
    }

    /// May change the reference set (desk, capture).
    pub fn can_edit(self) -> bool {
        self >= Role::CragAdmin
    }
}

impl std::str::FromStr for Role {
    type Err = String;
    /// Takes `super_admin` or `super-admin`, in any case.
    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim().to_lowercase().replace('-', "_");
        Role::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| format!("unknown role {s:?}: use super_admin, crag_admin or regular"))
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// In `user_areas`, a crag admin who may change every crag.
pub const ALL_CRAGS: &str = "*";

/// The most crags one crag admin can be given.
pub const MAX_CRAGS: usize = 200;

/// Where someone may change the reference set: the photos whose area is one of
/// these OpenBeta areas, or anywhere below one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Crags {
    /// Every crag, and photos with no area: super admins, and crag admins given
    /// all crags.
    All,
    /// Only photos in (or below) these areas. Empty: nowhere yet.
    Within(Vec<String>),
}

impl Crags {
    /// Whether a photo (or capture, or suggestion) in `area` is theirs to change.
    /// Without a pack only an exact match counts; a photo with no known area is
    /// for [`Crags::All`] only.
    pub fn allows(
        &self,
        pack: Option<&climbid_engine_topo::pack::Pack>,
        area: Option<&str>,
    ) -> bool {
        match self {
            Crags::All => true,
            Crags::Within(mine) => area.is_some_and(|a| {
                mine.iter().any(|m| match pack {
                    Some(p) => p.area_within(a, m),
                    None => a == m,
                })
            }),
        }
    }
}

/// A removed person keeps a row with this role, so the config files don't add
/// them back on the next restart. Never a [`Role`].
pub(crate) const REMOVED: &str = "removed";
/// Stands in for the address of someone who deleted their data, where a record
/// stays (an approved suggestion, a report).
pub const DELETED_ACCOUNT: &str = "(deleted account)";

/// For `#[serde(serialize_with)]`: a person goes out as their address, or as
/// [`DELETED_ACCOUNT`] when their row is retired.
pub fn email_or_deleted<S: serde::Serializer>(p: &Person, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(p.email.as_deref().unwrap_or(DELETED_ACCOUNT))
}

/// Why a change to the people list was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum UsersError {
    /// Not something that looks like an email address.
    BadEmail,
    /// The change would leave nobody who can give out roles.
    LastSuperAdmin,
    /// Nobody with that email is invited.
    NotFound,
    /// Not a list of crags we can keep.
    BadAreas,
    Internal(String),
}

impl std::fmt::Display for UsersError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UsersError::BadEmail => f.write_str("that doesn't look like an email address"),
            UsersError::LastSuperAdmin => f.write_str(
                "that would leave nobody who is a super admin; make someone else one first",
            ),
            UsersError::NotFound => f.write_str("nobody with that email is invited"),
            UsersError::BadAreas => {
                f.write_str("crags must be OpenBeta area ids (or \"*\" for all), at most 200")
            }
            UsersError::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for UsersError {}

impl From<rusqlite::Error> for UsersError {
    fn from(e: rusqlite::Error) -> Self {
        UsersError::Internal(e.to_string())
    }
}

/// One invited person, for the admin page and `climbid-engine users list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    /// Their row in the users table. Not sent to the page.
    #[serde(skip)]
    pub id: UserId,
    pub email: String,
    pub role: Role,
    /// When the role was last set, and by whom: an email, `config` or `cli`.
    pub updated_unix: i64,
    pub updated_by: String,
    /// Most recent use of any of their live sessions; None if never signed in.
    pub last_used_unix: Option<i64>,
    /// The crags a crag admin may change: OpenBeta area uuids, or [`ALL_CRAGS`].
    /// Kept across role changes; only crag admins use it.
    pub areas: Vec<String>,
}

/// What [`Accounts::open`] did with the config files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Seeded {
    /// People added from the files.
    pub added: usize,
    /// Editors made super admins because there were none.
    pub first_super_admins: Vec<String>,
}

/// Invited people, their roles and their sessions, in SQLite.
pub struct Accounts {
    db: Mutex<Connection>,
    /// The database file, which the server's other parts open too.
    path: std::path::PathBuf,
    /// For tests: the folder holding a throwaway database, kept as long as this is.
    #[cfg(any(test, feature = "testing"))]
    _temp: Option<tempfile::TempDir>,
    /// Seconds a session may go unused.
    max_idle_s: i64,
    /// Seconds a session lasts from sign-in, used or not.
    max_age_s: i64,
    seeded: Seeded,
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
    /// Their row in the users table. What records and changes name them by.
    pub id: UserId,
    pub sub: String,
    pub email: String,
    pub role: Role,
    /// A crag admin's crags, as stored (uuids, or [`ALL_CRAGS`]). Empty for others.
    pub areas: Vec<String>,
}

impl Who {
    /// Them as a record names a person.
    pub fn person(&self) -> Person {
        Person {
            id: self.id,
            email: Some(self.email.clone()),
        }
    }

    /// May change the reference set (desk, capture).
    pub fn can_edit(&self) -> bool {
        self.role.can_edit()
    }

    pub fn is_super_admin(&self) -> bool {
        self.role == Role::SuperAdmin
    }

    /// Where they may change the reference set; None for regular users.
    pub fn crags(&self) -> Option<Crags> {
        match self.role {
            Role::Regular => None,
            Role::SuperAdmin => Some(Crags::All),
            Role::CragAdmin if self.areas.iter().any(|a| a == ALL_CRAGS) => Some(Crags::All),
            Role::CragAdmin => Some(Crags::Within(self.areas.clone())),
        }
    }
}

fn email_set(emails: &[String]) -> HashSet<String> {
    emails
        .iter()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .collect()
}

/// Lower-cased and trimmed, if it looks like an email address.
pub fn normalize_email(email: &str) -> Option<String> {
    let e = email.trim().to_lowercase();
    let (local, domain) = e.split_once('@')?;
    let ok = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains('@')
        && e.len() <= 254
        && !e
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/');
    ok.then_some(e)
}

impl Accounts {
    /// Opens the database, then adds the people in the config files who aren't in
    /// it yet: `allowed_emails` as regular, `editor_emails` (each must be in
    /// `allowed_emails` too) as crag admins, or as super admins while there are none.
    pub fn open(db: &Path, allowed_emails: &[String], editor_emails: &[String]) -> Result<Self> {
        // The one database file: `db::open` makes the users table and turns
        // foreign keys on. `sessions revoke` writes from another process while
        // the server runs, so it waits for locks.
        let conn = climbid_engine_topo::db::open(db)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                token_sha256 TEXT PRIMARY KEY,
                google_sub TEXT NOT NULL,
                user_id INTEGER NOT NULL REFERENCES users(id),
                created_unix INTEGER NOT NULL,
                last_used_unix INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS sessions_sub ON sessions(google_sub);
            CREATE INDEX IF NOT EXISTS sessions_user ON sessions(user_id);
            CREATE TABLE IF NOT EXISTS user_areas (
                user_id INTEGER NOT NULL REFERENCES users(id),
                area_uuid TEXT NOT NULL,
                PRIMARY KEY (user_id, area_uuid)
            );",
        )?;
        crate::invites::create_tables(&conn)?;
        crate::email_link::create_tables(&conn)?;
        crate::waitlist::create_tables(&conn)?;
        crate::digest::create_tables(&conn)?;
        let seeded = seed(
            &conn,
            allowed_emails,
            editor_emails,
            crate::clock::now_unix(),
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            path: db.to_path_buf(),
            #[cfg(any(test, feature = "testing"))]
            _temp: None,
            max_idle_s: SESSION_MAX_IDLE.as_secs() as i64,
            max_age_s: SESSION_MAX_AGE.as_secs() as i64,
            seeded,
        })
    }

    /// The database file. The server's other parts (annotations, suggestions,
    /// reports) open the same one, so their records can point at its users.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// For tests: accounts in a throwaway database file that lasts as long as
    /// the accounts do. Other parts under test open [`Accounts::path`].
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn temp(allowed_emails: &[String], editor_emails: &[String]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Self::open(
            &dir.path().join("climbid.db"),
            allowed_emails,
            editor_emails,
        )
        .unwrap();
        a._temp = Some(dir);
        a
    }

    /// What opening did with the config files.
    pub fn seeded(&self) -> &Seeded {
        &self.seeded
    }

    /// Ends sessions unused for `max_idle` instead of [`SESSION_MAX_IDLE`].
    pub fn with_max_idle(mut self, max_idle: Duration) -> Self {
        self.max_idle_s = max_idle.as_secs().min(i64::MAX as u64) as i64;
        self
    }

    /// Ends sessions `max_age` after sign-in instead of [`SESSION_MAX_AGE`].
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age_s = max_age.as_secs().min(i64::MAX as u64) as i64;
        self
    }

    /// How many invited people have each role.
    pub fn role_counts(&self) -> Result<Vec<(Role, usize)>> {
        let users = self.users()?;
        Ok(Role::ALL
            .into_iter()
            .map(|r| (r, users.iter().filter(|u| u.role == r).count()))
            .collect())
    }

    pub(crate) fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens a session for a verified Google account, if it's invited.
    /// Returns the new session token and the account's email.
    pub fn sign_in(&self, c: &GoogleClaims) -> Result<(String, String), SignInError> {
        self.sign_in_at(c, crate::clock::now_unix())
    }

    fn sign_in_at(&self, c: &GoogleClaims, now: i64) -> Result<(String, String), SignInError> {
        let email = c
            .email
            .as_deref()
            .filter(|_| c.email_verified == Some(true))
            .map(str::to_lowercase)
            .ok_or(SignInError::NotAllowed)?;
        let token = random_token().map_err(|e| SignInError::Internal(e.to_string()))?;
        let conn = self.conn();
        if role_of(&conn, &email)
            .map_err(|e| SignInError::Internal(e.to_string()))?
            .is_none()
        {
            return Err(SignInError::NotAllowed);
        }
        let user = id_of(&conn, &email).map_err(|e| SignInError::Internal(e.to_string()))?;
        // Sign-ins are rare, so this is where expired sessions are cleared out.
        conn.execute(
            "DELETE FROM sessions WHERE last_used_unix < ?1 OR created_unix < ?2",
            params![
                now.saturating_sub(self.max_idle_s),
                now.saturating_sub(self.max_age_s)
            ],
        )
        .map_err(|e| SignInError::Internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO sessions (token_sha256, google_sub, user_id, created_unix, last_used_unix) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![sha_hex(&token), c.sub, user, now],
        )
        .map_err(|e| SignInError::Internal(e.to_string()))?;
        Ok((token, email))
    }

    /// The Google account behind a session token, while its email is still invited.
    pub fn session(&self, token: &str) -> Option<String> {
        self.who(token).map(|w| w.sub)
    }

    /// The account behind a session token and its role, read fresh on every call
    /// so a role change counts at once, while its email is still invited and the
    /// session has been used within the idle limit and is younger than the age
    /// limit. Using a session keeps it alive, up to the age limit.
    pub fn who(&self, token: &str) -> Option<Who> {
        self.who_at(token, crate::clock::now_unix())
    }

    #[cfg(test)]
    pub(crate) fn who_at_for_tests(&self, token: &str, now: i64) -> bool {
        self.who_at(token, now).is_some()
    }

    fn who_at(&self, token: &str, now: i64) -> Option<Who> {
        let key = sha_hex(token);
        let conn = self.conn();
        // A retired row has no email: its sessions (there should be none) are no one's.
        type Row = (String, String, i64, i64, Option<String>, UserId);
        let (sub, email, created, last_used, role, id): Row = conn
            .query_row(
                "SELECT s.google_sub, u.email, s.created_unix, s.last_used_unix, u.role, u.id \
                 FROM sessions s JOIN users u ON u.id = s.user_id \
                 WHERE s.token_sha256 = ?1 AND u.email IS NOT NULL",
                params![key],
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
            .optional()
            .ok()
            .flatten()?;
        let idle = now.saturating_sub(last_used);
        if idle > self.max_idle_s || now.saturating_sub(created) > self.max_age_s {
            let _ = conn.execute("DELETE FROM sessions WHERE token_sha256 = ?1", params![key]);
            return None;
        }
        if idle >= TOUCH_EVERY_S {
            let _ = conn.execute(
                "UPDATE sessions SET last_used_unix = ?2 WHERE token_sha256 = ?1",
                params![key, now],
            );
        }
        let role = role.and_then(|r| r.parse::<Role>().ok())?;
        let areas = if role == Role::CragAdmin {
            areas_of(&conn, id).ok()?
        } else {
            Vec::new()
        };
        drop(conn);
        Some(Who {
            id,
            sub,
            email,
            role,
            areas,
        })
    }

    /// Everyone invited, super admins first, then by email.
    pub fn users(&self) -> Result<Vec<User>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.email, u.role, u.updated_unix, u.id, \
               CASE WHEN u.updated_by_user IS NULL THEN COALESCE(u.updated_via, '') \
                    ELSE COALESCE(b.email, ?3) END, \
               (SELECT MAX(last_used_unix) FROM sessions s \
                WHERE s.user_id = u.id AND s.last_used_unix >= ?1) \
             FROM users u LEFT JOIN users b ON b.id = u.updated_by_user \
             WHERE u.role != ?2 AND u.email IS NOT NULL ORDER BY u.email",
        )?;
        let rows = stmt.query_map(
            params![
                crate::clock::now_unix().saturating_sub(self.max_idle_s),
                REMOVED,
                DELETED_ACCOUNT
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (email, role, updated_unix, id, updated_by, last_used_unix) = row?;
            let Ok(role) = role.parse::<Role>() else {
                continue; // a role from a newer version: leave it alone
            };
            out.push(User {
                id,
                areas: areas_of(&conn, id)?,
                email,
                role,
                updated_unix,
                updated_by,
                last_used_unix,
            });
        }
        out.sort_by(|a, b| b.role.cmp(&a.role).then_with(|| a.email.cmp(&b.email)));
        Ok(out)
    }

    /// Invites `email` with `role`, or changes the role of someone invited.
    /// `by` is who did it (a user, or a means such as [`By::CLI`]). Refuses to leave no super admin.
    /// Returns the email as stored.
    pub fn set_role(
        &self,
        by: impl Into<By>,
        email: &str,
        role: Role,
    ) -> Result<String, UsersError> {
        let email = normalize_email(email).ok_or(UsersError::BadEmail)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if role != Role::SuperAdmin {
            refuse_last_super_admin(&tx, &email)?;
        }
        let (by_user, via) = by.into().columns();
        tx.execute(
            "INSERT INTO users (email, role, updated_unix, updated_by_user, updated_via) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(email) DO UPDATE SET role = ?2, updated_unix = ?3, \
               updated_by_user = ?4, updated_via = ?5",
            params![email, role.as_str(), crate::clock::now_unix(), by_user, via],
        )?;
        tx.commit()?;
        Ok(email)
    }

    /// Sets the crags `email` may change as a crag admin: OpenBeta area uuids, or
    /// just [`ALL_CRAGS`]. The caller checks the uuids against the pack. Returns
    /// the email as stored and the crags, sorted.
    pub fn set_areas(
        &self,
        by: impl Into<By>,
        email: &str,
        areas: &[String],
    ) -> Result<(String, Vec<String>), UsersError> {
        let email = normalize_email(email).ok_or(UsersError::BadEmail)?;
        let mut areas: Vec<String> = areas.iter().map(|a| a.trim().to_string()).collect();
        areas.sort();
        areas.dedup();
        if areas.iter().any(|a| a == ALL_CRAGS) {
            areas = vec![ALL_CRAGS.to_string()];
        }
        if areas.len() > MAX_CRAGS
            || areas
                .iter()
                .any(|a| a.is_empty() || a.len() > 64 || a.chars().any(|c| c.is_control()))
        {
            return Err(UsersError::BadAreas);
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if role_of(&tx, &email)?.is_none() {
            return Err(UsersError::NotFound);
        }
        let user = id_of(&tx, &email)?;
        let (by_user, via) = by.into().columns();
        tx.execute("DELETE FROM user_areas WHERE user_id = ?1", params![user])?;
        for a in &areas {
            tx.execute(
                "INSERT INTO user_areas (user_id, area_uuid) VALUES (?1, ?2)",
                params![user, a],
            )?;
        }
        tx.execute(
            "UPDATE users SET updated_unix = ?2, updated_by_user = ?3, updated_via = ?4 \
             WHERE id = ?1",
            params![user, crate::clock::now_unix(), by_user, via],
        )?;
        tx.commit()?;
        Ok((email, areas))
    }

    /// Removes `email`: they can't sign in, and every session of theirs ends.
    /// Refuses to remove the last super admin.
    pub fn remove_user(&self, by: impl Into<By>, email: &str) -> Result<String, UsersError> {
        let email = normalize_email(email).ok_or(UsersError::BadEmail)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if role_of(&tx, &email)?.is_none() {
            return Err(UsersError::NotFound);
        }
        refuse_last_super_admin(&tx, &email)?;
        let user = id_of(&tx, &email)?;
        let (by_user, via) = by.into().columns();
        tx.execute(
            "UPDATE users SET role = ?2, updated_unix = ?3, updated_by_user = ?4, \
               updated_via = ?5 WHERE id = ?1",
            params![user, REMOVED, crate::clock::now_unix(), by_user, via],
        )?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![user])?;
        tx.execute("DELETE FROM user_areas WHERE user_id = ?1", params![user])?;
        tx.commit()?;
        Ok(email)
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

    /// "Delete my data" for user `old`, the last step: ends all its sessions, drops
    /// the emailed sign-in links sent to it, and retires its users row. The
    /// retired row keeps its id, so every record that points at it (lines,
    /// checks, uploads, reports, approved suggestions, invites it made) stays
    /// valid and now reads as nobody's. A fresh row takes over the address with
    /// the same role, crags and digest choice, so the person can sign in again.
    /// Returns how many sessions ended.
    pub fn forget(&self, old: UserId) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // A row already retired (or no row) has nothing left to forget.
        let Some((email, role)) = tx
            .query_row(
                "SELECT email, role FROM users WHERE id = ?1 AND email IS NOT NULL",
                params![old],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(0);
        };
        tx.execute("DELETE FROM email_links WHERE email = ?1", params![email])?;
        let sessions = tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![old])?;
        let now = crate::clock::now_unix();
        tx.execute(
            "UPDATE users SET email = NULL, role = ?2, updated_unix = ?3, \
               updated_by_user = NULL, updated_via = 'deleted' WHERE id = ?1",
            params![old, climbid_engine_topo::db::RETIRED, now],
        )?;
        tx.execute(
            "INSERT INTO users (email, role, updated_unix, updated_via) \
             VALUES (?1, ?2, ?3, 'deleted')",
            params![email, role, now],
        )?;
        let new = tx.last_insert_rowid();
        // Settings, not records: they carry on with the address.
        tx.execute(
            "UPDATE user_areas SET user_id = ?2 WHERE user_id = ?1",
            params![old, new],
        )?;
        tx.execute(
            "UPDATE digest_prefs SET user_id = ?2 WHERE user_id = ?1",
            params![old, new],
        )?;
        tx.commit()?;
        Ok(sessions)
    }

    /// Ends every session signed in with `email` (any case). Returns how many ended.
    pub fn revoke_email(&self, email: &str) -> Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM sessions WHERE user_id = (SELECT id FROM users WHERE email = ?1)",
            params![email.trim().to_lowercase()],
        )?)
    }

    /// Live sessions per email, most recently used first. Expired ones are left out.
    pub fn summaries(&self) -> Result<Vec<SessionSummary>> {
        self.summaries_at(crate::clock::now_unix())
    }

    fn summaries_at(&self, now: i64) -> Result<Vec<SessionSummary>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.email, COUNT(*), MAX(s.last_used_unix) \
             FROM sessions s JOIN users u ON u.id = s.user_id \
             WHERE s.last_used_unix >= ?1 AND s.created_unix >= ?2 AND u.email IS NOT NULL \
             GROUP BY u.email ORDER BY 3 DESC, 1",
        )?;
        let rows = stmt.query_map(
            params![
                now.saturating_sub(self.max_idle_s),
                now.saturating_sub(self.max_age_s)
            ],
            |r| {
                Ok(SessionSummary {
                    email: r.get(0)?,
                    sessions: r.get(1)?,
                    last_used_unix: r.get(2)?,
                })
            },
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// The role of an invited email; None if not invited or removed.
fn role_of(conn: &Connection, email: &str) -> rusqlite::Result<Option<Role>> {
    let r: Option<String> = conn
        .query_row(
            "SELECT role FROM users WHERE email = ?1",
            params![email],
            |r| r.get(0),
        )
        .optional()?;
    Ok(r.and_then(|r| r.parse().ok()))
}

/// For tests: people by the address they sign in with.
#[cfg(any(test, feature = "testing"))]
impl Accounts {
    /// The user signed in as `email`. Panics when there is none.
    pub(crate) fn person(&self, email: &str) -> Person {
        climbid_engine_topo::db::person(&self.conn(), email).unwrap()
    }

    pub fn uid(&self, email: &str) -> UserId {
        self.person(email).id
    }

    /// Who made a change: the user with that address, or a means such as `cli`.
    pub fn by(&self, who: &'static str) -> By {
        if who.contains('@') {
            By::User(self.uid(who))
        } else {
            By::Means(who)
        }
    }
}

/// The users row of `email` (lower-cased already). An error if there is none.
pub(crate) fn id_of(conn: &Connection, email: &str) -> rusqlite::Result<UserId> {
    conn.query_row(
        "SELECT id FROM users WHERE email = ?1",
        params![email],
        |r| r.get(0),
    )
}

/// Who made a change to a person or an invite: a signed-in user, or a means
/// when no person did it (`cli`, `config`, an invite link). Never an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    User(UserId),
    Means(&'static str),
}

impl By {
    pub const CLI: By = By::Means("cli");
    pub const CONFIG: By = By::Means("config");

    /// The two columns the users table keeps it in: `updated_by_user` and
    /// `updated_via`. Exactly one is set.
    pub(crate) fn columns(self) -> (Option<UserId>, Option<&'static str>) {
        match self {
            By::User(id) => (Some(id), None),
            By::Means(m) => (None, Some(m)),
        }
    }
}

impl From<UserId> for By {
    fn from(id: UserId) -> Self {
        By::User(id)
    }
}

impl From<&Who> for By {
    fn from(w: &Who) -> Self {
        By::User(w.id)
    }
}

/// A person's crags as stored, sorted.
fn areas_of(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        conn.prepare_cached("SELECT area_uuid FROM user_areas WHERE user_id = ?1 ORDER BY 1")?;
    let rows = stmt.query_map(params![user], |r| r.get(0))?;
    rows.collect()
}

fn super_admin_count(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM users WHERE role = ?1",
        params![Role::SuperAdmin.as_str()],
        |r| r.get(0),
    )
}

/// Errs if `email` is the only super admin, so taking that away would leave none.
fn refuse_last_super_admin(conn: &Connection, email: &str) -> Result<(), UsersError> {
    if role_of(conn, email)? == Some(Role::SuperAdmin) && super_admin_count(conn)? <= 1 {
        return Err(UsersError::LastSuperAdmin);
    }
    Ok(())
}

/// Adds the config files' people who have no row yet (a removed person keeps
/// theirs, so stays removed). While there is no super admin, the editors become
/// super admins, even if they already have a row.
fn seed(conn: &Connection, allowed: &[String], editors: &[String], now: i64) -> Result<Seeded> {
    let allowed = email_set(allowed);
    let mut editors: Vec<String> = email_set(editors)
        .into_iter()
        .filter(|e| allowed.contains(e))
        .collect();
    editors.sort();
    let mut allowed: Vec<String> = allowed.into_iter().collect();
    allowed.sort();
    let mut out = Seeded::default();
    let tx = conn.unchecked_transaction()?;
    let first = super_admin_count(&tx)? == 0;
    for e in &editors {
        if first {
            let had: Option<String> = tx
                .query_row("SELECT role FROM users WHERE email = ?1", params![e], |r| {
                    r.get(0)
                })
                .optional()?;
            tx.execute(
                "INSERT INTO users (email, role, updated_unix, updated_via) \
                 VALUES (?1, ?2, ?3, 'config') \
                 ON CONFLICT(email) DO UPDATE SET role = ?2, updated_unix = ?3, \
                   updated_by_user = NULL, updated_via = 'config'",
                params![e, Role::SuperAdmin.as_str(), now],
            )?;
            out.added += usize::from(had.is_none());
            out.first_super_admins.push(e.clone());
        } else {
            let added = tx.execute(
                "INSERT OR IGNORE INTO users (email, role, updated_unix, updated_via) \
                 VALUES (?1, ?2, ?3, 'config')",
                params![e, Role::CragAdmin.as_str(), now],
            )?;
            // The config files predate crags: their editors keep every crag.
            if added > 0 {
                tx.execute(
                    "INSERT OR IGNORE INTO user_areas (user_id, area_uuid) \
                     VALUES ((SELECT id FROM users WHERE email = ?1), ?2)",
                    params![e, ALL_CRAGS],
                )?;
            }
            out.added += added;
        }
    }
    for e in &allowed {
        out.added += tx.execute(
            "INSERT OR IGNORE INTO users (email, role, updated_unix, updated_via) \
             VALUES (?1, ?2, ?3, 'config')",
            params![e, Role::Regular.as_str(), now],
        )?;
    }
    tx.commit()?;
    Ok(out)
}

pub(crate) fn sha_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 32 random bytes from the OS, hex.
fn random_token() -> Result<String> {
    random_hex::<32>()
}

/// `N` random bytes from the OS, hex.
pub(crate) fn random_hex<const N: usize>() -> Result<String> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Reads an allowlist file: one email per line, `#` starts a comment.
pub fn read_emails_file(path: &Path) -> Result<Vec<String>> {
    crate::serve::read_keys_file(path)
}

#[cfg(any(test, feature = "testing"))]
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
        let now = crate::clock::now_unix();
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

    #[test]
    fn forgetting_retires_the_row_and_a_fresh_one_carries_on_the_invite() {
        let a = accounts();
        let perry = "perry@example.com";
        let friend = "friend@example.com";
        a.set_role(a.by(perry), friend, Role::CragAdmin).unwrap();
        a.set_areas(a.by(perry), friend, &["area-1".into()])
            .unwrap();
        a.set_role(a.by(friend), "new@example.com", Role::Regular)
            .unwrap();
        let id = |email: &str| id_of(&a.conn(), email).unwrap();
        let before = id(friend);
        let (t1, _) = a.sign_in(&claims("f", friend)).unwrap();
        a.sign_in(&claims("f", friend)).unwrap();
        let (p, _) = a.sign_in(&claims("p", perry)).unwrap();
        // Something elsewhere in the database points at the row.
        a.conn()
            .execute_batch(&format!(
                "CREATE TABLE drawn (by_user INTEGER NOT NULL REFERENCES users(id));
                 INSERT INTO drawn VALUES ({before});"
            ))
            .unwrap();

        assert_eq!(a.forget(before).unwrap(), 2);
        assert!(a.who(&t1).is_none(), "signed out everywhere");
        assert!(a.who(&p).is_some(), "nobody else is");
        // The old row stays for what points at it, with no address and no way in.
        let (email, role): (Option<String>, String) = a
            .conn()
            .query_row(
                "SELECT email, role FROM users WHERE id = ?1",
                [before],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((email, role.as_str()), (None, "retired"));
        let drawn: UserId = a
            .conn()
            .query_row("SELECT by_user FROM drawn", [], |r| r.get(0))
            .unwrap();
        assert_eq!(drawn, before);
        // A fresh row has the address, the role and the crags.
        assert_ne!(id(friend), before);
        let users = a.users().unwrap();
        let f = users.iter().find(|u| u.email == friend).unwrap();
        assert_eq!(f.role, Role::CragAdmin);
        assert_eq!(f.areas, ["area-1"]);
        assert_eq!(users.len(), 3, "the retired row isn't a person");
        // What they did to others no longer names them.
        let n = users.iter().find(|u| u.email == "new@example.com").unwrap();
        assert_eq!(n.updated_by, DELETED_ACCOUNT);
        // They can sign in again, and forget again.
        let (t2, _) = a.sign_in(&claims("f", friend)).unwrap();
        assert_eq!(a.who(&t2).unwrap().areas, ["area-1"]);
        assert_eq!(
            a.who(&t2).unwrap().id,
            id(friend),
            "signed in as the fresh row"
        );
        assert_eq!(a.forget(id(friend)).unwrap(), 1);
        // A row already retired, and no row at all, have nothing to forget.
        assert_eq!(a.forget(before).unwrap(), 0);
        assert_eq!(a.forget(UserId(999_999)).unwrap(), 0);
        let retired: i64 = a
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM users WHERE email IS NULL AND role = 'retired'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(retired, 2);
    }

    #[test]
    fn who_changed_a_role_is_a_user_or_a_means_never_a_loose_address() {
        let a = accounts();
        a.set_role(a.by("cli"), "new@example.com", Role::Regular)
            .unwrap();
        let by = |email: &str| {
            let users = a.users().unwrap();
            users
                .iter()
                .find(|u| u.email == email)
                .unwrap()
                .updated_by
                .clone()
        };
        assert_eq!(by("new@example.com"), "cli");
        assert_eq!(by("friend@example.com"), "config");
        a.set_role(
            a.by("perry@example.com"),
            "new@example.com",
            Role::CragAdmin,
        )
        .unwrap();
        assert_eq!(by("new@example.com"), "perry@example.com");
        // A user id that is nobody's can't be recorded as having done it.
        let stranger = UserId(999_999);
        assert!(
            a.set_role(stranger, "new@example.com", Role::Regular)
                .is_err()
        );
        assert!(a.set_areas(stranger, "new@example.com", &[]).is_err());
        assert!(a.remove_user(stranger, "new@example.com").is_err());
        // A signed-in person changes things as themselves.
        let (t, _) = a.sign_in(&claims("p", "perry@example.com")).unwrap();
        let who = a.who(&t).unwrap();
        assert_eq!(who.id, a.uid("perry@example.com"));
        assert_eq!(who.person().email.as_deref(), Some("perry@example.com"));
        a.set_areas(&who, "new@example.com", &["area-9".into()])
            .unwrap();
        // Ids stay inside the server: the People page gets addresses only.
        let users = a.users().unwrap();
        let new = users.iter().find(|u| u.email == "new@example.com").unwrap();
        assert_eq!(new.id, a.uid("new@example.com"));
        let sent = serde_json::to_value(new).unwrap();
        assert!(sent.get("id").is_none(), "{sent}");
        assert_eq!(sent["updated_by"], "perry@example.com");
        assert_eq!(by("new@example.com"), "perry@example.com");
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
    async fn the_first_editors_become_super_admins_and_the_rest_are_regular() {
        let v = verifier();
        let a = accounts();
        assert_eq!(
            a.seeded(),
            &Seeded {
                added: 2,
                first_super_admins: vec!["perry@example.com".into()],
            },
            "an editor who isn't invited isn't added"
        );
        let perry = v
            .verify(&id_token("perry@example.com", |_| {}))
            .await
            .unwrap();
        let (t, _) = a.sign_in(&perry).unwrap();
        let w = a.who(&t).unwrap();
        assert_eq!(w.role, Role::SuperAdmin);
        assert!(w.can_edit() && w.is_super_admin());
        let friend = v
            .verify(&id_token("friend@example.com", |_| {}))
            .await
            .unwrap();
        let (t, _) = a.sign_in(&friend).unwrap();
        let w = a.who(&t).unwrap();
        assert_eq!(w.email, "friend@example.com");
        assert_eq!(w.role, Role::Regular);
        assert!(!w.can_edit() && !w.is_super_admin());
    }

    #[test]
    fn once_there_is_a_super_admin_new_editors_are_crag_admins() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        let invited = ["perry@example.com".into(), "friend@example.com".into()];
        Accounts::open(&db, &invited, &["perry@example.com".into()]).unwrap();
        let a = Accounts::open(&db, &invited, &["friend@example.com".into()]).unwrap();
        // friend already had a row (regular): the file doesn't change it.
        assert_eq!(a.seeded(), &Seeded::default());
        let invited = [invited[0].clone(), "new@example.com".into()];
        let a = Accounts::open(&db, &invited, &["new@example.com".into()]).unwrap();
        assert_eq!(a.seeded().added, 1);
        let roles: Vec<(String, Role)> = a
            .users()
            .unwrap()
            .into_iter()
            .map(|u| (u.email, u.role))
            .collect();
        assert_eq!(
            roles,
            vec![
                ("perry@example.com".into(), Role::SuperAdmin),
                ("new@example.com".into(), Role::CragAdmin),
                ("friend@example.com".into(), Role::Regular),
            ]
        );
    }

    #[test]
    fn a_role_change_counts_at_once() {
        let a = accounts();
        let (t, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        assert_eq!(a.who(&t).unwrap().role, Role::Regular);
        a.set_role(
            a.by("perry@example.com"),
            "Friend@Example.com",
            Role::CragAdmin,
        )
        .unwrap();
        assert_eq!(a.who(&t).unwrap().role, Role::CragAdmin);
        let u = a
            .users()
            .unwrap()
            .into_iter()
            .find(|u| u.email == "friend@example.com")
            .unwrap();
        assert_eq!(u.updated_by, "perry@example.com");
        assert!(u.last_used_unix.is_some());
    }

    #[test]
    fn a_super_admin_can_invite_and_the_invited_can_sign_in() {
        let a = accounts();
        assert_eq!(
            a.sign_in(&claims("n", "new@example.com")),
            Err(SignInError::NotAllowed)
        );
        assert_eq!(
            a.set_role(
                a.by("perry@example.com"),
                " New@Example.com ",
                Role::Regular
            ),
            Ok("new@example.com".into())
        );
        let (t, _) = a.sign_in(&claims("n", "new@example.com")).unwrap();
        assert_eq!(a.who(&t).unwrap().role, Role::Regular);
        for bad in [
            "",
            "nobody",
            "a@b",
            "a b@example.com",
            "@example.com",
            "a@.com",
        ] {
            assert_eq!(
                a.set_role(a.by("perry@example.com"), bad, Role::Regular),
                Err(UsersError::BadEmail),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn the_last_super_admin_stays_one() {
        let a = accounts();
        for role in [Role::CragAdmin, Role::Regular] {
            assert_eq!(
                a.set_role(a.by("perry@example.com"), "perry@example.com", role),
                Err(UsersError::LastSuperAdmin)
            );
        }
        assert_eq!(
            a.remove_user(a.by("perry@example.com"), "perry@example.com"),
            Err(UsersError::LastSuperAdmin)
        );
        // With a second super admin, either may step down.
        a.set_role(
            a.by("perry@example.com"),
            "friend@example.com",
            Role::SuperAdmin,
        )
        .unwrap();
        a.set_role(
            a.by("friend@example.com"),
            "perry@example.com",
            Role::CragAdmin,
        )
        .unwrap();
        assert_eq!(
            a.remove_user(a.by("friend@example.com"), "friend@example.com"),
            Err(UsersError::LastSuperAdmin)
        );
    }

    #[test]
    fn removing_someone_ends_their_sessions_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        let invited = ["perry@example.com".into(), "friend@example.com".into()];
        let editors = ["perry@example.com".into()];
        let a = Accounts::open(&db, &invited, &editors).unwrap();
        let (t1, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        let (t2, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        assert_eq!(
            a.remove_user(a.by("perry@example.com"), "friend@example.com"),
            Ok("friend@example.com".into())
        );
        assert!(a.who(&t1).is_none() && a.who(&t2).is_none());
        assert_eq!(
            a.sign_in(&claims("f", "friend@example.com")),
            Err(SignInError::NotAllowed)
        );
        assert_eq!(
            a.remove_user(a.by("perry@example.com"), "friend@example.com"),
            Err(UsersError::NotFound)
        );
        assert_eq!(a.users().unwrap().len(), 1, "removed people aren't listed");
        drop(a);
        // Still in the config file, but the file doesn't bring them back.
        let a = Accounts::open(&db, &invited, &editors).unwrap();
        assert_eq!(
            a.sign_in(&claims("f", "friend@example.com")),
            Err(SignInError::NotAllowed)
        );
        // A super admin can invite them again.
        a.set_role(
            a.by("perry@example.com"),
            "friend@example.com",
            Role::Regular,
        )
        .unwrap();
        assert!(a.sign_in(&claims("f", "friend@example.com")).is_ok());
    }

    #[test]
    fn roles_parse_from_either_spelling() {
        assert_eq!("super-admin".parse::<Role>(), Ok(Role::SuperAdmin));
        assert_eq!("Crag_Admin".parse::<Role>(), Ok(Role::CragAdmin));
        assert_eq!("regular".parse::<Role>(), Ok(Role::Regular));
        assert!("admin".parse::<Role>().is_err());
        assert!(Role::SuperAdmin > Role::CragAdmin && Role::CragAdmin > Role::Regular);
    }

    fn claims(sub: &str, email: &str) -> GoogleClaims {
        GoogleClaims {
            sub: sub.into(),
            email: Some(email.into()),
            email_verified: Some(true),
            name: None,
        }
    }

    const DAY: i64 = 24 * 3600;
    const T0: i64 = 1_800_000_000;

    #[test]
    fn a_session_unused_past_the_idle_limit_ends() {
        // Shorter than the default, so three idle periods fit in the age limit.
        let a = accounts().with_max_idle(Duration::from_secs(20 * DAY as u64));
        let (t, _) = a.sign_in_at(&claims("s", "perry@example.com"), T0).unwrap();
        let max = 20 * DAY;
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
    fn a_session_in_daily_use_still_ends_at_the_age_limit() {
        let a = accounts();
        let (t, _) = a.sign_in_at(&claims("s", "perry@example.com"), T0).unwrap();
        let age = SESSION_MAX_AGE.as_secs() as i64;
        assert_eq!(age, 90 * DAY);
        // Used every day: never idle, still in on the last day.
        for d in 1..=90 {
            assert!(a.who_at(&t, T0 + d * DAY).is_some(), "day {d}");
        }
        assert!(a.who_at(&t, T0 + age).is_some(), "in at the limit");
        assert!(a.who_at(&t, T0 + age + 1).is_none(), "out a second after");
        // The row is gone, not just refused.
        let rows: i64 = a
            .conn()
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        // Signing in again gives a fresh 90 days.
        let (t2, _) = a
            .sign_in_at(&claims("s", "perry@example.com"), T0 + age + 2)
            .unwrap();
        assert!(a.who_at(&t2, T0 + 2 * age).is_some());
    }

    #[test]
    fn old_sessions_are_cleared_at_sign_in_and_left_out_of_summaries() {
        let a = accounts().with_max_age(Duration::from_secs(10 * DAY as u64));
        let (old, _) = a
            .sign_in_at(&claims("old", "friend@example.com"), T0)
            .unwrap();
        // Kept in use, so only its age can end it.
        assert!(a.who_at(&old, T0 + 9 * DAY).is_some());
        assert_eq!(a.summaries_at(T0 + 9 * DAY).unwrap().len(), 1);
        assert!(a.summaries_at(T0 + 11 * DAY).unwrap().is_empty());
        a.sign_in_at(&claims("s", "perry@example.com"), T0 + 11 * DAY)
            .unwrap();
        let emails: Vec<String> = a
            .conn()
            .prepare("SELECT u.email FROM sessions s JOIN users u ON u.id = s.user_id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(emails, vec!["perry@example.com".to_string()]);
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
    fn people_stay_invited_when_the_config_files_change() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        let a = Accounts::open(&db, &["perry@example.com".into()], &[]).unwrap();
        let (token, _) = a.sign_in(&claims("s", "perry@example.com")).unwrap();
        drop(a);
        // The database, not the file, says who is invited: removing someone is
        // done at /admin or with `climbid-engine users remove`.
        let a = Accounts::open(&db, &["other@example.com".into()], &[]).unwrap();
        assert!(a.session(&token).is_some());
        assert_eq!(a.users().unwrap().len(), 2);
    }

    // ---- Crags ----

    #[test]
    fn a_crag_admin_has_the_crags_they_are_given_and_only_they_are_limited() {
        let a = accounts();
        a.set_role(
            a.by("perry@example.com"),
            "friend@example.com",
            Role::CragAdmin,
        )
        .unwrap();
        let (friend, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        let (perry, _) = a.sign_in(&claims("p", "perry@example.com")).unwrap();
        // A new crag admin starts with no crags.
        assert_eq!(a.who(&friend).unwrap().crags(), Some(Crags::Within(vec![])));
        // Trimmed, sorted and deduplicated; a change counts on the next request.
        let (email, areas) = a
            .set_areas(
                a.by("perry@example.com"),
                " Friend@Example.com ",
                &[" b ".into(), "a".into(), "b".into()],
            )
            .unwrap();
        assert_eq!(email, "friend@example.com");
        assert_eq!(areas, ["a", "b"]);
        assert_eq!(
            a.who(&friend).unwrap().crags(),
            Some(Crags::Within(vec!["a".into(), "b".into()]))
        );
        // "*" anywhere means every crag, alone.
        let (_, areas) = a
            .set_areas(
                a.by("perry@example.com"),
                "friend@example.com",
                &["a".into(), ALL_CRAGS.into()],
            )
            .unwrap();
        assert_eq!(areas, [ALL_CRAGS]);
        assert_eq!(a.who(&friend).unwrap().crags(), Some(Crags::All));
        // Super admins are never limited, whatever is stored; regular users can't edit.
        a.set_areas(
            a.by("perry@example.com"),
            "perry@example.com",
            &["a".into()],
        )
        .unwrap();
        assert_eq!(a.who(&perry).unwrap().crags(), Some(Crags::All));
        a.set_role(
            a.by("perry@example.com"),
            "friend@example.com",
            Role::Regular,
        )
        .unwrap();
        assert_eq!(a.who(&friend).unwrap().crags(), None);
        // Kept across a role change, and listed.
        a.set_role(
            a.by("perry@example.com"),
            "friend@example.com",
            Role::CragAdmin,
        )
        .unwrap();
        assert_eq!(a.who(&friend).unwrap().crags(), Some(Crags::All));
        let users = a.users().unwrap();
        let f = users
            .iter()
            .find(|u| u.email == "friend@example.com")
            .unwrap();
        assert_eq!(f.areas, [ALL_CRAGS]);
        assert_eq!(f.updated_by, "perry@example.com");
        // An empty list takes every crag away.
        a.set_areas(a.by("perry@example.com"), "friend@example.com", &[])
            .unwrap();
        assert_eq!(a.who(&friend).unwrap().crags(), Some(Crags::Within(vec![])));
    }

    #[test]
    fn crags_are_refused_for_people_not_invited_and_for_bad_lists() {
        let a = accounts();
        assert_eq!(
            a.set_areas(a.by("p"), "nobody@example.com", &["a".into()]),
            Err(UsersError::NotFound)
        );
        assert_eq!(
            a.set_areas(a.by("p"), "not an email", &["a".into()]),
            Err(UsersError::BadEmail)
        );
        let many: Vec<String> = (0..=MAX_CRAGS).map(|i| format!("area-{i}")).collect();
        for bad in [
            vec!["".to_string()],
            vec!["x".repeat(65)],
            vec!["a\nb".into()],
            many,
        ] {
            assert_eq!(
                a.set_areas(a.by("p"), "friend@example.com", &bad),
                Err(UsersError::BadAreas),
                "{bad:?}"
            );
        }
        // A removed person's crags go with them.
        a.set_areas(a.by("p"), "friend@example.com", &["a".into()])
            .unwrap();
        a.remove_user(a.by("p"), "friend@example.com").unwrap();
        let left: i64 = a
            .conn()
            .query_row("SELECT COUNT(*) FROM user_areas", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
        a.set_role(a.by("p"), "friend@example.com", Role::CragAdmin)
            .unwrap();
        let (t, _) = a.sign_in(&claims("f", "friend@example.com")).unwrap();
        assert_eq!(a.who(&t).unwrap().crags(), Some(Crags::Within(vec![])));
    }

    #[test]
    fn editors_from_the_config_files_keep_every_crag() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("accounts.db");
        drop(
            Accounts::open(
                &db,
                &["perry@example.com".into()],
                &["perry@example.com".into()],
            )
            .unwrap(),
        );
        // Perry is the super admin now; a new editor in the files is a crag admin
        // who, like every editor before crags, may change every crag.
        let a = Accounts::open(
            &db,
            &["perry@example.com".into(), "ed@example.com".into()],
            &["perry@example.com".into(), "ed@example.com".into()],
        )
        .unwrap();
        let ed = a
            .users()
            .unwrap()
            .into_iter()
            .find(|u| u.email == "ed@example.com")
            .unwrap();
        assert_eq!(
            (ed.role, ed.areas),
            (Role::CragAdmin, vec![ALL_CRAGS.to_string()])
        );
    }

    #[test]
    fn crags_cover_their_areas_and_everything_below() {
        use climbid_engine_topo::pack::{Pack, testing as pk};
        let pack = Pack::from_connection(&pk::connection()).unwrap();
        let east = Crags::Within(vec![pk::PARK.into()]);
        let wall = Crags::Within(vec![pk::FLATIRON.into()]);
        for (crags, area, want) in [
            (&east, Some(pk::PARK), true),
            (&east, Some(pk::FLATIRON), true),
            (&east, Some(pk::PEDESTAL), true),
            (&east, Some(pk::WEST_BLUFF), false),
            (&east, None, false),
            (&wall, Some(pk::FLATIRON), true),
            (&wall, Some(pk::PARK), false),
            (&wall, Some(pk::PEDESTAL), false),
            (&Crags::Within(vec![]), Some(pk::PARK), false),
            (&Crags::All, None, true),
            (&Crags::All, Some(pk::WEST_BLUFF), true),
        ] {
            assert_eq!(crags.allows(Some(&pack), area), want, "{crags:?} {area:?}");
        }
        // Without the pack only the exact area counts.
        assert!(east.allows(None, Some(pk::PARK)));
        assert!(!east.allows(None, Some(pk::FLATIRON)));
    }
}
