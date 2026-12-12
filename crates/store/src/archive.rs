//! Archiving every reference photo, to start a crag's photos and lines again
//! from nothing, and putting an archive back.
//!
//! [`archive`] moves the reference photos (field imports and web captures), the
//! photos of suggestions and reports, and every row about a reference photo (its
//! lines and their history, names, areas, trash, line origins and checks, notes
//! and voice clips, rock pieces, uploaders, faces, suggestions, licence grants
//! and reports) into a new folder, and leaves the server with none. People,
//! roles, invites, sessions, the waiting list, metrics, climb aliases, the
//! climb data pack and the photos climbers chose to keep from Identify all stay.
//!
//! The archive folder holds a full copy of the database as it was (so nothing is
//! lost, whatever a later change does), the moved folders, and `archive.json`,
//! which says what moved and from where. [`restore`] reads that file and puts it
//! all back, into a server with no reference photos of its own.
//!
//! Both work on the files directly: stop the server first, since it keeps an
//! index of the photos in memory.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The tables about reference photos, parents before the rows that point at
/// them (`face_angles` points at `faces`). Restored in this order and cleared
/// in reverse.
pub const REFERENCE_TABLES: &[&str] = &[
    "sidecars",
    "sidecar_history",
    "photo_names",
    "photo_areas",
    "trash",
    "line_origins",
    "line_checks",
    "photo_notes",
    "photo_voice",
    "rock_pieces",
    "photo_uploaders",
    "faces",
    "face_angles",
    "suggestions",
    "licence_grants",
    "reports",
];

/// The tables that stay as they are: people and their sign-in, the server's own
/// bookkeeping, counters, and what is about climbs rather than photos. Every
/// table is in this list or in [`REFERENCE_TABLES`] (a test checks), so a new
/// table needs a decision.
pub const KEPT_TABLES: &[&str] = &[
    "users",
    "sessions",
    "user_areas",
    "invites",
    "invite_uses",
    "waitlist",
    "email_links",
    "digest_prefs",
    "identify_hours",
    "climb_aliases",
    "meta",
];

/// What an archive folder says about itself.
pub const MANIFEST: &str = "archive.json";
/// The manifest's name once its archive has been put back, so it isn't twice.
pub const RESTORED_MANIFEST: &str = "archive.restored.json";
/// The copy of the whole database, inside an archive folder.
pub const DATABASE: &str = "climbid.db";

/// Where the server keeps the files that go with reference photos.
#[derive(Debug, Clone)]
pub struct Folders {
    /// `serve --photos`: imported field photos.
    pub photos: PathBuf,
    /// `serve --captures`: photos from the capture page.
    pub captures: Option<PathBuf>,
    /// `serve --keep-dir`: its `suggestions/` and `reports/` go; the photos kept
    /// from Identify, at its top level, stay.
    pub keep_dir: Option<PathBuf>,
}

impl Folders {
    /// Each folder that moves, by its name inside the archive.
    fn moving(&self) -> Vec<(&'static str, PathBuf)> {
        let mut out = vec![("photos", self.photos.clone())];
        if let Some(c) = &self.captures {
            out.push(("captures", c.clone()));
        }
        if let Some(k) = &self.keep_dir {
            out.push(("kept-suggestions", k.join("suggestions")));
            out.push(("kept-reports", k.join("reports")));
        }
        out
    }
}

/// `archive.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub made_unix: i64,
    /// The database the rows came from.
    pub db: PathBuf,
    /// Rows moved, by table.
    pub rows: BTreeMap<String, u64>,
    /// Folders moved: the name inside the archive, and where it was.
    pub folders: BTreeMap<String, PathBuf>,
}

impl Manifest {
    pub fn total_rows(&self) -> u64 {
        self.rows.values().sum()
    }
}

impl std::fmt::Display for Manifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (table, n) in self.rows.iter().filter(|(_, n)| **n > 0) {
            writeln!(f, "  {table}: {n}")?;
        }
        for (name, from) in &self.folders {
            writeln!(f, "  {name}/ <- {}", from.display())?;
        }
        Ok(())
    }
}

