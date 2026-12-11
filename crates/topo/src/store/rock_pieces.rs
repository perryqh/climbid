//! A photo's rock pieces.

use super::{Store, has_table};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A photo's rock pieces as stored: `pieces` is the JSON the batch sent, already
/// checked by the server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RockPieces {
    pub photo_id: String,
    /// Which model and settings made them, e.g. `mobile_sam-amg16-v1`.
    pub model: String,
    pub pieces: String,
    pub made_at: String,
}

impl Store {
    /// Stores photo `id`'s rock pieces, replacing any earlier ones.
    pub fn set_rock_pieces(&self, id: &str, model: &str, pieces: &str) -> Result<()> {
        self.writable()?.execute(
            "INSERT INTO rock_pieces (photo_id, model, pieces, made_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(photo_id) DO UPDATE SET model = excluded.model,
                 pieces = excluded.pieces, made_at = excluded.made_at",
            params![id, model, pieces, crate::folder::now_rfc3339()],
        )?;
        Ok(())
    }

    /// Photo `id`'s rock pieces, if a batch has made them.
    pub fn rock_pieces(&self, id: &str) -> Result<Option<RockPieces>> {
        let conn = self.conn();
        if !has_table(&conn, "rock_pieces")? {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                "SELECT photo_id, model, pieces, made_at FROM rock_pieces WHERE photo_id = ?1",
                [id],
                |r| {
                    Ok(RockPieces {
                        photo_id: r.get(0)?,
                        model: r.get(1)?,
                        pieces: r.get(2)?,
                        made_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Which model made each photo's rock pieces, by photo id.
    pub fn rock_piece_models(&self) -> Result<BTreeMap<String, String>> {
        let conn = self.conn();
        if !has_table(&conn, "rock_pieces")? {
            return Ok(BTreeMap::new());
        }
        let mut q = conn.prepare("SELECT photo_id, model FROM rock_pieces")?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rock_pieces_are_stored_replaced_and_listed_by_model() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("a.db")).unwrap();
        assert_eq!(st.rock_pieces("p1").unwrap(), None);
        assert!(st.rock_piece_models().unwrap().is_empty());
        st.set_rock_pieces("p1", "m-v1", r#"[{"rings":[],"rock":true}]"#)
            .unwrap();
        st.set_rock_pieces("p2", "m-v1", "[]").unwrap();
        let got = st.rock_pieces("p1").unwrap().unwrap();
        assert_eq!((got.photo_id.as_str(), got.model.as_str()), ("p1", "m-v1"));
        assert!(got.pieces.contains("rock"));
        assert!(!got.made_at.is_empty(), "made_at is empty");
        st.set_rock_pieces("p1", "m-v2", "[]").unwrap();
        let got = st.rock_pieces("p1").unwrap().unwrap();
        assert_eq!((got.model.as_str(), got.pieces.as_str()), ("m-v2", "[]"));
        let models = st.rock_piece_models().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models["p1"], "m-v2");
        assert_eq!(models["p2"], "m-v1");
    }
}
