//! The annotations database: every photo's sidecar, its earlier versions, and
//! what the desk keeps about photos (display names, areas set by hand, deleted
//! photos). One SQLite file, `annotations.db`, beside the server's other
//! databases.
//!
//! Sidecars are stored as the same `climbid-engine/topo@1` JSON as before, byte
//! for byte, so validation and the format don't change. A save that replaces a
//! sidecar and keeps the old one in history, a delete that moves a sidecar into
//! the trash, and a restore are each one transaction.
//!
//! The older layout, a folder of `<id>.json` sidecars with `.history/` and
//! `.desk/{names.json,areas.json,trash/}`, can be imported ([`Store::import_folder`]),
//! exported ([`Store::export_folder`]), or opened read-only ([`Store::open_any`]).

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
const SCHEMA_VERSION: i64 = 1;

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
    deleted_by TEXT,
    sidecar    TEXT
);
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// Where each photo's line for a climb came from. Added after schema version 1
/// without a version bump, so older builds still open the file (they ignore it).
const ORIGINS: &str = "
CREATE TABLE IF NOT EXISTS line_origins (
    photo_id    TEXT NOT NULL,
    climb_uuid  TEXT NOT NULL,
    kind        TEXT NOT NULL,
    from_photo  TEXT,
    by_email    TEXT,
    approved_by TEXT,
    at          TEXT NOT NULL,
    seq         INTEGER NOT NULL,
    PRIMARY KEY (photo_id, climb_uuid)
);
CREATE INDEX IF NOT EXISTS line_origins_climb ON line_origins(climb_uuid);
";

/// How each line was made (see [`LINE_METHODS`]). A column added to
/// `line_origins` later still, again without a version bump: an older build
/// names its columns, so it reads and writes the table as before and leaves
/// this one alone (a line it saves keeps the method recorded before).
const ORIGIN_METHOD: &str = "ALTER TABLE line_origins ADD COLUMN method TEXT";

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

/// Notes about a photo, typed or spoken at the crag or on the desk, so it's
/// clear later which rock it shows. Added after schema version 1 without a
/// version bump, like `line_origins`. The voice clip is kept apart so listing
/// notes never reads the audio.
const NOTES: &str = "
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
";

/// Lines someone confirmed standing at the base of the climb, as against lines
/// drawn from memory or carried by the matcher. One row per photo and climb:
/// the latest check. `line_hash` is the line as it was when checked, so a line
/// changed since reads as no longer checked. Added after schema version 1
/// without a version bump, like `line_origins`.
const CHECKS: &str = "
CREATE TABLE IF NOT EXISTS line_checks (
    photo_id   TEXT NOT NULL,
    climb_uuid TEXT NOT NULL,
    checked_on TEXT NOT NULL,
    by_email   TEXT,
    line_hash  TEXT NOT NULL,
    at         TEXT NOT NULL,
    PRIMARY KEY (photo_id, climb_uuid)
);
";

/// Climbs drawn as `local:<slug>` (missing from OpenBeta at the time) that have
/// since appeared upstream, with the id OpenBeta gave them. Lines move over to
/// the new id, and anything still sending the local id is mapped on save.
/// Added after schema version 1 without a version bump, like `line_origins`.
const ALIASES: &str = "
CREATE TABLE IF NOT EXISTS climb_aliases (
    local_uuid TEXT PRIMARY KEY,
    climb_uuid TEXT NOT NULL,
    by_email   TEXT,
    at         TEXT NOT NULL
);
";

/// Rock pieces: a photo split into pieces by a segmentation model (MobileSAM, run
/// as a nightly batch on the home box), each with a guess of whether it is rock.
/// The desk shows them so a person can flip the wrong ones and use the rock
/// pieces as the photo's rock mask. One row per photo; a new run replaces it.
/// Added after schema version 1 without a version bump, like `line_origins`.
const ROCK_PIECES: &str = "
CREATE TABLE IF NOT EXISTS rock_pieces (
    photo_id TEXT PRIMARY KEY,
    model    TEXT NOT NULL,
    pieces   TEXT NOT NULL,
    made_at  TEXT NOT NULL
);
";

