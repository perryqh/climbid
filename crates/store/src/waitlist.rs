//! The waiting list, and requests to be a crag admin.
//!
//! Someone who signs in without an invite is put on the waiting list, with a
//! short-lived token that lets them ask to be a crag admin. Super admins let
//! them in or dismiss them.

use crate::accounts::{Accounts, By, REMOVED, Role, normalize_email, random_hex, sha_hex};
use crate::clock::now_unix;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// How long a waiting-list token lets its holder send a request.
pub const TOKEN_TTL_S: i64 = 3600;
/// Most people kept on the list; the longest-quiet without a request go first.
const MAX_WAITING: i64 = 2000;
const MAX_NAME_CHARS: usize = 80;
const MAX_NOTE_CHARS: usize = 500;
const MAX_REQUEST_CRAGS: usize = 10;

pub(crate) fn create_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS waitlist (
            email TEXT PRIMARY KEY,
            name TEXT,
            via TEXT NOT NULL,
            first_unix INTEGER NOT NULL,
            last_unix INTEGER NOT NULL,
            tries INTEGER NOT NULL DEFAULT 1,
            token_sha256 TEXT,
            token_expires_unix INTEGER,
            request_crags TEXT,
            request_note TEXT,
            request_unix INTEGER
        );
        CREATE INDEX IF NOT EXISTS waitlist_token ON waitlist(token_sha256);",
    )
}

/// How someone tried to sign in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Google,
    Email,
    /// A regular user asking from inside the app.
    App,
}

impl Via {
    fn as_str(self) -> &'static str {
        match self {
            Via::Google => "google",
            Via::Email => "email",
            Via::App => "app",
        }
    }
}

