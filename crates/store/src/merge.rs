//! Merges the separate database files the server used to keep (`accounts.db`,
//! `annotations.db`, `suggestions.db`, `reports.db`, `metrics.db`) into the one
//! database, where every record that names a person points at a users row.
//!
//! The old files are only read. The new file is built beside its final name
//! and renamed into place once everything is in and checked, so a merge that
//! fails leaves nothing behind and can be run again.
//!
//! People are matched by email. A record whose email has no users row (it never
//! should, since removed people keep their row) loses the name where the column
//! may be empty, and otherwise points at one retired "unknown" row. Records
//! already marked "(deleted account)" point at one retired "deleted" row. Both
//! read as a deleted account everywhere.

use crate::accounts::{Accounts, DELETED_ACCOUNT};
use anyhow::{Context, Result, bail, ensure};
use climbid_engine_topo::db::RETIRED;
use climbid_engine_topo::store::Store;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The old files, by the schema name each is attached as.
const OLD_FILES: [(&str, &str); 5] = [
    ("acc", "accounts.db"),
    ("ann", "annotations.db"),
    ("sug", "suggestions.db"),
    ("rep", "reports.db"),
    ("met", "metrics.db"),
];

/// What a merge did.
#[derive(Debug, Default, PartialEq)]
pub struct Merged {
    /// The old files that were there, by name.
    pub files: Vec<String>,
    /// Rows now in each table of the new database.
    pub rows: BTreeMap<String, i64>,
    /// Sessions, crags and digest choices of emails with no users row: left out.
    pub dropped: i64,
    /// Records whose email had no users row, by `table.column`.
    pub unknown: BTreeMap<String, i64>,
}

impl std::fmt::Display for Merged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "merged {}:", self.files.join(", "))?;
        for (t, n) in &self.rows {
            if *n > 0 {
                writeln!(f, "  {t}: {n}")?;
            }
        }
        if self.dropped > 0 {
            writeln!(
                f,
                "  left out {} session/crag/digest row(s) of emails that are nobody's",
                self.dropped
            )?;
        }
        for (c, n) in &self.unknown {
            writeln!(f, "  {n} record(s) in {c} named an email that is nobody's")?;
        }
        Ok(())
    }
}

/// The old files in `folder` that exist.
pub fn old_files(folder: &Path) -> Vec<PathBuf> {
    OLD_FILES
        .iter()
        .map(|(_, f)| folder.join(f))
        .filter(|p| p.is_file())
        .collect()
}

/// The `meta` key holding [`fingerprint`] of the old files as they were merged.
const FINGERPRINT_KEY: &str = "merged_fingerprint";

/// For `serve --merge-from`: merges `from`'s old files into `db` when `db`
/// doesn't exist yet and there is something to merge. Says what it did.
///
/// When `db` was merged from these files before, checks they are still as they
/// were then. If they changed, the previous version of the server ran again
/// after the merge (a deploy that was rolled back), so `db` is out of date and
/// what the old files gained since would be lost: that is an error, with what
/// to do, rather than a silent start on stale data.
pub fn merge_if_new(from: &Path, db: &Path) -> Result<Option<Merged>> {
    if old_files(from).is_empty() {
        return Ok(None);
    }
    if !db.exists() {
        return merge(from, db).map(Some);
    }
    let was: Option<String> = {
        let conn = climbid_engine_topo::db::open(db)?;
        let has_meta: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
            [],
            |r| r.get(0),
        )?;
        if has_meta {
            conn.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [FINGERPRINT_KEY],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        }
    };
    if let Some(was) = was
        && was != fingerprint(from)?
    {
        bail!(
            "the old database files in {from} changed after they were merged into {db}: \
             the previous version of the server ran again (a rolled-back deploy?), so {db} \
             is out of date. Move it away and start again to merge afresh: mv {db} {db}.stale",
            from = from.display(),
            db = db.display()
        );
    }
    Ok(None)
}

/// A hash of everything in the old files in `folder`: every row of every
/// table, in order. It follows what the files hold, not their bytes or times,
/// so a backup reading them or SQLite tidying its log doesn't change it.
pub fn fingerprint(folder: &Path) -> Result<String> {
    use rusqlite::types::ValueRef;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (_, file) in OLD_FILES {
        let path = folder.join(file);
        if !path.is_file() {
            continue;
        }
        h.update(file.as_bytes());
        let conn =
            Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        for table in tables(&conn, "main")? {
            h.update([0xFF]);
            h.update(table.as_bytes());
            let mut q = conn.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))?;
            let n = q.column_count();
            let mut rows = q.query([])?;
            while let Some(row) = rows.next()? {
                for i in 0..n {
                    match row.get_ref(i)? {
                        ValueRef::Null => h.update([0]),
                        ValueRef::Integer(v) => {
                            h.update([1]);
                            h.update(v.to_le_bytes());
                        }
                        ValueRef::Real(v) => {
                            h.update([2]);
                            h.update(v.to_le_bytes());
                        }
                        ValueRef::Text(b) | ValueRef::Blob(b) => {
                            h.update([3]);
                            h.update((b.len() as u64).to_le_bytes());
                            h.update(b);
                        }
                    }
                }
            }
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Merges the old files in `from` into a new database at `to`, which must not
/// exist. The old files are left as they are.
pub fn merge(from: &Path, to: &Path) -> Result<Merged> {
    ensure!(
        !to.exists(),
        "{} already exists; a merge only makes a new database",
        to.display()
    );
    let files = old_files(from);
    ensure!(
        !files.is_empty(),
        "none of the old database files are in {}",
        from.display()
    );
    let building = PathBuf::from(format!("{}.merging", to.display()));
    remove_with_wal(&building)?;
    let out = build(from, &building);
    match out {
        Ok(m) => {
            std::fs::rename(&building, to)
                .with_context(|| format!("renaming into {}", to.display()))?;
            Ok(m)
        }
        Err(e) => {
            let _ = remove_with_wal(&building);
            Err(e.context(format!(
                "merging {} into {}; nothing was changed",
                from.display(),
                to.display()
            )))
        }
    }
}

fn remove_with_wal(path: &Path) -> Result<()> {
    remove_suffixes(path, &["", "-wal", "-shm"])
}

fn remove_suffixes(path: &Path, suffixes: &[&str]) -> Result<()> {
    for suffix in suffixes {
        let p = PathBuf::from(format!("{}{suffix}", path.display()));
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", p.display())),
        }
    }
    Ok(())
}

