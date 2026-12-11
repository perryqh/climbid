//! Lines checked at the crag.

use super::Store;
use crate::db::Person;
use anyhow::Result;
use rusqlite::params;
use serde::Serialize;
use std::collections::BTreeMap;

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

impl Store {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_fixtures::{retire, users, who};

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
}
