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

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

mod aliases;
mod checks;
mod faces;
mod import;
mod notes;
mod origins;
mod rock_pieces;
mod sidecars;
#[cfg(test)]
mod test_fixtures;
mod trash;
mod uploaders;

pub use aliases::Alias;
pub use checks::{Check, line_hash};
pub use faces::{Face, FaceError, MAX_FACE_NAME};
pub use import::{Imported, snapshot};
pub use notes::{Note, VoiceInfo};
pub use origins::{CLIENT_LINE_METHODS, LINE_METHODS, Origin};
pub use rock_pieces::RockPieces;
pub use sidecars::{Earlier, Version};
pub use trash::Trashed;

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
    use super::test_fixtures::{A, B, old_layout};
    use super::*;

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
}
