//! Sidecars and their earlier versions.

use super::Store;
use crate::format::Sidecar;
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;

/// An earlier version of a sidecar, and when it was replaced.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Version {
    pub replaced_at: String,
    pub json: String,
}

/// An earlier version of a sidecar, with its place in history.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Earlier {
    /// Grows with each version kept, across all photos.
    pub seq: i64,
    pub replaced_at: String,
    pub json: String,
}

impl Store {
    // ---- Sidecars ----

    /// Photo `id`'s sidecar as stored, if it has one.
    pub fn sidecar_json(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT json FROM sidecars WHERE photo_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Photo `id`'s sidecar, parsed. An error when it doesn't parse.
    pub fn sidecar(&self, id: &str) -> Result<Option<Sidecar>> {
        self.sidecar_json(id)?
            .map(|t| Sidecar::from_json(&t).with_context(|| format!("parsing the sidecar of {id}")))
            .transpose()
    }

    /// Every stored sidecar as `(photo id, json)`, by id.
    pub fn sidecars(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT photo_id, json FROM sidecars ORDER BY photo_id")?;
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Saves photo `id`'s sidecar. With `keep_history`, the one it replaces (if
    /// any, and if different) goes into history in the same transaction.
    pub fn put_sidecar(&self, id: &str, json: &str, keep_history: bool) -> Result<()> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        put_sidecar_tx(&tx, id, json, keep_history)?;
        tx.commit()?;
        Ok(())
    }

    /// Photo `id`'s earlier versions, oldest first.
    pub fn history(&self, id: &str) -> Result<Vec<Version>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT replaced_at, json FROM sidecar_history WHERE photo_id = ?1 ORDER BY seq",
        )?;
        let rows = q
            .query_map([id], |r| {
                Ok(Version {
                    replaced_at: r.get(0)?,
                    json: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Photo `id`'s newest `limit` earlier versions, newest first, and whether
    /// there are older ones beyond them.
    pub fn recent_history(&self, id: &str, limit: usize) -> Result<(Vec<Earlier>, bool)> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT seq, replaced_at, json FROM sidecar_history WHERE photo_id = ?1
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let mut rows: Vec<Earlier> = q
            .query_map(
                params![id, i64::try_from(limit + 1).unwrap_or(i64::MAX)],
                |r| {
                    Ok(Earlier {
                        seq: r.get(0)?,
                        replaced_at: r.get(1)?,
                        json: r.get(2)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok((rows, more))
    }
}

pub(super) fn put_sidecar_tx(
    tx: &Transaction<'_>,
    id: &str,
    json: &str,
    keep_history: bool,
) -> Result<()> {
    let now = crate::folder::now_rfc3339();
    if keep_history {
        let old: Option<String> = tx
            .query_row("SELECT json FROM sidecars WHERE photo_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(old) = old.filter(|o| o != json) {
            tx.execute(
                "INSERT INTO sidecar_history (photo_id, json, replaced_at) VALUES (?1, ?2, ?3)",
                params![id, old, now],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO sidecars (photo_id, json, saved_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(photo_id) DO UPDATE SET json = excluded.json, saved_at = excluded.saved_at",
        params![id, json, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_fixtures::{A, B};

    #[test]
    fn sidecars_round_trip_and_history_keeps_replaced_versions() {
        let s = Store::in_memory().unwrap();
        assert!(s.is_empty().unwrap());
        assert_eq!(s.sidecar_json("p").unwrap(), None);
        s.put_sidecar("p", A, true).unwrap();
        assert!(s.history("p").unwrap().is_empty(), "nothing replaced yet");
        s.put_sidecar("p", A, true).unwrap();
        assert!(
            s.history("p").unwrap().is_empty(),
            "same text isn't a new version"
        );
        s.put_sidecar("p", B, true).unwrap();
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some(B));
        let h = s.history("p").unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].json, A);
        assert!(h[0].replaced_at.ends_with('Z'));
        s.put_sidecar("p", A, false).unwrap();
        assert_eq!(s.history("p").unwrap().len(), 1, "no history asked for");
        assert_eq!(s.sidecars().unwrap(), vec![("p".into(), A.into())]);
        assert!(!s.is_empty().unwrap());
    }

    #[test]
    fn recent_history_is_newest_first_per_photo_and_says_when_there_is_more() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.recent_history("p", 5).unwrap(), (vec![], false));
        for n in 1..=4 {
            s.put_sidecar("p", &format!(r#"{{"a":{n}}}"#), true)
                .unwrap();
            s.put_sidecar("q", &format!(r#"{{"q":{n}}}"#), true)
                .unwrap();
        }
        // p kept versions 1, 2, 3 (4 is current).
        let (all, more) = s.recent_history("p", 5).unwrap();
        assert!(!more);
        let texts: Vec<&str> = all.iter().map(|e| e.json.as_str()).collect();
        assert_eq!(texts, [r#"{"a":3}"#, r#"{"a":2}"#, r#"{"a":1}"#]);
        assert!(all.windows(2).all(|w| w[0].seq > w[1].seq));
        assert!(all.iter().all(|e| e.replaced_at.ends_with('Z')));
        let (two, more) = s.recent_history("p", 2).unwrap();
        assert!(more);
        assert_eq!(two, all[..2].to_vec());
        let (three, more) = s.recent_history("p", 3).unwrap();
        assert!(!more, "exactly as many as asked for is not more");
        assert_eq!(three.len(), 3);
        // Another photo's versions never show.
        assert!(
            s.recent_history("q", 9)
                .unwrap()
                .0
                .iter()
                .all(|e| e.json.contains("\"q\""))
        );
        assert_eq!(s.recent_history("r", 9).unwrap(), (vec![], false));
    }

    #[test]
    fn a_sidecar_that_does_not_parse_is_an_error_not_a_missing_one() {
        let s = Store::in_memory().unwrap();
        s.put_sidecar("bad", "{oops", false).unwrap();
        assert!(s.sidecar("bad").is_err());
        assert!(s.sidecar("none").unwrap().is_none());
    }
}
