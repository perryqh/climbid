//! Where lines came from: how each line was made and by whom.

use super::Store;
use crate::db::{Person, UserId};
use anyhow::{Result, bail};
use rusqlite::params;
use serde::Serialize;

/// How a line was made, recorded beside its origin so it can be measured later
/// which help saves time and which gets lines wrong:
/// - `hand`: tapped point by point on the desk or the suggest page.
/// - `snapped`: drawn by hand with at least one point snapped onto another line.
/// - `traced`: drawn by hand with at least one segment bent along a crack or edge
///   by the desk's Follow rock.
/// - `named_by_order`: drawn by hand, its climb picked by left-to-right order.
/// - `manual_aligned`: carried from another photo through points a person matched.
/// - `carried`: carried from another photo by the matcher.
/// - `guess`: Identify's guess, left as it was.
pub const LINE_METHODS: &[&str] = &[
    "hand",
    "snapped",
    "traced",
    "named_by_order",
    "manual_aligned",
    "carried",
    "guess",
];

/// The methods a page may claim for a line it sends. `carried` and `guess` are
/// only ever set by the server, from what it did itself.
pub const CLIENT_LINE_METHODS: &[&str] = &[
    "hand",
    "snapped",
    "traced",
    "named_by_order",
    "manual_aligned",
];

/// Where one photo's line for one climb came from, as last recorded.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Origin {
    pub photo_id: String,
    pub climb_uuid: String,
    /// `drawn` (on the desk), `suggested` (drawn or changed after Identify),
    /// `identify` (Identify's guess, left as it was), `guess` (carried from
    /// `from_photo` when this photo was added, not checked yet), `confirmed`
    /// (a guess someone marked right as it was), `redrawn` (carried from
    /// `from_photo`), `own` (couldn't be carried from `from_photo`, so it kept
    /// its own line), `kept` (couldn't be carried, kept as the photo's only
    /// line, flagged), `set_aside` (couldn't be carried, taken off the photo).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_photo: Option<String>,
    /// Goes out as their address; left out when nobody, or a deleted account.
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub by: Option<Person>,
    #[serde(
        serialize_with = "crate::db::serialize_email",
        skip_serializing_if = "crate::db::unnamed"
    )]
    pub approved_by: Option<Person>,
    pub at: String,
    /// Order of recording: higher is later. Set by [`Store::set_origins`].
    #[serde(default)]
    pub seq: i64,
    /// How the line now on the photo was made, one of [`LINE_METHODS`]. None
    /// when not known: recorded before methods were, or a row that didn't move
    /// the line (`own`, `kept`, `set_aside`), which keeps the method recorded
    /// before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

impl Origin {
    /// Whether the line's shape is a person's own drawing: not carried from
    /// another photo (by the matcher or by matched points), not a guess
    /// (Identify's, or a pre-filled one), and not a guess a person confirmed
    /// as it was. Gold test lines must be (docs/gold-set.md). A line with no
    /// recorded origin was drawn on the desk before origins were kept: a
    /// person's too.
    pub fn by_a_person(&self) -> bool {
        // `guess` (a pre-filled or hand-carried guess) and `confirmed` (one a
        // person accepted as it was) have a shape the system made.
        let carried_or_guessed = matches!(
            self.kind.as_str(),
            "redrawn" | "identify" | "guess" | "confirmed"
        ) || matches!(
            self.method.as_deref(),
            Some("carried" | "guess" | "manual_aligned")
        );
        !carried_or_guessed
    }
}

impl Store {
    // ---- Where lines came from ----

