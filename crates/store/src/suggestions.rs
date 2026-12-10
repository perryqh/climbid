//! Lines suggested by climbers, waiting for a crag admin, in SQLite, and their
//! photos on disk.

use crate::capture::NewCapture;
use anyhow::{Context, Result};
use climbid_engine_topo::db::{Person, UserId};
use climbid_engine_topo::format::Line;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Suggestions one account may have waiting for review. Each keeps a photo of up
/// to 15 MB, so this bounds what one account can put on the disk (about 300 MB).
pub const MAX_PENDING_PER_ACCOUNT: i64 = 20;

/// What storing a pending suggestion did.
#[derive(Debug, PartialEq, Eq)]
pub enum Added {
    New,
    /// One with this id is already there (a retry); nothing changed.
    Again,
    /// The suggester already has [`MAX_PENDING_PER_ACCOUNT`] waiting.
    TooMany,
}

/// Pending suggestions in SQLite, and their photos as `<photos>/<id>.jpg`.
pub struct Suggestions {
    db: Mutex<Connection>,
    /// None: no keep folder, so only editors' suggestions (applied at once) are taken.
    photos: Option<PathBuf>,
}

/// One suggestion as the list shows it.
#[derive(Debug, Serialize, PartialEq)]
pub struct Suggestion {
    /// Also the reference photo's id once approved.
    pub id: String,
    pub created_unix: i64,
    /// Goes out as their address, or as a deleted account.
    #[serde(serialize_with = "crate::accounts::email_or_deleted")]
    pub suggester: Person,
    pub request_id: String,
    /// What identify answered: match, `no_match` or `no_coverage`.
    pub answer: String,
    pub area_uuid: Option<String>,
    /// Filled from the pack when the server has one.
    pub area_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
    /// Climbs whose lines the climber drew or changed. The others are Identify's
    /// own guesses, kept on the photo but never spread as canonical. None: a
    /// suggestion from before this was recorded, where every line counts.
    pub edited: Option<Vec<String>>,
    /// How the climber made each line they drew, by climb uuid, when the page
    /// said (see `store::CLIENT_LINE_METHODS`). Recorded on approval.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub methods: BTreeMap<String, String>,
    /// Why it was sent, when the page says: `new_view` is a photo Identify matched
    /// only just (a new angle or new light), offered as a reference photo with
    /// Identify's own lines on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// pending, approved or rejected.
    pub state: String,
    pub decided_unix: Option<i64>,
    pub decided_by: Option<String>,
    /// Where the photo was taken, to find its wall when it has no area.
    #[serde(skip)]
    pub gps: Option<[f64; 2]>,
}

/// What's kept to apply a suggestion later.
pub struct Pending {
    pub capture: NewCapture,
    pub lines: Vec<Line>,
    pub edited: Option<Vec<String>>,
    pub methods: BTreeMap<String, String>,
    pub suggester: Person,
}

/// The licence a climber grants for lines they draw, as the page shows it.
/// The pages carry this exact text (tests check), so change both together and
/// bump [`LICENCE_VERSION`]: a grant is to the text of its version.
pub const LICENCE_TEXT: &str = "ClimbID may use, change and share the lines I draw, free and forever, \
     including in paid features and in open data such as OpenBeta. My photo stays inside ClimbID. \
     I keep my own rights to my lines too.";

/// Names [`LICENCE_TEXT`] in each grant. Earlier versions' texts stay in git.
pub const LICENCE_VERSION: &str = "lines-v1";

impl Suggestions {
    /// Where pending suggestions' photos go, if this server keeps them.
    pub fn photo_dir(&self) -> Option<&Path> {
        self.photos.as_deref()
    }

