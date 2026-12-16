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

/// A row of [`USERS`], by its id. Records point at people with this, and code
/// that acts for a signed-in person passes it along, never their address.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserId(pub i64);

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl rusqlite::ToSql for UserId {
    fn to_sql(&self, out: rusqlite::types::Assign<'_>) -> rusqlite::Result<()> {
        self.0.to_sql(out)
    }
}

impl rusqlite::types::FromSql for UserId {
    fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        i64::column_result(v).map(UserId)
    }
}

/// A person as a record names them: which users row, and the address to show
/// for it. `email` is None once that row is retired (they deleted their data):
/// the record still points at the row, and nothing shows who it was.
///
/// Written back, only `id` counts, so a record read and saved again keeps
/// pointing at the same row whether or not it still has an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: UserId,
    pub email: Option<String>,
}

impl Person {
    /// Reads a person from two columns of a row: `users.id` at `idx` and
    /// `users.email` after it. None when the id is NULL (nobody recorded).
    pub fn from_row(r: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<Person>> {
        let id: Option<UserId> = r.get(idx)?;
        match id {
            Some(id) => Ok(Some(Person {
                id,
                email: r.get(idx + 1)?,
            })),
            None => Ok(None),
        }
    }
}

/// The id of an optional person, for a nullable column.
pub fn id_of(p: &Option<Person>) -> Option<UserId> {
    p.as_ref().map(|p| p.id)
}

/// The address to show for an optional person, if there is one.
pub fn email_of(p: &Option<Person>) -> Option<&str> {
    p.as_ref().and_then(|p| p.email.as_deref())
}

/// For `#[serde(skip_serializing_if)]`: nobody, or someone with no address.
pub fn unnamed(p: &Option<Person>) -> bool {
    email_of(p).is_none()
}

/// For `#[serde(serialize_with)]`: a person goes out as their address alone.
/// Ids stay inside the server.
pub fn serialize_email<S: serde::Serializer>(
    p: &Option<Person>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    match email_of(p) {
        Some(e) => s.serialize_some(e),
        None => s.serialize_none(),
    }
}

/// The user signed in as `email`. An error if nobody is: every record that
/// names a person must name someone the server knows.
pub fn person(conn: &Connection, email: &str) -> Result<Person> {
    find_person(conn, email)?.with_context(|| format!("no user {email:?} in the users table"))
}

/// The user signed in as `email`, if there is one.
pub fn find_person(conn: &Connection, email: &str) -> Result<Option<Person>> {
    let email = email.trim().to_lowercase();
    Ok(find_user(conn, &email)?.map(|id| Person {
        id,
        email: Some(email),
    }))
}

/// The id of the user signed in as `email`. An error if nobody is.
pub fn user_id(conn: &Connection, email: &str) -> Result<UserId> {
    find_user(conn, email)?.with_context(|| format!("no user {email:?} in the users table"))
}

/// The id of the user signed in as `email`, if there is one.
pub fn find_user(conn: &Connection, email: &str) -> Result<Option<UserId>> {
    Ok(conn
        .query_row(
            "SELECT id FROM users WHERE email = ?1",
            params![email.trim().to_lowercase()],
            |r| r.get(0),
        )
        .optional()?)
}

/// For tests in this crate and the server's: adds `email` as a regular user if
/// it isn't one yet, and returns them.
pub fn add_test_user(conn: &Connection, email: &str) -> Result<Person> {
    conn.execute(
        "INSERT OR IGNORE INTO users (email, role, updated_unix, updated_via)
         VALUES (?1, 'regular', 0, 'test')",
        params![email],
    )?;
    person(conn, email)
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
        let id = add_test_user(&c, "a@example.com").unwrap().id;
        c.execute("INSERT INTO t VALUES (?1)", [id]).unwrap();
        // A user something points at can't be deleted.
        assert!(c.execute("DELETE FROM users WHERE id = ?1", [id]).is_err());
    }

    #[test]
    fn user_ids_are_found_by_email_in_any_case_and_unknown_emails_are_errors() {
        let c = Connection::open_in_memory().unwrap();
        prepare(&c).unwrap();
        let a = add_test_user(&c, "a@example.com").unwrap();
        assert_eq!(a.email.as_deref(), Some("a@example.com"));
        assert_eq!(add_test_user(&c, "a@example.com").unwrap(), a);
        assert_eq!(user_id(&c, " A@Example.com ").unwrap(), a.id);
        assert_eq!(person(&c, " A@Example.com ").unwrap(), a);
        assert_eq!(find_person(&c, "b@example.com").unwrap(), None);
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

    #[test]
    fn a_person_goes_out_as_their_address_and_never_their_id() {
        #[derive(serde::Serialize)]
        struct Rec {
            #[serde(serialize_with = "serialize_email", skip_serializing_if = "unnamed")]
            by: Option<Person>,
        }
        let json = |by| serde_json::to_string(&Rec { by }).unwrap();
        let named = Person {
            id: UserId(41),
            email: Some("a@example.com".into()),
        };
        assert_eq!(json(Some(named)), r#"{"by":"a@example.com"}"#);
        // A retired row, and nobody at all, both leave the field out.
        let retired = Person {
            id: UserId(41),
            email: None,
        };
        assert_eq!(json(Some(retired.clone())), "{}");
        assert_eq!(json(None), "{}");
        assert_eq!(id_of(&Some(retired)), Some(UserId(41)));
        assert_eq!(id_of(&None), None);
    }

    #[test]
    fn a_person_is_read_from_an_id_column_and_an_email_column() {
        let c = Connection::open_in_memory().unwrap();
        prepare(&c).unwrap();
        let a = add_test_user(&c, "a@example.com").unwrap();
        let read = |sql: &str| c.query_row(sql, [], |r| Person::from_row(r, 0)).unwrap();
        assert_eq!(read("SELECT id, email FROM users"), Some(a.clone()));
        assert_eq!(read("SELECT NULL, NULL"), None);
        c.execute("UPDATE users SET email = NULL, role = 'retired'", [])
            .unwrap();
        let gone = read("SELECT id, email FROM users").unwrap();
        assert_eq!((gone.id, gone.email), (a.id, None));
    }
}
