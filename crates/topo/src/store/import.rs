//! Import from and export to the older folder layout, and backups.

use super::trash::{TrashFile, Trashed, insert_trash};
use super::{AREAS_FILE, HISTORY_DIR, NAMES_FILE, Store, TRASH_DIR};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

impl Store {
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

pub(super) fn read(p: &Path) -> Result<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_fixtures::{A, B, old_layout, users};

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
}
