//! The annotations database: every photo's sidecar, its earlier versions, and
//! what the desk keeps about photos (display names, areas set by hand, deleted
//! photos, line origins and checks, who uploaded it). These tables live in the
//! server's one database file ([`crate::db`]); wherever they name a person they
//! hold a user id, and the structs here carry that user's email, looked up as
//! rows are read and written.
//!
//! Sidecars are stored as the same `climbid-engine/topo@1` JSON as before, byte
//! for byte, so validation and the format don't change. A save that replaces a
//! sidecar and keeps the old one in history, a delete that moves a sidecar into
//! the trash, and a restore are each one transaction.
//!
//! The older layout, a folder of `<id>.json` sidecars with `.history/` and
//! `.desk/{names.json,areas.json,trash/}`, can be imported ([`Store::import_folder`]),
//! exported ([`Store::export_folder`]), or opened read-only ([`Store::open_any`]).

use crate::db::{Person, UserId};
use crate::format::Sidecar;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// Earlier versions of each sidecar, inside a folder of annotations.
pub const HISTORY_DIR: &str = ".history";
/// Deleted photos' records (with their sidecars), inside a folder of annotations.
pub const TRASH_DIR: &str = ".desk/trash";
/// Display names given on the desk, by photo id, inside a folder of annotations.
pub const NAMES_FILE: &str = ".desk/names.json";
/// Areas set on the desk, by photo id, inside a folder of annotations.
pub const AREAS_FILE: &str = ".desk/areas.json";

/// The schema version this code writes, kept in SQLite's `user_version`.
/// Version 1 was a file of annotations alone (`annotations.db`), with people
/// named by email; version 2 is the one database ([`crate::db`]), with people
/// named by user id. A version 1 file is merged, not opened.
const SCHEMA_VERSION: i64 = 2;

/// Every table, as version 2 makes them. People are `users(id)`.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sidecars (
    photo_id   TEXT PRIMARY KEY,
    json       TEXT NOT NULL,
    saved_at   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sidecar_history (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    photo_id    TEXT NOT NULL,
    json        TEXT NOT NULL,
    replaced_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS sidecar_history_photo ON sidecar_history(photo_id, seq);
CREATE TABLE IF NOT EXISTS photo_names (
    photo_id TEXT PRIMARY KEY,
    name     TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS photo_areas (
    photo_id  TEXT PRIMARY KEY,
    area_uuid TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS trash (
    photo_id   TEXT PRIMARY KEY,
    deleted_at TEXT NOT NULL,
    deleted_by INTEGER REFERENCES users(id),
    sidecar    TEXT
);
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
-- Where each photo's line for a climb came from, and how it was made
-- (`method`, one of LINE_METHODS).
CREATE TABLE IF NOT EXISTS line_origins (
    photo_id    TEXT NOT NULL,
    climb_uuid  TEXT NOT NULL,
    kind        TEXT NOT NULL,
    from_photo  TEXT,
    by_user     INTEGER REFERENCES users(id),
    approved_by INTEGER REFERENCES users(id),
    at          TEXT NOT NULL,
    seq         INTEGER NOT NULL,
    method      TEXT,
    PRIMARY KEY (photo_id, climb_uuid)
);
CREATE INDEX IF NOT EXISTS line_origins_climb ON line_origins(climb_uuid);
-- Notes about a photo, typed or spoken at the crag or on the desk, so it's
-- clear later which rock it shows. The voice clip is kept apart so listing
-- notes never reads the audio.
CREATE TABLE IF NOT EXISTS photo_notes (
    photo_id   TEXT PRIMARY KEY,
    note       TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS photo_voice (
    photo_id    TEXT PRIMARY KEY,
    mime        TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    bytes       BLOB NOT NULL,
    recorded_at TEXT NOT NULL
);
-- Lines someone confirmed standing at the base of the climb. One row per photo
-- and climb: the latest check. `line_hash` is the line as it was when checked,
-- so a line changed since reads as no longer checked.
CREATE TABLE IF NOT EXISTS line_checks (
    photo_id   TEXT NOT NULL,
    climb_uuid TEXT NOT NULL,
    checked_on TEXT NOT NULL,
    by_user    INTEGER REFERENCES users(id),
    line_hash  TEXT NOT NULL,
    at         TEXT NOT NULL,
    PRIMARY KEY (photo_id, climb_uuid)
);
-- Climbs drawn as `local:<slug>` (missing from OpenBeta at the time) that have
-- since appeared upstream, with the id OpenBeta gave them.
CREATE TABLE IF NOT EXISTS climb_aliases (
    local_uuid TEXT PRIMARY KEY,
    climb_uuid TEXT NOT NULL,
    by_user    INTEGER REFERENCES users(id),
    at         TEXT NOT NULL
);
-- Rock pieces: a photo split into pieces by a segmentation model (MobileSAM, run
-- as a nightly batch on GitHub Actions), each with a guess of whether it is rock.
-- One row per photo; a new run replaces it.
CREATE TABLE IF NOT EXISTS rock_pieces (
    photo_id TEXT PRIMARY KEY,
    model    TEXT NOT NULL,
    pieces   TEXT NOT NULL,
    made_at  TEXT NOT NULL
);
-- Who uploaded each reference photo: the signed-in account that took it on the
-- capture page, or whose suggestion became it. Photos from before uploaders were
-- kept, and photos imported from a field export, have no row.
CREATE TABLE IF NOT EXISTS photo_uploaders (
    photo_id    TEXT PRIMARY KEY,
    by_user     INTEGER NOT NULL REFERENCES users(id),
    uploaded_at TEXT NOT NULL
);
";

/// Faces: one face of a rock, for annotating once. A face has a key photo,
/// taken head-on and drawn by hand, and angles: other photos of the same face
/// whose lines are carried from the key (docs/faces.md). Added after version 2
/// without a version bump, so [`Store::init`] makes these tables on an older
/// file the first time it opens it for writing.
///
/// - A photo is the key of at most one face, and can be an angle of several
///   (a shot that catches two faces takes lines from both keys).
/// - Rows stay when a photo is deleted on the desk, so a restore brings the face
///   back; readers leave deleted photos out.
const FACES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS faces (
    id         TEXT PRIMARY KEY,
    key_photo  TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL DEFAULT '',
    created_by INTEGER REFERENCES users(id),
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS face_angles (
    face_id  TEXT NOT NULL REFERENCES faces(id) ON DELETE CASCADE,
    photo_id TEXT NOT NULL,
    added_at TEXT NOT NULL,
    PRIMARY KEY (face_id, photo_id)
);
CREATE INDEX IF NOT EXISTS face_angles_photo ON face_angles(photo_id);
";

/// The longest face name, in characters.
pub const MAX_FACE_NAME: usize = 80;

/// One face: its key photo and its angles, oldest first.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Face {
    pub id: String,
    pub key_photo: String,
    pub name: String,
    pub angles: Vec<String>,
    pub created_at: String,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub created_by: Option<Person>,
}

/// Why a face change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceError {
    /// No face with that id.
    NoFace,
    /// The photo is already the key of another face (its id).
    KeyOfAnother(String),
    /// A face's key can't also be one of its angles.
    KeyIsAngle,
    /// The name is too long.
    Name,
}

impl std::fmt::Display for FaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoFace => write!(f, "no such face"),
            Self::KeyOfAnother(id) => write!(f, "that photo is already the key photo of face {id}"),
            Self::KeyIsAngle => write!(f, "a face's key photo can't also be one of its angles"),
            Self::Name => write!(f, "a face name is at most {MAX_FACE_NAME} characters"),
        }
    }
}

/// How a line was made, recorded beside its origin so it can be measured later
/// which help saves time and which gets lines wrong:
/// - `hand`: tapped point by point on the desk or the suggest page.
/// - `snapped`: drawn by hand with at least one point snapped onto another line.
/// - `traced`: drawn by hand with at least one segment bent along a crack or edge
///   by the desk's Follow rock.
/// - `named_by_order`: drawn by hand, its climb picked by left-to-right order.
/// - `manual_aligned`: carried from another photo through points a person matched.
/// - `carried`: carried from another photo by the matcher.
/// - `guess`: Identify's guess, left as it was.
pub const LINE_METHODS: &[&str] = &[
    "hand",
    "snapped",
    "traced",
    "named_by_order",
    "manual_aligned",
    "carried",
    "guess",
];

/// The methods a page may claim for a line it sends. `carried` and `guess` are
/// only ever set by the server, from what it did itself.
pub const CLIENT_LINE_METHODS: &[&str] = &[
    "hand",
    "snapped",
    "traced",
    "named_by_order",
    "manual_aligned",
];

/// A photo's rock pieces as stored: `pieces` is the JSON the batch sent, already
/// checked by the server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RockPieces {
    pub photo_id: String,
    /// Which model and settings made them, e.g. `mobile_sam-amg16-v1`.
    pub model: String,
    pub pieces: String,
    pub made_at: String,
}

/// A `local:` climb and the `OpenBeta` climb it turned out to be.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Alias {
    /// `local:<slug>`.
    pub local_uuid: String,
    /// The `OpenBeta` climb UUID.
    pub climb_uuid: String,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub by: Option<Person>,
    pub at: String,
}

/// A line confirmed at the crag.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub photo_id: String,
    pub climb_uuid: String,
    /// The day it was checked at the crag, `YYYY-MM-DD` in the checker's own time zone.
    pub checked_on: String,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub by: Option<Person>,
    /// [`line_hash`] of the line as it was when checked.
    pub line_hash: String,
    /// When it was recorded (RFC 3339, UTC).
    pub at: String,
}

/// A short fingerprint of a line's shape: its points and hidden stretches.
/// Names, notes and markers don't change it.
pub fn line_hash(line: &crate::format::Line) -> String {
    use sha2::{Digest, Sha256};
    let shape = serde_json::json!({ "points": line.points, "hidden": line.hidden });
    let digest = Sha256::digest(shape.to_string().as_bytes());
    crate::photo::hex(&digest[..8])
}

/// What is noted about one photo: a typed note, a voice clip, or both.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Note {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceInfo>,
}

impl Note {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.voice.is_none()
    }
}

/// A voice clip's details, without its audio.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct VoiceInfo {
    pub mime: String,
    pub duration_ms: i64,
    pub bytes: i64,
    pub recorded_at: String,
}