/// Who uploaded each reference photo: the signed-in account that took it on the
/// capture page, or whose suggestion became it. `by_email` is cleared (the row
/// and its time stay) by "Delete my data". Photos from before this table, and
/// photos imported from a field export, have no row. Added after schema
/// version 1 without a version bump, like `line_origins`.
const UPLOADERS: &str = "
CREATE TABLE IF NOT EXISTS photo_uploaders (
    photo_id    TEXT PRIMARY KEY,
    by_email    TEXT,
    uploaded_at TEXT NOT NULL
);
";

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

/// A `local:` climb and the OpenBeta climb it turned out to be.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Alias {
    /// `local:<slug>`.
    pub local_uuid: String,
    /// The OpenBeta climb UUID.
    pub climb_uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub at: String,
}

/// A line confirmed at the crag.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub photo_id: String,
    pub climb_uuid: String,
    /// The day it was checked at the crag, `YYYY-MM-DD` in the checker's own time zone.
    pub checked_on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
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
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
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
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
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
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Trashed {
    pub id: String,
    pub deleted_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_by: Option<String>,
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
                 Import it with `climbid-engine annotations import {} annotations.db`",
                path.display(),
                path.display()
            );
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // Backups and the CLI read it while the server runs.
        conn.busy_timeout(Duration::from_secs(5))?;
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            conn.pragma_update(None, "journal_mode", "WAL")?;
        }
        Self::init(conn, path.to_path_buf(), false)
    }

    /// An empty database in memory, for tests.
    pub fn in_memory() -> Result<Self> {
        Self::init(
            Connection::open_in_memory()?,
            PathBuf::from(":memory:"),
            false,
        )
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
        let has_origins = conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'line_origins'")?
            .exists([])?;
        if !has_origins && !read_only {
            conn.execute_batch(ORIGINS)?;
        }
        if !read_only && !has_column(&conn, "line_origins", "method")? {
            conn.execute_batch(ORIGIN_METHOD)?;
        }
        let has_notes = conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'photo_voice'")?
            .exists([])?;
        if !has_notes && !read_only {
            conn.execute_batch(NOTES)?;
        }
        if !read_only {
            conn.execute_batch(CHECKS)?;
            conn.execute_batch(ALIASES)?;
            conn.execute_batch(ROCK_PIECES)?;
            conn.execute_batch(UPLOADERS)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
            source,
            read_only,
        })
    }

    /// The database file (or, opened read-only, the folder it was read from).
    pub fn source(&self) -> &Path {
        &self.source
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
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
                   (photo_id, climb_uuid, kind, from_photo, by_email, approved_by, at, seq, method)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                         (SELECT COALESCE(MAX(seq), 0) + 1 FROM line_origins), ?8)
                 ON CONFLICT(photo_id, climb_uuid) DO UPDATE SET
                   kind = excluded.kind, from_photo = excluded.from_photo,
                   by_email = excluded.by_email, approved_by = excluded.approved_by,
                   at = excluded.at, seq = excluded.seq,
                   method = COALESCE(excluded.method, line_origins.method)",
                params![
                    o.photo_id,
                    o.climb_uuid,
                    o.kind,
                    o.from_photo,
                    o.by,
                    o.approved_by,
                    o.at,
                    o.method
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Takes `email` off every line it drew or suggested, for "Delete my data".
    /// The lines and the rest of their record stay. Returns how many changed.
    pub fn forget_author(&self, email: &str) -> Result<usize> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "UPDATE line_origins SET by_email = NULL WHERE by_email = ?1",
            params![email],
        )?)
    }

    /// Takes `email` off every line check it made, for "Delete my data". The
    /// checks stay. Returns how many changed.
    pub fn forget_checker(&self, email: &str) -> Result<usize> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "UPDATE line_checks SET by_email = NULL WHERE by_email = ?1",
            params![email],
        )?)
    }

    // ---- Who uploaded each photo ----

    /// Records that `email` uploaded photo `id`. The first record stands: a
    /// retried upload, or the same photo sent again by someone else, changes
    /// nothing. Whether this call recorded it.
    pub fn set_uploader(&self, id: &str, email: &str) -> Result<bool> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "INSERT INTO photo_uploaders (photo_id, by_email, uploaded_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(photo_id) DO NOTHING",
            params![id, email, crate::folder::now_rfc3339()],
        )? > 0)
    }

    /// Who uploaded each photo, by photo id. Photos with no record, or whose
    /// uploader deleted their data, aren't listed.
    pub fn uploaders(&self) -> Result<BTreeMap<String, String>> {
        let conn = self.conn();
        if !has_table(&conn, "photo_uploaders")? {
            return Ok(BTreeMap::new());
        }
        let mut q = conn
            .prepare("SELECT photo_id, by_email FROM photo_uploaders WHERE by_email IS NOT NULL")?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        Ok(rows)
    }

    /// Takes `email` off every photo it uploaded, for "Delete my data". The
    /// photos stay. Returns how many changed.
    pub fn forget_uploader(&self, email: &str) -> Result<usize> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "UPDATE photo_uploaders SET by_email = NULL WHERE by_email = ?1",
            params![email],
        )?)
    }

    // ---- Local climbs that appeared in OpenBeta ----

    /// Records that `a.local_uuid` is OpenBeta's `a.climb_uuid`, replacing an
    /// earlier alias for the same local climb. Lines and their records move
    /// photo by photo ([`Store::move_climb_records`]), since a local slug can
    /// repeat on another crag.
    pub fn set_alias(&self, a: &Alias) -> Result<()> {
        if !a.local_uuid.starts_with("local:") || a.climb_uuid.starts_with("local:") {
            bail!("an alias maps a local: climb to an OpenBeta climb");
        }
        let conn = self.writable()?;
        conn.execute(
            "INSERT INTO climb_aliases (local_uuid, climb_uuid, by_email, at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(local_uuid) DO UPDATE SET
               climb_uuid = excluded.climb_uuid, by_email = excluded.by_email, at = excluded.at",
            params![a.local_uuid, a.climb_uuid, a.by, a.at],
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
        let has = conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'climb_aliases'")?
            .exists([])?;
        if !has {
            return Ok(BTreeMap::new());
        }
        let mut q = conn.prepare(
            "SELECT local_uuid, climb_uuid, by_email, at FROM climb_aliases ORDER BY local_uuid",
        )?;
        let rows = q
            .query_map([], |r| {
                Ok(Alias {
                    local_uuid: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    by: r.get(2)?,
                    at: r.get(3)?,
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

    /// Takes `email` off every alias it set, for "Delete my data".
    pub fn forget_alias_author(&self, email: &str) -> Result<usize> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "UPDATE climb_aliases SET by_email = NULL WHERE by_email = ?1",
            params![email],
        )?)
    }

    // ---- Lines checked at the crag ----

    /// Records a check, replacing any earlier one for the same photo and climb.
    pub fn set_check(&self, c: &Check) -> Result<()> {
        let conn = self.writable()?;
        conn.execute(
            "INSERT INTO line_checks (photo_id, climb_uuid, checked_on, by_email, line_hash, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(photo_id, climb_uuid) DO UPDATE SET
               checked_on = excluded.checked_on, by_email = excluded.by_email,
               line_hash = excluded.line_hash, at = excluded.at",
            params![
                c.photo_id,
                c.climb_uuid,
                c.checked_on,
                c.by,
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
        let has = conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'line_checks'")?
            .exists([])?;
        if !has {
            return Ok(BTreeMap::new());
        }
        let mut q = conn.prepare(
            "SELECT photo_id, climb_uuid, checked_on, by_email, line_hash, at
             FROM line_checks WHERE photo_id = ?1",
        )?;
        let rows = q
            .query_map([id], |r| {
                Ok(Check {
                    photo_id: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    checked_on: r.get(2)?,
                    by: r.get(3)?,
                    line_hash: r.get(4)?,
                    at: r.get(5)?,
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
        self.origins("WHERE photo_id = ?1", id)
    }

    /// What's recorded for every photo's line for `climb`, newest first.
    pub fn origins_of_climb(&self, climb: &str) -> Result<Vec<Origin>> {
        self.origins("WHERE climb_uuid = ?1", climb)
    }

    fn origins(&self, filter: &str, key: &str) -> Result<Vec<Origin>> {
        let conn = self.conn();
        let has = conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'line_origins'")?
            .exists([])?;
        if !has {
            return Ok(vec![]);
        }
        // A file opened read-only may predate the method column.
        let method = if has_column(&conn, "line_origins", "method")? {
            "method"
        } else {
            "NULL"
        };
        let mut q = conn.prepare(&format!(
            "SELECT photo_id, climb_uuid, kind, from_photo, by_email, approved_by, at, seq, {method}
             FROM line_origins {filter} ORDER BY seq DESC"
        ))?;
        let rows = q
            .query_map([key], |r| {
                Ok(Origin {
                    photo_id: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    kind: r.get(2)?,
                    from_photo: r.get(3)?,
                    by: r.get(4)?,
                    approved_by: r.get(5)?,
                    at: r.get(6)?,
                    seq: r.get(7)?,
                    method: r.get(8)?,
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
        match clip {
            Some((mime, duration_ms, bytes)) => {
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
            }
            None => {
                conn.execute("DELETE FROM photo_voice WHERE photo_id = ?1", [id])?;
                Ok(None)
            }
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
            "SELECT photo_id, deleted_at, deleted_by, sidecar FROM trash ORDER BY photo_id",
        )?;
        let rows = q
            .query_map([], |r| {
                Ok(Trashed {
                    id: r.get(0)?,
                    deleted_at: r.get(1)?,
                    deleted_by: r.get(2)?,
                    sidecar: r.get(3)?,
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
        deleted_by: Option<&str>,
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
            deleted_by: deleted_by.map(str::to_string),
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
                "SELECT photo_id, deleted_at, deleted_by, sidecar FROM trash WHERE photo_id = ?1",
                [id],
                |r| {
                    Ok(Trashed {
                        id: r.get(0)?,
                        deleted_at: r.get(1)?,
                        deleted_by: r.get(2)?,
                        sidecar: r.get(3)?,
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
            let t: Trashed =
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
            insert_trash(&tx, t)?;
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

fn insert_trash(tx: &Transaction<'_>, t: &Trashed) -> Result<()> {
    tx.execute(
        "INSERT INTO trash (photo_id, deleted_at, deleted_by, sidecar) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(photo_id) DO UPDATE SET deleted_at = excluded.deleted_at,
           deleted_by = excluded.deleted_by, sidecar = excluded.sidecar",
        params![t.id, t.deleted_at, t.deleted_by, t.sidecar],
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
        .map(|d| crate::folder::rfc3339(d.as_secs() as i64))
        .unwrap_or_else(crate::folder::now_rfc3339)
}

/// Whether the database has a table called `table` (a read-only copy of an
/// older database may not).
fn has_table(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .exists([table])?)
}

/// Whether `table` has a column called `column`.
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut q = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = q
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names.iter().any(|n| n == column))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = r#"{"a":1}"#;
    const B: &str = r#"{"a":2}"#;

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
    fn a_database_from_before_notes_gets_their_tables_and_keeps_them_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("annotations.db");
        {
            let s = Store::open(&path).unwrap();
            s.set_name("p", Some("P")).unwrap();
            s.conn()
                .execute_batch("DROP TABLE photo_notes; DROP TABLE photo_voice;")
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert!(s.notes().unwrap().is_empty());
        s.set_note("p", Some("the arete")).unwrap();
        s.set_voice("p", Some(("audio/webm", 1, b"x"))).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.notes().unwrap()["p"].text.as_deref(), Some("the arete"));
        assert_eq!(s.names().unwrap()["p"], "P");
        assert!(s.voice("p").unwrap().is_some());
    }

    #[test]
    fn delete_moves_the_sidecar_into_the_trash_and_restore_puts_it_back() {
        let s = Store::in_memory().unwrap();
        s.put_sidecar("p", A, false).unwrap();
        let t = s
            .trash_photo("p", "2026-12-04T00:00:00Z", Some("me@x"))
            .unwrap();
        assert_eq!(t.sidecar.as_deref(), Some(A));
        assert_eq!(s.sidecar_json("p").unwrap(), None);
        assert_eq!(s.trash().unwrap(), vec![t.clone()]);
        let back = s.restore_photo("p").unwrap().unwrap();
        assert_eq!(back, t);
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(A));
        assert!(s.trash().unwrap().is_empty());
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
        assert_eq!(t.deleted_by.as_deref(), Some("me@x"));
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
    fn forgetting_an_author_keeps_the_lines_and_their_approver() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        let o = |climb: &str, by: &str| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: "suggested".into(),
            from_photo: None,
            by: Some(by.into()),
            approved_by: Some("crag@x".into()),
            at: "2026-12-04T20:00:00Z".into(),
            seq: 0,
            method: None,
        };
        s.set_origins(&[o("c1", "gone@x"), o("c2", "gone@x"), o("c3", "stays@x")])
            .unwrap();
        assert_eq!(s.forget_author("gone@x").unwrap(), 2);
        let rows = s.origins_of_photo("p").unwrap();
        assert_eq!(rows.len(), 3, "every line's record stays");
        for r in &rows {
            assert_eq!(r.approved_by.as_deref(), Some("crag@x"));
            let want = (r.climb_uuid == "c3").then_some("stays@x");
            assert_eq!(r.by.as_deref(), want, "{}", r.climb_uuid);
        }
        assert_eq!(s.forget_author("gone@x").unwrap(), 0);
    }

    #[test]
    fn line_origins_replace_per_photo_and_climb_and_come_back_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let s = Store::open(&path).unwrap();
        let o = |photo: &str, climb: &str, kind: &str, from: Option<&str>| Origin {
            photo_id: photo.into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: from.map(String::from),
            by: Some("a@x".into()),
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
        // A file from before the table existed gets it on open; reopening keeps rows.
        let s = Store::open(&path).unwrap();
        assert_eq!(s.origins_of_climb("c1").unwrap().len(), 2);
        let old = dir.path().join("old.db");
        {
            let c = Connection::open(&old).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION)
                .unwrap();
        }
        let s = Store::open(&old).unwrap();
        assert!(s.origins_of_climb("c1").unwrap().is_empty());
        s.set_origins(&[o("p", "c1", "drawn", None)]).unwrap();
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
        assert!(s.origins_of_photo("p").unwrap().is_empty());
    }

    #[test]
    fn a_database_from_before_line_methods_gets_the_column_and_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            // As PR 60 to 100 left it: line_origins without method, one row in it.
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute_batch(ORIGINS).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION)
                .unwrap();
            c.execute(
                "INSERT INTO line_origins (photo_id, climb_uuid, kind, at, seq)
                 VALUES ('p', 'c1', 'drawn', '2026-12-04T20:00:00Z', 1)",
                [],
            )
            .unwrap();
        }
        // Read-only, it isn't changed, and the row reads with no method.
        let ro = Store::init(Connection::open(&path).unwrap(), path.clone(), true).unwrap();
        let rows = ro.origins_of_photo("p").unwrap();
        assert_eq!((rows.len(), rows[0].method.clone()), (1, None));
        drop(ro);
        {
            let c = Connection::open(&path).unwrap();
            assert!(!has_column(&c, "line_origins", "method").unwrap());
        }
        // Opened for writing, it gains the column; the old row keeps no method.
        let s = Store::open(&path).unwrap();
        let rows = s.origins_of_photo("p").unwrap();
        assert_eq!((rows.len(), rows[0].method.clone()), (1, None));
        s.set_origins(&[Origin {
            photo_id: "p".into(),
            climb_uuid: "c2".into(),
            kind: "drawn".into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: Some("hand".into()),
        }])
        .unwrap();
        drop(s);
        // An older build (rollback) writes the table the way it always did, naming
        // its columns, and the method it doesn't know stays put.
        let c = Connection::open(&path).unwrap();
        c.execute(
            "INSERT INTO line_origins
               (photo_id, climb_uuid, kind, from_photo, by_email, approved_by, at, seq)
             VALUES ('p', 'c2', 'drawn', NULL, NULL, NULL, '2026-12-09T00:00:00Z', 9)
             ON CONFLICT(photo_id, climb_uuid) DO UPDATE SET
               kind = excluded.kind, at = excluded.at, seq = excluded.seq",
            [],
        )
        .unwrap();
        let m: Option<String> = c
            .query_row(
                "SELECT method FROM line_origins WHERE climb_uuid = 'c2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m.as_deref(), Some("hand"));
        // And reopening with this build changes nothing more.
        drop(c);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.origins_of_photo("p").unwrap().len(), 2);
    }

    #[test]
    fn line_checks_replace_per_photo_and_climb_clear_and_forget_the_checker() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        let c = |climb: &str, on: &str, by: &str| Check {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            checked_on: on.into(),
            by: Some(by.into()),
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
        assert_eq!(s.forget_checker("a@x").unwrap(), 1);
        let got = s.checks_of_photo("p").unwrap();
        assert_eq!(got["c1"].by, None, "the check stays, without the name");
        assert_eq!(got["c1"].checked_on, "2026-12-08");
    }

    #[test]
    fn a_database_from_before_line_checks_gets_the_table_and_a_read_only_one_reads_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute_batch(ORIGINS).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION)
                .unwrap();
        }
        let ro = Store::init(Connection::open(&path).unwrap(), path.clone(), true).unwrap();
        assert!(ro.checks_of_photo("p").unwrap().is_empty());
        drop(ro);
        let s = Store::open(&path).unwrap();
        s.set_check(&Check {
            photo_id: "p".into(),
            climb_uuid: "c1".into(),
            checked_on: "2026-12-08".into(),
            by: None,
            line_hash: "abc".into(),
            at: "2026-12-08T20:00:00Z".into(),
        })
        .unwrap();
        drop(s);
        // Reopening keeps the row; the user_version is unchanged, so an older
        // build still opens the file.
        let s = Store::open(&path).unwrap();
        assert_eq!(s.checks_of_photo("p").unwrap().len(), 1);
        let v: i64 = s
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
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
            by: Some("crag@x".into()),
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
        assert_eq!(s.forget_alias_author("crag@x").unwrap(), 1);
        assert_eq!(s.aliases().unwrap()["local:pedestal"].by, None);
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
        assert!(!got.made_at.is_empty());
        st.set_rock_pieces("p1", "m-v2", "[]").unwrap();
        let got = st.rock_pieces("p1").unwrap().unwrap();
        assert_eq!((got.model.as_str(), got.pieces.as_str()), ("m-v2", "[]"));
        let models = st.rock_piece_models().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models["p1"], "m-v2");
        assert_eq!(models["p2"], "m-v1");
    }

    #[test]
    fn an_older_database_without_rock_pieces_reads_as_none_and_gains_the_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION)
                .unwrap();
        }
        let st = Store::open(&path).unwrap();
        assert_eq!(st.rock_pieces("p1").unwrap(), None);
        st.set_rock_pieces("p1", "m", "[]").unwrap();
        assert!(st.rock_pieces("p1").unwrap().is_some());
    }

    #[test]
    fn the_first_uploader_stands_and_delete_my_data_clears_only_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("a.db")).unwrap();
        assert!(st.uploaders().unwrap().is_empty());
        assert!(st.set_uploader("p1", "a@example.com").unwrap());
        assert!(st.set_uploader("p2", "b@example.com").unwrap());
        assert!(st.set_uploader("p3", "a@example.com").unwrap());
        // A retry, or someone else sending the same photo, changes nothing.
        assert!(!st.set_uploader("p1", "a@example.com").unwrap());
        assert!(!st.set_uploader("p1", "b@example.com").unwrap());
        let up = st.uploaders().unwrap();
        assert_eq!(up.len(), 3);
        assert_eq!(up["p1"], "a@example.com");
        assert_eq!(up["p2"], "b@example.com");

        assert_eq!(st.forget_uploader("a@example.com").unwrap(), 2);
        assert_eq!(st.forget_uploader("a@example.com").unwrap(), 0);
        let up = st.uploaders().unwrap();
        assert_eq!(up.len(), 1);
        assert_eq!(up["p2"], "b@example.com");
        // Forgotten stays forgotten: a later retry doesn't bring the name back.
        assert!(!st.set_uploader("p1", "a@example.com").unwrap());
        assert!(!st.uploaders().unwrap().contains_key("p1"));
    }

    #[test]
    fn an_older_database_without_uploaders_lists_none_and_gains_the_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION)
                .unwrap();
        }
        // A read-only copy (as `check` opens a folder) has no table and lists none.
        let ro = Store::in_memory().unwrap();
        ro.conn()
            .execute_batch("DROP TABLE photo_uploaders")
            .unwrap();
        assert!(ro.uploaders().unwrap().is_empty());

        let st = Store::open(&path).unwrap();
        assert!(st.uploaders().unwrap().is_empty());
        st.set_uploader("p1", "a@example.com").unwrap();
        assert_eq!(st.uploaders().unwrap()["p1"], "a@example.com");
    }
}