fn build(from: &Path, building: &Path) -> Result<Merged> {
    // Nothing writes the old files now (the old server is stopped).
    let fingerprint = fingerprint(from)?;
    // Every part makes its own tables, exactly as the server will.
    drop(Accounts::open(building, &[], &[])?);
    drop(Store::open(building)?);
    drop(crate::suggestions::Suggestions::open(building, None)?);
    drop(crate::reports::Reports::open(building, None)?);
    drop(crate::metrics::Metrics::open(building)?);

    let mut conn = climbid_engine_topo::db::open(building)?;
    let mut merged = Merged::default();
    for (schema, file) in OLD_FILES {
        let path = from.join(file);
        if path.is_file() {
            conn.execute(
                &format!("ATTACH DATABASE ?1 AS {schema}"),
                [path.to_str().context("the folder's path isn't UTF-8")?],
            )?;
            merged.files.push(file.to_string());
        }
    }
    let tx = conn.transaction()?;
    let m = Merge {
        tx: &tx,
        deleted: retired_row(&tx, "merge: deleted accounts")?,
        unknown: retired_row(&tx, "merge: unknown emails")?,
    };
    m.accounts(&mut merged)?;
    m.annotations(&mut merged)?;
    m.suggestions(&mut merged)?;
    m.reports(&mut merged)?;
    m.plain("met", "identify_hours")?;
    // So a later start can tell whether the old files were written again.
    tx.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2), ('merged_from', ?3),
                                                         ('merged_at', ?4)",
        params![
            FINGERPRINT_KEY,
            fingerprint,
            from.display().to_string(),
            climbid_engine_topo::folder::now_rfc3339()
        ],
    )?;
    // The stand-in rows go again if nothing ended up pointing at them: with
    // foreign keys on, deleting a row something points at is refused.
    for id in [m.deleted, m.unknown] {
        let _ = tx.execute("DELETE FROM users WHERE id = ?1", [id]);
    }
    let broken: i64 = tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
        r.get(0)
    })?;
    ensure!(
        broken == 0,
        "{broken} row(s) point at a user that isn't there"
    );
    for table in tables(&tx, "main")? {
        let n: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM main.{table}"), [], |r| {
            r.get(0)
        })?;
        merged.rows.insert(table, n);
    }
    tx.commit()?;
    for (schema, file) in OLD_FILES {
        if merged.files.iter().any(|f| f == file) {
            conn.execute_batch(&format!("DETACH DATABASE {schema}"))?;
        }
    }
    // Everything in the main file before the rename: no -wal left to lose.
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    drop(conn);
    remove_suffixes(building, &["-wal", "-shm"])?;
    Ok(merged)
}

fn retired_row(conn: &Connection, via: &str) -> Result<i64> {
    conn.execute(
        "INSERT INTO users (email, role, updated_unix, updated_via) VALUES (NULL, ?1, 0, ?2)",
        params![RETIRED, via],
    )?;
    Ok(conn.last_insert_rowid())
}