    pub fn open(db: &std::path::Path, photos: Option<PathBuf>) -> Result<Self> {
        // In the one database file, so people are `users(id)`.
        let conn = climbid_engine_topo::db::open(db)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS suggestions (
               id           TEXT PRIMARY KEY,
               created_unix INTEGER NOT NULL,
               suggester    INTEGER NOT NULL REFERENCES users(id),
               request_id   TEXT NOT NULL,
               answer       TEXT NOT NULL,
               area_uuid    TEXT,
               capture      TEXT NOT NULL,
               width        INTEGER NOT NULL,
               height       INTEGER NOT NULL,
               lines        TEXT NOT NULL,
               state        TEXT NOT NULL,
               decided_unix INTEGER,
               decided_by   INTEGER REFERENCES users(id),
               -- Which lines the climber drew or changed (JSON list).
               edited       TEXT,
               -- Why it was sent (`new_view`), when the page said.
               reason       TEXT,
               -- How each line was made (JSON object), when the page said.
               methods      TEXT
             );
             CREATE INDEX IF NOT EXISTS suggestions_suggester ON suggestions(suggester);
             -- Each climber's licence for the lines they sent with a photo, kept
             -- after the suggestion is decided.
             CREATE TABLE IF NOT EXISTS licence_grants (
               photo_id   TEXT NOT NULL,
               user_id    INTEGER NOT NULL REFERENCES users(id),
               licence    TEXT NOT NULL,
               at_unix    INTEGER NOT NULL,
               PRIMARY KEY (photo_id, user_id)
             );",
        )?;
        // A claim left behind by a restart mid-approval: waiting again. Applying
        // is safe to repeat (the photo is saved by content, the lines replaced).
        conn.execute(
            "UPDATE suggestions SET state = 'pending', decided_by = NULL WHERE state = 'applying'",
            [],
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            photos,
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn keeps_photos(&self) -> bool {
        self.photos.is_some()
    }

    fn photo_path(&self, id: &str) -> Option<PathBuf> {
        self.photos.as_ref().map(|d| d.join(format!("{id}.jpg")))
    }

    /// Stores a pending suggestion and its photo, unless it's a retry or the
    /// suggester has too many waiting already.
    pub fn add(&self, s: &Suggestion, capture: &NewCapture, photo: &[u8]) -> Result<Added> {
        let path = self
            .photo_path(&s.id)
            .context("no folder for suggestion photos")?;
        let conn = self.conn();
        let have: Option<String> = conn
            .query_row("SELECT id FROM suggestions WHERE id = ?1", [&s.id], |r| {
                r.get(0)
            })
            .optional()?;
        if have.is_some() {
            return Ok(Added::Again);
        }
        let waiting: i64 = conn.query_row(
            "SELECT COUNT(*) FROM suggestions \
             WHERE suggester = ?1 AND state = 'pending'",
            [s.suggester.id],
            |r| r.get(0),
        )?;
        if waiting >= MAX_PENDING_PER_ACCOUNT {
            return Ok(Added::TooMany);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("jpg.tmp");
        std::fs::write(&tmp, photo)?;
        std::fs::rename(&tmp, &path)?;
        conn.execute(
            "INSERT INTO suggestions (id, created_unix, suggester, request_id, answer, area_uuid,
                                      capture, width, height, lines, state, edited, reason,
                                      methods)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                     ?10, 'pending', ?11, ?12, ?13)",
            params![
                s.id,
                s.created_unix,
                s.suggester.id,
                s.request_id,
                s.answer,
                s.area_uuid,
                serde_json::to_string(capture)?,
                s.width,
                s.height,
                serde_json::to_string(&s.lines)?,
                s.edited.as_ref().map(serde_json::to_string).transpose()?,
                s.reason,
                (!s.methods.is_empty())
                    .then(|| serde_json::to_string(&s.methods))
                    .transpose()?,
            ],
        )?;
        Ok(Added::New)
    }