/// Where one photo's line for one climb came from, as last recorded.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Origin {
    pub photo_id: String,
    pub climb_uuid: String,
    /// `drawn` (on the desk), `suggested` (drawn or changed after Identify),
    /// `identify` (Identify's guess, left as it was), `guess` (carried from
    /// `from_photo` when this photo was added, not checked yet), `confirmed`
    /// (a guess someone marked right as it was), `redrawn` (carried from
    /// `from_photo`), `own` (couldn't be carried from `from_photo`, so it kept
    /// its own line), `kept` (couldn't be carried, kept as the photo's only
    /// line, flagged), `set_aside` (couldn't be carried, taken off the photo).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_photo: Option<String>,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub by: Option<Person>,
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub approved_by: Option<Person>,
    pub at: String,
    /// Order of recording: higher is later. Set by [`Store::set_origins`].
    #[serde(default)]
    pub seq: i64,
    /// How the line now on the photo was made, one of [`LINE_METHODS`]. None
    /// when not known: recorded before methods were, or a row that didn't move
    /// the line (`own`, `kept`, `set_aside`), which keeps the method recorded
    /// before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

impl Origin {
    /// Whether the line's shape is a person's own drawing: not carried from
    /// another photo (by the matcher or by matched points), not a guess
    /// (Identify's, or a pre-filled one), and not a guess a person confirmed
    /// as it was. Gold test lines must be (docs/gold-set.md). A line with no
    /// recorded origin was drawn on the desk before origins were kept: a
    /// person's too.
    pub fn by_a_person(&self) -> bool {
        // `guess` (a pre-filled or hand-carried guess) and `confirmed` (one a
        // person accepted as it was) have a shape the system made.
        let carried_or_guessed = matches!(
            self.kind.as_str(),
            "redrawn" | "identify" | "guess" | "confirmed"
        ) || matches!(
            self.method.as_deref(),
            Some("carried" | "guess" | "manual_aligned")
        );
        !carried_or_guessed
    }
}

/// A deleted photo's record: when and by whom, and its sidecar as it was.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Trashed {
    pub id: String,
    pub deleted_at: String,
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub deleted_by: Option<Person>,
    /// The sidecar as it was, byte for byte, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidecar: Option<String>,
}

/// An earlier version of a sidecar, and when it was replaced.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Version {
    pub replaced_at: String,
    pub json: String,
}

/// An earlier version of a sidecar, with its place in history.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Earlier {
    /// Grows with each version kept, across all photos.
    pub seq: i64,
    pub replaced_at: String,
    pub json: String,
}

/// What [`Store::import_folder`] brought in.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub sidecars: usize,
    pub history: usize,
    pub names: usize,
    pub areas: usize,
    pub trash: usize,
}

impl std::fmt::Display for Imported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} sidecars, {} earlier versions, {} names, {} areas, {} deleted photos",
            self.sidecars, self.history, self.names, self.areas, self.trash
        )
    }
}

pub struct Store {
    conn: Mutex<Connection>,
    /// Where it lives, or for a folder opened read-only, that folder.
    source: PathBuf,
    read_only: bool,
}