    /// Records where these lines came from, replacing what was recorded for the
    /// same photo and climb. Later calls get higher `seq`s.
    pub fn set_origins(&self, rows: &[Origin]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self.writable()?;
        let tx = conn.transaction()?;
        for o in rows {
            if let Some(m) = &o.method
                && !LINE_METHODS.contains(&m.as_str())
            {
                bail!("{m:?} is not a line method; one of {LINE_METHODS:?}");
            }
            tx.execute(
                "INSERT INTO line_origins
                   (photo_id, climb_uuid, kind, from_photo, by_user, approved_by, at, seq, method)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                         (SELECT COALESCE(MAX(seq), 0) + 1 FROM line_origins), ?8)
                 ON CONFLICT(photo_id, climb_uuid) DO UPDATE SET
                   kind = excluded.kind, from_photo = excluded.from_photo,
                   by_user = excluded.by_user, approved_by = excluded.approved_by,
                   at = excluded.at, seq = excluded.seq,
                   method = COALESCE(excluded.method, line_origins.method)",
                params![
                    o.photo_id,
                    o.climb_uuid,
                    o.kind,
                    o.from_photo,
                    crate::db::id_of(&o.by),
                    crate::db::id_of(&o.approved_by),
                    o.at,
                    o.method
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// How many records name `user`, for "Delete my data" to say what stops
    /// naming them once their users row is retired: (lines drawn or suggested,
    /// line checks, photos uploaded). Nothing here is changed.
    pub fn named(&self, user: UserId) -> Result<(usize, usize, usize)> {
        let conn = self.conn();
        let count = |table: &str| -> Result<usize> {
            let n: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE by_user = ?1"),
                [user],
                |r| r.get(0),
            )?;
            Ok(n as usize)
        };
        Ok((
            count("line_origins")?,
            count("line_checks")?,
            count("photo_uploaders")?,
        ))
    }
}

impl Store {
    /// What's recorded for photo `id`'s lines.
    pub fn origins_of_photo(&self, id: &str) -> Result<Vec<Origin>> {
        self.origins("WHERE o.photo_id = ?1", id)
    }

    /// What's recorded for every photo's line for `climb`, newest first.
    pub fn origins_of_climb(&self, climb: &str) -> Result<Vec<Origin>> {
        self.origins("WHERE o.climb_uuid = ?1", climb)
    }

    pub(super) fn origins(&self, filter: &str, key: &str) -> Result<Vec<Origin>> {
        let conn = self.conn();
        let mut q = conn.prepare(&format!(
            "SELECT o.photo_id, o.climb_uuid, o.kind, o.from_photo, o.at, o.seq, o.method,
                    o.by_user, b.email, o.approved_by, a.email
             FROM line_origins o
             LEFT JOIN users b ON b.id = o.by_user
             LEFT JOIN users a ON a.id = o.approved_by
             {filter} ORDER BY o.seq DESC"
        ))?;
        let rows = q
            .query_map([key], |r| {
                Ok(Origin {
                    photo_id: r.get(0)?,
                    climb_uuid: r.get(1)?,
                    kind: r.get(2)?,
                    from_photo: r.get(3)?,
                    at: r.get(4)?,
                    seq: r.get(5)?,
                    method: r.get(6)?,
                    by: Person::from_row(r, 7)?,
                    approved_by: Person::from_row(r, 9)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_fixtures::{nobody, users, who};

    #[test]
    fn a_retired_author_reads_as_nobody_and_an_unknown_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        users(&s, &["gone@x", "stays@x", "crag@x"]);
        let o = |climb: &str, by: &str| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: "suggested".into(),
            from_photo: None,
            by: Some(who(&s, by)),
            approved_by: Some(who(&s, "crag@x")),
            at: "2026-12-04T20:00:00Z".into(),
            seq: 0,
            method: None,
        };
        s.set_origins(&[o("c1", "gone@x"), o("c2", "gone@x"), o("c3", "stays@x")])
            .unwrap();
        // "Delete my data" retires the row: it keeps its id and loses the address.
        s.raw()
            .execute(
                "UPDATE users SET email = NULL, role = 'retired' WHERE email = 'gone@x'",
                [],
            )
            .unwrap();
        let rows = s.origins_of_photo("p").unwrap();
        assert_eq!(rows.len(), 3, "every line's record stays");
        for r in &rows {
            assert_eq!(crate::db::email_of(&r.approved_by), Some("crag@x"));
            let want = (r.climb_uuid == "c3").then_some("stays@x");
            assert_eq!(crate::db::email_of(&r.by), want, "{}", r.climb_uuid);
        }
        // Someone the users table doesn't know: refused, and the batch is not written.
        let unknown = Origin {
            by: Some(nobody()),
            ..o("c5", "stays@x")
        };
        assert!(s.set_origins(&[o("c4", "stays@x"), unknown]).is_err());
        assert_eq!(s.origins_of_photo("p").unwrap().len(), 3);
        // Read and saved again, a retired author's line still points at their
        // row: the link isn't lost because the address is.
        let gone_row = who(&s, "stays@x").id.0 - 1;
        let mut c1 = rows.iter().find(|r| r.climb_uuid == "c1").unwrap().clone();
        assert_eq!(
            c1.by.as_ref().map(|p| (p.id.0, p.email.clone())),
            Some((gone_row, None))
        );
        c1.kind = "redrawn".into();
        s.set_origins(&[c1]).unwrap();
        let by: i64 = s
            .raw()
            .query_row(
                "SELECT by_user FROM line_origins WHERE climb_uuid = 'c1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(by, gone_row);
    }

    #[test]
    fn line_origins_replace_per_photo_and_climb_and_come_back_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let s = Store::open(&path).unwrap();
        users(&s, &["a@x"]);
        let o = |photo: &str, climb: &str, kind: &str, from: Option<&str>| Origin {
            photo_id: photo.into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: from.map(String::from),
            by: Some(who(&s, "a@x")),
            approved_by: None,
            at: "2026-12-04T20:00:00Z".into(),
            seq: 0,
            method: None,
        };
        s.set_origins(&[o("p", "c1", "drawn", None), o("p", "c2", "drawn", None)])
            .unwrap();
        s.set_origins(&[o("q", "c1", "drawn", None)]).unwrap();
        s.set_origins(&[o("p", "c1", "redrawn", Some("q"))])
            .unwrap();
        let c1 = s.origins_of_climb("c1").unwrap();
        assert_eq!(c1.len(), 2);
        assert_eq!(
            (c1[0].photo_id.as_str(), c1[0].kind.as_str()),
            ("p", "redrawn")
        );
        assert_eq!(c1[0].from_photo.as_deref(), Some("q"));
        assert!(c1[0].seq > c1[1].seq);
        assert_eq!(s.origins_of_photo("p").unwrap().len(), 2);
        drop(s);
        // Reopening keeps rows.
        let s = Store::open(&path).unwrap();
        assert_eq!(s.origins_of_climb("c1").unwrap().len(), 2);
    }

    #[test]
    fn line_methods_are_kept_and_a_row_without_one_keeps_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        let o = |climb: &str, kind: &str, method: Option<&str>| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: method.map(String::from),
        };
        s.set_origins(&[
            o("c1", "drawn", Some("snapped")),
            o("c2", "identify", Some("guess")),
            o("c3", "drawn", None),
        ])
        .unwrap();
        let method = |climb: &str| {
            s.origins_of_photo("p")
                .unwrap()
                .into_iter()
                .find(|r| r.climb_uuid == climb)
                .unwrap()
                .method
        };
        assert_eq!(method("c1").as_deref(), Some("snapped"));
        assert_eq!(method("c2").as_deref(), Some("guess"));
        assert_eq!(method("c3"), None);
        // Carried: the line moved, so its method changes.
        s.set_origins(&[o("c1", "redrawn", Some("carried"))])
            .unwrap();
        assert_eq!(method("c1").as_deref(), Some("carried"));
        // Couldn't be carried: the line stays as it was, and so does its method.
        s.set_origins(&[o("c1", "own", None)]).unwrap();
        assert_eq!(method("c1").as_deref(), Some("carried"));
        let rows = s.origins_of_photo("p").unwrap();
        let c1 = rows.iter().find(|r| r.climb_uuid == "c1").unwrap();
        assert_eq!(c1.kind, "own");
        // Every method in the list is taken.
        for (i, m) in LINE_METHODS.iter().enumerate() {
            s.set_origins(&[o(&format!("m{i}"), "drawn", Some(m))])
                .unwrap();
            assert_eq!(method(&format!("m{i}")).as_deref(), Some(*m));
        }
        assert!(CLIENT_LINE_METHODS.iter().all(|m| LINE_METHODS.contains(m)));
        assert!(
            !CLIENT_LINE_METHODS.contains(&"carried") && !CLIENT_LINE_METHODS.contains(&"guess")
        );
    }

    #[test]
    fn an_unknown_line_method_is_refused_and_nothing_in_the_batch_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("a.db")).unwrap();
        let o = |climb: &str, method: &str| Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: "drawn".into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: Some(method.into()),
        };
        let err = s
            .set_origins(&[o("c1", "hand"), o("c2", "magic")])
            .unwrap_err();
        assert!(err.to_string().contains("magic"), "{err}");
        let left = s.origins_of_photo("p").unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_line_is_a_persons_unless_carried_or_guessed() {
        let o = |kind: &str, method: Option<&str>| Origin {
            photo_id: "p".into(),
            climb_uuid: "c".into(),
            kind: kind.into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: method.map(String::from),
        };
        for (kind, method, theirs) in [
            ("drawn", None, true),
            ("drawn", Some("hand"), true),
            ("drawn", Some("snapped"), true),
            ("drawn", Some("named_by_order"), true),
            ("suggested", Some("hand"), true),
            ("suggested", None, true),
            ("drawn", Some("manual_aligned"), false),
            ("redrawn", None, false),
            ("redrawn", Some("carried"), false),
            ("identify", Some("guess"), false),
            ("identify", None, false),
            ("guess", None, false),
            ("guess", Some("guess"), false),
            ("confirmed", None, false),
            ("confirmed", Some("manual_aligned"), false),
            // A line that couldn't be carried kept its own shape; its method says how that was made.
            ("own", Some("hand"), true),
            ("own", Some("carried"), false),
        ] {
            assert_eq!(o(kind, method).by_a_person(), theirs, "{kind} {method:?}");
        }
    }
}