    /// Newest first; decided ones too when `all`.
    pub fn list(&self, all: bool) -> Result<Vec<Suggestion>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.created_unix, u.email, s.request_id, s.answer,
                    s.area_uuid, s.width, s.height, s.lines, s.state, s.decided_unix,
                    CASE WHEN s.decided_by IS NULL THEN NULL ELSE COALESCE(d.email, ?2) END,
                    s.capture, s.edited, s.reason, s.methods, s.suggester
             FROM suggestions s
             JOIN users u ON u.id = s.suggester
             LEFT JOIN users d ON d.id = s.decided_by
             WHERE ?1 OR s.state = 'pending'
             ORDER BY s.created_unix DESC, s.rowid DESC LIMIT 200",
        )?;
        let rows = stmt.query_map(params![all, crate::accounts::DELETED_ACCOUNT], |r| {
            let lines: String = r.get(8)?;
            let capture: String = r.get(12)?;
            let edited: Option<String> = r.get(13)?;
            let methods: Option<String> = r.get(15)?;
            let gps = serde_json::from_str::<NewCapture>(&capture)
                .ok()
                .and_then(|c| c.lat.zip(c.lng))
                .map(|(a, b)| [a, b]);
            Ok(Suggestion {
                gps,
                id: r.get(0)?,
                created_unix: r.get(1)?,
                suggester: Person {
                    id: r.get(16)?,
                    email: r.get(2)?,
                },
                request_id: r.get(3)?,
                answer: r.get(4)?,
                area_uuid: r.get(5)?,
                area_name: None,
                width: r.get(6)?,
                height: r.get(7)?,
                lines: serde_json::from_str(&lines).unwrap_or_default(),
                edited: edited.and_then(|e| serde_json::from_str(&e).ok()),
                methods: methods
                    .and_then(|m| serde_json::from_str(&m).ok())
                    .unwrap_or_default(),
                reason: r.get(14)?,
                state: r.get(9)?,
                decided_unix: r.get(10)?,
                decided_by: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// A pending suggestion's capture details and lines (also while it's being
    /// approved, so a second decision gets a conflict rather than "not found").
    pub fn pending(&self, id: &str) -> Result<Option<Pending>> {
        type Row = (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            UserId,
        );
        let row: Option<Row> = self
            .conn()
            .query_row(
                "SELECT s.capture, s.lines, s.edited, u.email, s.methods, s.suggester
                 FROM suggestions s
                 JOIN users u ON u.id = s.suggester
                 WHERE s.id = ?1 AND s.state IN ('pending', 'applying')",
                [id],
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
            .optional()?;
        let Some((capture, lines, edited, email, methods, id)) = row else {
            return Ok(None);
        };
        Ok(Some(Pending {
            capture: serde_json::from_str(&capture)?,
            lines: serde_json::from_str(&lines)?,
            edited: edited.map(|e| serde_json::from_str(&e)).transpose()?,
            methods: methods
                .map(|m| serde_json::from_str(&m))
                .transpose()?
                .unwrap_or_default(),
            suggester: Person { id, email },
        }))
    }

    /// The photo of a pending suggestion, or of one being approved right now.
    pub fn photo(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let pending: Option<String> = self
            .conn()
            .query_row(
                "SELECT id FROM suggestions WHERE id = ?1 AND state IN ('pending', 'applying')",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let (Some(_), Some(path)) = (pending, self.photo_path(id)) else {
            return Ok(None);
        };
        match std::fs::read(path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// "Delete my data" for `email`: deletes its pending suggestions, their
    /// photos and the licence grants for them. Decided ones stay (an approved
    /// one's photo and lines are a reference photo now), as do the grants for
    /// lines in use (given for good); they stop naming the person when the
    /// account's users row is retired. Returns how many pending went.
    pub fn forget(&self, user: UserId) -> Result<usize> {
        let mut conn = self.conn();
        let pending: Vec<String> = conn
            .prepare("SELECT id FROM suggestions WHERE suggester = ?1 AND state = 'pending'")?
            .query_map([user], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in &pending {
            if let Some(path) = self.photo_path(id) {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(e).with_context(|| format!("deleting {}", path.display()));
                    }
                }
            }
        }
        let tx = conn.transaction()?;
        for id in &pending {
            tx.execute(
                "DELETE FROM licence_grants WHERE photo_id = ?1 AND user_id = ?2",
                params![id, user],
            )?;
        }
        tx.execute(
            "DELETE FROM suggestions WHERE suggester = ?1 AND state = 'pending'",
            [user],
        )?;
        tx.commit()?;
        Ok(pending.len())
    }

    /// Records `user`'s grant of `licence` for the lines sent with photo `id`.
    /// A retry of the same photo keeps the first grant's time.
    pub fn grant(&self, id: &str, user: UserId, licence: &str) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO licence_grants (photo_id, user_id, licence, at_unix)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, user, licence, crate::clock::now_unix()],
        )?;
        Ok(())
    }

    /// The grants for photo `id`'s lines: (email, licence).
    pub fn grants(&self, id: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT COALESCE(u.email, ?2), g.licence FROM licence_grants g
             JOIN users u ON u.id = g.user_id WHERE g.photo_id = ?1 ORDER BY 1",
        )?;
        let rows = q
            .query_map(params![id, crate::accounts::DELETED_ACCOUNT], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Claims a pending suggestion for approval, so nobody else can approve or
    /// reject it while its lines are applied. False when it isn't pending (already
    /// decided, or another admin got there first). Follow with [`Self::approved`]
    /// or, if applying failed, [`Self::release`].
    pub fn claim(&self, id: &str, by: UserId) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE suggestions SET state = 'applying', decided_by = ?2
             WHERE id = ?1 AND state = 'pending'",
            params![id, by],
        )?;
        Ok(n == 1)
    }

    /// Puts a claimed suggestion back to waiting, after applying it failed.
    pub fn release(&self, id: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE suggestions SET state = 'pending', decided_by = NULL
             WHERE id = ?1 AND state = 'applying'",
            [id],
        )?;
        Ok(n == 1)
    }

    /// Records the approval of a claimed suggestion and deletes its pending photo,
    /// which now lives with the reference photos.
    pub fn approved(&self, id: &str, by: UserId) -> Result<bool> {
        self.decide_from(id, by, "approved", "applying")
    }

    /// Rejects a pending suggestion and deletes its photo. False when it isn't
    /// pending, including while someone is approving it.
    pub fn reject(&self, id: &str, by: UserId) -> Result<bool> {
        let done = self.decide_from(id, by, "rejected", "pending")?;
        if done {
            // Its lines are never used, so the grant for them goes with the photo.
            self.conn()
                .execute("DELETE FROM licence_grants WHERE photo_id = ?1", [id])?;
        }
        Ok(done)
    }

    /// Records the decision and deletes the pending photo.
    pub fn decide_from(&self, id: &str, by: UserId, state: &str, from: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE suggestions SET state = ?2, decided_unix = ?3, decided_by = ?4
             WHERE id = ?1 AND state = ?5",
            params![id, state, crate::clock::now_unix(), by, from],
        )?;
        if n == 1
            && let Some(path) = self.photo_path(id)
        {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("deleting {}", path.display())),
            }
        }
        Ok(n == 1)
    }
}