/// Someone on the list, or a regular user who asked to be a crag admin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub email: String,
    pub name: Option<String>,
    pub via: String,
    pub first_unix: i64,
    pub last_unix: i64,
    pub tries: i64,
    /// Their role when they're already in (a regular asking for more); None: waiting.
    pub role: Option<Role>,
    pub request: Option<CragRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CragRequest {
    pub crags: Vec<String>,
    pub note: String,
    pub unix: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RequestError {
    /// No session or token, or the token expired.
    Unknown,
    /// Already a crag admin or super admin.
    AlreadyEditor,
    Bad(String),
    Internal(String),
}

impl From<rusqlite::Error> for RequestError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApproveError {
    NotWaiting,
    Removed,
    NoCragsAsked,
    Internal(String),
}

impl From<rusqlite::Error> for ApproveError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

/// Who is asking to be a crag admin.
#[derive(Clone, Copy)]
pub enum Asker<'a> {
    /// A signed-in regular user.
    Member(&'a str),
    /// Someone on the waiting list, with the token their sign-in answer gave them.
    Token(&'a str),
}

fn clean_name(name: Option<&str>) -> Option<String> {
    let n: String = name?.chars().filter(|c| !c.is_control()).collect();
    let n: String = n.trim().chars().take(MAX_NAME_CHARS).collect();
    let n = n.trim_end().to_string();
    (!n.is_empty()).then_some(n)
}

impl Accounts {
    /// Puts a verified address that isn't invited on the waiting list (or counts
    /// another try) and returns a fresh waiting-list token. None: removed, or
    /// actually invited, so nothing is recorded.
    pub fn add_to_waitlist(
        &self,
        email: &str,
        name: Option<&str>,
        via: Via,
    ) -> Result<Option<String>> {
        self.add_to_waitlist_at(email, name, via, now_unix())
    }

    pub(crate) fn add_to_waitlist_at(
        &self,
        email: &str,
        name: Option<&str>,
        via: Via,
        now: i64,
    ) -> Result<Option<String>> {
        let Some(email) = normalize_email(email) else {
            return Ok(None);
        };
        let token = random_hex::<32>()?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let role: Option<String> = tx
            .query_row(
                "SELECT role FROM users WHERE email = ?1",
                params![email],
                |r| r.get(0),
            )
            .optional()?;
        if role.is_some() {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO waitlist (email, name, via, first_unix, last_unix, tries, token_sha256, token_expires_unix) \
             VALUES (?1, ?2, ?3, ?4, ?4, 1, ?5, ?6) \
             ON CONFLICT(email) DO UPDATE SET name = COALESCE(?2, name), via = ?3, last_unix = ?4, \
             tries = tries + 1, token_sha256 = ?5, token_expires_unix = ?6",
            params![email, clean_name(name), via.as_str(), now, sha_hex(&token), now + TOKEN_TTL_S],
        )?;
        // A full list drops whoever has been quiet longest and asked for nothing.
        tx.execute(
            "DELETE FROM waitlist WHERE email IN (SELECT email FROM waitlist \
             WHERE request_unix IS NULL ORDER BY last_unix ASC \
             LIMIT MAX(0, (SELECT COUNT(*) FROM waitlist) - ?1))",
            params![MAX_WAITING],
        )?;
        tx.commit()?;
        Ok(Some(token))
    }

    /// The email a waiting-list token belongs to, while it works.
    pub fn waitlist_token_email(&self, token: &str, now: i64) -> rusqlite::Result<Option<String>> {
        let t = token.trim().to_ascii_lowercase();
        if t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        self.conn()
            .query_row(
                "SELECT email FROM waitlist WHERE token_sha256 = ?1 AND token_expires_unix > ?2",
                params![sha_hex(&t), now],
                |r| r.get(0),
            )
            .optional()
    }

    /// Records a request to be a crag admin: `crags` are pack area uuids (the
    /// caller checks them against the pack). Asking again replaces the request.
    pub fn request_crag_admin(
        &self,
        asker: Asker,
        crags: &[String],
        note: &str,
    ) -> Result<String, RequestError> {
        self.request_crag_admin_at(asker, crags, note, now_unix())
    }

    pub(crate) fn request_crag_admin_at(
        &self,
        asker: Asker,
        crags: &[String],
        note: &str,
        now: i64,
    ) -> Result<String, RequestError> {
        let mut crags: Vec<String> = crags
            .iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        crags.sort();
        crags.dedup();
        let note: String = note
            .trim()
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .collect();
        if crags.len() > MAX_REQUEST_CRAGS {
            return Err(RequestError::Bad(format!(
                "pick at most {MAX_REQUEST_CRAGS} crags"
            )));
        }
        if note.chars().count() > MAX_NOTE_CHARS {
            return Err(RequestError::Bad(format!(
                "keep the note under {MAX_NOTE_CHARS} characters"
            )));
        }
        if crags.is_empty() && note.is_empty() {
            return Err(RequestError::Bad(
                "pick a crag, or say which ones in the note".into(),
            ));
        }
        let crags_json =
            serde_json::to_string(&crags).map_err(|e| RequestError::Internal(e.to_string()))?;
        match asker {
            Asker::Token(t) => {
                let email = self
                    .waitlist_token_email(t, now)?
                    .ok_or(RequestError::Unknown)?;
                self.conn().execute(
                    "UPDATE waitlist SET request_crags = ?2, request_note = ?3, request_unix = ?4 WHERE email = ?1",
                    params![email, crags_json, note, now],
                )?;
                Ok(email)
            }
            Asker::Member(email) => {
                let conn = self.conn();
                let role: Option<String> = conn
                    .query_row(
                        "SELECT role FROM users WHERE email = ?1",
                        params![email],
                        |r| r.get(0),
                    )
                    .optional()?;
                match role.as_deref().map(str::parse::<Role>) {
                    Some(Ok(Role::Regular)) => {}
                    Some(Ok(_)) => return Err(RequestError::AlreadyEditor),
                    _ => return Err(RequestError::Unknown),
                }
                conn.execute(
                    "INSERT INTO waitlist (email, via, first_unix, last_unix, tries, request_crags, request_note, request_unix) \
                     VALUES (?1, 'app', ?2, ?2, 0, ?3, ?4, ?2) \
                     ON CONFLICT(email) DO UPDATE SET request_crags = ?3, request_note = ?4, request_unix = ?2",
                    params![email, now, crags_json, note],
                )?;
                Ok(email.to_string())
            }
        }
    }

    /// Who is waiting, and regular users who asked to be crag admins, newest first.
    /// Leaves out people since removed, and invited people who asked for nothing
    /// or are crag admins already.
    pub fn waitlist(&self) -> Result<Vec<Waiting>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT w.email, w.name, w.via, w.first_unix, w.last_unix, w.tries, u.role, \
             w.request_crags, w.request_note, w.request_unix \
             FROM waitlist w LEFT JOIN users u ON u.email = w.email \
             WHERE u.role IS NULL OR (u.role = 'regular' AND w.request_unix IS NOT NULL) \
             ORDER BY COALESCE(w.request_unix, w.last_unix) DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let role: Option<String> = r.get(6)?;
            let crags: Option<String> = r.get(7)?;
            let unix: Option<i64> = r.get(9)?;
            Ok(Waiting {
                email: r.get(0)?,
                name: r.get(1)?,
                via: r.get(2)?,
                first_unix: r.get(3)?,
                last_unix: r.get(4)?,
                tries: r.get(5)?,
                role: role.and_then(|r| r.parse().ok()),
                request: unix.map(|unix| CragRequest {
                    crags: crags
                        .and_then(|c| serde_json::from_str(&c).ok())
                        .unwrap_or_default(),
                    note: r
                        .get::<_, Option<String>>(8)
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    unix,
                }),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Lets someone in from the list: as regular, or as crag admin of the crags
    /// they asked for. Takes them off the list. Returns their email.
    pub fn approve(&self, by: By, email: &str, role: Role) -> Result<String, ApproveError> {
        let email = normalize_email(email).ok_or(ApproveError::NotWaiting)?;
        let (crags, had): (Option<String>, Option<String>) = {
            let conn = self.conn();
            let row: Option<(Option<String>, Option<i64>)> = conn
                .query_row(
                    "SELECT request_crags, request_unix FROM waitlist WHERE email = ?1",
                    params![email],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (crags, _) = row.ok_or(ApproveError::NotWaiting)?;
            let had = conn
                .query_row(
                    "SELECT role FROM users WHERE email = ?1",
                    params![email],
                    |r| r.get(0),
                )
                .optional()?;
            (crags, had)
        };
        match had.as_deref() {
            Some(REMOVED) => return Err(ApproveError::Removed),
            Some(r) if r != "regular" => {
                // Already an editor: nothing to give.
                self.conn()
                    .execute("DELETE FROM waitlist WHERE email = ?1", params![email])?;
                return Ok(email);
            }
            _ => {}
        }
        let crags: Vec<String> = crags
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default();
        if role == Role::CragAdmin && crags.is_empty() {
            return Err(ApproveError::NoCragsAsked);
        }
        let role = if role == Role::SuperAdmin {
            Role::Regular
        } else {
            role
        };
        let internal = |e: crate::accounts::UsersError| ApproveError::Internal(e.to_string());
        self.set_role(by, &email, role).map_err(internal)?;
        if role == Role::CragAdmin {
            self.set_areas(by, &email, &crags).map_err(internal)?;
        }
        self.conn()
            .execute("DELETE FROM waitlist WHERE email = ?1", params![email])?;
        Ok(email)
    }

    /// Takes someone off the list (or drops a regular user's request).
    pub fn dismiss(&self, email: &str) -> Result<bool> {
        let Some(email) = normalize_email(email) else {
            return Ok(false);
        };
        Ok(self
            .conn()
            .execute("DELETE FROM waitlist WHERE email = ?1", params![email])?
            > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FRIEND, PERRY};

    const NEW: &str = "new@example.com";

    const CRAG: &str = "crag@example.com";

    const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";

    const AREA2: &str = "1c8b1f4d-3a2f-4d9b-8e7c-4b2d7f3a5c21";

    const T0: i64 = 1_800_000_000;

    fn accounts() -> Accounts {
        let a = Accounts::open(
            std::path::Path::new(":memory:"),
            &[PERRY.into(), FRIEND.into(), CRAG.into()],
            &[PERRY.into()],
        )
        .unwrap();
        a.set_role(a.by(PERRY), CRAG, Role::CragAdmin).unwrap();
        a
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
    fn strangers_are_listed_once_and_counted() {
        let a = accounts();
        let t1 = a
            .add_to_waitlist_at("New@Example.com", Some("Sam Climber"), Via::Google, T0)
            .unwrap()
            .unwrap();
        let t2 = a
            .add_to_waitlist_at(NEW, None, Via::Email, T0 + 60)
            .unwrap()
            .unwrap();
        assert_ne!(t1, t2);
        let w = a.waitlist().unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].email, NEW);
        assert_eq!(
            w[0].name.as_deref(),
            Some("Sam Climber"),
            "a later try without a name keeps it"
        );
        assert_eq!(
            (w[0].tries, w[0].first_unix, w[0].last_unix),
            (2, T0, T0 + 60)
        );
        assert_eq!(w[0].via, "email");
        assert_eq!(w[0].role, None);
        // Only the newest token works, and only for an hour.
        assert_eq!(a.waitlist_token_email(&t1, T0 + 61).unwrap(), None);
        assert_eq!(
            a.waitlist_token_email(&t2, T0 + 61).unwrap().as_deref(),
            Some(NEW)
        );
        assert_eq!(
            a.waitlist_token_email(&t2, T0 + 60 + TOKEN_TTL_S).unwrap(),
            None
        );
        let stored: String = a
            .conn()
            .query_row("SELECT token_sha256 FROM waitlist", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, sha_hex(&t2), "only the token's hash is kept");
    }

    #[test]
    fn removed_and_invited_people_never_join_the_list() {
        let a = accounts();
        a.remove_user(a.by(PERRY), FRIEND).unwrap();
        assert_eq!(
            a.add_to_waitlist_at(FRIEND, None, Via::Google, T0).unwrap(),
            None
        );
        assert_eq!(
            a.add_to_waitlist_at(CRAG, None, Via::Google, T0).unwrap(),
            None
        );
        assert_eq!(
            a.add_to_waitlist_at("not an email", None, Via::Google, T0)
                .unwrap(),
            None
        );
        let left = a.waitlist().unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn names_are_trimmed_and_capped() {
        let a = accounts();
        let long = format!("  {}\u{7}x  ", "a".repeat(200));
        a.add_to_waitlist_at(NEW, Some(&long), Via::Google, T0)
            .unwrap();
        let n = a.waitlist().unwrap()[0].name.clone().unwrap();
        assert_eq!(n.chars().count(), MAX_NAME_CHARS);
        assert!(!n.contains('\u{7}'));
        a.add_to_waitlist_at("b@example.com", Some("   "), Via::Google, T0)
            .unwrap();
        assert_eq!(
            a.waitlist()
                .unwrap()
                .iter()
                .find(|w| w.email == "b@example.com")
                .unwrap()
                .name,
            None
        );
    }

    #[test]
    fn a_waiting_stranger_asks_to_be_a_crag_admin_and_is_let_in_with_those_crags() {
        let a = accounts();
        let t = a
            .add_to_waitlist_at(NEW, None, Via::Google, T0)
            .unwrap()
            .unwrap();
        let email = a
            .request_crag_admin_at(
                Asker::Token(&t),
                &[AREA.into(), AREA.into(), AREA2.into()],
                " I climb there ",
                T0 + 5,
            )
            .unwrap();
        assert_eq!(email, NEW);
        let w = &a.waitlist().unwrap()[0];
        let r = w.request.as_ref().unwrap();
        let mut want = vec![AREA.to_string(), AREA2.to_string()];
        want.sort();
        assert_eq!(
            (r.crags.clone(), r.note.as_str(), r.unix),
            (want.clone(), "I climb there", T0 + 5)
        );
        assert_eq!(a.approve(a.by(PERRY), NEW, Role::CragAdmin).unwrap(), NEW);
        assert_eq!(role(&a, NEW).as_deref(), Some("crag_admin"));
        let areas: Vec<String> = a
            .conn()
            .prepare(
                "SELECT area_uuid FROM user_areas \
                 WHERE user_id = (SELECT id FROM users WHERE email = ?1) ORDER BY area_uuid",
            )
            .unwrap()
            .query_map(params![NEW], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(areas, want, "scoped to the crags they asked for");
        assert!(a.waitlist().unwrap().is_empty(), "off the list");
        assert_eq!(
            a.approve(a.by(PERRY), NEW, Role::Regular),
            Err(ApproveError::NotWaiting)
        );
    }

    #[test]
    fn a_regular_user_asks_from_the_app() {
        let a = accounts();
        a.request_crag_admin_at(Asker::Member(FRIEND), &[AREA.into()], "", T0)
            .unwrap();
        let w = a.waitlist().unwrap();
        assert_eq!(
            (w[0].email.as_str(), w[0].role, w[0].via.as_str()),
            (FRIEND, Some(Role::Regular), "app")
        );
        assert_eq!(
            a.request_crag_admin_at(Asker::Member(CRAG), &[AREA.into()], "", T0),
            Err(RequestError::AlreadyEditor)
        );
        a.approve(a.by(PERRY), FRIEND, Role::CragAdmin).unwrap();
        assert_eq!(role(&a, FRIEND).as_deref(), Some("crag_admin"));
    }

    #[test]
    fn requests_are_checked() {
        let a = accounts();
        let t = a
            .add_to_waitlist_at(NEW, None, Via::Google, T0)
            .unwrap()
            .unwrap();
        let ask = |crags: &[String], note: &str| {
            a.request_crag_admin_at(Asker::Token(&t), crags, note, T0 + 1)
        };
        assert!(matches!(ask(&[], "  "), Err(RequestError::Bad(_))));
        assert!(matches!(
            ask(&[], &"x".repeat(MAX_NOTE_CHARS + 1)),
            Err(RequestError::Bad(_))
        ));
        let many: Vec<String> = (0..=MAX_REQUEST_CRAGS)
            .map(|i| format!("area-{i}"))
            .collect();
        assert!(matches!(ask(&many, ""), Err(RequestError::Bad(_))));
        assert!(
            ask(&[], "Devil's Lake, not sure which wall").is_ok(),
            "a note alone will do"
        );
        assert_eq!(
            a.request_crag_admin_at(Asker::Token(&"0".repeat(64)), &[AREA.into()], "", T0),
            Err(RequestError::Unknown)
        );
        assert_eq!(
            a.request_crag_admin_at(Asker::Token(&t), &[AREA.into()], "", T0 + TOKEN_TTL_S),
            Err(RequestError::Unknown),
            "the token runs out"
        );
        // A request with no crags can be let in as regular, not as crag admin.
        assert_eq!(
            a.approve(a.by(PERRY), NEW, Role::CragAdmin),
            Err(ApproveError::NoCragsAsked)
        );
        a.approve(a.by(PERRY), NEW, Role::Regular).unwrap();
        assert_eq!(role(&a, NEW).as_deref(), Some("regular"));
    }

    #[test]
    fn invited_people_drop_off_the_list_and_removed_ones_stay_out() {
        let a = accounts();
        a.add_to_waitlist_at(NEW, None, Via::Google, T0).unwrap();
        a.add_to_waitlist_at("gone@example.com", None, Via::Google, T0)
            .unwrap();
        // Invited another way (People list, invite link): no longer waiting.
        a.set_role(a.by(PERRY), NEW, Role::Regular).unwrap();
        a.set_role(a.by(PERRY), "gone@example.com", Role::Regular)
            .unwrap();
        a.remove_user(a.by(PERRY), "gone@example.com").unwrap();
        let left = a.waitlist().unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(
            a.approve(a.by(PERRY), "gone@example.com", Role::Regular),
            Err(ApproveError::Removed)
        );
        assert!(a.dismiss(NEW).unwrap());
        assert!(!a.dismiss(NEW).unwrap());
    }

    #[test]
    fn a_full_list_drops_the_quietest_who_asked_for_nothing() {
        let a = accounts();
        let t = a
            .add_to_waitlist_at("asker@example.com", None, Via::Google, T0)
            .unwrap()
            .unwrap();
        a.request_crag_admin_at(Asker::Token(&t), &[AREA.into()], "", T0)
            .unwrap();
        for i in 0..MAX_WAITING {
            a.add_to_waitlist_at(&format!("p{i}@example.com"), None, Via::Email, T0 + 1 + i)
                .unwrap();
        }
        let w = a.waitlist().unwrap();
        assert_eq!(w.len() as i64, MAX_WAITING);
        assert!(
            w.iter().any(|x| x.email == "asker@example.com"),
            "requests are kept"
        );
        assert!(
            !w.iter().any(|x| x.email == "p0@example.com"),
            "the quietest went"
        );
    }
}
