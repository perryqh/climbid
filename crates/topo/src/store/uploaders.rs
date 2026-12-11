//! Who uploaded each photo.

use super::Store;
use crate::db::UserId;
use anyhow::Result;
use rusqlite::params;
use std::collections::BTreeMap;

impl Store {
    // ---- Who uploaded each photo ----

    /// Records that `user` uploaded photo `id`. The first record stands: a
    /// retried upload, or the same photo sent again by someone else, changes
    /// nothing. Whether this call recorded it.
    pub fn set_uploader(&self, id: &str, user: UserId) -> Result<bool> {
        let conn = self.writable()?;
        Ok(conn.execute(
            "INSERT INTO photo_uploaders (photo_id, by_user, uploaded_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(photo_id) DO NOTHING",
            params![id, user, crate::folder::now_rfc3339()],
        )? > 0)
    }

    /// Who uploaded each photo, by photo id. Photos with no record, or whose
    /// uploader deleted their data, aren't listed.
    pub fn uploaders(&self) -> Result<BTreeMap<String, String>> {
        self.map(
            "SELECT p.photo_id, u.email FROM photo_uploaders p
             JOIN users u ON u.id = p.by_user WHERE u.email IS NOT NULL",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_fixtures::{nobody, retire, users, who};

    #[test]
    fn the_first_uploader_stands_and_a_retired_one_reads_as_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("a.db")).unwrap();
        users(&st, &["a@example.com", "b@example.com"]);
        assert!(st.uploaders().unwrap().is_empty());
        assert!(st.set_uploader("p1", who(&st, "a@example.com").id).unwrap());
        assert!(st.set_uploader("p2", who(&st, "b@example.com").id).unwrap());
        assert!(st.set_uploader("p3", who(&st, "a@example.com").id).unwrap());
        // A retry, or someone else sending the same photo, changes nothing.
        assert!(!st.set_uploader("p1", who(&st, "a@example.com").id).unwrap());
        assert!(!st.set_uploader("p1", who(&st, "b@example.com").id).unwrap());
        // Someone the users table doesn't know can't be an uploader.
        assert!(st.set_uploader("p4", nobody().id).is_err());
        let up = st.uploaders().unwrap();
        assert_eq!(up.len(), 3);
        assert_eq!(up["p1"], "a@example.com");
        assert_eq!(up["p2"], "b@example.com");

        let a = who(&st, "a@example.com").id;
        assert_eq!(st.named(a).unwrap(), (0, 0, 2));
        assert_eq!(st.named(nobody().id).unwrap(), (0, 0, 0));
        retire(&st, "a@example.com");
        assert_eq!(st.named(a).unwrap(), (0, 0, 2), "still their row's");
        let fresh = who(&st, "a@example.com").id;
        assert_ne!(fresh, a);
        assert_eq!(st.named(fresh).unwrap(), (0, 0, 0));
        let up = st.uploaders().unwrap();
        assert_eq!(up.len(), 1);
        assert_eq!(up["p2"], "b@example.com");
    }
}