fn tables(conn: &Connection, schema: &str) -> Result<Vec<String>> {
    let mut q = conn.prepare(&format!(
        "SELECT name FROM {schema}.sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
    ))?;
    let rows = q
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn columns(conn: &Connection, schema: &str, table: &str) -> Result<Vec<String>> {
    let mut q = conn.prepare("SELECT name FROM pragma_table_info(?1, ?2)")?;
    let rows = q
        .query_map([table, schema], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// How an old column that holds an email becomes a user id.
#[derive(Clone, Copy)]
enum Person {
    /// The new column may be empty: an email that is nobody's is left out.
    Maybe,
    /// The new column must name someone: an email that is nobody's points at
    /// the unknown row, and an empty or "(deleted account)" one at the deleted row.
    Must,
    /// Like `Must`, but `ClimbID` (a report ClimbID filed itself) is nobody.
    Reporter,
}

struct Merge<'a> {
    tx: &'a Connection,
    deleted: i64,
    unknown: i64,
}

impl Merge<'_> {
    fn has(&self, schema: &str, table: &str) -> Result<bool> {
        let attached: bool = self.tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_database_list WHERE name = ?1)",
            [schema],
            |r| r.get(0),
        )?;
        if !attached {
            return Ok(false);
        }
        Ok(self.tx.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {schema}.sqlite_master
                                WHERE type = 'table' AND name = ?1)"
            ),
            [table],
            |r| r.get(0),
        )?)
    }

    /// Copies a table with no people in it, column for column.
    fn plain(&self, schema: &str, table: &str) -> Result<()> {
        self.copy(schema, table, &[], "", &mut Merged::default())
    }

    /// Copies `schema.table` into the new table of the same name. Each
    /// `(old column, new column, how)` in `people` turns an email into a user
    /// id; every other old column must have a new column of the same name, so
    /// nothing is dropped without saying. `filter` is an extra WHERE clause.
    fn copy(
        &self,
        schema: &str,
        table: &str,
        people: &[(&str, &str, Person)],
        filter: &str,
        merged: &mut Merged,
    ) -> Result<()> {
        if !self.has(schema, table)? {
            return Ok(());
        }
        let new_cols = columns(self.tx, "main", table)?;
        ensure!(!new_cols.is_empty(), "no table {table} in the new database");
        let mut into = Vec::new();
        let mut select = Vec::new();
        for col in columns(self.tx, schema, table)? {
            match people.iter().find(|(old, _, _)| *old == col) {
                Some((old, new, how)) => {
                    into.push(new.to_string());
                    select.push(self.person(old, *how));
                    let n: i64 = self.tx.query_row(
                        &format!(
                            "SELECT COUNT(*) FROM {schema}.{table} o
                             WHERE o.{old} IS NOT NULL AND o.{old} NOT IN (?1, ?2)
                               AND NOT EXISTS (SELECT 1 FROM main.users u
                                               WHERE u.email = lower(trim(o.{old})))"
                        ),
                        params![DELETED_ACCOUNT, crate::reports::CLIMBID],
                        |r| r.get(0),
                    )?;
                    if n > 0 && filter.is_empty() {
                        merged.unknown.insert(format!("{table}.{old}"), n);
                    }
                }
                None => {
                    if !new_cols.contains(&col) {
                        bail!("{table}.{col} in the old database has no place in the new one");
                    }
                    select.push(format!("o.{col}"));
                    into.push(col);
                }
            }
        }
        self.tx.execute(
            &format!(
                "INSERT OR IGNORE INTO main.{table} ({}) SELECT {} FROM {schema}.{table} o {filter}",
                into.join(", "),
                select.join(", ")
            ),
            [],
        )?;
        // Every row made it, unless rows were left out on purpose (`filter`) or
        // may fold together (grants of several deleted accounts for one photo).
        if filter.is_empty() && table != "licence_grants" {
            let (old, new): (i64, i64) = self.tx.query_row(
                &format!(
                    "SELECT (SELECT COUNT(*) FROM {schema}.{table}),
                            (SELECT COUNT(*) FROM main.{table})"
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            ensure!(
                old == new,
                "{table}: {old} row(s) in the old database, {new} merged"
            );
        }
        Ok(())
    }

    fn person(&self, col: &str, how: Person) -> String {
        let found = format!("(SELECT id FROM main.users WHERE email = lower(trim(o.{col})))");
        let must = format!(
            "COALESCE({found}, CASE WHEN o.{col} IS NULL OR o.{col} = '{DELETED_ACCOUNT}'
                                    THEN {} ELSE {} END)",
            self.deleted, self.unknown
        );
        match how {
            Person::Maybe => format!(
                "CASE WHEN o.{col} = '{DELETED_ACCOUNT}' THEN {} ELSE {found} END",
                self.deleted
            ),
            Person::Must => must,
            Person::Reporter => format!(
                "CASE WHEN o.{col} = '{}' THEN NULL ELSE {must} END",
                crate::reports::CLIMBID
            ),
        }
    }

    fn accounts(&self, merged: &mut Merged) -> Result<()> {
        if !self.has("acc", "users")? {
            return Ok(());
        }
        // Everyone first, then who last changed each: a user's id when it was
        // one, else the words that were there (`config`, `cli`, `invite link #3`).
        self.tx.execute(
            "INSERT INTO main.users (email, role, updated_unix)
             SELECT lower(trim(email)), role, updated_unix FROM acc.users",
            [],
        )?;
        self.tx.execute(
            "UPDATE main.users SET
               updated_by_user = (SELECT b.id FROM acc.users o JOIN main.users b
                                    ON b.email = lower(trim(o.updated_by))
                                  WHERE lower(trim(o.email)) = users.email),
               updated_via = (SELECT CASE WHEN o.updated_by LIKE '%@%' THEN NULL
                                          ELSE o.updated_by END
                              FROM acc.users o WHERE lower(trim(o.email)) = users.email)
             WHERE email IS NOT NULL",
            [],
        )?;
        // What belongs to an account goes with it; an account that isn't there
        // (it never should be missing) has nothing to keep these for.
        let known =
            "WHERE EXISTS (SELECT 1 FROM main.users u WHERE u.email = lower(trim(o.email)))";
        for table in ["sessions", "user_areas", "digest_prefs"] {
            if !self.has("acc", table)? {
                continue;
            }
            self.copy(
                "acc",
                table,
                &[("email", "user_id", Person::Must)],
                known,
                merged,
            )?;
            let (old, new): (i64, i64) = self.tx.query_row(
                &format!(
                    "SELECT (SELECT COUNT(*) FROM acc.{table}), (SELECT COUNT(*) FROM main.{table})"
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            merged.dropped += old - new;
        }
        self.copy(
            "acc",
            "invites",
            &[
                ("created_by", "created_by", Person::Must),
                ("revoked_by", "revoked_by", Person::Maybe),
            ],
            "",
            merged,
        )?;
        self.copy(
            "acc",
            "invite_uses",
            &[("email", "user_id", Person::Must)],
            "",
            merged,
        )?;
        // Addresses of people who may not have an account yet: kept as they are.
        self.plain("acc", "email_links")?;
        self.plain("acc", "waitlist")?;
        Ok(())
    }

    fn annotations(&self, merged: &mut Merged) -> Result<()> {
        for table in [
            "sidecars",
            "sidecar_history",
            "photo_names",
            "photo_areas",
            "meta",
            "photo_notes",
            "photo_voice",
            "rock_pieces",
        ] {
            self.plain("ann", table)?;
        }
        self.copy(
            "ann",
            "trash",
            &[("deleted_by", "deleted_by", Person::Maybe)],
            "",
            merged,
        )?;
        self.copy(
            "ann",
            "line_origins",
            &[
                ("by_email", "by_user", Person::Maybe),
                ("approved_by", "approved_by", Person::Maybe),
            ],
            "",
            merged,
        )?;
        for table in ["line_checks", "climb_aliases"] {
            self.copy(
                "ann",
                table,
                &[("by_email", "by_user", Person::Maybe)],
                "",
                merged,
            )?;
        }
        // An uploader who deleted their data left a row with no email.
        self.copy(
            "ann",
            "photo_uploaders",
            &[("by_email", "by_user", Person::Must)],
            "",
            merged,
        )?;
        Ok(())
    }

    fn suggestions(&self, merged: &mut Merged) -> Result<()> {
        self.copy(
            "sug",
            "suggestions",
            &[
                ("suggester", "suggester", Person::Must),
                ("decided_by", "decided_by", Person::Maybe),
            ],
            "",
            merged,
        )?;
        self.copy(
            "sug",
            "licence_grants",
            &[("email", "user_id", Person::Must)],
            "",
            merged,
        )
    }

    fn reports(&self, merged: &mut Merged) -> Result<()> {
        self.copy(
            "rep",
            "reports",
            &[
                ("reporter", "reporter", Person::Reporter),
                ("resolved_by", "resolved_by", Person::Maybe),
            ],
            "",
            merged,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{GoogleClaims, Role, sha_hex};
    use crate::reports::Reports;
    use crate::suggestions::Suggestions;

    /// The old files' tables, as the last version before the merge made them.
    const OLD_ACCOUNTS: &str = "
        CREATE TABLE sessions (token_sha256 TEXT PRIMARY KEY, google_sub TEXT NOT NULL,
            email TEXT NOT NULL, created_unix INTEGER NOT NULL, last_used_unix INTEGER NOT NULL);
        CREATE TABLE users (email TEXT PRIMARY KEY, role TEXT NOT NULL,
            updated_unix INTEGER NOT NULL, updated_by TEXT NOT NULL);
        CREATE TABLE user_areas (email TEXT NOT NULL, area_uuid TEXT NOT NULL,
            PRIMARY KEY (email, area_uuid));
        CREATE TABLE invites (id INTEGER PRIMARY KEY, code_sha256 TEXT NOT NULL UNIQUE,
            role TEXT NOT NULL, note TEXT NOT NULL, created_by TEXT NOT NULL,
            created_unix INTEGER NOT NULL, expires_unix INTEGER, max_uses INTEGER,
            uses INTEGER NOT NULL DEFAULT 0, revoked_unix INTEGER, revoked_by TEXT);
        CREATE TABLE invite_uses (invite_id INTEGER NOT NULL REFERENCES invites(id),
            email TEXT NOT NULL, used_unix INTEGER NOT NULL);
        CREATE TABLE email_links (token_sha256 TEXT PRIMARY KEY, email TEXT NOT NULL,
            invite_sha256 TEXT, created_unix INTEGER NOT NULL, expires_unix INTEGER NOT NULL,
            used_unix INTEGER);
        CREATE TABLE waitlist (email TEXT PRIMARY KEY, name TEXT, via TEXT NOT NULL,
            first_unix INTEGER NOT NULL, last_unix INTEGER NOT NULL,
            tries INTEGER NOT NULL DEFAULT 1, token_sha256 TEXT, token_expires_unix INTEGER,
            request_crags TEXT, request_note TEXT, request_unix INTEGER);
        CREATE TABLE digest_prefs (email TEXT PRIMARY KEY, daily INTEGER NOT NULL DEFAULT 1,
            token TEXT NOT NULL UNIQUE, last_slot_unix INTEGER, last_sent_unix INTEGER);";
    const OLD_ANNOTATIONS: &str = "
        CREATE TABLE sidecars (photo_id TEXT PRIMARY KEY, json TEXT NOT NULL, saved_at TEXT NOT NULL);
        CREATE TABLE sidecar_history (seq INTEGER PRIMARY KEY AUTOINCREMENT,
            photo_id TEXT NOT NULL, json TEXT NOT NULL, replaced_at TEXT NOT NULL);
        CREATE TABLE photo_names (photo_id TEXT PRIMARY KEY, name TEXT NOT NULL);
        CREATE TABLE photo_areas (photo_id TEXT PRIMARY KEY, area_uuid TEXT NOT NULL);
        CREATE TABLE trash (photo_id TEXT PRIMARY KEY, deleted_at TEXT NOT NULL,
            deleted_by TEXT, sidecar TEXT);
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE line_origins (photo_id TEXT NOT NULL, climb_uuid TEXT NOT NULL,
            kind TEXT NOT NULL, from_photo TEXT, by_email TEXT, approved_by TEXT,
            at TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY (photo_id, climb_uuid));
        ALTER TABLE line_origins ADD COLUMN method TEXT;
        CREATE TABLE photo_notes (photo_id TEXT PRIMARY KEY, note TEXT NOT NULL,
            updated_at TEXT NOT NULL);
        CREATE TABLE photo_voice (photo_id TEXT PRIMARY KEY, mime TEXT NOT NULL,
            duration_ms INTEGER NOT NULL, bytes BLOB NOT NULL, recorded_at TEXT NOT NULL);
        CREATE TABLE line_checks (photo_id TEXT NOT NULL, climb_uuid TEXT NOT NULL,
            checked_on TEXT NOT NULL, by_email TEXT, line_hash TEXT NOT NULL, at TEXT NOT NULL,
            PRIMARY KEY (photo_id, climb_uuid));
        CREATE TABLE climb_aliases (local_uuid TEXT PRIMARY KEY, climb_uuid TEXT NOT NULL,
            by_email TEXT, at TEXT NOT NULL);
        CREATE TABLE rock_pieces (photo_id TEXT PRIMARY KEY, model TEXT NOT NULL,
            pieces TEXT NOT NULL, made_at TEXT NOT NULL);
        CREATE TABLE photo_uploaders (photo_id TEXT PRIMARY KEY, by_email TEXT,
            uploaded_at TEXT NOT NULL);
        PRAGMA user_version = 1;";
    const OLD_SUGGESTIONS: &str = "
        CREATE TABLE suggestions (id TEXT PRIMARY KEY, created_unix INTEGER NOT NULL,
            suggester TEXT NOT NULL, request_id TEXT NOT NULL, answer TEXT NOT NULL,
            area_uuid TEXT, capture TEXT NOT NULL, width INTEGER NOT NULL,
            height INTEGER NOT NULL, lines TEXT NOT NULL, state TEXT NOT NULL,
            decided_unix INTEGER, decided_by TEXT);
        ALTER TABLE suggestions ADD COLUMN edited TEXT;
        ALTER TABLE suggestions ADD COLUMN reason TEXT;
        ALTER TABLE suggestions ADD COLUMN methods TEXT;
        CREATE TABLE licence_grants (photo_id TEXT NOT NULL, email TEXT NOT NULL,
            licence TEXT NOT NULL, at_unix INTEGER NOT NULL, PRIMARY KEY (photo_id, email));";
    const OLD_REPORTS: &str = "
        CREATE TABLE reports (id TEXT PRIMARY KEY, created_unix INTEGER NOT NULL,
            reporter TEXT NOT NULL, request_id TEXT NOT NULL, what TEXT NOT NULL,
            note TEXT NOT NULL, status TEXT NOT NULL, area_uuid TEXT, climbs TEXT NOT NULL,
            lat REAL, lng REAL, accuracy_m REAL, has_photo INTEGER NOT NULL,
            resolved_unix INTEGER, resolved_by TEXT);";
    const OLD_METRICS: &str =
        "CREATE TABLE identify_hours (hour_unix INTEGER PRIMARY KEY, counts TEXT NOT NULL);";

    const PERRY: &str = "perry@example.com";
    const CRAG: &str = "crag@example.com";
    const FRIEND: &str = "friend@example.com";
    const GONE: &str = "gone@example.com";
    /// In the records, but nobody's: no users row.
    const GHOST: &str = "ghost@example.com";
    const CAPTURE: &str =
        r#"{"client_id":"abcdefgh","captured_at_millis":1796000000000,"targets":[]}"#;

    fn old(dir: &Path, file: &str, schema: &str, rows: &str) {
        let c = Connection::open(dir.join(file)).unwrap();
        c.execute_batch(schema).unwrap();
        c.execute_batch(rows).unwrap();
    }

    /// A folder with all five old files, holding one of everything.
    fn old_folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        old(
            d,
            "accounts.db",
            OLD_ACCOUNTS,
            &format!(
                "INSERT INTO users VALUES
                   ('{PERRY}', 'super_admin', 10, 'config'),
                   ('{CRAG}', 'crag_admin', 20, '{PERRY}'),
                   ('{FRIEND}', 'regular', 30, 'invite link #1'),
                   ('{GONE}', 'removed', 40, '{PERRY}');
                 INSERT INTO sessions VALUES
                   ('{}', 'sub-perry', '{PERRY}', 4000000000, 4000000000),
                   ('{}', 'sub-ghost', '{GHOST}', 4000000000, 4000000000);
                 INSERT INTO user_areas VALUES ('{CRAG}', 'area-1'), ('{CRAG}', 'area-2'),
                   ('{GHOST}', 'area-9');
                 INSERT INTO invites VALUES
                   (1, 'code-hash', 'regular', 'climbing friends', '{PERRY}', 25, NULL, 5, 1,
                    NULL, NULL),
                   (2, 'code-hash-2', 'crag_admin', '', '{CRAG}', 26, NULL, NULL, 0, 27, '{PERRY}');
                 INSERT INTO invite_uses VALUES (1, '{FRIEND}', 30);
                 INSERT INTO email_links VALUES ('link-hash', 'stranger@example.com', NULL, 50, 60, NULL);
                 INSERT INTO waitlist (email, name, via, first_unix, last_unix)
                   VALUES ('stranger@example.com', 'A Stranger', 'email', 50, 50);
                 INSERT INTO digest_prefs VALUES ('{CRAG}', 0, 'digest-token', 70, 71),
                   ('{GHOST}', 1, 'ghost-token', NULL, NULL);",
                sha_hex("perry-token"),
                sha_hex("ghost-token"),
            ),
        );
        old(
            d,
            "annotations.db",
            OLD_ANNOTATIONS,
            &format!(
                r#"INSERT INTO sidecars VALUES ('p', '{{"v":2}}', '2026-12-04T00:00:00Z');
                 INSERT INTO sidecar_history VALUES (7, 'p', '{{"v":1}}', '2026-12-03T00:00:00Z');
                 INSERT INTO photo_names VALUES ('p', 'Left side');
                 INSERT INTO photo_areas VALUES ('p', 'area-1');
                 INSERT INTO trash VALUES ('t', '2026-12-05T00:00:00Z', '{PERRY}', NULL),
                   ('t2', '2026-12-05T00:00:00Z', NULL, '{{"v":0}}');
                 INSERT INTO meta VALUES ('imported_from', '/srv/old');
                 INSERT INTO line_origins VALUES
                   ('p', 'c1', 'suggested', NULL, '{FRIEND}', '{CRAG}', '2026-12-04T01:00:00Z', 1, 'hand'),
                   ('p', 'c2', 'drawn', NULL, '{GHOST}', NULL, '2026-12-04T02:00:00Z', 2, NULL),
                   ('p', 'c3', 'redrawn', 'q', NULL, NULL, '2026-12-04T03:00:00Z', 3, 'carried');
                 INSERT INTO photo_notes VALUES ('p', 'the big roof', '2026-12-04T00:00:00Z');
                 INSERT INTO photo_voice VALUES ('p', 'audio/webm', 4200, x'01020304', '2026-12-04T00:00:00Z');
                 INSERT INTO line_checks VALUES ('p', 'c1', '2026-12-06', '{CRAG}', 'hash', '2026-12-06T00:00:00Z');
                 INSERT INTO climb_aliases VALUES ('local:x', 'ob-1', '{CRAG}', '2026-12-06T00:00:00Z');
                 INSERT INTO rock_pieces VALUES ('p', 'm-v1', '[]', '2026-12-07T00:00:00Z');
                 INSERT INTO photo_uploaders VALUES
                   ('p', '{FRIEND}', '2026-12-04T00:00:00Z'),
                   ('q', NULL, '2026-12-04T00:00:00Z'),
                   ('r', '{GHOST}', '2026-12-04T00:00:00Z');"#
            ),
        );
        old(
            d,
            "suggestions.db",
            OLD_SUGGESTIONS,
            &format!(
                "INSERT INTO suggestions VALUES
                   ('s1', 100, '{FRIEND}', 'r1', 'match', 'area-1', '{CAPTURE}', 64, 48, '[]',
                    'pending', NULL, NULL, '[\"c1\"]', 'new_view', '{{\"c1\":\"hand\"}}'),
                   ('s2', 90, '{DELETED_ACCOUNT}', 'r2', 'no_match', NULL, '{CAPTURE}', 64, 48, '[]',
                    'approved', 95, '{CRAG}', NULL, NULL, NULL);
                 INSERT INTO licence_grants VALUES ('s1', '{FRIEND}', 'lines-v1', 100),
                   ('s2', '{DELETED_ACCOUNT}', 'lines-v1', 90);"
            ),
        );
        old(
            d,
            "reports.db",
            OLD_REPORTS,
            &format!(
                "INSERT INTO reports VALUES
                   ('r1', 300, '{FRIEND}', 'q1', 'wrong_wall', 'it is the Pedestal', 'match',
                    'area-1', '[]', 43.4, -89.7, 12.0, 1, NULL, NULL),
                   ('r2', 200, '{}', 'q2', 'wrong_wall', '', 'match', 'area-1', '[]',
                    NULL, NULL, NULL, 0, 250, '{CRAG}'),
                   ('r3', 100, '{DELETED_ACCOUNT}', 'q3', 'wrong_line', '', 'match', NULL, '[]',
                    NULL, NULL, NULL, 0, NULL, NULL);",
                crate::reports::CLIMBID
            ),
        );
        old(
            d,
            "metrics.db",
            OLD_METRICS,
            "INSERT INTO identify_hours VALUES (3600, '{}');",
        );
        dir
    }

    fn bytes(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|f| {
                let f = f.unwrap();
                (
                    f.file_name().into_string().unwrap(),
                    std::fs::read(f.path()).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn everything_in_the_old_files_reads_back_through_the_one_database() {
        let dir = old_folder();
        let before = bytes(dir.path());
        let out = tempfile::tempdir().unwrap();
        let db = out.path().join("climbid.db");
        let merged = merge(dir.path(), &db).unwrap();
        assert_eq!(merged.files.len(), 5);
        // The old files are exactly as they were, and nothing is left beside the new one.
        assert_eq!(bytes(dir.path()), before);
        assert_eq!(
            bytes(out.path()).keys().collect::<Vec<_>>(),
            ["climbid.db"],
            "one file, no -wal and no half-built copy"
        );

        // People: roles, crags, who set them, and a session that still works.
        let a = Accounts::open(&db, &[], &[]).unwrap();
        let users = a.users().unwrap();
        let by = |email: &str| users.iter().find(|u| u.email == email).unwrap();
        assert_eq!(users.len(), 3, "the removed person isn't listed");
        assert_eq!(
            (by(PERRY).role, by(PERRY).updated_by.as_str()),
            (Role::SuperAdmin, "config")
        );
        assert_eq!(
            (by(CRAG).role, by(CRAG).updated_by.as_str()),
            (Role::CragAdmin, PERRY)
        );
        assert_eq!(by(CRAG).areas, ["area-1", "area-2"]);
        assert_eq!(by(FRIEND).updated_by, "invite link #1");
        assert_eq!(a.who("perry-token").unwrap().email, PERRY);
        assert!(
            a.who("ghost-token").is_none(),
            "nobody's session is nobody's"
        );
        // The removed person stays removed.
        let claims = |email: &str| GoogleClaims {
            sub: "s".into(),
            email: Some(email.into()),
            email_verified: Some(true),
            name: None,
        };
        assert!(a.sign_in(&claims(GONE)).is_err());
        assert!(a.sign_in(&claims(FRIEND)).is_ok());
        let invites = a.invites().unwrap();
        assert_eq!(invites.len(), 2);
        let one = invites.iter().find(|i| i.id == 1).unwrap();
        assert_eq!(one.created_by, PERRY);
        assert_eq!(one.joined.len(), 1);
        assert_eq!(one.joined[0].email, FRIEND);
        assert!(
            invites
                .iter()
                .find(|i| i.id == 2)
                .unwrap()
                .revoked_unix
                .is_some()
        );
        // 2 of the ghost's rows (session, crags) and its digest choice are left out.
        assert_eq!(merged.dropped, 3);
        let count = |table: &str| -> i64 {
            a.conn()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count("email_links"), 1);
        assert_eq!(count("waitlist"), 1);
        assert_eq!(count("digest_prefs"), 1);
        assert_eq!(count("identify_hours"), 1);
        assert_eq!(merged.rows["sidecars"], 1);

        // Annotations.
        let s = Store::open(&db).unwrap();
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(r#"{"v":2}"#));
        let h = s.history("p").unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(s.names().unwrap()["p"], "Left side");
        assert_eq!(s.areas().unwrap()["p"], "area-1");
        assert_eq!(
            s.meta("imported_from").unwrap().as_deref(),
            Some("/srv/old")
        );
        assert_eq!(
            s.meta("merged_from").unwrap().as_deref(),
            dir.path().to_str()
        );
        assert!(s.meta("merged_at").unwrap().is_some());
        // Merged annotations are never empty, so no older folder is imported over them.
        assert!(!s.is_empty().unwrap());
        assert_eq!(
            s.notes().unwrap()["p"].text.as_deref(),
            Some("the big roof")
        );
        assert_eq!(s.voice("p").unwrap().unwrap().1, [1, 2, 3, 4]);
        assert_eq!(s.rock_pieces("p").unwrap().unwrap().model, "m-v1");
        let trash = s.trash().unwrap();
        assert_eq!(trash.len(), 2);
        assert_eq!(
            climbid_engine_topo::db::email_of(&trash[0].deleted_by),
            Some(PERRY)
        );
        assert_eq!(trash[1].sidecar.as_deref(), Some(r#"{"v":0}"#));
        let origins = s.origins_of_photo("p").unwrap();
        let o = |climb: &str| origins.iter().find(|o| o.climb_uuid == climb).unwrap();
        assert_eq!(climbid_engine_topo::db::email_of(&o("c1").by), Some(FRIEND));
        assert_eq!(
            climbid_engine_topo::db::email_of(&o("c1").approved_by),
            Some(CRAG)
        );
        assert_eq!(o("c1").method.as_deref(), Some("hand"));
        assert_eq!(o("c2").by, None, "an email that is nobody's is left out");
        assert_eq!(
            (o("c3").by.clone(), o("c3").from_photo.as_deref()),
            (None, Some("q"))
        );
        assert_eq!(
            climbid_engine_topo::db::email_of(&s.checks_of_photo("p").unwrap()["c1"].by),
            Some(CRAG)
        );
        assert_eq!(
            climbid_engine_topo::db::email_of(&s.aliases().unwrap()["local:x"].by),
            Some(CRAG)
        );
        // One uploader known; the deleted one and the unknown one read as nobody.
        let up = s.uploaders().unwrap();
        assert_eq!(up.len(), 1);
        assert_eq!(up["p"], FRIEND);
        assert_eq!(merged.rows["photo_uploaders"], 3);
        // A save after the merge takes the next history number.
        s.put_sidecar("p", r#"{"v":3}"#, true).unwrap();
        assert_eq!(s.history("p").unwrap().len(), 2);

        // Suggestions and grants.
        let sug = Suggestions::open(&db, None).unwrap();
        let list = sug.list(true).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "s1");
        assert_eq!(list[0].suggester.email.as_deref(), Some(FRIEND));
        assert_eq!(list[0].reason.as_deref(), Some("new_view"));
        assert_eq!(list[0].edited.as_deref(), Some(&["c1".to_string()][..]));
        assert_eq!(list[0].methods["c1"], "hand");
        assert_eq!(list[1].suggester.email, None);
        assert_eq!(list[1].decided_by.as_deref(), Some(CRAG));
        assert_eq!(sug.grants("s1").unwrap()[0].0, FRIEND);
        assert_eq!(sug.grants("s2").unwrap()[0].0, DELETED_ACCOUNT);

        // Reports.
        let rep = Reports::open(&db, None).unwrap();
        let reports = rep.list(true).unwrap();
        let r = |id: &str| reports.iter().find(|r| r.id == id).unwrap();
        assert_eq!(reports.len(), 3);
        assert_eq!(
            (r("r1").reporter.as_str(), r("r1").note.as_str()),
            (FRIEND, "it is the Pedestal")
        );
        assert_eq!(r("r1").lat, Some(43.4));
        assert_eq!(r("r2").reporter, crate::reports::CLIMBID);
        assert_eq!(r("r2").resolved_by.as_deref(), Some(CRAG));
        assert_eq!(r("r3").reporter, DELETED_ACCOUNT);

        // What the merge says: which records named an email that is nobody's.
        assert_eq!(
            merged.unknown,
            BTreeMap::from([
                ("line_origins.by_email".to_string(), 1),
                ("photo_uploaders.by_email".to_string(), 1),
            ])
        );
        let said = merged.to_string();
        assert!(
            said.contains("accounts.db") && said.contains("nobody's"),
            "{said}"
        );
        // Every link holds.
        let broken: i64 = a
            .conn()
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(broken, 0);
        // Two stand-in rows (deleted, unknown), both retired; no email is kept
        // for the ghost anywhere.
        let (retired, ghosts): (i64, i64) = a
            .conn()
            .query_row(
                "SELECT (SELECT COUNT(*) FROM users WHERE email IS NULL AND role = 'retired'),
                        (SELECT COUNT(*) FROM users WHERE email = ?1)",
                [GHOST],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((retired, ghosts), (2, 0));
        assert!(
            !std::fs::read(&db)
                .unwrap()
                .windows(GHOST.len())
                .any(|w| w == GHOST.as_bytes())
        );
    }

    #[test]
    fn a_merge_only_makes_a_new_database_and_needs_something_to_merge() {
        let dir = old_folder();
        let out = tempfile::tempdir().unwrap();
        let db = out.path().join("climbid.db");
        merge(dir.path(), &db).unwrap();
        let first = std::fs::read(&db).unwrap();
        let e = format!("{:#}", merge(dir.path(), &db).unwrap_err());
        assert!(e.contains("already exists"), "{e}");
        assert_eq!(merge_if_new(dir.path(), &db).unwrap(), None, "done once");
        assert_eq!(std::fs::read(&db).unwrap(), first);

        let empty = tempfile::tempdir().unwrap();
        let fresh = out.path().join("fresh.db");
        assert!(merge(empty.path(), &fresh).is_err());
        assert_eq!(merge_if_new(empty.path(), &fresh).unwrap(), None);
        assert!(!fresh.exists(), "a new server starts with no file to merge");
    }

    #[test]
    fn old_files_written_again_after_the_merge_stop_the_server_from_starting_on_stale_data() {
        let dir = old_folder();
        let out = tempfile::tempdir().unwrap();
        let db = out.path().join("climbid.db");
        assert!(merge_if_new(dir.path(), &db).unwrap().is_some());
        // Later starts: nothing to do, however often.
        assert_eq!(merge_if_new(dir.path(), &db).unwrap(), None);
        // Reading the old files (a backup), or SQLite rewriting one, changes nothing.
        let print = fingerprint(dir.path()).unwrap();
        Connection::open(dir.path().join("accounts.db"))
            .unwrap()
            .execute_batch("VACUUM;")
            .unwrap();
        assert_eq!(fingerprint(dir.path()).unwrap(), print);
        assert_eq!(merge_if_new(dir.path(), &db).unwrap(), None);
        // The deploy was rolled back and the previous version ran again: a session
        // was used. The merged database no longer has everything.
        Connection::open(dir.path().join("accounts.db"))
            .unwrap()
            .execute_batch("UPDATE sessions SET last_used_unix = last_used_unix + 3600;")
            .unwrap();
        assert_ne!(fingerprint(dir.path()).unwrap(), print);
        let e = format!("{:#}", merge_if_new(dir.path(), &db).unwrap_err());
        assert!(e.contains("out of date") && e.contains(".stale"), "{e}");
        // Moved away as the message says, the next start merges afresh.
        std::fs::rename(&db, out.path().join("climbid.db.stale")).unwrap();
        assert!(merge_if_new(dir.path(), &db).unwrap().is_some());
        assert_eq!(merge_if_new(dir.path(), &db).unwrap(), None);
        // A database that was never merged (a new server) isn't checked at all.
        let fresh = out.path().join("fresh.db");
        drop(Store::open(&fresh).unwrap());
        assert_eq!(merge_if_new(dir.path(), &fresh).unwrap(), None);
    }

    #[test]
    fn only_some_of_the_old_files_is_fine_and_unused_stand_ins_are_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        old(
            dir.path(),
            "accounts.db",
            OLD_ACCOUNTS,
            &format!("INSERT INTO users VALUES ('{PERRY}', 'super_admin', 10, 'config');"),
        );
        old(
            dir.path(),
            "annotations.db",
            OLD_ANNOTATIONS,
            &format!(
                "INSERT INTO photo_uploaders VALUES ('p', '{PERRY}', '2026-12-04T00:00:00Z');"
            ),
        );
        let db = dir.path().join("climbid.db");
        let merged = merge_if_new(dir.path(), &db).unwrap().unwrap();
        assert_eq!(merged.files, ["accounts.db", "annotations.db"]);
        assert!(merged.unknown.is_empty());
        assert_eq!(merged.dropped, 0);
        assert_eq!(
            merged.rows["users"], 1,
            "no stand-in rows when nothing needs them"
        );
        assert_eq!(Store::open(&db).unwrap().uploaders().unwrap()["p"], PERRY);
    }

    #[test]
    fn a_merge_that_fails_leaves_nothing_behind_and_can_run_again() {
        let dir = old_folder();
        // A column this version has no place for: refused, not dropped.
        Connection::open(dir.path().join("reports.db"))
            .unwrap()
            .execute_batch("ALTER TABLE reports ADD COLUMN mood TEXT;")
            .unwrap();
        let out = tempfile::tempdir().unwrap();
        let db = out.path().join("climbid.db");
        let e = format!("{:#}", merge(dir.path(), &db).unwrap_err());
        assert!(
            e.contains("reports.mood") && e.contains("nothing was changed"),
            "{e}"
        );
        assert!(
            bytes(out.path()).is_empty(),
            "no database and no half-built copy"
        );
        // Put right, it merges.
        Connection::open(dir.path().join("reports.db"))
            .unwrap()
            .execute_batch("ALTER TABLE reports DROP COLUMN mood;")
            .unwrap();
        merge(dir.path(), &db).unwrap();
        assert_eq!(
            Reports::open(&db, None).unwrap().list(true).unwrap().len(),
            3
        );
    }

    #[test]
    fn the_new_binary_refuses_the_old_files_themselves() {
        let dir = old_folder();
        let e = format!(
            "{:#}",
            Accounts::open(&dir.path().join("accounts.db"), &[], &[])
                .err()
                .unwrap()
        );
        assert!(e.contains("db merge"), "{e}");
        let e = format!(
            "{:#}",
            Store::open(&dir.path().join("annotations.db"))
                .err()
                .unwrap()
        );
        assert!(e.contains("db merge"), "{e}");
    }
}
