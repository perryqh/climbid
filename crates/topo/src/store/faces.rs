//! Faces: a key photo and the other angles of the same rock.

use super::{Store, has_table};
use crate::db::{Person, UserId};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

/// The longest face name, in characters.
pub const MAX_FACE_NAME: usize = 80;

/// One face: its key photo and its angles, oldest first.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Face {
    pub id: String,
    pub key_photo: String,
    pub name: String,
    pub angles: Vec<String>,
    pub created_at: String,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub created_by: Option<Person>,
}

/// Why a face change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceError {
    /// No face with that id.
    NoFace,
    /// The photo is already the key of another face (its id).
    KeyOfAnother(String),
    /// A face's key can't also be one of its angles.
    KeyIsAngle,
    /// The name is too long.
    Name,
}

impl std::fmt::Display for FaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoFace => write!(f, "no such face"),
            Self::KeyOfAnother(id) => write!(f, "that photo is already the key photo of face {id}"),
            Self::KeyIsAngle => write!(f, "a face's key photo can't also be one of its angles"),
            Self::Name => write!(f, "a face name is at most {MAX_FACE_NAME} characters"),
        }
    }
}

impl Store {
    // ---- Faces ----

    /// Every face, by key photo order of creation.
    pub fn faces(&self) -> Result<Vec<Face>> {
        let conn = self.conn();
        if !has_table(&conn, "face_angles")? {
            return Ok(vec![]);
        }
        let mut q = conn.prepare(
            "SELECT f.id, f.key_photo, f.name, f.created_at, f.created_by, u.email FROM faces f
             LEFT JOIN users u ON u.id = f.created_by ORDER BY f.created_at, f.rowid",
        )?;
        let mut faces = q
            .query_map([], |r| {
                Ok(Face {
                    id: r.get(0)?,
                    key_photo: r.get(1)?,
                    name: r.get(2)?,
                    created_at: r.get(3)?,
                    created_by: Person::from_row(r, 4)?,
                    angles: vec![],
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut q =
            conn.prepare("SELECT face_id, photo_id FROM face_angles ORDER BY added_at, rowid")?;
        let angles = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (face, photo) in angles {
            if let Some(f) = faces.iter_mut().find(|f| f.id == face) {
                f.angles.push(photo);
            }
        }
        Ok(faces)
    }

    /// The face with this id.
    pub fn face(&self, id: &str) -> Result<Option<Face>> {
        Ok(self.faces()?.into_iter().find(|f| f.id == id))
    }

    /// Makes a face with `key` as its key photo. The id is the caller's (the
    /// desk makes one), so a retry is safe: the same id and key again returns
    /// the face as it is.
    pub fn create_face(
        &self,
        id: &str,
        key: &str,
        name: &str,
        by: Option<UserId>,
    ) -> Result<std::result::Result<Face, FaceError>> {
        let name = name.trim();
        if name.chars().count() > MAX_FACE_NAME {
            return Ok(Err(FaceError::Name));
        }
        {
            let conn = self.writable()?;
            let other: Option<String> = conn
                .query_row("SELECT id FROM faces WHERE key_photo = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()?;
            match other {
                Some(o) if o == id => {}
                Some(o) => return Ok(Err(FaceError::KeyOfAnother(o))),
                None => {
                    conn.execute(
                        "INSERT INTO faces (id, key_photo, name, created_by, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![id, key, name, by, crate::folder::now_rfc3339()],
                    )?;
                }
            }
        }
        Ok(self.face(id)?.ok_or(FaceError::NoFace))
    }

    /// Renames a face (an empty name clears it).
    pub fn rename_face(&self, id: &str, name: &str) -> Result<std::result::Result<(), FaceError>> {
        let name = name.trim();
        if name.chars().count() > MAX_FACE_NAME {
            return Ok(Err(FaceError::Name));
        }
        let n = self.writable()?.execute(
            "UPDATE faces SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(if n == 0 {
            Err(FaceError::NoFace)
        } else {
            Ok(())
        })
    }

    /// Makes `photo` the face's key photo. The old key becomes an angle, and
    /// `photo` stops being one.
    pub fn set_face_key(
        &self,
        id: &str,
        photo: &str,
    ) -> Result<std::result::Result<(), FaceError>> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        let old: Option<String> = tx
            .query_row("SELECT key_photo FROM faces WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(old) = old else {
            return Ok(Err(FaceError::NoFace));
        };
        if old == photo {
            return Ok(Ok(()));
        }
        let other: Option<String> = tx
            .query_row(
                "SELECT id FROM faces WHERE key_photo = ?1 AND id <> ?2",
                params![photo, id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(o) = other {
            return Ok(Err(FaceError::KeyOfAnother(o)));
        }
        let now = crate::folder::now_rfc3339();
        tx.execute(
            "DELETE FROM face_angles WHERE face_id = ?1 AND photo_id = ?2",
            params![id, photo],
        )?;
        tx.execute(
            "UPDATE faces SET key_photo = ?2 WHERE id = ?1",
            params![id, photo],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO face_angles (face_id, photo_id, added_at) VALUES (?1, ?2, ?3)",
            params![id, old, now],
        )?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Adds `photo` to the face as an angle. Adding it again changes nothing.
    pub fn add_face_angle(
        &self,
        id: &str,
        photo: &str,
    ) -> Result<std::result::Result<(), FaceError>> {
        let conn = self.writable()?;
        let key: Option<String> = conn
            .query_row("SELECT key_photo FROM faces WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        match key {
            None => Ok(Err(FaceError::NoFace)),
            Some(k) if k == photo => Ok(Err(FaceError::KeyIsAngle)),
            Some(_) => {
                conn.execute(
                    "INSERT OR IGNORE INTO face_angles (face_id, photo_id, added_at)
                     VALUES (?1, ?2, ?3)",
                    params![id, photo, crate::folder::now_rfc3339()],
                )?;
                Ok(Ok(()))
            }
        }
    }

    /// Takes `photo` out of the face's angles. Whether it was one. Its lines stay.
    pub fn remove_face_angle(&self, id: &str, photo: &str) -> Result<bool> {
        Ok(self.writable()?.execute(
            "DELETE FROM face_angles WHERE face_id = ?1 AND photo_id = ?2",
            params![id, photo],
        )? > 0)
    }

    /// Deletes a face (not its photos or their lines). Whether there was one.
    pub fn delete_face(&self, id: &str) -> Result<bool> {
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM face_angles WHERE face_id = ?1", [id])?;
        let n = tx.execute("DELETE FROM faces WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn faces_keep_one_key_and_many_angles() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.faces().unwrap(), vec![]);
        let f = s
            .create_face("f1", "key", " Gill's Nose ", None)
            .unwrap()
            .unwrap();
        assert_eq!(
            (f.key_photo.as_str(), f.name.as_str()),
            ("key", "Gill's Nose")
        );
        assert_eq!(f.angles, Vec::<String>::new());
        // A retry with the same id is the same face; another face can't share the key.
        assert_eq!(
            s.create_face("f1", "key", "x", None).unwrap().unwrap().name,
            "Gill's Nose"
        );
        assert_eq!(
            s.create_face("f2", "key", "", None).unwrap(),
            Err(FaceError::KeyOfAnother("f1".into()))
        );
        assert_eq!(
            s.create_face("f2", "k2", &"x".repeat(MAX_FACE_NAME + 1), None)
                .unwrap(),
            Err(FaceError::Name)
        );
        s.create_face("f2", "k2", "", None).unwrap().unwrap();

        // Angles: once each, never the face's own key; one photo can be an angle of two faces.
        s.add_face_angle("f1", "left").unwrap().unwrap();
        s.add_face_angle("f1", "left").unwrap().unwrap();
        s.add_face_angle("f1", "right").unwrap().unwrap();
        s.add_face_angle("f2", "right").unwrap().unwrap();
        assert_eq!(
            s.add_face_angle("f1", "key").unwrap(),
            Err(FaceError::KeyIsAngle)
        );
        assert_eq!(
            s.add_face_angle("nope", "x").unwrap(),
            Err(FaceError::NoFace)
        );
        assert_eq!(s.face("f1").unwrap().unwrap().angles, vec!["left", "right"]);
        assert_eq!(s.face("f2").unwrap().unwrap().angles, vec!["right"]);

        // A new key: the old key becomes an angle, the new one stops being one.
        s.set_face_key("f1", "left").unwrap().unwrap();
        let f = s.face("f1").unwrap().unwrap();
        assert_eq!(f.key_photo, "left");
        assert_eq!(f.angles, vec!["right", "key"]);
        assert_eq!(
            s.set_face_key("f1", "k2").unwrap(),
            Err(FaceError::KeyOfAnother("f2".into()))
        );
        assert_eq!(s.set_face_key("nope", "x").unwrap(), Err(FaceError::NoFace));
        s.set_face_key("f1", "left").unwrap().unwrap(); // already the key: no change
        assert_eq!(s.face("f1").unwrap().unwrap().angles, vec!["right", "key"]);

        s.rename_face("f2", "Boy Scout face").unwrap().unwrap();
        assert_eq!(s.face("f2").unwrap().unwrap().name, "Boy Scout face");
        assert_eq!(s.rename_face("nope", "x").unwrap(), Err(FaceError::NoFace));
        assert_eq!(
            s.rename_face("f2", &"x".repeat(MAX_FACE_NAME + 1)).unwrap(),
            Err(FaceError::Name)
        );

        assert!(s.remove_face_angle("f1", "right").unwrap());
        assert!(!s.remove_face_angle("f1", "right").unwrap());
        assert!(s.delete_face("f1").unwrap());
        assert!(!s.delete_face("f1").unwrap());
        let left: Vec<String> = s.faces().unwrap().into_iter().map(|f| f.id).collect();
        assert_eq!(left, vec!["f2"]);
        // Its key is free again.
        s.create_face("f3", "left", "", None).unwrap().unwrap();
    }

    #[test]
    fn faces_tables_are_added_to_a_version_2_file_that_lacks_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("climbid.db");
        drop(Store::open(&path).unwrap());
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("DROP TABLE face_angles; DROP TABLE faces;")
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        s.create_face("f", "k", "", None).unwrap().unwrap();
        assert_eq!(s.faces().unwrap().len(), 1);
    }
}
