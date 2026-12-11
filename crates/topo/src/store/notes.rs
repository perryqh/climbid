//! Display names, areas set by hand, notes and voice clips.

use super::Store;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;

/// What is noted about one photo: a typed note, a voice clip, or both.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Note {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceInfo>,
}

impl Note {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.voice.is_none()
    }
}

/// A voice clip's details, without its audio.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct VoiceInfo {
    pub mime: String,
    pub duration_ms: i64,
    pub bytes: i64,
    pub recorded_at: String,
}

impl Store {
    // ---- Names and areas ----

    /// Display names, by photo id.
    pub fn names(&self) -> Result<BTreeMap<String, String>> {
        self.map("SELECT photo_id, name FROM photo_names")
    }

    /// Sets photo `id`'s display name, or clears it with None.
    pub fn set_name(&self, id: &str, name: Option<&str>) -> Result<()> {
        let conn = self.writable()?;
        match name {
            Some(n) => conn.execute(
                "INSERT INTO photo_names (photo_id, name) VALUES (?1, ?2)
                 ON CONFLICT(photo_id) DO UPDATE SET name = excluded.name",
                params![id, n],
            )?,
            None => conn.execute("DELETE FROM photo_names WHERE photo_id = ?1", [id])?,
        };
        Ok(())
    }

    // ---- Notes ----