/// For tests: the id of the user signed in as `email`, added if they aren't one yet.
#[cfg(any(test, feature = "testing"))]
impl Suggestions {
    pub fn uid(&self, email: &str) -> UserId {
        climbid_engine_topo::db::add_test_user(&self.conn(), email)
            .unwrap()
            .id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the store with the people these tests act as in its users table.
    fn open_with_people(db: &std::path::Path, photos: Option<PathBuf>) -> Suggestions {
        let s = Suggestions::open(db, photos).unwrap();
        for e in [
            "crag@example.com",
            "friend@example.com",
            "one@example.com",
            "other@example.com",
            "two@example.com",
        ] {
            climbid_engine_topo::db::add_test_user(&s.conn(), e).unwrap();
        }
        // `person` below counts on this order.
        assert_eq!(s.uid("friend@example.com"), UserId(2));
        assert_eq!(s.uid("other@example.com"), UserId(4));
        s
    }

    /// One of [`open_with_people`]'s people, by their row and address.
    fn person(id: i64, email: &str) -> Person {
        Person {
            id: UserId(id),
            email: Some(email.into()),
        }
    }

    fn suggestion(id: &str) -> Suggestion {
        Suggestion {
            id: id.into(),
            created_unix: crate::clock::now_unix(),
            suggester: person(2, "friend@example.com"),
            request_id: "3f9c2a7e61b04d0c".into(),
            answer: "no_match".into(),
            area_uuid: None,
            area_name: None,
            width: 64,
            height: 48,
            lines: vec![],
            edited: Some(vec![]),
            methods: BTreeMap::new(),
            reason: None,
            state: "pending".into(),
            decided_unix: None,
            decided_by: None,
            gps: None,
        }
    }

    fn capture() -> NewCapture {
        NewCapture {
            client_id: "k3x9q2m7".into(),
            captured_at_millis: 1_764_806_400_000,
            ..Default::default()
        }
    }

    #[test]
    fn an_account_may_have_twenty_waiting_and_a_decision_frees_a_place() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = open_with_people(&dir.path().join("s.db"), Some(photos.clone()));
        for i in 0..MAX_PENDING_PER_ACCOUNT {
            assert_eq!(
                s.add(&suggestion(&format!("s{i}")), &capture(), b"\xFF\xD8\xFFa")
                    .unwrap(),
                Added::New,
                "{i}"
            );
        }
        assert_eq!(
            s.add(&suggestion("one-more"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::TooMany
        );
        assert!(!photos.join("one-more.jpg").exists(), "nothing written");
        assert_eq!(
            s.list(false).unwrap().len(),
            MAX_PENDING_PER_ACCOUNT as usize
        );
        // A retry of one already waiting isn't a new one, so it's still fine.
        assert_eq!(
            s.add(&suggestion("s0"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::Again
        );
        // Someone else isn't held up.
        let mut theirs = suggestion("theirs");
        theirs.suggester = person(4, "other@example.com");
        assert_eq!(
            s.add(&theirs, &capture(), b"\xFF\xD8\xFFa").unwrap(),
            Added::New
        );
        // Once one is decided (either way), there's room again.
        assert!(s.reject("s0", s.uid("crag@example.com")).unwrap());
        assert_eq!(
            s.add(&suggestion("one-more"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
    }

    #[test]
    fn stores_lists_and_deletes_the_photo_once_decided() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = open_with_people(&dir.path().join("s.db"), Some(photos.clone()));
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::Again
        );
        assert_eq!(
            s.add(&suggestion("b"), &capture(), b"\xFF\xD8\xFFb")
                .unwrap(),
            Added::New
        );
        assert_eq!(s.list(false).unwrap().len(), 2);
        assert_eq!(
            s.photo("a").unwrap().as_deref(),
            Some(&b"\xFF\xD8\xFFa"[..])
        );
        assert!(s.pending("a").unwrap().is_some());

        assert!(s.reject("a", s.uid("crag@example.com")).unwrap());
        assert!(!s.reject("a", s.uid("crag@example.com")).unwrap());
        assert!(!s.claim("a", s.uid("crag@example.com")).unwrap());
        assert!(!s.approved("a", s.uid("crag@example.com")).unwrap());
        assert!(!photos.join("a.jpg").exists());
        assert_eq!(s.photo("a").unwrap(), None);
        assert!(s.pending("a").unwrap().is_none());
        let open: Vec<_> = s.list(false).unwrap().into_iter().map(|x| x.id).collect();
        assert_eq!(open, vec!["b".to_string()]);
        let all = s.list(true).unwrap();
        let a = all.iter().find(|x| x.id == "a").unwrap();
        assert_eq!(a.state, "rejected");
        assert_eq!(a.decided_by.as_deref(), Some("crag@example.com"));
    }

    #[test]
    fn without_a_keep_folder_nothing_pending_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let s = open_with_people(&dir.path().join("s.db"), None);
        assert!(!s.keeps_photos());
        assert!(s.add(&suggestion("a"), &capture(), b"x").is_err());
        let left = s.list(true).unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_new_view_keeps_its_reason_and_others_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        let s = open_with_people(&db, Some(photos.clone()));
        s.add(&suggestion("old"), &capture(), b"\xFF\xD8\xFFo")
            .unwrap();
        let mut offered = suggestion("offered");
        offered.answer = "match".into();
        offered.reason = Some("new_view".into());
        assert_eq!(
            s.add(&offered, &capture(), b"\xFF\xD8\xFFv").unwrap(),
            Added::New
        );
        let reason = |s: &Suggestions, id: &str| {
            s.list(true)
                .unwrap()
                .into_iter()
                .find(|x| x.id == id)
                .unwrap()
                .reason
        };
        assert_eq!(reason(&s, "old"), None);
        assert_eq!(reason(&s, "offered").as_deref(), Some("new_view"));
        // The list says why only when there is a reason.
        let listed = serde_json::to_value(s.list(true).unwrap()).unwrap();
        let by_id = |id: &str| {
            listed
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(by_id("offered")["reason"], "new_view");
        assert!(by_id("old").get("reason").is_none());
        drop(s);
        // Opening again doesn't add the column twice or lose the reason.
        let s = open_with_people(&db, Some(photos));
        assert_eq!(reason(&s, "offered").as_deref(), Some("new_view"));
        let columns: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('suggestions') WHERE name = 'reason'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(columns, 1);
    }

    #[test]
    fn a_claimed_suggestion_cant_be_claimed_or_rejected_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = open_with_people(&dir.path().join("s.db"), Some(photos.clone()));
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );

        // Approval without a claim records nothing.
        assert!(!s.approved("a", s.uid("one@example.com")).unwrap());
        assert!(s.claim("a", s.uid("one@example.com")).unwrap());
        // A second admin can neither claim nor reject it now...
        assert!(!s.claim("a", s.uid("two@example.com")).unwrap());
        assert!(!s.reject("a", s.uid("two@example.com")).unwrap());
        // ...but the photo and lines stay readable while it is applied,
        assert!(s.photo("a").unwrap().is_some());
        assert!(s.pending("a").unwrap().is_some());
        // and it drops out of the waiting list.
        let left = s.list(false).unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(s.list(true).unwrap()[0].state, "applying");

        // Applying failed: back to waiting, photo kept, anyone may decide.
        assert!(s.release("a").unwrap());
        assert!(!s.release("a").unwrap());
        let waiting = s.list(false).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].decided_by, None);
        assert!(photos.join("a.jpg").is_file());
        assert!(!s.approved("a", s.uid("one@example.com")).unwrap());

        // Claimed again and approved: the photo moves out, nothing more to decide.
        assert!(s.claim("a", s.uid("two@example.com")).unwrap());
        assert!(s.approved("a", s.uid("two@example.com")).unwrap());
        assert!(!s.approved("a", s.uid("two@example.com")).unwrap());
        assert!(!s.release("a").unwrap());
        assert!(!s.reject("a", s.uid("one@example.com")).unwrap());
        assert!(!photos.join("a.jpg").exists());
        let a = &s.list(true).unwrap()[0];
        assert_eq!(a.state, "approved");
        assert_eq!(a.decided_by.as_deref(), Some("two@example.com"));
    }

    #[test]
    fn a_claim_left_by_a_restart_is_waiting_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        let s = open_with_people(&db, Some(photos.clone()));
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
        assert_eq!(
            s.add(&suggestion("b"), &capture(), b"\xFF\xD8\xFFb")
                .unwrap(),
            Added::New
        );
        assert!(s.claim("a", s.uid("one@example.com")).unwrap());
        assert!(s.reject("b", s.uid("one@example.com")).unwrap());
        drop(s);

        let s = open_with_people(&db, Some(photos));
        let all = s.list(true).unwrap();
        let state = |id: &str| all.iter().find(|x| x.id == id).unwrap().state.clone();
        assert_eq!(state("a"), "pending");
        assert_eq!(state("b"), "rejected", "decided ones stay decided");
        assert_eq!(all.iter().find(|x| x.id == "a").unwrap().decided_by, None);
        assert!(s.claim("a", s.uid("two@example.com")).unwrap());
    }

