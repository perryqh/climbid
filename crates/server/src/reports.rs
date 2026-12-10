//! "This is wrong": climbers flag a bad identify answer, and crag admins and super
//! admins review the flags at `/reports`.
//!
//! - `POST /web/reports` (anyone signed in): what the answer was (request id,
//!   status, wall, climbs), where the phone was, what's wrong and a note.
//! - `GET /web/reports` (editors): open reports, newest first; `?all=true` adds
//!   resolved ones.
//!   A crag admin gets the ones for walls in their crags only, and can resolve or
//!   see the photo of only those.
//! - `PUT /web/reports/{id}` `{"resolved": true}` (editors): mark one done or open again.
//! - `GET /web/reports/{id}/photo` (editors): the photo, when the climber shared it.
//!
//! Privacy: a report holds the answer's details, not the photo. The photo is kept
//! only when the climber ticks "send my photo too" (`share_photo=true`), and only
//! on a server with a keep folder for opted-in photos.

use crate::auth::Who;
use crate::serve::{ApiError, MAX_PHOTO_BYTES, Server, number};
use crate::web::{asset, not_found, page, web, web_editor, web_user};
use anyhow::{Context, Result};
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use climbid_engine_topo::db::UserId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const REPORTS_HTML: &str = include_str!("../web/app/reports.html");
const REPORTS_JS: &str = include_str!("../web/app/reports.js");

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

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/reports", get(reports_page))
        .route(
            "/web/reports.js",
            get(|s| asset(s, "text/javascript", REPORTS_JS)),
        )
        .route("/web/reports", post(create).get(list))
        .route("/web/reports/{id}", put(resolve))
        .route("/web/reports/{id}/photo", get(photo))
}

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

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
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
                now_unix(),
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
            deleted = crate::auth::DELETED_ACCOUNT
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
                params![id, now_unix(), by],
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

fn store(st: &Server) -> Option<&Reports> {
    web(st)?;
    st.reports.as_deref()
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn reports_page(s: State<Arc<Server>>) -> Response {
    if store(&s).is_none() {
        return not_found();
    }
    page(s, REPORTS_HTML).await
}

#[derive(Serialize)]
struct Created {
    id: String,
    photo_kept: bool,
}

async fn create(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = web_user(&st, &headers, true)?;
    // Shares the account's identify bucket, so a loop can't fill the table.
    let key: [u8; 32] = Sha256::digest(format!("google:{}", who.sub).as_bytes()).into();
    st.take(key, Instant::now())
        .map_err(ApiError::rate_limited)?;
    let mut mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    // A report can carry a photo: held until it's written or dropped.
    let _upload = st.upload_permit().await?;
    let mut r = NewReport {
        reporter: Some(who.id),
        ..Default::default()
    };
    let mut share_photo = false;
    let mut photo: Option<Vec<u8>> = None;
    while let Some(field) = mp.next_field().await.map_err(ApiError::multipart)? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "photo" {
            let bytes = field.bytes().await.map_err(ApiError::multipart)?;
            if bytes.len() > MAX_PHOTO_BYTES {
                return Err(ApiError::too_large());
            }
            photo = Some(bytes.to_vec());
            continue;
        }
        let text = field.text().await.map_err(ApiError::multipart)?;
        let t = text.trim();
        match name.as_str() {
            "request_id" => r.request_id = t.to_string(),
            "what" => r.what = t.to_string(),
            "note" => r.note = t.to_string(),
            "status" => r.status = t.to_string(),
            "area_uuid" if !t.is_empty() => r.area_uuid = Some(t.to_string()),
            "climbs" => {
                r.climbs = t
                    .split(',')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "lat" => r.lat = Some(number("lat", t, -90.0, 90.0)?),
            "lng" => r.lng = Some(number("lng", t, -180.0, 180.0)?),
            "accuracy_m" => r.accuracy_m = Some(number("accuracy_m", t, 0.0, f64::MAX)?),
            // Only an explicit "true" shares the photo.
            "share_photo" => share_photo = t == "true",
            _ => {} // Unknown fields are ignored, so the page can send more later.
        }
    }
    r.check().map_err(ApiError::bad_request)?;
    // Without consent the photo isn't looked at, only dropped.
    let photo = photo.filter(|_| share_photo);
    if let Some(p) = &photo
        && !(p.starts_with(&[0xFF, 0xD8, 0xFF])
            && climbid_engine_topo::photo::PhotoFacts::from_bytes(p).is_ok())
    {
        return Err(ApiError::bad_request("the photo must be a readable JPEG"));
    }
    // Nearly out of disk: the report still goes in, without its photo.
    let photo = photo.filter(|_| reports.photo_dir().is_none_or(|d| st.storage.room(d)));
    let (id, photo_kept) = reports
        .add(&r, photo.as_deref())
        .map_err(ApiError::internal)?;
    eprintln!("report {id}: {} photo={photo_kept}", r.what);
    Ok((StatusCode::CREATED, Json(Created { id, photo_kept })).into_response())
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    all: bool,
}

#[derive(Serialize)]
struct ListOut {
    reports: Vec<Report>,
}

async fn list(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    q: Result<Query<ListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, false)?;
    let all = q.is_ok_and(|Query(q)| q.all);
    let out = for_crags(&st, reports, &who, all).map_err(ApiError::internal)?;
    Ok(no_store(Json(ListOut { reports: out }).into_response()))
}

