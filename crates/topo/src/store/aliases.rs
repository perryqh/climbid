//! Local climbs that appeared in `OpenBeta`.

use super::Store;
use crate::db::Person;
use anyhow::{Result, bail};
use rusqlite::params;
use serde::Serialize;
use std::collections::BTreeMap;

/// A `local:` climb and the `OpenBeta` climb it turned out to be.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Alias {
    /// `local:<slug>`.
    pub local_uuid: String,
    /// The `OpenBeta` climb UUID.
    pub climb_uuid: String,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub by: Option<Person>,
    pub at: String,
}

impl Store {
    // ---- Local climbs that appeared in OpenBeta ----

    /// Records that `a.local_uuid` is `OpenBeta`'s `a.climb_uuid`, replacing an
    /// earlier alias for the same local climb. Lines and their records move
    /// photo by photo ([`Store::move_climb_records`]), since a local slug can
    /// repeat on another crag.
    pub fn set_alias(&self, a: &Alias) -> Result<()> {
        if !a.local_uuid.starts_with("local:") || a.climb_uuid.starts_with("local:") {
            bail!("an alias maps a local: climb to an OpenBeta climb");
        }
        let conn = self.writable()?;
        let by = crate::db::id_of(&a.by);
        conn.execute(
            "INSERT INTO climb_aliases (local_uuid, climb_uuid, by_user, at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(local_uuid) DO UPDATE SET
               climb_uuid = excluded.climb_uuid, by_user = excluded.by_user, at = excluded.at",
            params![a.local_uuid, a.climb_uuid, by, a.at],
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
}

impl Store {
    /// Every alias, by local id.
    pub fn aliases(&self) -> Result<BTreeMap<String, Alias>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT a.local_uuid, a.climb_uuid, a.at, a.by_user, u.email FROM climb_aliases a
             LEFT JOIN users u ON u.id = a.by_user ORDER BY a.local_uuid",
        )?;
        let rows = q
            .query_map([], |r| {
                Ok(Alias {
                    local_uuid: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    at: r.get(2)?,
                    by: Person::from_row(r, 3)?,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::checks::Check;
    use crate::store::origins::Origin;
    use crate::store::test_fixtures::{retire, users, who};

    #[test]
    fn aliases_and_moving_a_photos_records_to_the_openbeta_id() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        users(&s, &["crag@x"]);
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
            by: Some(who(&s, "crag@x")),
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
        retire(&s, "crag@x");
        let by = s.aliases().unwrap()["local:pedestal"].by.clone();
        assert_eq!(by.map(|p| p.email), Some(None), "kept, without the name");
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
}
