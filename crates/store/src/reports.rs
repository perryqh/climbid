//! Problem reports from climbers, in SQLite, and their photos on disk.

use anyhow::{Context, Result};
use climbid_engine_topo::db::UserId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;

/// What the climber says is wrong.
pub const WHAT: &[&str] = &["wrong_wall", "wrong_lines", "missing_climbs", "other"];

/// Reports ClimbID files itself, never taken from a climber: a newer approved
/// line couldn't be carried onto this reference photo, so its old line was set
/// aside (or, being the photo's only line, kept).
pub const LINE_SET_ASIDE: &str = "line_set_aside";
pub const LINE_KEPT: &str = "line_kept";
/// Who files them.
pub const CLIMBID: &str = "ClimbID";
const MAX_NOTE_CHARS: usize = 1000;
const MAX_CLIMBS: usize = 60;

/// Reports in SQLite, and shared photos as `<photos>/<id>.jpg`.
pub struct Reports {
    db: Mutex<Connection>,
    /// None: photos are never kept, whatever the climber ticks.
    photos: Option<PathBuf>,
}

/// One report as the climber sent it.
#[derive(Debug, Default, Clone)]
pub struct NewReport {
    /// Who filed it. None: ClimbID itself did, with no person behind it.
    pub reporter: Option<UserId>,
    pub request_id: String,
    pub what: String,
    pub note: String,
    pub status: String,
    pub area_uuid: Option<String>,
    pub climbs: Vec<String>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub accuracy_m: Option<f64>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Report {
    pub id: String,
    pub created_unix: i64,
    pub reporter: String,
    pub request_id: String,
    pub what: String,
    pub note: String,
    pub status: String,
    pub area_uuid: Option<String>,
    /// Filled from the pack when the server has one.
    pub area_name: Option<String>,
    pub climbs: Vec<ReportClimb>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub accuracy_m: Option<f64>,
    pub has_photo: bool,
    pub resolved_unix: Option<i64>,
    pub resolved_by: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ReportClimb {
    pub climb_uuid: String,
    pub name: Option<String>,
}

fn new_id() -> Result<String> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Ids, uuids and codes: short, and nothing that could be a path or markup.
fn token_ok(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}

impl NewReport {
    pub fn check(&self) -> Result<(), String> {
        if !token_ok(&self.request_id, 64) {
            return Err("request_id is missing or malformed".into());
        }
        if !WHAT.contains(&self.what.as_str()) {
            return Err(format!("what must be one of {}", WHAT.join(", ")));
        }
        if !matches!(self.status.as_str(), "match" | "no_match" | "no_coverage") {
            return Err("status must be match, no_match or no_coverage".into());
        }
        if self.note.chars().count() > MAX_NOTE_CHARS {
            return Err(format!(
                "the note is longer than {MAX_NOTE_CHARS} characters"
            ));
        }
        if self.area_uuid.as_deref().is_some_and(|a| !token_ok(a, 80)) {
            return Err("area_uuid is malformed".into());
        }
        if self.climbs.len() > MAX_CLIMBS || self.climbs.iter().any(|c| !token_ok(c, 80)) {
            return Err("climbs is malformed".into());
        }
        if self.lat.is_some() != self.lng.is_some() {
            return Err("send lat and lng together".into());
        }
        Ok(())
    }
}

impl Reports {
    /// Opens (or creates) the reports database. `photos`: where shared photos go.
    pub fn open(db: &std::path::Path, photos: Option<PathBuf>) -> Result<Self> {
        // In the one database file, so people are `users(id)`.
        let conn = climbid_engine_topo::db::open(db)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS reports (
               id            TEXT PRIMARY KEY,
               created_unix  INTEGER NOT NULL,
               -- NULL: ClimbID filed it itself.
               reporter      INTEGER REFERENCES users(id),
               request_id    TEXT NOT NULL,
               what          TEXT NOT NULL,
               note          TEXT NOT NULL,
               status        TEXT NOT NULL,
               area_uuid     TEXT,
               climbs        TEXT NOT NULL,
               lat           REAL,
               lng           REAL,
               accuracy_m    REAL,
               has_photo     INTEGER NOT NULL,
               resolved_unix INTEGER,
               resolved_by   INTEGER REFERENCES users(id)
             );
             CREATE INDEX IF NOT EXISTS reports_reporter ON reports(reporter);",
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            photos,
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn keeps_photos(&self) -> bool {
        self.photos.is_some()
    }

    /// Where shared photos go, when they're kept.
    pub fn photo_dir(&self) -> Option<&std::path::Path> {
        self.photos.as_deref()
    }

    /// Saves a checked report and, when given and this store keeps photos, its
    /// photo. Returns the new id and whether the photo was kept.
    pub fn add(&self, r: &NewReport, photo: Option<&[u8]>) -> Result<(String, bool)> {
        let id = new_id()?;
        let mut kept = false;
        if let (Some(dir), Some(bytes)) = (&self.photos, photo) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            let tmp = dir.join(format!("{id}.jpg.tmp"));
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, dir.join(format!("{id}.jpg")))?;
            kept = true;
        }
        let conn = self.conn();
        conn.execute(
            "INSERT INTO reports (id, created_unix, reporter, request_id, what, note, status,
                                  area_uuid, climbs, lat, lng, accuracy_m, has_photo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                id,
                crate::clock::now_unix(),
                r.reporter,
                r.request_id,
                r.what,
                r.note,
                r.status,
                r.area_uuid,
                serde_json::to_string(&r.climbs)?,
                r.lat,
                r.lng,
                r.accuracy_m,
                kept,
            ],
        )?;
        Ok((id, kept))
    }