/// The reports for walls in `who`'s crags (resolved ones too when `all`), newest
/// first, with wall and climb names. The reports list and the daily digest.
pub(crate) fn for_crags(
    st: &Server,
    reports: &Reports,
    who: &Who,
    all: bool,
) -> Result<Vec<Report>> {
    let mut out = reports.list(all)?;
    // A crag admin sees the reports for their crags only.
    out.retain(|r| in_crags(st, who, r));
    if let Some(pack) = st.desk.as_ref().and_then(|d| d.pack()) {
        for r in &mut out {
            r.area_name = r
                .area_uuid
                .as_deref()
                .and_then(|a| pack.areas.get(a))
                .map(|a| a.name.clone());
            for c in &mut r.climbs {
                c.name = pack.climbs.get(&c.climb_uuid).map(|p| p.name.clone());
            }
        }
    }
    Ok(out)
}

/// Crag admins and super admins. Reads don't need our `Origin`; writes do.
fn editor(st: &Server, headers: &HeaderMap, write: bool) -> Result<Who, ApiError> {
    if write {
        return web_editor(st, headers);
    }
    let who = web_user(st, headers, false)?;
    if !who.can_edit() {
        return Err(ApiError::not_allowed());
    }
    Ok(who)
}

/// Whether report `r` is for a wall in `who`'s crags: the wall identify named,
/// else the area of a climb on it, else the formation nearest the phone. A
/// report with none of these is for super admins (and all-crag admins) only.
fn in_crags(st: &Server, who: &Who, r: &Report) -> bool {
    let Some(crags) = who.crags() else {
        return false;
    };
    let desk = st.desk.as_ref();
    let climbs: Vec<&str> = r.climbs.iter().map(|c| c.climb_uuid.as_str()).collect();
    let area = match desk {
        Some(d) => d.area_for(
            r.area_uuid.as_deref(),
            &climbs,
            r.lat.zip(r.lng).map(|(a, b)| [a, b]),
        ),
        None => r.area_uuid.clone(),
    };
    crags.allows(desk.and_then(|d| d.pack()), area.as_deref())
}

/// Report `id`, if it is for `who`'s crags.
fn report_for(st: &Server, reports: &Reports, who: &Who, id: &str) -> Result<Report, ApiError> {
    let r = reports
        .get(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no such report"))?;
    if !in_crags(st, who, &r) {
        return Err(ApiError::forbidden(
            "this report is for a wall outside your crags",
        ));
    }
    Ok(r)
}

#[derive(Deserialize)]
struct Resolve {
    resolved: bool,
}

async fn resolve(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Resolve>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = web_editor(&st, &headers)?;
    let Json(Resolve { resolved }) =
        body.map_err(|_| ApiError::bad_request("send {\"resolved\": true | false}"))?;
    report_for(&st, reports, &who, &id)?;
    if !reports
        .resolve(&id, who.id, resolved)
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found("no such report"));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn photo(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, false)?;
    report_for(&st, reports, &who, &id)?;
    let bytes = reports
        .photo(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("this report has no photo"))?;
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(r)
}

/// For tests: the id of the user signed in as `email`, added if they aren't one yet.
#[cfg(test)]
impl Reports {
    pub(crate) fn uid(&self, email: &str) -> UserId {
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