/// Moves every reference photo and its records into `to`, a new folder on the
/// same filesystem as the photos. Each moved folder is made again, empty, with
/// the owner and mode it had, so the server can write to it as before.
///
/// If clearing the database fails, the folders are moved back.
pub fn archive(db: &Path, folders: &Folders, to: &Path) -> Result<Manifest> {
    ensure!(db.is_file(), "no database at {}", db.display());
    ensure!(!to.exists(), "{} already exists", to.display());
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    climbid_engine_topo::store::snapshot(db, &to.join(DATABASE))?;

    let conn = climbid_engine_topo::db::open(db)?;
    let rows = count_rows(&conn)?;
    let mut moved: Vec<(String, PathBuf)> = vec![];
    for (name, from) in folders.moving() {
        if !from.is_dir() {
            continue;
        }
        if let Err(e) = move_out(&from, &to.join(name)) {
            undo_moves(to, &moved);
            return Err(e);
        }
        moved.push((name.to_string(), from));
    }
    if let Err(e) = clear(&conn) {
        undo_moves(to, &moved);
        return Err(e.context("clearing the reference photos' rows (folders put back)"));
    }
    let manifest = Manifest {
        made_unix: crate::clock::now_unix(),
        db: db.to_path_buf(),
        rows,
        folders: moved.into_iter().collect(),
    };
    std::fs::write(to.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)
        .with_context(|| format!("writing {}", to.join(MANIFEST).display()))?;
    Ok(manifest)
}

/// Puts the archive in `from` back into `db` and the folders it came from. The
/// server must have no reference photos of its own by then: no rows in any of
/// [`REFERENCE_TABLES`] and each folder empty (or only the empty layout the
/// server makes for itself), so nothing is overwritten or mixed.
pub fn restore(db: &Path, from: &Path) -> Result<Manifest> {
    let manifest_path = from.join(MANIFEST);
    if !manifest_path.is_file() && from.join(RESTORED_MANIFEST).is_file() {
        bail!("{} was put back already", from.display());
    }
    let manifest: Manifest = serde_json::from_slice(
        &std::fs::read(&manifest_path)
            .with_context(|| format!("reading {}", manifest_path.display()))?,
    )
    .with_context(|| format!("parsing {}", manifest_path.display()))?;
    let archived = from.join(DATABASE);
    ensure!(archived.is_file(), "no {} in {}", DATABASE, from.display());

    let conn = climbid_engine_topo::db::open(db)?;
    let now = count_rows(&conn)?;
    let busy: Vec<String> = now
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(t, n)| format!("{t} ({n})"))
        .collect();
    ensure!(
        busy.is_empty(),
        "{} has reference photos of its own ({}); archive them first",
        db.display(),
        busy.join(", ")
    );
    for (name, to) in &manifest.folders {
        ensure!(
            from.join(name).is_dir(),
            "{} is missing from the archive",
            from.join(name).display()
        );
        ensure!(
            is_effectively_empty(to)?,
            "{} has files in it; move them away first",
            to.display()
        );
    }

    let mut moved: Vec<(String, PathBuf)> = vec![];
    for (name, to) in &manifest.folders {
        if let Err(e) = move_back(&from.join(name), to) {
            undo_restore(from, &moved);
            return Err(e);
        }
        moved.push((name.clone(), to.clone()));
    }
    if let Err(e) = copy_rows_from(&conn, &archived) {
        undo_restore(from, &moved);
        return Err(e.context("copying the rows back (folders returned to the archive)"));
    }
    std::fs::rename(&manifest_path, from.join(RESTORED_MANIFEST))
        .with_context(|| format!("marking {} as put back", from.display()))?;
    Ok(manifest)
}

/// Rows in each reference table that exists (a table the server hasn't made
/// yet counts as none).
fn count_rows(conn: &Connection) -> Result<BTreeMap<String, u64>> {
    let mut out = BTreeMap::new();
    for t in REFERENCE_TABLES {
        let n: i64 = if has_table(conn, "main", t)? {
            conn.query_row(&format!("SELECT COUNT(*) FROM main.{t}"), [], |r| r.get(0))?
        } else {
            0
        };
        out.insert((*t).to_string(), u64::try_from(n).unwrap_or(0));
    }
    Ok(out)
}