    /// Climbers' reports per wall per week since `since_unix`, for the health
    /// page: (area uuid, start of the week in unix seconds, count). Weeks are
    /// 7-day blocks counted from `since_unix`. Reports ClimbID filed itself and
    /// reports with no wall are left out.
    pub fn weekly_by_area(&self, since_unix: i64) -> Result<Vec<(String, i64, u32)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT area_uuid, ?1 + ((created_unix - ?1) / 604800) * 604800 AS week, COUNT(*)
             FROM reports
             WHERE created_unix >= ?1 AND area_uuid IS NOT NULL AND reporter IS NOT NULL
             GROUP BY area_uuid, week ORDER BY area_uuid, week",
        )?;
        let rows = stmt
            .query_map(params![since_unix], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Moves a report's time, for tests of time windows.
    #[cfg(test)]
    pub(crate) fn set_created(&self, id: &str, unix: i64) {
        self.conn()
            .execute(
                "UPDATE reports SET created_unix = ?2 WHERE id = ?1",
                params![id, unix],
            )
            .unwrap();
    }

    /// Newest first; resolved ones too when `all`.
    pub fn list(&self, all: bool) -> Result<Vec<Report>> {
        self.select(
            "WHERE ?1 OR r.resolved_unix IS NULL",
            rusqlite::params![all],
        )
    }

    /// One report, resolved or not.
    pub fn get(&self, id: &str) -> Result<Option<Report>> {
        Ok(self
            .select("WHERE r.id = ?1", rusqlite::params![id])?
            .into_iter()
            .next())
    }

    fn select(&self, filter: &str, args: impl rusqlite::Params) -> Result<Vec<Report>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT r.id, r.created_unix,
                    CASE WHEN r.reporter IS NULL THEN '{CLIMBID}'
                         ELSE COALESCE(u.email, '{deleted}') END,
                    r.request_id, r.what, r.note, r.status, r.area_uuid,
                    r.climbs, r.lat, r.lng, r.accuracy_m, r.has_photo, r.resolved_unix,
                    CASE WHEN r.resolved_by IS NULL THEN NULL
                         ELSE COALESCE(b.email, '{deleted}') END
             FROM reports r
             LEFT JOIN users u ON u.id = r.reporter
             LEFT JOIN users b ON b.id = r.resolved_by
             {filter}
             ORDER BY r.created_unix DESC, r.rowid DESC LIMIT 500",
            deleted = crate::accounts::DELETED_ACCOUNT
        ))?;
        let rows = stmt.query_map(args, |r| {
            let climbs: String = r.get(8)?;
            let climbs: Vec<String> = serde_json::from_str(&climbs).unwrap_or_default();
            Ok(Report {
                id: r.get(0)?,
                created_unix: r.get(1)?,
                reporter: r.get(2)?,
                request_id: r.get(3)?,
                what: r.get(4)?,
                note: r.get(5)?,
                status: r.get(6)?,
                area_uuid: r.get(7)?,
                area_name: None,
                climbs: climbs
                    .into_iter()
                    .map(|climb_uuid| ReportClimb {
                        climb_uuid,
                        name: None,
                    })
                    .collect(),
                lat: r.get(9)?,
                lng: r.get(10)?,
                accuracy_m: r.get(11)?,
                has_photo: r.get(12)?,
                resolved_unix: r.get(13)?,
                resolved_by: r.get(14)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Marks a report resolved (or open again). False when there's no such report.
    pub fn resolve(&self, id: &str, by: UserId, resolved: bool) -> Result<bool> {
        let n = if resolved {
            self.conn().execute(
                "UPDATE reports SET resolved_unix = ?2, resolved_by = ?3 WHERE id = ?1",
                params![id, crate::clock::now_unix(), by],
            )?
        } else {
            self.conn().execute(
                "UPDATE reports SET resolved_unix = NULL, resolved_by = NULL WHERE id = ?1",
                params![id],
            )?
        };
        Ok(n == 1)
    }

    /// Deletes report photos past `r`: resolved more than `report_photo_days`
    /// before `now`, or filed more than `keep_days` before it, resolved or not.
    /// The reports stay, without their photos. Returns how many went.
    pub fn expire_photos(&self, r: &crate::storage::Retention, now: i64) -> Result<usize> {
        let day = 24 * 3600_i64;
        let days = |d: u64| i64::try_from(d).unwrap_or(i64::MAX).saturating_mul(day);
        let ids: Vec<String> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT id FROM reports WHERE has_photo = 1 AND \
                 ((resolved_unix IS NOT NULL AND resolved_unix < ?1) OR created_unix < ?2)",
            )?;
            stmt.query_map(
                params![
                    now.saturating_sub(days(r.report_photo_days)),
                    now.saturating_sub(days(r.keep_days))
                ],
                |row| row.get(0),
            )?
            .collect::<Result<_, _>>()?
        };
        for id in &ids {
            self.drop_photo(id)?;
        }
        Ok(ids.len())
    }

    /// "Delete my data" for `email`: deletes the photos it shared with reports,
    /// and takes its notes and location off them. What the answer was and what
    /// was wrong stay, for the crag admins; they stop naming the person when the
    /// account's users row is retired. Returns (reports, photos).
    pub fn forget(&self, user: UserId) -> Result<(usize, usize)> {
        let with_photo: Vec<String> = self
            .conn()
            .prepare("SELECT id FROM reports WHERE reporter = ?1 AND has_photo = 1")?
            .query_map([user], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in &with_photo {
            self.drop_photo(id)?;
        }
        let n = self.conn().execute(
            "UPDATE reports SET note = '', lat = NULL, lng = NULL, accuracy_m = NULL \
             WHERE reporter = ?1",
            params![user],
        )?;
        Ok((n, with_photo.len()))
    }

    /// Deletes report `id`'s photo file and marks it as having none.
    fn drop_photo(&self, id: &str) -> Result<()> {
        if let Some(dir) = &self.photos {
            let path = dir.join(format!("{id}.jpg"));
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("deleting {}", path.display())),
            }
        }
        self.conn()
            .execute("UPDATE reports SET has_photo = 0 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The shared photo of report `id`, if it has one.
    pub fn photo(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let has: Option<bool> = self
            .conn()
            .query_row("SELECT has_photo FROM reports WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let (Some(true), Some(dir)) = (has, &self.photos) else {
            return Ok(None);
        };
        match std::fs::read(dir.join(format!("{id}.jpg"))) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

/// For tests: the id of the user signed in as `email`, added if they aren't one yet.
#[cfg(any(test, feature = "testing"))]
impl Reports {
    pub fn uid(&self, email: &str) -> UserId {
        climbid_engine_topo::db::add_test_user(&self.conn(), email)
            .unwrap()
            .id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the store with the people these tests act as in its users table.
    fn open_with_people(db: &std::path::Path, photos: Option<PathBuf>) -> Reports {
        let s = Reports::open(db, photos).unwrap();
        for e in ["crag@example.com", "friend@example.com"] {
            climbid_engine_topo::db::add_test_user(&s.conn(), e).unwrap();
        }
        // `report` below counts on this order.
        assert_eq!(s.uid("friend@example.com"), UserId(2));
        s
    }

    fn report() -> NewReport {
        NewReport {
            reporter: Some(UserId(2)),
            request_id: "3f9c2a7e61b04d0c".into(),
            what: "wrong_wall".into(),
            note: "This is the Pedestal, not the Flatiron".into(),
            status: "match".into(),
            area_uuid: Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10".into()),
            climbs: vec!["6c2d1e4a-9b3f-5a7e-8c1d-2e4f6a8b0c12".into()],
            lat: Some(43.41),
            lng: Some(-89.71),
            accuracy_m: Some(12.0),
        }
    }

    /// Moves report `id`'s filing and resolution back in time.
    fn backdate(s: &Reports, id: &str, created: i64, resolved: Option<i64>) {
        s.conn()
            .execute(
                "UPDATE reports SET created_unix = ?2, resolved_unix = ?3 WHERE id = ?1",
                params![id, created, resolved],
            )
            .unwrap();
    }

    #[test]
    fn checks_what_a_climber_sends() {
        assert_eq!(report().check(), Ok(()));
        let bad = |f: fn(&mut NewReport)| {
            let mut r = report();
            f(&mut r);
            r.check().is_err()
        };
        assert!(bad(|r| r.request_id.clear()));
        assert!(bad(|r| r.request_id = "../../etc".into()));
        assert!(bad(|r| r.what = "rude".into()));
        assert!(bad(|r| r.status = "maybe".into()));
        assert!(bad(|r| r.note = "x".repeat(MAX_NOTE_CHARS + 1)));
        assert!(bad(|r| r.area_uuid = Some("<script>".into())));
        assert!(bad(|r| r.climbs = vec!["a b".into()]));
        assert!(bad(|r| r.lng = None));
    }

    #[test]
    fn counts_climbers_reports_per_wall_per_week() {
        let s = open_with_people(std::path::Path::new(":memory:"), None);
        let since = 1_000_000_000;
        let week = 7 * 86_400;
        let wall = report().area_uuid.unwrap();
        let other = "1c8b1f4d-3a2f-4d9b-8e7c-4b2d7f3a5c21";
        let at = |r: &NewReport, unix: i64| {
            let (id, _) = s.add(r, None).unwrap();
            s.set_created(&id, unix);
        };
        at(&report(), since + 10); // week 0
        at(&report(), since + week - 1); // still week 0
        at(&report(), since + week); // week 1
        at(&report(), since - 1); // before the window: left out
        let mut o = report();
        o.area_uuid = Some(other.into());
        at(&o, since + 2 * week + 5);
        let mut none = report();
        none.area_uuid = None;
        at(&none, since + 20); // no wall: left out
        let mut auto = report();
        auto.reporter = None;
        auto.what = LINE_KEPT.into();
        at(&auto, since + 30); // filed by ClimbID: left out
        let mut got = s.weekly_by_area(since).unwrap();
        got.sort();
        let mut want = vec![
            (wall.clone(), since, 2),
            (wall, since + week, 1),
            (other.to_string(), since + 2 * week, 1),
        ];
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn stores_lists_and_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let s = open_with_people(&dir.path().join("reports.db"), Some(dir.path().join("p")));
        let (a, kept) = s.add(&report(), None).unwrap();
        assert!(!kept);
        let (b, kept) = s.add(&report(), Some(b"\xFF\xD8\xFFjpeg")).unwrap();
        assert!(kept);
        let ids: Vec<_> = s.list(false).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&a) && ids.contains(&b));
        assert_eq!(s.photo(&a).unwrap(), None);
        assert_eq!(
            s.photo(&b).unwrap().as_deref(),
            Some(&b"\xFF\xD8\xFFjpeg"[..])
        );

        assert!(s.resolve(&a, s.uid("crag@example.com"), true).unwrap());
        assert!(!s.resolve("nope", s.uid("crag@example.com"), true).unwrap());
        let open: Vec<_> = s.list(false).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(open, std::slice::from_ref(&b));
        let all = s.list(true).unwrap();
        let done = all.iter().find(|r| r.id == a).unwrap();
        assert_eq!(done.resolved_by.as_deref(), Some("crag@example.com"));
        assert!(s.resolve(&a, s.uid("crag@example.com"), false).unwrap());
        assert_eq!(s.list(false).unwrap().len(), 2);
    }

    #[test]
    fn photos_expire_after_resolution_or_at_the_keep_limit_and_reports_stay() {
        use crate::storage::Retention;
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = open_with_people(&dir.path().join("reports.db"), Some(photos.clone()));
        let jpeg = &b"\xFF\xD8\xFFjpeg"[..];
        let day = 24 * 3600;
        let now = 1_900_000_000;
        let r = Retention {
            keep_days: 90,
            report_photo_days: 30,
        };
        let add = |created_days_ago: i64, resolved_days_ago: Option<i64>| {
            let (id, _) = s.add(&report(), Some(jpeg)).unwrap();
            backdate(
                &s,
                &id,
                now - created_days_ago * day,
                resolved_days_ago.map(|d| now - d * day),
            );
            id
        };
        let resolved_long_ago = add(60, Some(31));
        let resolved_lately = add(60, Some(29));
        let open_old = add(91, None);
        let open_new = add(89, None);
        let (no_photo, _) = s.add(&report(), None).unwrap();
        backdate(&s, &no_photo, now - 400 * day, None);

        assert_eq!(s.expire_photos(&r, now).unwrap(), 2);
        for gone in [&resolved_long_ago, &open_old] {
            assert_eq!(s.photo(gone).unwrap(), None);
            assert!(!photos.join(format!("{gone}.jpg")).exists());
            let rep = s.get(gone).unwrap().expect("the report stays");
            assert!(!rep.has_photo);
            assert_eq!(rep.note, report().note);
        }
        for kept in [&resolved_lately, &open_new] {
            assert_eq!(s.photo(kept).unwrap().as_deref(), Some(jpeg));
            assert!(s.get(kept).unwrap().unwrap().has_photo);
        }
        assert_eq!(s.list(true).unwrap().len(), 5);
        assert_eq!(s.expire_photos(&r, now).unwrap(), 0, "nothing twice");
    }

    #[test]
    fn an_expired_photo_already_gone_from_disk_is_still_marked() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = open_with_people(&dir.path().join("reports.db"), Some(photos.clone()));
        let (id, _) = s.add(&report(), Some(b"\xFF\xD8\xFFjpeg")).unwrap();
        backdate(&s, &id, 0, None);
        std::fs::remove_file(photos.join(format!("{id}.jpg"))).unwrap();
        let r = crate::storage::Retention::default();
        assert_eq!(s.expire_photos(&r, 1_900_000_000).unwrap(), 1);
        assert!(!s.get(&id).unwrap().unwrap().has_photo);
    }

    #[test]
    fn without_a_photo_folder_no_photo_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let s = open_with_people(&dir.path().join("reports.db"), None);
        let (id, kept) = s.add(&report(), Some(b"\xFF\xD8\xFFjpeg")).unwrap();
        assert!(!kept);
        assert_eq!(s.photo(&id).unwrap(), None);
        // Just the database (and its write-ahead files).
        for f in std::fs::read_dir(dir.path()).unwrap() {
            let name = f.unwrap().file_name().into_string().unwrap();
            assert!(name.starts_with("reports.db"), "{name}");
        }
    }
}