    #[test]
    fn deleting_my_data_drops_waiting_photos_and_their_grants_and_retiring_unnames_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let s = open_with_people(&dir.path().join("s.db"), Some(dir.path().join("p")));
        for id in ["a", "b"] {
            assert_eq!(
                s.add(&suggestion(id), &capture(), b"\xFF\xD8\xFFa")
                    .unwrap(),
                Added::New
            );
            s.grant(id, s.uid("friend@example.com"), LICENCE_VERSION)
                .unwrap();
        }
        // A second grant for the same photo by the same person is the same grant.
        s.grant("a", s.uid("friend@example.com"), LICENCE_VERSION)
            .unwrap();
        // Someone else's grant on the same photo is theirs to keep.
        s.grant("a", s.uid("other@example.com"), LICENCE_VERSION)
            .unwrap();
        assert!(s.claim("b", s.uid("crag@example.com")).unwrap());
        assert!(s.approved("b", s.uid("crag@example.com")).unwrap());

        assert_eq!(s.forget(s.uid("friend@example.com")).unwrap(), 1);
        let pair = |e: &str| (e.to_string(), LICENCE_VERSION.to_string());
        assert_eq!(s.grants("a").unwrap(), vec![pair("other@example.com")]);
        // The approved photo's lines are in use, so the grant stays. It names
        // them only until their users row is retired, the last step of the delete.
        assert_eq!(s.grants("b").unwrap(), vec![pair("friend@example.com")]);
        s.conn()
            .execute(
                "UPDATE users SET email = NULL, role = 'retired' WHERE email = 'friend@example.com'",
                [],
            )
            .unwrap();
        assert_eq!(
            s.grants("b").unwrap(),
            vec![pair(crate::accounts::DELETED_ACCOUNT)]
        );
        let kept = s.list(true).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].suggester.email, None, "kept, without the name");
        assert_eq!(kept[0].decided_by.as_deref(), Some("crag@example.com"));
        // Nobody to forget: nothing happens.
        assert_eq!(s.forget(s.uid("friend@example.com")).unwrap(), 0);
    }

    #[test]
    fn line_methods_wait_with_the_suggestion_and_others_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        let s = open_with_people(&db, Some(photos.clone()));
        s.add(&suggestion("old"), &capture(), b"\xFF\xD8\xFFo")
            .unwrap();
        let mut with = suggestion("with");
        with.methods = [("local:left-crack".to_string(), "snapped".to_string())].into();
        s.add(&with, &capture(), b"\xFF\xD8\xFFm").unwrap();
        s.add(&suggestion("without"), &capture(), b"\xFF\xD8\xFFn")
            .unwrap();
        assert_eq!(s.pending("with").unwrap().unwrap().methods, with.methods);
        assert!(s.pending("without").unwrap().unwrap().methods.is_empty());
        assert!(s.pending("old").unwrap().unwrap().methods.is_empty());
        let listed = serde_json::to_value(s.list(true).unwrap()).unwrap();
        let by_id = |id: &str| {
            listed
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(
            by_id("with")["methods"],
            serde_json::json!({"local:left-crack": "snapped"})
        );
        assert!(by_id("without").get("methods").is_none());
        assert!(by_id("old").get("methods").is_none());
        // Stored as NULL, not "{}", when there are none.
        let raw: Option<String> = s
            .conn()
            .query_row(
                "SELECT methods FROM suggestions WHERE id = 'without'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw, None);
        drop(s);
        // Opening again doesn't add the column twice.
        let s = open_with_people(&db, Some(photos));
        assert_eq!(s.pending("with").unwrap().unwrap().methods, with.methods);
    }
}
