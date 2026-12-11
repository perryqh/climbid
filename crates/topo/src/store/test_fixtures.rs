//! Fixtures shared by the unit tests of this module's files.

use super::{AREAS_FILE, HISTORY_DIR, NAMES_FILE, Store, TRASH_DIR};
use crate::db::{Person, UserId};
use std::path::Path;

pub(super) const A: &str = r#"{"a":1}"#;
pub(super) const B: &str = r#"{"a":2}"#;

pub(super) fn old_layout(dir: &Path) {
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

/// The user signed in as `email`, added if they aren't one yet.
pub(super) fn who(s: &Store, email: &str) -> Person {
    crate::db::add_test_user(&s.raw(), email).unwrap()
}

/// A person no row of the users table stands for.
pub(super) fn nobody() -> Person {
    Person {
        id: UserId(999_999),
        email: None,
    }
}

pub(super) fn users(s: &Store, emails: &[&str]) {
    for e in emails {
        crate::db::add_test_user(&s.raw(), e).unwrap();
    }
}

/// What "Delete my data" does to the users row.
pub(super) fn retire(s: &Store, email: &str) {
    s.raw()
        .execute(
            "UPDATE users SET email = NULL, role = 'retired' WHERE email = ?1",
            [email],
        )
        .unwrap();
}
