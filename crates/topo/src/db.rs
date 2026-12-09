//! The one database file the server keeps: annotations, accounts, suggestions
//! and reports side by side, so every record that names a person points at a
//! row of [`USERS`] by id, and SQLite enforces it.
//!
//! Each part (the annotations [`crate::store::Store`], and the server's
//! accounts, suggestions and reports) opens its own connection to the same file
//! with [`open`], which turns foreign keys on and makes sure the users table is
//! there before any table that points at it.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::time::Duration;

/// Everyone the server knows: invited people (with their role), removed people,
/// and retired rows. Records elsewhere point here by `id`, never by email.
///
/// - `email` is the sign-in address, lower-cased. NULL on a retired row: when
///   someone deletes their data, their row keeps its id (so the records that
///   point at it stay valid) but loses the address, and a new row with the same
///   address and role carries on the invite.
/// - `role` is the server's role name, `removed`, or [`RETIRED`].
/// - `updated_by_user` is who last changed the role or crags; `updated_via`
///   says what did it when no person did (`config`, `cli`, `invite`).
pub const USERS: &str = "
CREATE TABLE IF NOT EXISTS users (
    id              INTEGER PRIMARY KEY,
    email           TEXT UNIQUE,
    role            TEXT NOT NULL,
    updated_unix    INTEGER NOT NULL,
    updated_by_user INTEGER REFERENCES users(id),
    updated_via     TEXT
);
";

/// The role of a row whose person deleted their data. Never a sign-in role.
pub const RETIRED: &str = "retired";

/// Opens (creating if needed) the database at `path` for one part of the server:
/// waits up to 5 s for a lock (backups and the CLI read it while the server
/// runs), uses WAL, enforces foreign keys, and has the users table.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") && path.to_str() != Some(":memory:") {
        conn.pragma_update(None, "journal_mode", "WAL")?;
    }
    prepare(&conn)?;
    Ok(conn)
}

/// Turns foreign keys on for this connection and makes the users table if it
/// isn't there. For connections not made by [`open`] (in memory).
pub fn prepare(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", true)?;
    let on: bool = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    if !on {
        bail!("this SQLite can't enforce foreign keys");
    }
    // A users table from before the merge is keyed by email and has no id.
    let old: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'users')
            AND NOT EXISTS (SELECT 1 FROM pragma_table_info('users') WHERE name = 'id')",
        [],
        |r| r.get(0),
    )?;
    if old {
        bail!(
            "this is an accounts database from before the merge into one database; \
             merge the old files with `climbid-engine db merge --from <folder> --to climbid.db`"
        );
    }
    conn.execute_batch(USERS)?;
    Ok(())
}

/// The id of the user signed in as `email`. An error if nobody is: every
/// record that names a person must name someone the server knows.
pub fn user_id(conn: &Connection, email: &str) -> Result<i64> {
    find_user(conn, email)?.with_context(|| format!("no user {email:?} in the users table"))
}

/// Like [`user_id`], for an optional email.
pub fn opt_user_id(conn: &Connection, email: Option<&str>) -> Result<Option<i64>> {
    email.map(|e| user_id(conn, e)).transpose()
}

/// The id of the user signed in as `email`, if there is one.
pub fn find_user(conn: &Connection, email: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM users WHERE email = ?1",
            params![email.trim().to_lowercase()],
            |r| r.get(0),
        )
        .optional()?)
}

/// For tests in this crate and the server's: adds `email` as a regular user if
/// it isn't one yet, and returns its id.
pub fn add_test_user(conn: &Connection, email: &str) -> Result<i64> {
    conn.execute(
        "INSERT OR IGNORE INTO users (email, role, updated_unix, updated_via)
         VALUES (?1, 'regular', 0, 'test')",
        params![email],
    )?;
    user_id(conn, email)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_turns_foreign_keys_on_and_makes_the_users_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("climbid.db");
        let c = open(&path).unwrap();
        let on: bool = c
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert!(on);
        let mode: String = c
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        c.execute_batch("CREATE TABLE t (by_user INTEGER NOT NULL REFERENCES users(id));")
            .unwrap();
        // Nobody with id 7: refused.
        assert!(c.execute("INSERT INTO t VALUES (7)", []).is_err());
        let id = add_test_user(&c, "a@example.com").unwrap();
        c.execute("INSERT INTO t VALUES (?1)", [id]).unwrap();
        // A user something points at can't be deleted.
        assert!(c.execute("DELETE FROM users WHERE id = ?1", [id]).is_err());
    }

    #[test]
    fn user_ids_are_found_by_email_in_any_case_and_unknown_emails_are_errors() {
        let c = Connection::open_in_memory().unwrap();
        prepare(&c).unwrap();
        let id = add_test_user(&c, "a@example.com").unwrap();
        assert_eq!(add_test_user(&c, "a@example.com").unwrap(), id);
        assert_eq!(user_id(&c, " A@Example.com ").unwrap(), id);
        assert_eq!(opt_user_id(&c, None).unwrap(), None);
        assert_eq!(find_user(&c, "b@example.com").unwrap(), None);
        let e = user_id(&c, "b@example.com").unwrap_err().to_string();
        assert!(e.contains("no user"), "{e}");
    }

    #[test]
    fn an_accounts_database_from_before_the_merge_is_refused() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE users (email TEXT PRIMARY KEY, role TEXT NOT NULL);")
            .unwrap();
        let e = prepare(&c).unwrap_err().to_string();
        assert!(e.contains("db merge"), "{e}");
    }
}
