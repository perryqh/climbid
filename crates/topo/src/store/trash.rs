//! Deleted photos.

use super::Store;
use super::sidecars::put_sidecar_tx;
use crate::db::Person;
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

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

impl Store {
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
}

/// A trash record as the older folder layout keeps it: people by address.
#[derive(Deserialize)]
pub(super) struct TrashFile {
    pub(super) id: String,
    pub(super) deleted_at: String,
    #[serde(default)]
    pub(super) deleted_by: Option<String>,
    #[serde(default)]
    pub(super) sidecar: Option<String>,
}

pub(super) fn insert_trash(tx: &Transaction<'_>, t: &Trashed) -> Result<()> {
    let by = crate::db::id_of(&t.deleted_by);
    tx.execute(
        "INSERT INTO trash (photo_id, deleted_at, deleted_by, sidecar) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(photo_id) DO UPDATE SET deleted_at = excluded.deleted_at,
           deleted_by = excluded.deleted_by, sidecar = excluded.sidecar",
        params![t.id, t.deleted_at, by, t.sidecar],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_fixtures::{A, nobody, users, who};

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
}