    /// Every photo's note and voice clip details (no audio), by photo id.
    /// Empty when the database predates notes and was opened read-only.
    pub fn notes(&self) -> Result<BTreeMap<String, Note>> {
        let conn = self.conn();
        let mut out: BTreeMap<String, Note> = BTreeMap::new();
        if !conn
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'photo_voice'")?
            .exists([])?
        {
            return Ok(out);
        }
        let mut st = conn.prepare("SELECT photo_id, note FROM photo_notes")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, text) = row?;
            out.entry(id).or_default().text = Some(text);
        }
        let mut st = conn.prepare(
            "SELECT photo_id, mime, duration_ms, length(bytes), recorded_at FROM photo_voice",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                VoiceInfo {
                    mime: r.get(1)?,
                    duration_ms: r.get(2)?,
                    bytes: r.get(3)?,
                    recorded_at: r.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (id, v) = row?;
            out.entry(id).or_default().voice = Some(v);
        }
        Ok(out)
    }

    /// Sets photo `id`'s typed note, or clears it with None.
    pub fn set_note(&self, id: &str, note: Option<&str>) -> Result<()> {
        let conn = self.writable()?;
        match note {
            Some(n) => conn.execute(
                "INSERT INTO photo_notes (photo_id, note, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(photo_id) DO UPDATE SET note = excluded.note, updated_at = excluded.updated_at",
                params![id, n, crate::folder::now_rfc3339()],
            )?,
            None => conn.execute("DELETE FROM photo_notes WHERE photo_id = ?1", [id])?,
        };
        Ok(())
    }

    /// Sets photo `id`'s voice clip (`mime`, length in ms, audio), replacing
    /// any earlier one, or clears it with None. Returns its details.
    pub fn set_voice(
        &self,
        id: &str,
        clip: Option<(&str, i64, &[u8])>,
    ) -> Result<Option<VoiceInfo>> {
        let conn = self.writable()?;
        if let Some((mime, duration_ms, bytes)) = clip {
            let at = crate::folder::now_rfc3339();
            conn.execute(
                "INSERT INTO photo_voice (photo_id, mime, duration_ms, bytes, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(photo_id) DO UPDATE SET mime = excluded.mime,
                   duration_ms = excluded.duration_ms, bytes = excluded.bytes,
                   recorded_at = excluded.recorded_at",
                params![id, mime, duration_ms, bytes, at],
            )?;
            Ok(Some(VoiceInfo {
                mime: mime.to_string(),
                duration_ms,
                bytes: bytes.len() as i64,
                recorded_at: at,
            }))
        } else {
            conn.execute("DELETE FROM photo_voice WHERE photo_id = ?1", [id])?;
            Ok(None)
        }
    }

    /// Photo `id`'s voice clip as `(mime, audio)`, if it has one.
    pub fn voice(&self, id: &str) -> Result<Option<(String, Vec<u8>)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT mime, bytes FROM photo_voice WHERE photo_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Areas set on the desk, by photo id.
    pub fn areas(&self) -> Result<BTreeMap<String, String>> {
        self.map("SELECT photo_id, area_uuid FROM photo_areas")
    }

    /// Sets photo `id`'s area, or clears it with None.
    pub fn set_area(&self, id: &str, area_uuid: Option<&str>) -> Result<()> {
        let conn = self.writable()?;
        match area_uuid {
            Some(a) => conn.execute(
                "INSERT INTO photo_areas (photo_id, area_uuid) VALUES (?1, ?2)
                 ON CONFLICT(photo_id) DO UPDATE SET area_uuid = excluded.area_uuid",
                params![id, a],
            )?,
            None => conn.execute("DELETE FROM photo_areas WHERE photo_id = ?1", [id])?,
        };
        Ok(())
    }

    pub(super) fn map(&self, sql: &str) -> Result<BTreeMap<String, String>> {
        let conn = self.conn();
        let mut q = conn.prepare(sql)?;
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_areas_set_and_clear() {
        let s = Store::in_memory().unwrap();
        s.set_name("p", Some("Left side")).unwrap();
        s.set_name("p", Some("Right side")).unwrap();
        s.set_name("q", Some("Q")).unwrap();
        s.set_name("q", None).unwrap();
        s.set_name("never", None).unwrap();
        assert_eq!(
            s.names().unwrap(),
            BTreeMap::from([("p".into(), "Right side".into())])
        );
        s.set_area("p", Some("area-1")).unwrap();
        s.set_area("p", Some("area-2")).unwrap();
        assert_eq!(
            s.areas().unwrap(),
            BTreeMap::from([("p".into(), "area-2".into())])
        );
        s.set_area("p", None).unwrap();
        assert!(s.areas().unwrap().is_empty());
    }

    #[test]
    fn notes_and_voice_clips_set_replace_and_clear() {
        let s = Store::in_memory().unwrap();
        assert!(s.notes().unwrap().is_empty());
        s.set_note("p", Some("big roof, left of the gully"))
            .unwrap();
        s.set_note("p", Some("big roof, right of the gully"))
            .unwrap();
        s.set_note("q", Some("Q")).unwrap();
        s.set_note("q", None).unwrap();
        s.set_note("never", None).unwrap();
        let v = s
            .set_voice("p", Some(("audio/webm", 4200, b"first")))
            .unwrap()
            .unwrap();
        assert_eq!(
            (v.mime.as_str(), v.duration_ms, v.bytes),
            ("audio/webm", 4200, 5)
        );
        s.set_voice("p", Some(("audio/mp4", 900, b"second clip")))
            .unwrap();
        s.set_voice("r", Some(("audio/ogg", 100, b"r"))).unwrap();
        let notes = s.notes().unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(
            notes["p"].text.as_deref(),
            Some("big roof, right of the gully")
        );
        let pv = notes["p"].voice.as_ref().unwrap();
        assert_eq!(
            (pv.mime.as_str(), pv.duration_ms, pv.bytes),
            ("audio/mp4", 900, 11)
        );
        assert_eq!(notes["r"].text, None, "a voice clip alone is a note");
        assert_eq!(
            s.voice("p").unwrap(),
            Some(("audio/mp4".to_string(), b"second clip".to_vec()))
        );
        assert_eq!(s.set_voice("p", None).unwrap(), None);
        assert_eq!(s.voice("p").unwrap(), None);
        assert_eq!(s.notes().unwrap()["p"].voice, None);
        assert!(!s.notes().unwrap()["p"].is_empty());
    }
}