/// Empties every reference table, in one transaction. `meta` stays, so the
/// server doesn't take the database for a new one and import an older folder
/// of annotations into it.
fn clear(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for t in REFERENCE_TABLES.iter().rev() {
        if has_table(&tx, "main", t)? {
            tx.execute(&format!("DELETE FROM main.{t}"), [])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Copies each reference table's rows from the archived database, by the
/// columns both have, in one transaction.
fn copy_rows_from(conn: &Connection, archived: &Path) -> Result<()> {
    let path = archived
        .to_str()
        .with_context(|| format!("{} isn't valid UTF-8", archived.display()))?;
    conn.execute("ATTACH DATABASE ?1 AS archived", [path])?;
    let copied = (|| -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        for t in REFERENCE_TABLES {
            if !has_table(&tx, "archived", t)? {
                continue;
            }
            ensure!(
                has_table(&tx, "main", t)?,
                "the archive has table {t}, which this database doesn't; \
                 start the server once so it makes its tables, then try again"
            );
            let theirs = columns(&tx, "archived", t)?;
            let shared: Vec<String> = columns(&tx, "main", t)?
                .into_iter()
                .filter(|c| theirs.contains(c))
                .map(|c| format!("\"{c}\""))
                .collect();
            let cols = shared.join(", ");
            tx.execute(
                &format!("INSERT INTO main.{t} ({cols}) SELECT {cols} FROM archived.{t}"),
                [],
            )
            .with_context(|| format!("copying {t}"))?;
        }
        tx.commit()?;
        Ok(())
    })();
    conn.execute("DETACH DATABASE archived", [])?;
    copied
}

fn has_table(conn: &Connection, schema: &str, table: &str) -> Result<bool> {
    Ok(conn
        .prepare(&format!(
            "SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = ?1"
        ))?
        .exists([table])?)
}

fn columns(conn: &Connection, schema: &str, table: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA {schema}.table_info({table})"))?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Moves `from` to `to` and makes `from` again, empty, as it was.
fn move_out(from: &Path, to: &Path) -> Result<()> {
    let meta = std::fs::metadata(from).with_context(|| format!("reading {}", from.display()))?;
    std::fs::rename(from, to).with_context(|| {
        format!(
            "moving {} to {} (they must be on the same filesystem)",
            from.display(),
            to.display()
        )
    })?;
    std::fs::create_dir(from).with_context(|| format!("making {} again", from.display()))?;
    std::os::unix::fs::chown(from, Some(meta.uid()), Some(meta.gid()))
        .with_context(|| format!("giving {} its owner back", from.display()))?;
    std::fs::set_permissions(from, meta.permissions())
        .with_context(|| format!("giving {} its mode back", from.display()))?;
    Ok(())
}

/// Puts an archived folder back where it was, in place of the empty one there.
fn move_back(archived: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        std::fs::remove_dir_all(to).with_context(|| format!("removing {}", to.display()))?;
    }
    std::fs::rename(archived, to)
        .with_context(|| format!("moving {} to {}", archived.display(), to.display()))
}

fn undo_moves(archive: &Path, moved: &[(String, PathBuf)]) {
    for (name, from) in moved.iter().rev() {
        if let Err(e) = move_back(&archive.join(name), from) {
            eprintln!("could not put {} back: {e:#}", from.display());
        }
    }
}

fn undo_restore(archive: &Path, moved: &[(String, PathBuf)]) {
    for (name, to) in moved.iter().rev() {
        if let Err(e) = move_out(to, &archive.join(name)) {
            eprintln!("could not return {} to the archive: {e:#}", to.display());
        }
    }
}

/// Whether a folder holds no photos: missing, empty, or only what the server
/// makes in an empty folder (an empty `photos/` and an `inventory.json` that
/// lists nothing).
fn is_effectively_empty(dir: &Path) -> Result<bool> {
    if !dir.exists() {
        return Ok(true);
    }
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let empty = match name {
            "photos" if path.is_dir() => is_effectively_empty(&path)?,
            "inventory.json" => lists_no_photos(&path),
            _ => false,
        };
        if !empty {
            return Ok(false);
        }
    }
    Ok(true)
}

fn lists_no_photos(inventory: &Path) -> bool {
    std::fs::read(inventory)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| {
            v.get("photos")
                .and_then(|p| p.as_array())
                .map(Vec::is_empty)
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::store::Store;
    use std::fs;

    /// A server's files: a database with a reference photo's rows in several
    /// tables, an imported photo, a capture, a suggestion's and a report's
    /// photo, and a photo kept from Identify.
    struct Server {
        _dir: tempfile::TempDir,
        root: PathBuf,
        db: PathBuf,
        folders: Folders,
    }

    impl Server {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let db = root.join("climbid.db");
            drop(Store::open(&db).unwrap());
            drop(crate::suggestions::Suggestions::open(&db, None).unwrap());
            drop(crate::reports::Reports::open(&db, None).unwrap());
            let conn = climbid_engine_topo::db::open(&db).unwrap();
            let perry = climbid_engine_topo::db::add_test_user(&conn, "perry@example.com")
                .unwrap()
                .id;
            conn.execute_batch(&format!(
                "INSERT INTO sidecars VALUES ('wall_1', '{{}}', '2026-12-01');
                 INSERT INTO sidecar_history (photo_id, json, replaced_at)
                   VALUES ('wall_1', '{{}}', '2026-11-30');
                 INSERT INTO photo_names VALUES ('wall_1', 'Pedestal');
                 INSERT INTO photo_uploaders VALUES ('wall_1', {perry}, '2026-12-01');
                 INSERT INTO faces (id, key_photo, created_by, created_at)
                   VALUES ('f1', 'wall_1', {perry}, '2026-12-11');
                 INSERT INTO face_angles VALUES ('f1', 'wall_2', '2026-12-11');
                 INSERT INTO meta VALUES ('imported_from', '/srv/annotations');",
                perry = perry.0
            ))
            .unwrap();
            drop(conn);

            let photos = root.join("photos");
            let captures = root.join("captures");
            let kept = root.join("kept");
            for d in [
                &photos,
                &captures.join("photos"),
                &kept.join("suggestions"),
                &kept.join("reports"),
            ] {
                fs::create_dir_all(d).unwrap();
            }
            fs::write(photos.join("wall_1.jpg"), b"jpeg").unwrap();
            fs::write(captures.join("photos/web_1_a.jpg"), b"jpeg").unwrap();
            fs::write(captures.join("inventory.json"), r#"{"photos":[{}]}"#).unwrap();
            fs::write(kept.join("suggestions/s1.jpg"), b"jpeg").unwrap();
            fs::write(kept.join("reports/r1.jpg"), b"jpeg").unwrap();
            fs::write(kept.join("identify_1.jpg"), b"jpeg").unwrap();
            let folders = Folders {
                photos,
                captures: Some(captures),
                keep_dir: Some(kept),
            };
            Self {
                _dir: dir,
                root,
                db,
                folders,
            }
        }

        fn rows(&self, table: &str) -> i64 {
            let conn = climbid_engine_topo::db::open(&self.db).unwrap();
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        }

        fn files(&self, dir: &Path) -> Vec<String> {
            let mut out: Vec<String> = walk(dir)
                .into_iter()
                .map(|p| p.strip_prefix(&self.root).unwrap().display().to_string())
                .collect();
            out.sort();
            out
        }
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn archive_leaves_no_reference_photos_and_keeps_everything_else() {
        let s = Server::new();
        let to = s.root.join("archive/2026-12-12");
        let m = archive(&s.db, &s.folders, &to).unwrap();

        assert_eq!(m.rows["sidecars"], 1);
        assert_eq!(m.rows["face_angles"], 1);
        assert_eq!(m.total_rows(), 6);
        for t in REFERENCE_TABLES {
            assert_eq!(s.rows(t), 0, "{t} cleared");
        }
        assert_eq!(s.rows("users"), 1, "people stay");
        assert_eq!(s.rows("meta"), 1, "meta stays, so no re-import");
        assert!(!Store::open(&s.db).unwrap().is_empty().unwrap());

        let photos = s.files(&s.folders.photos);
        assert!(photos.is_empty(), "{photos:?}");
        let captures = s.files(s.folders.captures.as_ref().unwrap());
        assert!(captures.is_empty(), "{captures:?}");
        let kept = s.folders.keep_dir.as_ref().unwrap();
        assert_eq!(
            s.files(kept),
            ["kept/identify_1.jpg"],
            "Identify's kept photos stay"
        );
        assert!(kept.join("suggestions").is_dir() && kept.join("reports").is_dir());

        assert_eq!(
            s.files(&to),
            [
                "archive/2026-12-12/archive.json",
                "archive/2026-12-12/captures/inventory.json",
                "archive/2026-12-12/captures/photos/web_1_a.jpg",
                "archive/2026-12-12/climbid.db",
                "archive/2026-12-12/kept-reports/r1.jpg",
                "archive/2026-12-12/kept-suggestions/s1.jpg",
                "archive/2026-12-12/photos/wall_1.jpg",
            ]
        );
        let saved: Manifest =
            serde_json::from_slice(&fs::read(to.join(MANIFEST)).unwrap()).unwrap();
        assert_eq!(saved, m);
    }

    #[test]
    fn every_table_is_either_archived_or_kept() {
        let s = Server::new();
        drop(crate::accounts::Accounts::open(&s.db, &[], &[]).unwrap());
        drop(crate::metrics::Metrics::open(&s.db).unwrap());
        let conn = climbid_engine_topo::db::open(&s.db).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap();
        let tables: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(tables.len() > REFERENCE_TABLES.len(), "{tables:?}");
        for t in &tables {
            assert!(
                REFERENCE_TABLES.contains(&t.as_str()) || KEPT_TABLES.contains(&t.as_str()),
                "decide whether {t} is archived with the reference photos or kept"
            );
        }
    }

    #[test]
    fn a_made_again_folder_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let s = Server::new();
        fs::set_permissions(&s.folders.photos, fs::Permissions::from_mode(0o750)).unwrap();
        archive(&s.db, &s.folders, &s.root.join("a")).unwrap();
        let mode = fs::metadata(&s.folders.photos)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o750);
    }

    #[test]
    fn archive_refuses_a_folder_that_exists() {
        let s = Server::new();
        let to = s.root.join("a");
        fs::create_dir(&to).unwrap();
        let e = archive(&s.db, &s.folders, &to).unwrap_err();
        assert!(e.to_string().contains("already exists"), "{e}");
        assert_eq!(s.rows("sidecars"), 1, "nothing changed");
    }

    #[test]
    fn restore_puts_everything_back() {
        let s = Server::new();
        let before: Vec<String> = [&s.folders.photos, s.folders.captures.as_ref().unwrap()]
            .iter()
            .flat_map(|d| s.files(d))
            .collect();
        let to = s.root.join("a");
        archive(&s.db, &s.folders, &to).unwrap();
        // The server ran in between and made an empty captures layout.
        fs::write(
            s.folders.captures.as_ref().unwrap().join("inventory.json"),
            r#"{"photos":[]}"#,
        )
        .unwrap();

        let m = restore(&s.db, &to).unwrap();
        assert_eq!(m.total_rows(), 6);
        for (t, n) in &m.rows {
            assert_eq!(s.rows(t), i64::try_from(*n).unwrap(), "{t}");
        }
        let after: Vec<String> = [&s.folders.photos, s.folders.captures.as_ref().unwrap()]
            .iter()
            .flat_map(|d| s.files(d))
            .collect();
        assert_eq!(after, before);
        let kept = s.folders.keep_dir.as_ref().unwrap();
        assert!(kept.join("suggestions/s1.jpg").is_file());
        assert!(to.join(RESTORED_MANIFEST).is_file());

        let e = restore(&s.db, &to).unwrap_err();
        assert!(e.to_string().contains("put back already"), "{e}");
    }

    #[test]
    fn restore_refuses_a_server_with_photos_of_its_own() {
        let s = Server::new();
        let to = s.root.join("a");
        archive(&s.db, &s.folders, &to).unwrap();
        fs::write(s.folders.photos.join("new.jpg"), b"jpeg").unwrap();
        let e = restore(&s.db, &to).unwrap_err();
        assert!(e.to_string().contains("has files in it"), "{e}");

        fs::remove_file(s.folders.photos.join("new.jpg")).unwrap();
        let conn = climbid_engine_topo::db::open(&s.db).unwrap();
        conn.execute("INSERT INTO photo_names VALUES ('new', 'New')", [])
            .unwrap();
        drop(conn);
        let e = restore(&s.db, &to).unwrap_err();
        assert!(e.to_string().contains("photo_names (1)"), "{e}");
        assert!(to.join("photos/wall_1.jpg").is_file(), "archive untouched");
    }

    #[test]
    fn effectively_empty_allows_only_the_servers_own_empty_layout() {
        let d = tempfile::tempdir().unwrap();
        assert!(is_effectively_empty(&d.path().join("missing")).unwrap());
        assert!(is_effectively_empty(d.path()).unwrap());
        fs::create_dir(d.path().join("photos")).unwrap();
        fs::write(d.path().join("inventory.json"), r#"{"photos":[]}"#).unwrap();
        assert!(is_effectively_empty(d.path()).unwrap());
        fs::write(d.path().join("inventory.json"), r#"{"photos":[{}]}"#).unwrap();
        assert!(!is_effectively_empty(d.path()).unwrap());
    }
}