impl Store {
    /// Opens (creating if needed) the database at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if path.is_dir() {
            bail!(
                "{} is a folder; annotations now live in a database file. \
                 Import it with `climbid-engine annotations import {} climbid.db`",
                path.display(),
                path.display()
            );
        }
        Self::init(crate::db::open(path)?, path.to_path_buf(), false)
    }

    /// An empty database in memory, for tests.
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        crate::db::prepare(&conn)?;
        Self::init(conn, PathBuf::from(":memory:"), false)
    }

    /// Opens a database file, or reads a folder of sidecars in the older layout
    /// into memory, read-only. For the commands that only read annotations
    /// (`check`, `eval-lines`, `identify`).
    pub fn open_any(path: &Path) -> Result<Self> {
        if !path.is_dir() {
            anyhow::ensure!(path.exists(), "no annotations at {}", path.display());
            return Self::open(path);
        }
        let mut s = Self::in_memory()?;
        s.import_folder(path)?;
        s.source = path.to_path_buf();
        s.read_only = true;
        Ok(s)
    }

    fn init(conn: Connection, source: PathBuf, read_only: bool) -> Result<Self> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 1 {
            bail!(
                "{} is an annotations database from before the merge into one \
                 database (people named by email); merge it with \
                 `climbid-engine db merge --from <folder> --to climbid.db`",
                source.display()
            );
        }
        if version > SCHEMA_VERSION {
            bail!(
                "{} has schema version {version}; this build knows up to {SCHEMA_VERSION}",
                source.display()
            );
        }
        // Already current: open without writing, so readers (backups, tests)
        // never wait on the server for a lock.
        if version < SCHEMA_VERSION {
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        // Tables added since version 2, made once on a file that lacks them.
        if !read_only && !has_table(&conn, "face_angles")? {
            conn.execute_batch(FACES_SCHEMA)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
            source,
            read_only,
        })
    }

    /// A connection to the same database, for code that needs the rows as
    /// stored (the merge, tests).
    pub fn raw(&self) -> MutexGuard<'_, Connection> {
        self.conn()
    }

    /// The database file (or, opened read-only, the folder it was read from).
    pub fn source(&self) -> &Path {
        &self.source
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn writable(&self) -> Result<MutexGuard<'_, Connection>> {
        if self.read_only {
            bail!(
                "annotations read from the folder {} are read-only; import them into a database first",
                self.source.display()
            );
        }
        Ok(self.conn())
    }

    /// Whether nothing has been stored yet: no sidecar, name, area, deleted
    /// photo or history, and no import.
    pub fn is_empty(&self) -> Result<bool> {
        let n: i64 = self.conn().query_row(
            "SELECT (SELECT COUNT(*) FROM sidecars) + (SELECT COUNT(*) FROM sidecar_history)
                  + (SELECT COUNT(*) FROM photo_names) + (SELECT COUNT(*) FROM photo_areas)
                  + (SELECT COUNT(*) FROM trash) + (SELECT COUNT(*) FROM meta)",
            [],
            |r| r.get(0),
        )?;
        Ok(n == 0)
    }

    /// A value from the `meta` table (`imported_from`, `imported_at`).
    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    // ---- Sidecars ----

    /// Photo `id`'s sidecar as stored, if it has one.
    pub fn sidecar_json(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT json FROM sidecars WHERE photo_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Photo `id`'s sidecar, parsed. An error when it doesn't parse.
    pub fn sidecar(&self, id: &str) -> Result<Option<Sidecar>> {
        self.sidecar_json(id)?
            .map(|t| Sidecar::from_json(&t).with_context(|| format!("parsing the sidecar of {id}")))
            .transpose()
    }

    /// Every stored sidecar as `(photo id, json)`, by id.
    pub fn sidecars(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT photo_id, json FROM sidecars ORDER BY photo_id")?;
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Saves photo `id`'s sidecar. With `keep_history`, the one it replaces (if
    /// any, and if different) goes into history in the same transaction.
    pub fn put_sidecar(&self, id: &str, json: &str, keep_history: bool) -> Result<()> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        put_sidecar_tx(&tx, id, json, keep_history)?;
        tx.commit()?;
        Ok(())
    }

    /// Photo `id`'s earlier versions, oldest first.
    pub fn history(&self, id: &str) -> Result<Vec<Version>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT replaced_at, json FROM sidecar_history WHERE photo_id = ?1 ORDER BY seq",
        )?;
        let rows = q
            .query_map([id], |r| {
                Ok(Version {
                    replaced_at: r.get(0)?,
                    json: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Photo `id`'s newest `limit` earlier versions, newest first, and whether
    /// there are older ones beyond them.
    pub fn recent_history(&self, id: &str, limit: usize) -> Result<(Vec<Earlier>, bool)> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT seq, replaced_at, json FROM sidecar_history WHERE photo_id = ?1
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let mut rows: Vec<Earlier> = q
            .query_map(
                params![id, i64::try_from(limit + 1).unwrap_or(i64::MAX)],
                |r| {
                    Ok(Earlier {
                        seq: r.get(0)?,
                        replaced_at: r.get(1)?,
                        json: r.get(2)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok((rows, more))
    }

    // ---- Where lines came from ----

    /// Records where these lines came from, replacing what was recorded for the
    /// same photo and climb. Later calls get higher `seq`s.
    pub fn set_origins(&self, rows: &[Origin]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        for o in rows {
            if let Some(m) = &o.method
                && !LINE_METHODS.contains(&m.as_str())
            {
                bail!("{m:?} is not a line method; one of {LINE_METHODS:?}");
            }
            tx.execute(
                "INSERT INTO line_origins
                   (photo_id, climb_uuid, kind, from_photo, by_user, approved_by, at, seq, method)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                         (SELECT COALESCE(MAX(seq), 0) + 1 FROM line_origins), ?8)
                 ON CONFLICT(photo_id, climb_uuid) DO UPDATE SET
                   kind = excluded.kind, from_photo = excluded.from_photo,
                   by_user = excluded.by_user, approved_by = excluded.approved_by,
                   at = excluded.at, seq = excluded.seq,
                   method = COALESCE(excluded.method, line_origins.method)",
                params![
                    o.photo_id,
                    o.climb_uuid,
                    o.kind,
                    o.from_photo,
                    crate::db::id_of(&o.by),
                    crate::db::id_of(&o.approved_by),
                    o.at,
                    o.method
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// How many records name `user`, for "Delete my data" to say what stops
    /// naming them once their users row is retired: (lines drawn or suggested,
    /// line checks, photos uploaded). Nothing here is changed.
    pub fn named(&self, user: UserId) -> Result<(usize, usize, usize)> {
        let conn = self.conn();
        let count = |table: &str| -> Result<usize> {
            let n: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE by_user = ?1"),
                [user],
                |r| r.get(0),
            )?;
            Ok(n as usize)
        };
        Ok((
            count("line_origins")?,
            count("line_checks")?,
            count("photo_uploaders")?,
        ))
    }

    // ---- Who uploaded each photo ----

    /// Records that `user` uploaded photo `id`. The first record stands: a
    /// retried upload, or the same photo sent again by someone else, changes
    /// nothing. Whether this call recorded it.
    pub fn set_uploader(&self, id: &str, user: UserId) -> Result<bool> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "INSERT INTO photo_uploaders (photo_id, by_user, uploaded_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(photo_id) DO NOTHING",
            params![id, user, crate::folder::now_rfc3339()],
        )? > 0)
    }

    /// Who uploaded each photo, by photo id. Photos with no record, or whose
    /// uploader deleted their data, aren't listed.
    pub fn uploaders(&self) -> Result<BTreeMap<String, String>> {
        self.map(
            "SELECT p.photo_id, u.email FROM photo_uploaders p
             JOIN users u ON u.id = p.by_user WHERE u.email IS NOT NULL",
        )
    }

    // ---- Local climbs that appeared in OpenBeta ----

    /// Records that `a.local_uuid` is `OpenBeta`'s `a.climb_uuid`, replacing an
    /// earlier alias for the same local climb. Lines and their records move
    /// photo by photo ([`Store::move_climb_records`]), since a local slug can
    /// repeat on another crag.
    pub fn set_alias(&self, a: &Alias) -> Result<()> {
        if !a.local_uuid.starts_with("local:") || a.climb_uuid.starts_with("local:") {
            bail!("an alias maps a local: climb to an OpenBeta climb");
        }
        let conn = self.writable()?;
        let by = crate::db::id_of(&a.by);
        conn.execute(
            "INSERT INTO climb_aliases (local_uuid, climb_uuid, by_user, at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(local_uuid) DO UPDATE SET
               climb_uuid = excluded.climb_uuid, by_user = excluded.by_user, at = excluded.at",
            params![a.local_uuid, a.climb_uuid, by, a.at],
        )?;
        Ok(())
    }

    /// Moves photo `id`'s line records (origin and check) for climb `from` to
    /// climb `to`, when its line moved. Records already under `to` stay.
    pub fn move_climb_records(&self, id: &str, from: &str, to: &str) -> Result<()> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        for table in ["line_origins", "line_checks"] {
            tx.execute(
                &format!(
                    "UPDATE OR IGNORE {table} SET climb_uuid = ?3
                     WHERE photo_id = ?1 AND climb_uuid = ?2"
                ),
                params![id, from, to],
            )?;
            tx.execute(
                &format!("DELETE FROM {table} WHERE photo_id = ?1 AND climb_uuid = ?2"),
                params![id, from],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Every alias, by local id.
    /// Stores photo `id`'s rock pieces, replacing any earlier ones.
    pub fn set_rock_pieces(&self, id: &str, model: &str, pieces: &str) -> Result<()> {
        self.writable()?.execute(
            "INSERT INTO rock_pieces (photo_id, model, pieces, made_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(photo_id) DO UPDATE SET model = excluded.model,
                 pieces = excluded.pieces, made_at = excluded.made_at",
            params![id, model, pieces, crate::folder::now_rfc3339()],
        )?;
        Ok(())
    }

    /// Photo `id`'s rock pieces, if a batch has made them.
    pub fn rock_pieces(&self, id: &str) -> Result<Option<RockPieces>> {
        let conn = self.conn();
        if !has_table(&conn, "rock_pieces")? {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                "SELECT photo_id, model, pieces, made_at FROM rock_pieces WHERE photo_id = ?1",
                [id],
                |r| {
                    Ok(RockPieces {
                        photo_id: r.get(0)?,
                        model: r.get(1)?,
                        pieces: r.get(2)?,
                        made_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Which model made each photo's rock pieces, by photo id.
    pub fn rock_piece_models(&self) -> Result<BTreeMap<String, String>> {
        let conn = self.conn();
        if !has_table(&conn, "rock_pieces")? {
            return Ok(BTreeMap::new());
        }
        let mut q = conn.prepare("SELECT photo_id, model FROM rock_pieces")?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        Ok(rows)
    }

    pub fn aliases(&self) -> Result<BTreeMap<String, Alias>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT a.local_uuid, a.climb_uuid, a.at, a.by_user, u.email FROM climb_aliases a
             LEFT JOIN users u ON u.id = a.by_user ORDER BY a.local_uuid",
        )?;
        let rows = q
            .query_map([], |r| {
                Ok(Alias {
                    local_uuid: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    at: r.get(2)?,
                    by: Person::from_row(r, 3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .map(|a| (a.local_uuid.clone(), a))
            .collect())
    }

    /// Forgets the alias for `local` (set by mistake). Lines already moved
    /// stay where they are. Whether there was one.
    pub fn remove_alias(&self, local: &str) -> Result<bool> {
        let conn = self.writable()?;
        Ok(conn.execute("DELETE FROM climb_aliases WHERE local_uuid = ?1", [local])? > 0)
    }

    // ---- Faces ----

    /// Every face, by key photo order of creation.
    pub fn faces(&self) -> Result<Vec<Face>> {
        let conn = self.conn();
        if !has_table(&conn, "face_angles")? {
            return Ok(vec![]);
        }
        let mut q = conn.prepare(
            "SELECT f.id, f.key_photo, f.name, f.created_at, f.created_by, u.email FROM faces f
             LEFT JOIN users u ON u.id = f.created_by ORDER BY f.created_at, f.rowid",
        )?;
        let mut faces = q
            .query_map([], |r| {
                Ok(Face {
                    id: r.get(0)?,
                    key_photo: r.get(1)?,
                    name: r.get(2)?,
                    created_at: r.get(3)?,
                    created_by: Person::from_row(r, 4)?,
                    angles: vec![],
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut q =
            conn.prepare("SELECT face_id, photo_id FROM face_angles ORDER BY added_at, rowid")?;
        let angles = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (face, photo) in angles {
            if let Some(f) = faces.iter_mut().find(|f| f.id == face) {
                f.angles.push(photo);
            }
        }
        Ok(faces)
    }

    /// The face with this id.
    pub fn face(&self, id: &str) -> Result<Option<Face>> {
        Ok(self.faces()?.into_iter().find(|f| f.id == id))
    }

    /// Makes a face with `key` as its key photo. The id is the caller's (the
    /// desk makes one), so a retry is safe: the same id and key again returns
    /// the face as it is.
    pub fn create_face(
        &self,
        id: &str,
        key: &str,
        name: &str,
        by: Option<UserId>,
    ) -> Result<std::result::Result<Face, FaceError>> {
        let name = name.trim();
        if name.chars().count() > MAX_FACE_NAME {
            return Ok(Err(FaceError::Name));
        }
        {
            let conn = self.writable()?;
            let other: Option<String> = conn
                .query_row("SELECT id FROM faces WHERE key_photo = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()?;
            match other {
                Some(o) if o == id => {}
                Some(o) => return Ok(Err(FaceError::KeyOfAnother(o))),
                None => {
                    conn.execute(
                        "INSERT INTO faces (id, key_photo, name, created_by, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![id, key, name, by, crate::folder::now_rfc3339()],
                    )?;
                }
            }
        }
        Ok(self.face(id)?.ok_or(FaceError::NoFace))
    }

    /// Renames a face (an empty name clears it).
    pub fn rename_face(&self, id: &str, name: &str) -> Result<std::result::Result<(), FaceError>> {
        let name = name.trim();
        if name.chars().count() > MAX_FACE_NAME {
            return Ok(Err(FaceError::Name));
        }
        let n = self.writable()?.execute(
            "UPDATE faces SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(if n == 0 {
            Err(FaceError::NoFace)
        } else {
            Ok(())
        })
    }

    /// Makes `photo` the face's key photo. The old key becomes an angle, and
    /// `photo` stops being one.
    pub fn set_face_key(
        &self,
        id: &str,
        photo: &str,
    ) -> Result<std::result::Result<(), FaceError>> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        let old: Option<String> = tx
            .query_row("SELECT key_photo FROM faces WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(old) = old else {
            return Ok(Err(FaceError::NoFace));
        };
        if old == photo {
            return Ok(Ok(()));
        }
        let other: Option<String> = tx
            .query_row(
                "SELECT id FROM faces WHERE key_photo = ?1 AND id <> ?2",
                params![photo, id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(o) = other {
            return Ok(Err(FaceError::KeyOfAnother(o)));
        }
        let now = crate::folder::now_rfc3339();
        tx.execute(
            "DELETE FROM face_angles WHERE face_id = ?1 AND photo_id = ?2",
            params![id, photo],
        )?;
        tx.execute(
            "UPDATE faces SET key_photo = ?2 WHERE id = ?1",
            params![id, photo],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO face_angles (face_id, photo_id, added_at) VALUES (?1, ?2, ?3)",
            params![id, old, now],
        )?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Adds `photo` to the face as an angle. Adding it again changes nothing.
    pub fn add_face_angle(
        &self,
        id: &str,
        photo: &str,
    ) -> Result<std::result::Result<(), FaceError>> {
        let conn = self.writable()?;
        let key: Option<String> = conn
            .query_row("SELECT key_photo FROM faces WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        match key {
            None => Ok(Err(FaceError::NoFace)),
            Some(k) if k == photo => Ok(Err(FaceError::KeyIsAngle)),
            Some(_) => {
                conn.execute(
                    "INSERT OR IGNORE INTO face_angles (face_id, photo_id, added_at)
                     VALUES (?1, ?2, ?3)",
                    params![id, photo, crate::folder::now_rfc3339()],
                )?;
                Ok(Ok(()))
            }
        }
    }

    /// Takes `photo` out of the face's angles. Whether it was one. Its lines stay.
    pub fn remove_face_angle(&self, id: &str, photo: &str) -> Result<bool> {
        Ok(self.writable()?.execute(
            "DELETE FROM face_angles WHERE face_id = ?1 AND photo_id = ?2",
            params![id, photo],
        )? > 0)
    }

    /// Deletes a face (not its photos or their lines). Whether there was one.
    pub fn delete_face(&self, id: &str) -> Result<bool> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM face_angles WHERE face_id = ?1", [id])?;
        let n = tx.execute("DELETE FROM faces WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    // ---- Lines checked at the crag ----

    /// Records a check, replacing any earlier one for the same photo and climb.
    pub fn set_check(&self, c: &Check) -> Result<()> {
        let conn = self.writable()?;
        let by = crate::db::id_of(&c.by);
        conn.execute(
            "INSERT INTO line_checks (photo_id, climb_uuid, checked_on, by_user, line_hash, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(photo_id, climb_uuid) DO UPDATE SET
               checked_on = excluded.checked_on, by_user = excluded.by_user,
               line_hash = excluded.line_hash, at = excluded.at",
            params![
                c.photo_id,
                c.climb_uuid,
                c.checked_on,
                by,
                c.line_hash,
                c.at
            ],
        )?;
        Ok(())
    }

    /// Takes the check off photo `id`'s line for `climb`. Whether there was one.
    pub fn clear_check(&self, id: &str, climb: &str) -> Result<bool> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "DELETE FROM line_checks WHERE photo_id = ?1 AND climb_uuid = ?2",
            params![id, climb],
        )? > 0)
    }

    /// The checks on photo `id`'s lines, by climb.
    pub fn checks_of_photo(&self, id: &str) -> Result<BTreeMap<String, Check>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT c.photo_id, c.climb_uuid, c.checked_on, c.line_hash, c.at, c.by_user, u.email
             FROM line_checks c LEFT JOIN users u ON u.id = c.by_user WHERE c.photo_id = ?1",
        )?;
        let rows = q
            .query_map([id], |r| {
                Ok(Check {
                    photo_id: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    checked_on: r.get(2)?,
                    line_hash: r.get(3)?,
                    at: r.get(4)?,
                    by: Person::from_row(r, 5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .map(|c| (c.climb_uuid.clone(), c))
            .collect())
    }

    /// What's recorded for photo `id`'s lines.
    pub fn origins_of_photo(&self, id: &str) -> Result<Vec<Origin>> {
        self.origins("WHERE o.photo_id = ?1", id)
    }

    /// What's recorded for every photo's line for `climb`, newest first.
    pub fn origins_of_climb(&self, climb: &str) -> Result<Vec<Origin>> {
        self.origins("WHERE o.climb_uuid = ?1", climb)
    }

    fn origins(&self, filter: &str, key: &str) -> Result<Vec<Origin>> {
        let conn = self.conn();
        let mut q = conn.prepare(&format!(
            "SELECT o.photo_id, o.climb_uuid, o.kind, o.from_photo, o.at, o.seq, o.method,
                    o.by_user, b.email, o.approved_by, a.email
             FROM line_origins o
             LEFT JOIN users b ON b.id = o.by_user
             LEFT JOIN users a ON a.id = o.approved_by
             {filter} ORDER BY o.seq DESC"
        ))?;
        let rows = q
            .query_map([key], |r| {
                Ok(Origin {
                    photo_id: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    kind: r.get(2)?,
                    from_photo: r.get(3)?,
                    at: r.get(4)?,
                    seq: r.get(5)?,
                    method: r.get(6)?,
                    by: Person::from_row(r, 7)?,
                    approved_by: Person::from_row(r, 9)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    // ---- Names and areas ----

    /// Display names, by photo id.
    pub fn names(&self) -> Result<BTreeMap<String, String>> {
        self.map("SELECT photo_id, name FROM photo_names")
    }

    /// Sets photo `id`'s display name, or clears it with None.
    pub fn set_name(&self, id: &str, name: Option<&str>) -> Result<()> {
        let conn = self.writable()?;
        match name {
            Some(n) => conn.execute(
                "INSERT INTO photo_names (photo_id, name) VALUES (?1, ?2)
                 ON CONFLICT(photo_id) DO UPDATE SET name = excluded.name",
                params![id, n],
            )?,
            None => conn.execute("DELETE FROM photo_names WHERE photo_id = ?1", [id])?,
        };
        Ok(())
    }

    // ---- Notes ----

    /// Every photo's note and voice clip details (no audio), by photo id.
    /// Empty when the database predates notes and was opened read-only.
    pub fn notes(&self) -> Result<BTreeMap<String, Note>> {
        let conn = self.conn();
        let mut out: BTreeMap<String, Note> = BTreeMap::new();
        if !conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'photo_voice'")?
            .exists([])?
        {
            return Ok(out);
        }
        let mut st = conn.prepare("SELECT photo_id, note FROM photo_notes")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, text) = row?;
            out.entry(id).or_default().text = Some(text);
        }
        let mut st = conn.prepare(
            "SELECT photo_id, mime, duration_ms, length(bytes), recorded_at FROM photo_voice",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                VoiceInfo {
                    mime: r.get(1)?,
                    duration_ms: r.get(2)?,
                    bytes: r.get(3)?,
                    recorded_at: r.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (id, v) = row?;
            out.entry(id).or_default().voice = Some(v);
        }
        Ok(out)
    }

    /// Sets photo `id`'s typed note, or clears it with None.
    pub fn set_note(&self, id: &str, note: Option<&str>) -> Result<()> {
        let conn = self.writable()?;
        match note {
            Some(n) => conn.execute(
                "INSERT INTO photo_notes (photo_id, note, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(photo_id) DO UPDATE SET note = excluded.note, updated_at = excluded.updated_at",
                params![id, n, crate::folder::now_rfc3339()],
            )?,
            None => conn.execute("DELETE FROM photo_notes WHERE photo_id = ?1", [id])?,
        };
        Ok(())
    }

    /// Sets photo `id`'s voice clip (`mime`, length in ms, audio), replacing
    /// any earlier one, or clears it with None. Returns its details.
    pub fn set_voice(
        &self,
        id: &str,
        clip: Option<(&str, i64, &[u8])>,
    ) -> Result<Option<VoiceInfo>> {
        let conn = self.writable()?;
        if let Some((mime, duration_ms, bytes)) = clip {
            let at = crate::folder::now_rfc3339();
            conn.execute(
                "INSERT INTO photo_voice (photo_id, mime, duration_ms, bytes, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(photo_id) DO UPDATE SET mime = excluded.mime,
                   duration_ms = excluded.duration_ms, bytes = excluded.bytes,
                   recorded_at = excluded.recorded_at",
                params![id, mime, duration_ms, bytes, at],
            )?;
            Ok(Some(VoiceInfo {
                mime: mime.to_string(),
                duration_ms,
                bytes: bytes.len() as i64,
                recorded_at: at,
            }))
        } else {
            conn.execute("DELETE FROM photo_voice WHERE photo_id = ?1", [id])?;
            Ok(None)
        }
    }

    /// Photo `id`'s voice clip as `(mime, audio)`, if it has one.
    pub fn voice(&self, id: &str) -> Result<Option<(String, Vec<u8>)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT mime, bytes FROM photo_voice WHERE photo_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Areas set on the desk, by photo id.
    pub fn areas(&self) -> Result<BTreeMap<String, String>> {
        self.map("SELECT photo_id, area_uuid FROM photo_areas")
    }

    /// Sets photo `id`'s area, or clears it with None.
    pub fn set_area(&self, id: &str, area_uuid: Option<&str>) -> Result<()> {
        let conn = self.writable()?;
        match area_uuid {
            Some(a) => conn.execute(
                "INSERT INTO photo_areas (photo_id, area_uuid) VALUES (?1, ?2)
                 ON CONFLICT(photo_id) DO UPDATE SET area_uuid = excluded.area_uuid",
                params![id, a],
            )?,
            None => conn.execute("DELETE FROM photo_areas WHERE photo_id = ?1", [id])?,
        };
        Ok(())
    }

    fn map(&self, sql: &str) -> Result<BTreeMap<String, String>> {
        let conn = self.conn();
        let mut q = conn.prepare(sql)?;
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    // ---- Deleted photos ----

    /// Deleted photos, by id.
    pub fn trash(&self) -> Result<Vec<Trashed>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT t.photo_id, t.deleted_at, t.sidecar, t.deleted_by, u.email FROM trash t
             LEFT JOIN users u ON u.id = t.deleted_by ORDER BY t.photo_id",
        )?;
        let rows = q
            .query_map([], |r| {
                Ok(Trashed {
                    id: r.get(0)?,
                    deleted_at: r.get(1)?,
                    sidecar: r.get(2)?,
                    deleted_by: Person::from_row(r, 3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Deletes photo `id`: its sidecar (if any) moves into a trash record, in one
    /// transaction. Returns the record.
    pub fn trash_photo(
        &self,
        id: &str,
        deleted_at: &str,
        deleted_by: Option<Person>,
    ) -> Result<Trashed> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        let sidecar: Option<String> = tx
            .query_row("SELECT json FROM sidecars WHERE photo_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let record = Trashed {
            id: id.to_string(),
            deleted_at: deleted_at.to_string(),
            deleted_by,
            sidecar,
        };
        insert_trash(&tx, &record)?;
        tx.execute("DELETE FROM sidecars WHERE photo_id = ?1", [id])?;
        tx.commit()?;
        Ok(record)
    }

    /// Brings photo `id` back from the trash: its sidecar (if it had one) is put
    /// back as it was, in one transaction. None when it isn't in the trash.
    pub fn restore_photo(&self, id: &str) -> Result<Option<Trashed>> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        let record = tx
            .query_row(
                "SELECT t.photo_id, t.deleted_at, t.sidecar, t.deleted_by, u.email FROM trash t
                 LEFT JOIN users u ON u.id = t.deleted_by WHERE t.photo_id = ?1",
                [id],
                |r| {
                    Ok(Trashed {
                        id: r.get(0)?,
                        deleted_at: r.get(1)?,
                        sidecar: r.get(2)?,
                        deleted_by: Person::from_row(r, 3)?,
                    })
                },
            )
            .optional()?;
        let Some(record) = record else {
            return Ok(None);
        };
        if let Some(json) = &record.sidecar {
            put_sidecar_tx(&tx, id, json, false)?;
        }
        tx.execute("DELETE FROM trash WHERE photo_id = ?1", [id])?;
        tx.commit()?;
        Ok(Some(record))
    }

    // ---- Import, export, backup ----

    /// Reads a folder in the older layout into this database, in one
    /// transaction: `<id>.json` sidecars (stored as they are, even ones that
    /// don't parse, so `check` can report them), `.history/<id>.<time>.json`,
    /// `.desk/names.json`, `.desk/areas.json` and `.desk/trash/<id>.json`.
    /// Refuses unless the database is empty, so it never mixes two copies.
    pub fn import_folder(&self, dir: &Path) -> Result<Imported> {
        anyhow::ensure!(dir.is_dir(), "{} is not a folder", dir.display());
        anyhow::ensure!(
            self.is_empty()?,
            "{} already has annotations; import only into an empty database",
            self.source.display()
        );
        let sidecars = json_files(dir)?;
        let history = {
            let mut h: Vec<(String, String, PathBuf)> = json_files(&dir.join(HISTORY_DIR))?
                .into_iter()
                .filter_map(|p| {
                    let stem = p.file_stem()?.to_string_lossy().into_owned();
                    let (id, stamp) = stem.split_once('.')?;
                    Some((id.to_string(), stamp.to_string(), p))
                })
                .collect();
            // Oldest first within a photo: stamps sort by time, and `-n` suffixes
            // (same second) after the plain one.
            h.sort_by(|a, b| (&a.0, stamp_key(&a.1)).cmp(&(&b.0, stamp_key(&b.1))));
            h
        };
        let names: BTreeMap<String, String> = read_json_or_default(&dir.join(NAMES_FILE))?;
        let areas: BTreeMap<String, String> = read_json_or_default(&dir.join(AREAS_FILE))?;
        let mut trash = Vec::new();
        for p in json_files(&dir.join(TRASH_DIR))? {
            let text = read(&p)?;
            let t: TrashFile =
                serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
            trash.push(t);
        }

        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut n = Imported::default();
        for p in &sidecars {
            let id = p.file_stem().unwrap().to_string_lossy().into_owned();
            tx.execute(
                "INSERT INTO sidecars (photo_id, json, saved_at) VALUES (?1, ?2, ?3)",
                params![id, read(p)?, modified_rfc3339(p)],
            )?;
            n.sidecars += 1;
        }
        for (id, stamp, p) in &history {
            tx.execute(
                "INSERT INTO sidecar_history (photo_id, json, replaced_at) VALUES (?1, ?2, ?3)",
                params![id, read(p)?, stamp_rfc3339(stamp)],
            )?;
            n.history += 1;
        }
        for (id, name) in &names {
            tx.execute(
                "INSERT INTO photo_names (photo_id, name) VALUES (?1, ?2)",
                params![id, name],
            )?;
            n.names += 1;
        }
        for (id, area) in &areas {
            tx.execute(
                "INSERT INTO photo_areas (photo_id, area_uuid) VALUES (?1, ?2)",
                params![id, area],
            )?;
            n.areas += 1;
        }
        for t in &trash {
            // Imported from files, which name people by address: a deleter the
            // users table doesn't know is dropped.
            let deleted_by = match &t.deleted_by {
                Some(e) => crate::db::find_person(&tx, e)?,
                None => None,
            };
            insert_trash(
                &tx,
                &Trashed {
                    id: t.id.clone(),
                    deleted_at: t.deleted_at.clone(),
                    deleted_by,
                    sidecar: t.sidecar.clone(),
                },
            )?;
            n.trash += 1;
        }
        let abs = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('imported_from', ?1), ('imported_at', ?2)",
            params![abs.display().to_string(), crate::folder::now_rfc3339()],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// Writes everything out in the older folder layout, for reading or
    /// diffing. `dir` must be empty or not exist yet.
    pub fn export_folder(&self, dir: &Path) -> Result<()> {
        if dir.exists() {
            let mut entries =
                std::fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))?;
            anyhow::ensure!(entries.next().is_none(), "{} isn't empty", dir.display());
        }
        std::fs::create_dir_all(dir)?;
        for (id, json) in self.sidecars()? {
            crate::folder::write_atomic(&dir.join(format!("{id}.json")), &json)?;
        }
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT photo_id, replaced_at, json FROM sidecar_history ORDER BY photo_id, seq",
        )?;
        let rows: Vec<(String, String, String)> = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(q);
        drop(conn);
        for (id, at, json) in rows {
            let stamp: String = at.chars().filter(char::is_ascii_alphanumeric).collect();
            let hist = dir.join(HISTORY_DIR);
            let mut target = hist.join(format!("{id}.{stamp}.json"));
            let mut n = 1;
            while target.exists() {
                target = hist.join(format!("{id}.{stamp}-{n}.json"));
                n += 1;
            }
            crate::folder::write_atomic(&target, &json)?;
        }
        let names = self.names()?;
        if !names.is_empty() {
            crate::folder::write_atomic(
                &dir.join(NAMES_FILE),
                &serde_json::to_string_pretty(&names)?,
            )?;
        }
        let areas = self.areas()?;
        if !areas.is_empty() {
            crate::folder::write_atomic(
                &dir.join(AREAS_FILE),
                &serde_json::to_string_pretty(&areas)?,
            )?;
        }
        for t in self.trash()? {
            crate::folder::write_atomic(
                &dir.join(TRASH_DIR).join(format!("{}.json", t.id)),
                &serde_json::to_string_pretty(&t)?,
            )?;
        }
        Ok(())
    }
}

/// Writes a consistent copy of any SQLite database `src` to `dest` (which must
/// not exist yet), safe while a server is writing to it. For nightly backups
/// and for copying the server's databases off the Droplet.
pub fn snapshot(src: &Path, dest: &Path) -> Result<()> {
    anyhow::ensure!(src.is_file(), "no database at {}", src.display());
    anyhow::ensure!(!dest.exists(), "{} already exists", dest.display());
    let conn = Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening {}", src.display()))?;
    conn.busy_timeout(Duration::from_secs(30))?;
    let dest_text = dest
        .to_str()
        .with_context(|| format!("{} isn't valid UTF-8", dest.display()))?;
    conn.execute("VACUUM INTO ?1", [dest_text])
        .with_context(|| format!("copying {} to {}", src.display(), dest.display()))?;
    Ok(())
}

fn put_sidecar_tx(tx: &Transaction<'_>, id: &str, json: &str, keep_history: bool) -> Result<()> {
    let now = crate::folder::now_rfc3339();
    if keep_history {
        let old: Option<String> = tx
            .query_row("SELECT json FROM sidecars WHERE photo_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(old) = old.filter(|o| o != json) {
            tx.execute(
                "INSERT INTO sidecar_history (photo_id, json, replaced_at) VALUES (?1, ?2, ?3)",
                params![id, old, now],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO sidecars (photo_id, json, saved_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(photo_id) DO UPDATE SET json = excluded.json, saved_at = excluded.saved_at",
        params![id, json, now],
    )?;
    Ok(())
}

/// A trash record as the older folder layout keeps it: people by address.
#[derive(Deserialize)]
struct TrashFile {
    id: String,
    deleted_at: String,
    #[serde(default)]
    deleted_by: Option<String>,
    #[serde(default)]
    sidecar: Option<String>,
}

fn insert_trash(tx: &Transaction<'_>, t: &Trashed) -> Result<()> {
    let by = crate::db::id_of(&t.deleted_by);
    tx.execute(
        "INSERT INTO trash (photo_id, deleted_at, deleted_by, sidecar) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(photo_id) DO UPDATE SET deleted_at = excluded.deleted_at,
           deleted_by = excluded.deleted_by, sidecar = excluded.sidecar",
        params![t.id, t.deleted_at, by, t.sidecar],
    )?;
    Ok(())
}

/// The `*.json` files directly in `dir` (none when it doesn't exist), by name.
fn json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
    };
    let mut out = Vec::new();
    for e in entries {
        let p = e?.path();
        if p.is_file() && p.extension().is_some_and(|x| x == "json") {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

fn read(p: &Path) -> Result<String> {
    std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))
}

fn read_json_or_default<T: serde::de::DeserializeOwned + Default>(p: &Path) -> Result<T> {
    match std::fs::read_to_string(p) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("parsing {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// `20261204T183000Z` or `20261204T183000Z-2` as (stamp, n) for sorting.
fn stamp_key(stamp: &str) -> (&str, u32) {
    match stamp.split_once('-') {
        Some((s, n)) => (s, n.parse().unwrap_or(0)),
        None => (stamp, 0),
    }
}

/// A history file's compact stamp (`20261204T183000Z`) as RFC 3339; anything
/// else is kept as it is.
fn stamp_rfc3339(stamp: &str) -> String {
    let s = stamp_key(stamp).0;
    let b = s.as_bytes();
    if b.len() == 16
        && b[8] == b'T'
        && b[15] == b'Z'
        && s[..8]
            .bytes()
            .chain(s[9..15].bytes())
            .all(|c| c.is_ascii_digit())
    {
        format!(
            "{}-{}-{}T{}:{}:{}Z",
            &s[0..4],
            &s[4..6],
            &s[6..8],
            &s[9..11],
            &s[11..13],
            &s[13..15]
        )
    } else {
        stamp.to_string()
    }
}

/// A file's modified time as RFC 3339, or now.
fn modified_rfc3339(p: &Path) -> String {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(crate::folder::now_rfc3339, |d| {
            crate::folder::rfc3339(d.as_secs() as i64)
        })
}

/// Whether the database has a table called `table` (a read-only copy of an
/// older database may not).
fn has_table(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .exists([table])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = r#"{"a":1}"#;
    const B: &str = r#"{"a":2}"#;

    #[test]
    fn faces_keep_one_key_and_many_angles() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.faces().unwrap(), vec![]);
        let f = s
            .create_face("f1", "key", " Gill's Nose ", None)
            .unwrap()
            .unwrap();
        assert_eq!(
            (f.key_photo.as_str(), f.name.as_str()),
            ("key", "Gill's Nose")
        );
        assert_eq!(f.angles, Vec::<String>::new());
        // A retry with the same id is the same face; another face can't share the key.
        assert_eq!(
            s.create_face("f1", "key", "x", None).unwrap().unwrap().name,
            "Gill's Nose"
        );
        assert_eq!(
            s.create_face("f2", "key", "", None).unwrap(),
            Err(FaceError::KeyOfAnother("f1".into()))
        );
        assert_eq!(
            s.create_face("f2", "k2", &"x".repeat(MAX_FACE_NAME + 1), None)
                .unwrap(),
            Err(FaceError::Name)
        );
        s.create_face("f2", "k2", "", None).unwrap().unwrap();

        // Angles: once each, never the face's own key; one photo can be an angle of two faces.
        s.add_face_angle("f1", "left").unwrap().unwrap();
        s.add_face_angle("f1", "left").unwrap().unwrap();
        s.add_face_angle("f1", "right").unwrap().unwrap();
        s.add_face_angle("f2", "right").unwrap().unwrap();
        assert_eq!(
            s.add_face_angle("f1", "key").unwrap(),
            Err(FaceError::KeyIsAngle)
        );
        assert_eq!(
            s.add_face_angle("nope", "x").unwrap(),
            Err(FaceError::NoFace)
        );
        assert_eq!(s.face("f1").unwrap().unwrap().angles, vec!["left", "right"]);
        assert_eq!(s.face("f2").unwrap().unwrap().angles, vec!["right"]);

        // A new key: the old key becomes an angle, the new one stops being one.
        s.set_face_key("f1", "left").unwrap().unwrap();
        let f = s.face("f1").unwrap().unwrap();
        assert_eq!(f.key_photo, "left");
        assert_eq!(f.angles, vec!["right", "key"]);
        assert_eq!(
            s.set_face_key("f1", "k2").unwrap(),
            Err(FaceError::KeyOfAnother("f2".into()))
        );
        assert_eq!(s.set_face_key("nope", "x").unwrap(), Err(FaceError::NoFace));
        s.set_face_key("f1", "left").unwrap().unwrap(); // already the key: no change
        assert_eq!(s.face("f1").unwrap().unwrap().angles, vec!["right", "key"]);

        s.rename_face("f2", "Boy Scout face").unwrap().unwrap();
        assert_eq!(s.face("f2").unwrap().unwrap().name, "Boy Scout face");
        assert_eq!(s.rename_face("nope", "x").unwrap(), Err(FaceError::NoFace));
        assert_eq!(
            s.rename_face("f2", &"x".repeat(MAX_FACE_NAME + 1)).unwrap(),
            Err(FaceError::Name)
        );

        assert!(s.remove_face_angle("f1", "right").unwrap());
        assert!(!s.remove_face_angle("f1", "right").unwrap());
        assert!(s.delete_face("f1").unwrap());
        assert!(!s.delete_face("f1").unwrap());
        let left: Vec<String> = s.faces().unwrap().into_iter().map(|f| f.id).collect();
        assert_eq!(left, vec!["f2"]);
        // Its key is free again.
        s.create_face("f3", "left", "", None).unwrap().unwrap();
    }

    #[test]
    fn faces_tables_are_added_to_a_version_2_file_that_lacks_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("climbid.db");
        drop(Store::open(&path).unwrap());
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("DROP TABLE face_angles; DROP TABLE faces;")
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        s.create_face("f", "k", "", None).unwrap().unwrap();
        assert_eq!(s.faces().unwrap().len(), 1);
    }

    #[test]
    fn sidecars_round_trip_and_history_keeps_replaced_versions() {
        let s = Store::in_memory().unwrap();
        assert!(s.is_empty().unwrap());
        assert_eq!(s.sidecar_json("p").unwrap(), None);
        s.put_sidecar("p", A, true).unwrap();
        assert!(s.history("p").unwrap().is_empty(), "nothing replaced yet");
        s.put_sidecar("p", A, true).unwrap();
        assert!(
            s.history("p").unwrap().is_empty(),
            "same text isn't a new version"
        );
        s.put_sidecar("p", B, true).unwrap();
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(B));
        let h = s.history("p").unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].json, A);
        assert!(h[0].replaced_at.ends_with('Z'));
        s.put_sidecar("p", A, false).unwrap();
        assert_eq!(s.history("p").unwrap().len(), 1, "no history asked for");
        assert_eq!(s.sidecars().unwrap(), vec![("p".into(), A.into())]);
        assert!(!s.is_empty().unwrap());
    }

    #[test]
    fn recent_history_is_newest_first_per_photo_and_says_when_there_is_more() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.recent_history("p", 5).unwrap(), (vec![], false));
        for n in 1..=4 {
            s.put_sidecar("p", &format!(r#"{{"a":{n}}}"#), true)
                .unwrap();
            s.put_sidecar("q", &format!(r#"{{"q":{n}}}"#), true)
                .unwrap();
        }
        // p kept versions 1, 2, 3 (4 is current).
        let (all, more) = s.recent_history("p", 5).unwrap();
        assert!(!more);
        let texts: Vec<&str> = all.iter().map(|e| e.json.as_str()).collect();
        assert_eq!(texts, [r#"{"a":3}"#, r#"{"a":2}"#, r#"{"a":1}"#]);
        assert!(all.windows(2).all(|w| w[0].seq > w[1].seq));
        assert!(all.iter().all(|e| e.replaced_at.ends_with('Z')));
        let (two, more) = s.recent_history("p", 2).unwrap();
        assert!(more);
        assert_eq!(two, all[..2].to_vec());
        let (three, more) = s.recent_history("p", 3).unwrap();
        assert!(!more, "exactly as many as asked for is not more");
        assert_eq!(three.len(), 3);
        // Another photo's versions never show.
        assert!(
            s.recent_history("q", 9)
                .unwrap()
                .0
                .iter()
                .all(|e| e.json.contains("\"q\""))
        );
        assert_eq!(s.recent_history("r", 9).unwrap(), (vec![], false));
    }

    #[test]
    fn a_sidecar_that_does_not_parse_is_an_error_not_a_missing_one() {
        let s = Store::in_memory().unwrap();
        s.put_sidecar("bad", "{oops", false).unwrap();
        assert!(s.sidecar("bad").is_err());
        assert!(s.sidecar("none").unwrap().is_none());
    }

    #[test]
    fn names_and_areas_set_and_clear() {
        let s = Store::in_memory().unwrap();
        s.set_name("p", Some("Left side")).unwrap();
        s.set_name("p", Some("Right side")).unwrap();
        s.set_name("q", Some("Q")).unwrap();
        s.set_name("q", None).unwrap();
        s.set_name("never", None).unwrap();
        assert_eq!(
            s.names().unwrap(),
            BTreeMap::from([("p".into(), "Right side".into())])
        );
        s.set_area("p", Some("area-1")).unwrap();
        s.set_area("p", Some("area-2")).unwrap();
        assert_eq!(
            s.areas().unwrap(),
            BTreeMap::from([("p".into(), "area-2".into())])
        );
        s.set_area("p", None).unwrap();
        assert!(s.areas().unwrap().is_empty());
    }

    #[test]
    fn notes_and_voice_clips_set_replace_and_clear() {
        let s = Store::in_memory().unwrap();
        assert!(s.notes().unwrap().is_empty());
        s.set_note("p", Some("big roof, left of the gully"))
            .unwrap();
        s.set_note("p", Some("big roof, right of the gully"))
            .unwrap();
        s.set_note("q", Some("Q")).unwrap();
        s.set_note("q", None).unwrap();
        s.set_note("never", None).unwrap();
        let v = s
            .set_voice("p", Some(("audio/webm", 4200, b"first")))
            .unwrap()
            .unwrap();
        assert_eq!(
            (v.mime.as_str(), v.duration_ms, v.bytes),
            ("audio/webm", 4200, 5)
        );
        s.set_voice("p", Some(("audio/mp4", 900, b"second clip")))
            .unwrap();
        s.set_voice("r", Some(("audio/ogg", 100, b"r"))).unwrap();
        let notes = s.notes().unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(
            notes["p"].text.as_deref(),
            Some("big roof, right of the gully")
        );
        let pv = notes["p"].voice.as_ref().unwrap();
        assert_eq!(
            (pv.mime.as_str(), pv.duration_ms, pv.bytes),
            ("audio/mp4", 900, 11)
        );
        assert_eq!(notes["r"].text, None, "a voice clip alone is a note");
        assert_eq!(
            s.voice("p").unwrap(),
            Some(("audio/mp4".to_string(), b"second clip".to_vec()))
        );
        assert_eq!(s.set_voice("p", None).unwrap(), None);
        assert_eq!(s.voice("p").unwrap(), None);
        assert_eq!(s.notes().unwrap()["p"].voice, None);
        assert!(!s.notes().unwrap()["p"].is_empty());
    }

    #[test]
    fn delete_moves_the_sidecar_into_the_trash_and_restore_puts_it_back() {
        let s = Store::in_memory().unwrap();
        users(&s, &["me@x"]);
        // Nobody the users table knows can't be recorded as the deleter.
        assert!(
            s.trash_photo("p", "2026-12-04T00:00:00Z", Some(nobody()))
                .is_err()
        );
        s.put_sidecar("p", A, false).unwrap();
        let t = s
            .trash_photo("p", "2026-12-04T00:00:00Z", Some(who(&s, "me@x")))
            .unwrap();
        assert_eq!(t.sidecar.as_deref(), Some(A));
        assert_eq!(s.sidecar_json("p").unwrap(), None);
        assert_eq!(s.trash().unwrap(), vec![t.clone()]);
        let back = s.restore_photo("p").unwrap().unwrap();
        assert_eq!(back, t);
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(A));
        let left = s.trash().unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(s.restore_photo("p").unwrap(), None, "not in the trash");
        // A photo with no lines yet can be deleted and restored too.
        let t = s.trash_photo("bare", "2026-12-04T00:00:00Z", None).unwrap();
        assert_eq!(t.sidecar, None);
        s.restore_photo("bare").unwrap().unwrap();
        assert_eq!(s.sidecar_json("bare").unwrap(), None);
    }

    fn old_layout(dir: &Path) {
        std::fs::create_dir_all(dir.join(HISTORY_DIR)).unwrap();
        std::fs::create_dir_all(dir.join(TRASH_DIR)).unwrap();
        std::fs::write(dir.join("p.json"), B).unwrap();
        std::fs::write(dir.join("bad.json"), "{oops").unwrap();
        std::fs::write(dir.join("p.json.tmp"), "half").unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        std::fs::write(
            dir.join(HISTORY_DIR).join("p.20261203T100000Z-1.json"),
            "v2",
        )
        .unwrap();
        std::fs::write(dir.join(HISTORY_DIR).join("p.20261203T100000Z.json"), "v1").unwrap();
        std::fs::write(dir.join(HISTORY_DIR).join("p.20261204T090000Z.json"), "v3").unwrap();
        std::fs::write(dir.join(NAMES_FILE), r#"{"p":"Left"}"#).unwrap();
        std::fs::write(dir.join(AREAS_FILE), r#"{"p":"area-1"}"#).unwrap();
        std::fs::write(
            dir.join(TRASH_DIR).join("gone.json"),
            r#"{"id":"gone","deleted_at":"2026-12-04T01:00:00Z","deleted_by":"me@x","sidecar":"{\"a\":3}"}"#,
        )
        .unwrap();
    }

    #[test]
    fn import_reads_the_whole_old_layout_in_order() {
        let dir = tempfile::tempdir().unwrap();
        old_layout(dir.path());
        let s = Store::in_memory().unwrap();
        users(&s, &["me@x"]);
        let n = s.import_folder(dir.path()).unwrap();
        assert_eq!(
            n,
            Imported {
                sidecars: 2,
                history: 3,
                names: 1,
                areas: 1,
                trash: 1
            }
        );
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(B));
        assert_eq!(
            s.sidecar_json("bad").unwrap().as_deref(),
            Some("{oops"),
            "kept as it was, for check to report"
        );
        let h: Vec<_> = s.history("p").unwrap();
        assert_eq!(
            h.iter().map(|v| v.json.as_str()).collect::<Vec<_>>(),
            ["v1", "v2", "v3"]
        );
        assert_eq!(h[0].replaced_at, "2026-12-03T10:00:00Z");
        assert_eq!(s.names().unwrap()["p"], "Left");
        assert_eq!(s.areas().unwrap()["p"], "area-1");
        let t = &s.trash().unwrap()[0];
        assert_eq!(t.id, "gone");
        assert_eq!(crate::db::email_of(&t.deleted_by), Some("me@x"));
        assert_eq!(t.sidecar.as_deref(), Some(r#"{"a":3}"#));
        assert!(s.meta("imported_from").unwrap().is_some());
        assert!(s.meta("imported_at").unwrap().is_some());
        // The folder is left as it was.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("p.json")).unwrap(),
            B
        );
    }

    #[test]
    fn import_refuses_a_database_that_has_anything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        old_layout(dir.path());
        let s = Store::in_memory().unwrap();
        s.set_name("x", Some("X")).unwrap();
        let e = s.import_folder(dir.path()).unwrap_err().to_string();
        assert!(e.contains("empty"), "{e}");
        // And a second import over a first one.
        let s = Store::in_memory().unwrap();
        s.import_folder(dir.path()).unwrap();
        assert!(s.import_folder(dir.path()).is_err());
        // Even an empty folder's import counts, so it isn't imported twice.
        let empty = tempfile::tempdir().unwrap();
        let s = Store::in_memory().unwrap();
        s.import_folder(empty.path()).unwrap();
        assert!(!s.is_empty().unwrap());
    }

    #[test]
    fn a_broken_desk_file_fails_the_import_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        old_layout(dir.path());
        std::fs::write(dir.path().join(TRASH_DIR).join("bad.json"), "{oops").unwrap();
        let s = Store::in_memory().unwrap();
        assert!(s.import_folder(dir.path()).is_err());
        assert!(s.is_empty().unwrap());
        assert!(
            Store::in_memory()
                .unwrap()
                .import_folder(&dir.path().join("nope"))
                .is_err()
        );
    }

    #[test]
    fn export_then_import_gives_the_same_data() {
        let dir = tempfile::tempdir().unwrap();
        old_layout(dir.path());
        let a = Store::in_memory().unwrap();
        a.import_folder(dir.path()).unwrap();
        let out = dir.path().join("out");
        a.export_folder(&out).unwrap();
        let b = Store::in_memory().unwrap();
        b.import_folder(&out).unwrap();
        assert_eq!(a.sidecars().unwrap(), b.sidecars().unwrap());
        assert_eq!(a.history("p").unwrap(), b.history("p").unwrap());
        assert_eq!(a.names().unwrap(), b.names().unwrap());
        assert_eq!(a.areas().unwrap(), b.areas().unwrap());
        assert_eq!(a.trash().unwrap(), b.trash().unwrap());
        // Never over a folder that has files in it.
        assert!(a.export_folder(dir.path()).is_err());
    }

    #[test]
    fn a_database_file_keeps_everything_across_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/annotations.db");
        {
            let s = Store::open(&path).unwrap();
            s.put_sidecar("p", A, true).unwrap();
            s.put_sidecar("p", B, true).unwrap();
            s.set_name("p", Some("Left")).unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(B));
        assert_eq!(s.history("p").unwrap().len(), 1);
        assert_eq!(s.names().unwrap()["p"], "Left");
        assert_eq!(s.source(), path);
        // open_any opens a file the same way, writable.
        let s = Store::open_any(&path).unwrap();
        s.set_name("q", Some("Q")).unwrap();
    }

    #[test]
    fn open_refuses_a_folder_and_open_any_reads_it_read_only() {
        let dir = tempfile::tempdir().unwrap();
        old_layout(dir.path());
        let e = Store::open(dir.path()).err().unwrap().to_string();
        assert!(e.contains("annotations import"), "{e}");
        let s = Store::open_any(dir.path()).unwrap();
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(B));
        assert!(s.put_sidecar("p", A, false).is_err());
        assert!(s.set_name("p", None).is_err());
        assert!(s.set_area("p", None).is_err());
        assert!(s.trash_photo("p", "t", None).is_err());
        assert!(s.restore_photo("gone").is_err());
        assert_eq!(
            s.sidecar_json("p").unwrap().as_deref(),
            Some(B),
            "unchanged"
        );
        assert!(Store::open_any(&dir.path().join("missing.db")).is_err());
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        let e = Store::open(&path).err().unwrap().to_string();
        assert!(e.contains("schema version"), "{e}");
    }

    #[test]
    fn a_snapshot_is_a_full_copy_taken_while_the_database_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("annotations.db");
        let live = Store::open(&src).unwrap();
        live.put_sidecar("p", A, true).unwrap();
        live.put_sidecar("p", B, true).unwrap();
        live.set_name("p", Some("Left")).unwrap();
        let copy = dir.path().join("copy.db");
        snapshot(&src, &copy).unwrap();
        // Writes after the snapshot aren't in it.
        live.set_name("p", Some("Right")).unwrap();
        let c = Store::open(&copy).unwrap();
        assert_eq!(c.sidecar_json("p").unwrap().as_deref(), Some(B));
        assert_eq!(c.history("p").unwrap().len(), 1);
        assert_eq!(c.names().unwrap()["p"], "Left");
        // Never over an existing file, and never from a missing one.
        assert!(snapshot(&src, &copy).is_err());
        assert!(snapshot(&dir.path().join("none.db"), &dir.path().join("x.db")).is_err());
        assert!(!dir.path().join("none.db").exists(), "nothing created");
    }

    #[test]
    fn stamps_convert_to_rfc3339() {
        assert_eq!(stamp_rfc3339("20261204T183000Z"), "2026-12-04T18:30:00Z");
        assert_eq!(stamp_rfc3339("20261204T183000Z-3"), "2026-12-04T18:30:00Z");
        assert_eq!(stamp_rfc3339("whenever"), "whenever");
    }

    #[test]
    fn a_retired_author_reads_as_nobody_and_an_unknown_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        users(&s, &["gone@x", "stays@x", "crag@x"]);
        let o = |climb: &str, by: &str| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: "suggested".into(),
            from_photo: None,
            by: Some(who(&s, by)),
            approved_by: Some(who(&s, "crag@x")),
            at: "2026-12-04T20:00:00Z".into(),
            seq: 0,
            method: None,
        };
        s.set_origins(&[o("c1", "gone@x"), o("c2", "gone@x"), o("c3", "stays@x")])
            .unwrap();
        // "Delete my data" retires the row: it keeps its id and loses the address.
        s.raw()
            .execute(
                "UPDATE users SET email = NULL, role = 'retired' WHERE email = 'gone@x'",
                [],
            )
            .unwrap();
        let rows = s.origins_of_photo("p").unwrap();
        assert_eq!(rows.len(), 3, "every line's record stays");
        for r in &rows {
            assert_eq!(crate::db::email_of(&r.approved_by), Some("crag@x"));
            let want = (r.climb_uuid == "c3").then_some("stays@x");
            assert_eq!(crate::db::email_of(&r.by), want, "{}", r.climb_uuid);
        }
        // Someone the users table doesn't know: refused, and the batch is not written.
        let unknown = Origin {
            by: Some(nobody()),
            ..o("c5", "stays@x")
        };
        assert!(s.set_origins(&[o("c4", "stays@x"), unknown]).is_err());
        assert_eq!(s.origins_of_photo("p").unwrap().len(), 3);
        // Read and saved again, a retired author's line still points at their
        // row: the link isn't lost because the address is.
        let gone_row = who(&s, "stays@x").id.0 - 1;
        let mut c1 = rows.iter().find(|r| r.climb_uuid == "c1").unwrap().clone();
        assert_eq!(
            c1.by.as_ref().map(|p| (p.id.0, p.email.clone())),
            Some((gone_row, None))
        );
        c1.kind = "redrawn".into();
        s.set_origins(&[c1]).unwrap();
        let by: i64 = s
            .raw()
            .query_row(
                "SELECT by_user FROM line_origins WHERE climb_uuid = 'c1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(by, gone_row);
    }

    #[test]
    fn line_origins_replace_per_photo_and_climb_and_come_back_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let s = Store::open(&path).unwrap();
        users(&s, &["a@x"]);
        let o = |photo: &str, climb: &str, kind: &str, from: Option<&str>| Origin {
            photo_id: photo.into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: from.map(String::from),
            by: Some(who(&s, "a@x")),
            approved_by: None,
            at: "2026-12-04T20:00:00Z".into(),
            seq: 0,
            method: None,
        };
        s.set_origins(&[o("p", "c1", "drawn", None), o("p", "c2", "drawn", None)])
            .unwrap();
        s.set_origins(&[o("q", "c1", "drawn", None)]).unwrap();
        s.set_origins(&[o("p", "c1", "redrawn", Some("q"))])
            .unwrap();
        let c1 = s.origins_of_climb("c1").unwrap();
        assert_eq!(c1.len(), 2);
        assert_eq!(
            (c1[0].photo_id.as_str(), c1[0].kind.as_str()),
            ("p", "redrawn")
        );
        assert_eq!(c1[0].from_photo.as_deref(), Some("q"));
        assert!(c1[0].seq > c1[1].seq);
        assert_eq!(s.origins_of_photo("p").unwrap().len(), 2);
        drop(s);
        // Reopening keeps rows.
        let s = Store::open(&path).unwrap();
        assert_eq!(s.origins_of_climb("c1").unwrap().len(), 2);
    }

    #[test]
    fn line_methods_are_kept_and_a_row_without_one_keeps_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        let o = |climb: &str, kind: &str, method: Option<&str>| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: method.map(String::from),
        };
        s.set_origins(&[
            o("c1", "drawn", Some("snapped")),
            o("c2", "identify", Some("guess")),
            o("c3", "drawn", None),
        ])
        .unwrap();
        let method = |climb: &str| {
            s.origins_of_photo("p")
                .unwrap()
                .into_iter()
                .find(|r| r.climb_uuid == climb)
                .unwrap()
                .method
        };
        assert_eq!(method("c1").as_deref(), Some("snapped"));
        assert_eq!(method("c2").as_deref(), Some("guess"));
        assert_eq!(method("c3"), None);
        // Carried: the line moved, so its method changes.
        s.set_origins(&[o("c1", "redrawn", Some("carried"))])
            .unwrap();
        assert_eq!(method("c1").as_deref(), Some("carried"));
        // Couldn't be carried: the line stays as it was, and so does its method.
        s.set_origins(&[o("c1", "own", None)]).unwrap();
        assert_eq!(method("c1").as_deref(), Some("carried"));
        let rows = s.origins_of_photo("p").unwrap();
        let c1 = rows.iter().find(|r| r.climb_uuid == "c1").unwrap();
        assert_eq!(c1.kind, "own");
        // Every method in the list is taken.
        for (i, m) in LINE_METHODS.iter().enumerate() {
            s.set_origins(&[o(&format!("m{i}"), "drawn", Some(m))])
                .unwrap();
            assert_eq!(method(&format!("m{i}")).as_deref(), Some(*m));
        }
        assert!(CLIENT_LINE_METHODS.iter().all(|m| LINE_METHODS.contains(m)));
        assert!(
            !CLIENT_LINE_METHODS.contains(&"carried") && !CLIENT_LINE_METHODS.contains(&"guess")
        );
    }

    #[test]
    fn an_unknown_line_method_is_refused_and_nothing_in_the_batch_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        let o = |climb: &str, method: &str| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: "drawn".into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: Some(method.into()),
        };
        let err = s
            .set_origins(&[o("c1", "hand"), o("c2", "magic")])
            .unwrap_err();
        assert!(err.to_string().contains("magic"), "{err}");
        let left = s.origins_of_photo("p").unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn line_checks_replace_per_photo_and_climb_clear_and_forget_the_checker() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        users(&s, &["a@x", "b@x"]);
        let c = |climb: &str, on: &str, by: &str| Check {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            checked_on: on.into(),
            by: Some(who(&s, by)),
            line_hash: "abc".into(),
            at: "2026-12-08T20:00:00Z".into(),
        };
        assert!(s.checks_of_photo("p").unwrap().is_empty());
        s.set_check(&c("c1", "2026-12-01", "a@x")).unwrap();
        s.set_check(&c("c2", "2026-12-01", "b@x")).unwrap();
        s.set_check(&c("c1", "2026-12-08", "a@x")).unwrap();
        let got = s.checks_of_photo("p").unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got["c1"].checked_on, "2026-12-08", "the latest check wins");
        assert!(s.checks_of_photo("q").unwrap().is_empty());
        assert!(s.clear_check("p", "c2").unwrap());
        assert!(!s.clear_check("p", "c2").unwrap(), "nothing left to clear");
        retire(&s, "a@x");
        let got = s.checks_of_photo("p").unwrap();
        let by = got["c1"]
            .by
            .as_ref()
            .expect("the check still points at their row");
        assert_eq!(by.email, None, "the check stays, without the name");
        assert_eq!(got["c1"].checked_on, "2026-12-08");
    }

    #[test]
    fn line_hash_follows_the_shape_only() {
        use crate::format::Line;
        let mut a: Line = serde_json::from_value(serde_json::json!({
            "climb_uuid": "c1", "climb_name": "One", "points": [[0.1, 0.9], [0.2, 0.1]]
        }))
        .unwrap();
        let h = line_hash(&a);
        assert_eq!(h.len(), 16);
        a.climb_name = "Renamed".into();
        a.note = "a note".into();
        assert_eq!(line_hash(&a), h, "name and note don't count");
        a.points[1] = [0.2, 0.15];
        assert_ne!(line_hash(&a), h, "a moved point does");
        let moved = line_hash(&a);
        a.hidden = vec![[0, 1]];
        assert_ne!(line_hash(&a), moved, "so does a hidden stretch");
    }

    #[test]
    fn a_line_is_a_persons_unless_carried_or_guessed() {
        let o = |kind: &str, method: Option<&str>| Origin {
            photo_id: "p".into(),
            climb_uuid: "c".into(),
            kind: kind.into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: method.map(String::from),
        };
        for (kind, method, theirs) in [
            ("drawn", None, true),
            ("drawn", Some("hand"), true),
            ("drawn", Some("snapped"), true),
            ("drawn", Some("named_by_order"), true),
            ("suggested", Some("hand"), true),
            ("suggested", None, true),
            ("drawn", Some("manual_aligned"), false),
            ("redrawn", None, false),
            ("redrawn", Some("carried"), false),
            ("identify", Some("guess"), false),
            ("identify", None, false),
            ("guess", None, false),
            ("guess", Some("guess"), false),
            ("confirmed", None, false),
            ("confirmed", Some("manual_aligned"), false),
            // A line that couldn't be carried kept its own shape; its method says how that was made.
            ("own", Some("hand"), true),
            ("own", Some("carried"), false),
        ] {
            assert_eq!(o(kind, method).by_a_person(), theirs, "{kind} {method:?}");
        }
    }

    #[test]
    fn aliases_and_moving_a_photos_records_to_the_openbeta_id() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        users(&s, &["crag@x"]);
        let o = |photo: &str, climb: &str, kind: &str| Origin {
            photo_id: photo.into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: Some("hand".into()),
        };
        // p has only the local climb; q has both; w is another crag's same slug.
        s.set_origins(&[
            o("p", "local:pedestal", "drawn"),
            o("q", "local:pedestal", "drawn"),
            o("q", "ob-1", "suggested"),
            o("w", "local:pedestal", "drawn"),
        ])
        .unwrap();
        s.set_check(&Check {
            photo_id: "p".into(),
            climb_uuid: "local:pedestal".into(),
            checked_on: "2026-12-01".into(),
            by: None,
            line_hash: "h".into(),
            at: "2026-12-08T20:00:00Z".into(),
        })
        .unwrap();
        let alias = Alias {
            local_uuid: "local:pedestal".into(),
            climb_uuid: "ob-1".into(),
            by: Some(who(&s, "crag@x")),
            at: "2026-12-08T21:00:00Z".into(),
        };
        s.set_alias(&alias).unwrap();
        assert_eq!(s.aliases().unwrap()["local:pedestal"], alias);
        // Setting the alias alone moves nothing.
        assert_eq!(s.origins_of_climb("local:pedestal").unwrap().len(), 3);
        s.move_climb_records("p", "local:pedestal", "ob-1").unwrap();
        s.move_climb_records("q", "local:pedestal", "ob-1").unwrap();
        let ob = s.origins_of_climb("ob-1").unwrap();
        assert_eq!(ob.len(), 2);
        let q = ob.iter().find(|r| r.photo_id == "q").unwrap();
        assert_eq!(
            q.kind, "suggested",
            "a record already under the new id stays"
        );
        assert!(s.checks_of_photo("p").unwrap().contains_key("ob-1"));
        assert!(
            !s.checks_of_photo("p")
                .unwrap()
                .contains_key("local:pedestal")
        );
        let left: Vec<String> = s
            .origins_of_climb("local:pedestal")
            .unwrap()
            .into_iter()
            .map(|r| r.photo_id)
            .collect();
        assert_eq!(left, ["w"], "the other crag's photo is untouched");

        // Pointed at another climb later: the alias follows.
        s.set_alias(&Alias {
            climb_uuid: "ob-2".into(),
            ..alias.clone()
        })
        .unwrap();
        assert_eq!(s.aliases().unwrap()["local:pedestal"].climb_uuid, "ob-2");
        retire(&s, "crag@x");
        let by = s.aliases().unwrap()["local:pedestal"].by.clone();
        assert_eq!(by.map(|p| p.email), Some(None), "kept, without the name");
        assert!(s.remove_alias("local:pedestal").unwrap());
        assert!(!s.remove_alias("local:pedestal").unwrap());
        assert!(s.aliases().unwrap().is_empty());
        assert_eq!(
            s.origins_of_climb("ob-1").unwrap().len(),
            2,
            "moved records stay"
        );
    }

    #[test]
    fn an_alias_must_map_local_to_openbeta() {
        let s = Store::in_memory().unwrap();
        let a = |local: &str, to: &str| Alias {
            local_uuid: local.into(),
            climb_uuid: to.into(),
            by: None,
            at: "2026-12-08T21:00:00Z".into(),
        };
        assert!(s.set_alias(&a("ob-1", "ob-2")).is_err());
        assert!(s.set_alias(&a("local:x", "local:y")).is_err());
        assert!(s.aliases().unwrap().is_empty());
    }

    #[test]
    fn rock_pieces_are_stored_replaced_and_listed_by_model() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("a.db")).unwrap();
        assert_eq!(st.rock_pieces("p1").unwrap(), None);
        assert!(st.rock_piece_models().unwrap().is_empty());
        st.set_rock_pieces("p1", "m-v1", r#"[{"rings":[],"rock":true}]"#)
            .unwrap();
        st.set_rock_pieces("p2", "m-v1", "[]").unwrap();
        let got = st.rock_pieces("p1").unwrap().unwrap();
        assert_eq!((got.photo_id.as_str(), got.model.as_str()), ("p1", "m-v1"));
        assert!(got.pieces.contains("rock"));
        assert!(!got.made_at.is_empty(), "made_at is empty");
        st.set_rock_pieces("p1", "m-v2", "[]").unwrap();
        let got = st.rock_pieces("p1").unwrap().unwrap();
        assert_eq!((got.model.as_str(), got.pieces.as_str()), ("m-v2", "[]"));
        let models = st.rock_piece_models().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models["p1"], "m-v2");
        assert_eq!(models["p2"], "m-v1");
    }

    #[test]
    fn the_first_uploader_stands_and_a_retired_one_reads_as_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("a.db")).unwrap();
        users(&st, &["a@example.com", "b@example.com"]);
        assert!(st.uploaders().unwrap().is_empty());
        assert!(st.set_uploader("p1", who(&st, "a@example.com").id).unwrap());
        assert!(st.set_uploader("p2", who(&st, "b@example.com").id).unwrap());
        assert!(st.set_uploader("p3", who(&st, "a@example.com").id).unwrap());
        // A retry, or someone else sending the same photo, changes nothing.
        assert!(!st.set_uploader("p1", who(&st, "a@example.com").id).unwrap());
        assert!(!st.set_uploader("p1", who(&st, "b@example.com").id).unwrap());
        // Someone the users table doesn't know can't be an uploader.
        assert!(st.set_uploader("p4", nobody().id).is_err());
        let up = st.uploaders().unwrap();
        assert_eq!(up.len(), 3);
        assert_eq!(up["p1"], "a@example.com");
        assert_eq!(up["p2"], "b@example.com");

        let a = who(&st, "a@example.com").id;
        assert_eq!(st.named(a).unwrap(), (0, 0, 2));
        assert_eq!(st.named(nobody().id).unwrap(), (0, 0, 0));
        retire(&st, "a@example.com");
        assert_eq!(st.named(a).unwrap(), (0, 0, 2), "still their row's");
        let fresh = who(&st, "a@example.com").id;
        assert_ne!(fresh, a);
        assert_eq!(st.named(fresh).unwrap(), (0, 0, 0));
        let up = st.uploaders().unwrap();
        assert_eq!(up.len(), 1);
        assert_eq!(up["p2"], "b@example.com");
    }

    #[test]
    fn a_version_1_annotations_file_is_refused_with_how_to_merge_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("annotations.db");
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 1)
            .unwrap();
        let e = Store::open(&path).err().unwrap().to_string();
        assert!(e.contains("db merge"), "{e}");
    }

    /// The user signed in as `email`, added if they aren't one yet.
    fn who(s: &Store, email: &str) -> Person {
        crate::db::add_test_user(&s.raw(), email).unwrap()
    }

    /// A person no row of the users table stands for.
    fn nobody() -> Person {
        Person {
            id: UserId(999_999),
            email: None,
        }
    }

    fn users(s: &Store, emails: &[&str]) {
        for e in emails {
            crate::db::add_test_user(&s.raw(), e).unwrap();
        }
    }

    /// What "Delete my data" does to the users row.
    fn retire(s: &Store, email: &str) {
        s.raw()
            .execute(
                "UPDATE users SET email = NULL, role = 'retired' WHERE email = ?1",
                [email],
            )
            .unwrap();
    }
}
