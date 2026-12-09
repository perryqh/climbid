//! Lines from everyone: after any identify answer (a match or not), a climber can
//! draw or fix the lines on the photo they just took, in a cut-down desk at
//! `/suggest/` that shows only that photo.
//!
//! - Crag admins and super admins: the photo becomes a reference photo with those
//!   lines straight away, like a capture plus a desk save. Identify uses it within
//!   seconds.
//! - Everyone else: it waits as a suggestion until a crag admin or super admin
//!   approves it (then the same happens) or rejects it (then the photo is deleted).
//!
//! Privacy: lines on a photo are no use without the photo, so a suggestion always
//! keeps it. The page asks first, and the server refuses a suggestion without
//! `consent=true` before it looks at the photo. Pending photos sit in the keep
//! folder (`<keep-dir>/suggestions/`); a server without one takes suggestions
//! from editors only. A rejected suggestion's photo is deleted.
//!
//! Licence: lines a climber drew or changed come with a grant to ClimbID
//! ([`LICENCE_TEXT`]), ticked on the page and sent as `licence=<LICENCE_VERSION>`.
//! The server refuses drawn lines without it and records each grant (photo,
//! person, version, time) in `licence_grants`. A new view with only
//! Identify's own lines (`edited` empty) has no lines of the climber's, so no grant.
//!
//! Routes:
//! - `GET /suggest/` (anyone signed in): the page. It reads the photo and the answer
//!   from the phone's identify history, so nothing is uploaded until Send.
//! - `GET /suggest/api/climbs?q=` and `GET /suggest/api/near?area=&lat=&lng=&on=`
//!   (anyone signed in): the climb lists the editor offers.
//! - `POST /web/suggestions` (anyone signed in): photo, lines and consent.
//! - `GET /web/suggestions` (editors): pending ones; `?all=true` adds decided ones.
//! - `GET /web/suggestions/{id}/photo` (editors): a pending suggestion's photo.
//! - `POST /web/suggestions/{id}/approve` and `/reject` (editors).

use crate::capture::{NewCapture, SaveError, Saved, Target, now_millis};
use crate::serve::{ApiError, MAX_PHOTO_BYTES, Server, number};
use crate::web::{asset, not_found, web, web_editor, web_user};
use anyhow::{Context, Result};
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_topo::folder;
use climbid_engine_topo::format::{Line, Photo, Role};
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::store::Origin;
use climbid_engine_topo::validate::{self, Issue};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The desk page, marked so its script runs the one-photo suggest mode.
static SUGGEST_HTML: LazyLock<&'static str> = LazyLock::new(|| {
    let html = crate::desk::INDEX_HTML
        .replace("<body>", "<body data-mode=\"suggest\">")
        .replace(
            "<title>climbid-engine desk</title>",
            "<title>Add or fix lines · ClimbID</title>",
        );
    Box::leak(html.into_boxed_str())
});

/// At most this many lines in one suggestion, and points in one line.
const MAX_LINES: usize = 60;
const MAX_POINTS: usize = 200;
/// Suggestions one account may have waiting for review. Each keeps a photo of up
/// to 15 MB, so this bounds what one account can put on the disk (about 300 MB).
pub const MAX_PENDING_PER_ACCOUNT: i64 = 20;

/// What storing a pending suggestion did.
#[derive(Debug, PartialEq, Eq)]
enum Added {
    New,
    /// One with this id is already there (a retry); nothing changed.
    Again,
    /// The suggester already has [`MAX_PENDING_PER_ACCOUNT`] waiting.
    TooMany,
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/suggest",
            get(|| async { Redirect::permanent("/suggest/") }),
        )
        .route("/suggest/", get(page))
        .route(
            "/suggest/desk.js",
            get(|s| asset(s, "text/javascript", crate::desk::DESK_JS)),
        )
        .route(
            "/suggest/desk.css",
            get(|s| asset(s, "text/css", crate::desk::DESK_CSS)),
        )
        .route("/suggest/api/climbs", get(search_climbs))
        .route("/suggest/api/near", get(near_climbs))
        .route("/web/suggestions", post(create).get(list))
        .route("/web/suggestions/{id}/photo", get(photo))
        .route("/web/suggestions/{id}/approve", post(approve))
        .route("/web/suggestions/{id}/reject", post(reject))
}

/// Pending suggestions in SQLite, and their photos as `<photos>/<id>.jpg`.
pub struct Suggestions {
    db: Mutex<Connection>,
    /// None: no keep folder, so only editors' suggestions (applied at once) are taken.
    photos: Option<PathBuf>,
}

/// One suggestion as the list shows it.
#[derive(Debug, Serialize, PartialEq)]
pub struct Suggestion {
    /// Also the reference photo's id once approved.
    pub id: String,
    pub created_unix: i64,
    pub suggester: String,
    pub request_id: String,
    /// What identify answered: match, no_match or no_coverage.
    pub answer: String,
    pub area_uuid: Option<String>,
    /// Filled from the pack when the server has one.
    pub area_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
    /// Climbs whose lines the climber drew or changed. The others are Identify's
    /// own guesses, kept on the photo but never spread as canonical. None: a
    /// suggestion from before this was recorded, where every line counts.
    pub edited: Option<Vec<String>>,
    /// How the climber made each line they drew, by climb uuid, when the page
    /// said (see `store::CLIENT_LINE_METHODS`). Recorded on approval.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub methods: BTreeMap<String, String>,
    /// Why it was sent, when the page says: `new_view` is a photo Identify matched
    /// only just (a new angle or new light), offered as a reference photo with
    /// Identify's own lines on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// pending, approved or rejected.
    pub state: String,
    pub decided_unix: Option<i64>,
    pub decided_by: Option<String>,
    /// Where the photo was taken, to find its wall when it has no area.
    #[serde(skip)]
    pub gps: Option<[f64; 2]>,
}

/// What's kept to apply a suggestion later.
struct Pending {
    capture: NewCapture,
    lines: Vec<Line>,
    edited: Option<Vec<String>>,
    methods: BTreeMap<String, String>,
    suggester: String,
}

/// The licence a climber grants for lines they draw, as the page shows it.
/// The pages carry this exact text (tests check), so change both together and
/// bump [`LICENCE_VERSION`]: a grant is to the text of its version.
pub const LICENCE_TEXT: &str = "ClimbID may use, change and share the lines I draw, free and forever, \
     including in paid features and in open data such as OpenBeta. My photo stays inside ClimbID. \
     I keep my own rights to my lines too.";
/// Names [`LICENCE_TEXT`] in each grant. Earlier versions' texts stay in git.
pub const LICENCE_VERSION: &str = "lines-v1";

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

impl Suggestions {
    pub fn open(db: &std::path::Path, photos: Option<PathBuf>) -> Result<Self> {
        let conn = Connection::open(db).with_context(|| format!("opening {}", db.display()))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS suggestions (
               id           TEXT PRIMARY KEY,
               created_unix INTEGER NOT NULL,
               suggester    TEXT NOT NULL,
               request_id   TEXT NOT NULL,
               answer       TEXT NOT NULL,
               area_uuid    TEXT,
               capture      TEXT NOT NULL,
               width        INTEGER NOT NULL,
               height       INTEGER NOT NULL,
               lines        TEXT NOT NULL,
               state        TEXT NOT NULL,
               decided_unix INTEGER,
               decided_by   TEXT
             );",
        )?;
        // Added later: which lines the climber drew or changed (JSON list).
        let has_edited = conn
            .prepare("SELECT 1 FROM pragma_table_info('suggestions') WHERE name = 'edited'")?
            .exists([])?;
        if !has_edited {
            conn.execute_batch("ALTER TABLE suggestions ADD COLUMN edited TEXT;")?;
        }
        // Added later: why it was sent (`new_view`), when the page said.
        let has_reason = conn
            .prepare("SELECT 1 FROM pragma_table_info('suggestions') WHERE name = 'reason'")?
            .exists([])?;
        if !has_reason {
            conn.execute_batch("ALTER TABLE suggestions ADD COLUMN reason TEXT;")?;
        }
        // Added later: how each line was made (JSON object), when the page said.
        let has_methods = conn
            .prepare("SELECT 1 FROM pragma_table_info('suggestions') WHERE name = 'methods'")?
            .exists([])?;
        if !has_methods {
            conn.execute_batch("ALTER TABLE suggestions ADD COLUMN methods TEXT;")?;
        }
        // Added later: each climber's licence for the lines they sent with a
        // photo, kept after the suggestion is decided.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS licence_grants (
               photo_id   TEXT NOT NULL,
               email      TEXT NOT NULL,
               licence    TEXT NOT NULL,
               at_unix    INTEGER NOT NULL,
               PRIMARY KEY (photo_id, email)
             );",
        )?;
        // A claim left behind by a restart mid-approval: waiting again. Applying
        // is safe to repeat (the photo is saved by content, the lines replaced).
        conn.execute(
            "UPDATE suggestions SET state = 'pending', decided_by = NULL WHERE state = 'applying'",
            [],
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

    fn photo_path(&self, id: &str) -> Option<PathBuf> {
        self.photos.as_ref().map(|d| d.join(format!("{id}.jpg")))
    }

    /// Stores a pending suggestion and its photo, unless it's a retry or the
    /// suggester has too many waiting already.
    fn add(&self, s: &Suggestion, capture: &NewCapture, photo: &[u8]) -> Result<Added> {
        let path = self
            .photo_path(&s.id)
            .context("no folder for suggestion photos")?;
        let conn = self.conn();
        let have: Option<String> = conn
            .query_row("SELECT id FROM suggestions WHERE id = ?1", [&s.id], |r| {
                r.get(0)
            })
            .optional()?;
        if have.is_some() {
            return Ok(Added::Again);
        }
        let waiting: i64 = conn.query_row(
            "SELECT COUNT(*) FROM suggestions WHERE suggester = ?1 AND state = 'pending'",
            [&s.suggester],
            |r| r.get(0),
        )?;
        if waiting >= MAX_PENDING_PER_ACCOUNT {
            return Ok(Added::TooMany);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("jpg.tmp");
        std::fs::write(&tmp, photo)?;
        std::fs::rename(&tmp, &path)?;
        conn.execute(
            "INSERT INTO suggestions (id, created_unix, suggester, request_id, answer, area_uuid,
                                      capture, width, height, lines, state, edited, reason,
                                      methods)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', ?11, ?12, ?13)",
            params![
                s.id,
                s.created_unix,
                s.suggester,
                s.request_id,
                s.answer,
                s.area_uuid,
                serde_json::to_string(capture)?,
                s.width,
                s.height,
                serde_json::to_string(&s.lines)?,
                s.edited.as_ref().map(serde_json::to_string).transpose()?,
                s.reason,
                (!s.methods.is_empty())
                    .then(|| serde_json::to_string(&s.methods))
                    .transpose()?,
            ],
        )?;
        Ok(Added::New)
    }

    /// Newest first; decided ones too when `all`.
    pub fn list(&self, all: bool) -> Result<Vec<Suggestion>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, created_unix, suggester, request_id, answer, area_uuid, width, height,
                    lines, state, decided_unix, decided_by, capture, edited, reason, methods
             FROM suggestions WHERE ?1 OR state = 'pending'
             ORDER BY created_unix DESC, rowid DESC LIMIT 200",
        )?;
        let rows = stmt.query_map([all], |r| {
            let lines: String = r.get(8)?;
            let capture: String = r.get(12)?;
            let edited: Option<String> = r.get(13)?;
            let methods: Option<String> = r.get(15)?;
            let gps = serde_json::from_str::<NewCapture>(&capture)
                .ok()
                .and_then(|c| c.lat.zip(c.lng))
                .map(|(a, b)| [a, b]);
            Ok(Suggestion {
                gps,
                id: r.get(0)?,
                created_unix: r.get(1)?,
                suggester: r.get(2)?,
                request_id: r.get(3)?,
                answer: r.get(4)?,
                area_uuid: r.get(5)?,
                area_name: None,
                width: r.get(6)?,
                height: r.get(7)?,
                lines: serde_json::from_str(&lines).unwrap_or_default(),
                edited: edited.and_then(|e| serde_json::from_str(&e).ok()),
                methods: methods
                    .and_then(|m| serde_json::from_str(&m).ok())
                    .unwrap_or_default(),
                reason: r.get(14)?,
                state: r.get(9)?,
                decided_unix: r.get(10)?,
                decided_by: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// A pending suggestion's capture details and lines (also while it's being
    /// approved, so a second decision gets a conflict rather than "not found").
    fn pending(&self, id: &str) -> Result<Option<Pending>> {
        type Row = (String, String, Option<String>, String, Option<String>);
        let row: Option<Row> = self
            .conn()
            .query_row(
                "SELECT capture, lines, edited, suggester, methods FROM suggestions
                 WHERE id = ?1 AND state IN ('pending', 'applying')",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((capture, lines, edited, suggester, methods)) = row else {
            return Ok(None);
        };
        Ok(Some(Pending {
            capture: serde_json::from_str(&capture)?,
            lines: serde_json::from_str(&lines)?,
            edited: edited.map(|e| serde_json::from_str(&e)).transpose()?,
            methods: methods
                .map(|m| serde_json::from_str(&m))
                .transpose()?
                .unwrap_or_default(),
            suggester,
        }))
    }

    /// The photo of a pending suggestion, or of one being approved right now.
    pub fn photo(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let pending: Option<String> = self
            .conn()
            .query_row(
                "SELECT id FROM suggestions WHERE id = ?1 AND state IN ('pending', 'applying')",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let (Some(_), Some(path)) = (pending, self.photo_path(id)) else {
            return Ok(None);
        };
        match std::fs::read(path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// "Delete my data" for `email`: deletes its pending suggestions and their
    /// photos, and takes its address off decided ones (an approved one's photo
    /// and lines are a reference photo now). Returns how many pending went.
    pub fn forget(&self, email: &str) -> Result<usize> {
        let conn = self.conn();
        let pending: Vec<String> = conn
            .prepare("SELECT id FROM suggestions WHERE suggester = ?1 AND state = 'pending'")?
            .query_map([email], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in &pending {
            if let Some(path) = self.photo_path(id) {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(e).with_context(|| format!("deleting {}", path.display()));
                    }
                }
            }
        }
        conn.execute(
            "DELETE FROM suggestions WHERE suggester = ?1 AND state = 'pending'",
            [email],
        )?;
        conn.execute(
            "UPDATE suggestions SET suggester = ?2 WHERE suggester = ?1",
            params![email, crate::auth::DELETED_ACCOUNT],
        )?;
        // A grant for lines still in use stays (it was given for good); it
        // just no longer names them. One for a deleted pending photo goes.
        for id in &pending {
            conn.execute(
                "DELETE FROM licence_grants WHERE photo_id = ?1 AND email = ?2",
                params![id, email],
            )?;
        }
        conn.execute(
            "UPDATE OR REPLACE licence_grants SET email = ?2 WHERE email = ?1",
            params![email, crate::auth::DELETED_ACCOUNT],
        )?;
        Ok(pending.len())
    }

    /// Records `email`'s grant of `licence` for the lines sent with photo `id`.
    /// A retry of the same photo keeps the first grant's time.
    pub fn grant(&self, id: &str, email: &str, licence: &str) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO licence_grants (photo_id, email, licence, at_unix)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, email, licence, now_unix()],
        )?;
        Ok(())
    }

    /// The grants for photo `id`'s lines: (email, licence).
    pub fn grants(&self, id: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT email, licence FROM licence_grants WHERE photo_id = ?1 ORDER BY email",
        )?;
        let rows = q
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Claims a pending suggestion for approval, so nobody else can approve or
    /// reject it while its lines are applied. False when it isn't pending (already
    /// decided, or another admin got there first). Follow with [`Self::approved`]
    /// or, if applying failed, [`Self::release`].
    pub(crate) fn claim(&self, id: &str, by: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE suggestions SET state = 'applying', decided_by = ?2
             WHERE id = ?1 AND state = 'pending'",
            params![id, by],
        )?;
        Ok(n == 1)
    }

    /// Puts a claimed suggestion back to waiting, after applying it failed.
    pub(crate) fn release(&self, id: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE suggestions SET state = 'pending', decided_by = NULL
             WHERE id = ?1 AND state = 'applying'",
            [id],
        )?;
        Ok(n == 1)
    }

    /// Records the approval of a claimed suggestion and deletes its pending photo,
    /// which now lives with the reference photos.
    fn approved(&self, id: &str, by: &str) -> Result<bool> {
        self.decide_from(id, by, "approved", "applying")
    }

    /// Rejects a pending suggestion and deletes its photo. False when it isn't
    /// pending, including while someone is approving it.
    fn reject(&self, id: &str, by: &str) -> Result<bool> {
        let done = self.decide_from(id, by, "rejected", "pending")?;
        if done {
            // Its lines are never used, so the grant for them goes with the photo.
            self.conn()
                .execute("DELETE FROM licence_grants WHERE photo_id = ?1", [id])?;
        }
        Ok(done)
    }

    /// Records the decision and deletes the pending photo.
    fn decide_from(&self, id: &str, by: &str, state: &str, from: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE suggestions SET state = ?2, decided_unix = ?3, decided_by = ?4
             WHERE id = ?1 AND state = ?5",
            params![id, state, now_unix(), by, from],
        )?;
        if n == 1
            && let Some(path) = self.photo_path(id)
        {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("deleting {}", path.display())),
            }
        }
        Ok(n == 1)
    }
}

fn store(st: &Server) -> Option<&Suggestions> {
    web(st)?;
    st.desk.as_ref()?;
    st.captures.as_ref()?;
    st.suggestions.as_deref()
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn page(s: State<Arc<Server>>, headers: HeaderMap) -> Response {
    if store(&s).is_none() {
        return not_found();
    }
    // Signed out: the sign-in page, as for the desk.
    if web_user(&s, &headers, false).is_err() {
        return Redirect::to(crate::web::APP_HOME).into_response();
    }
    crate::web::page(s, &SUGGEST_HTML).await
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

async fn search_climbs(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> Result<Response, ApiError> {
    if store(&st).is_none() {
        return Ok(not_found());
    }
    web_user(&st, &headers, false)?;
    let desk = st.desk.as_ref().expect("store() checked");
    Ok(no_store(Json(desk.search(&q.q)).into_response()))
}

#[derive(Deserialize)]
struct NearQuery {
    area: Option<String>,
    lat: Option<f64>,
    lng: Option<f64>,
    /// Climbs already on the photo, comma separated.
    #[serde(default)]
    on: String,
}

async fn near_climbs(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    Query(q): Query<NearQuery>,
) -> Result<Response, ApiError> {
    if store(&st).is_none() {
        return Ok(not_found());
    }
    web_user(&st, &headers, false)?;
    let desk = st.desk.as_ref().expect("store() checked");
    let on: Vec<String> =
        q.on.split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .take(MAX_LINES)
            .map(str::to_string)
            .collect();
    let gps = q
        .lat
        .zip(q.lng)
        .filter(|(a, b)| (-90.0..=90.0).contains(a) && (-180.0..=180.0).contains(b))
        .map(|(a, b)| [a, b]);
    let out = desk.climbs_for(q.area.as_deref(), gps, &on);
    Ok(no_store(Json(out).into_response()))
}

#[derive(Serialize)]
struct Created {
    id: String,
    /// applied (an editor's: a reference photo now) or pending (waits for review).
    state: &'static str,
    issues: Vec<Issue>,
}

/// What the page sends besides the photo.
#[derive(Default)]
struct Form {
    capture: NewCapture,
    captured_at: Option<i64>,
    request_id: String,
    answer: String,
    area_uuid: Option<String>,
    lines: Option<Vec<Line>>,
    /// Climbs the climber drew or changed, comma separated. Absent: all of them.
    edited: Option<Vec<String>>,
    /// How the climber made each line: `{"<climb uuid>": "snapped"}`.
    methods: BTreeMap<String, String>,
    /// The licence version the climber ticked for their lines.
    licence: Option<String>,
    /// `new_view`: Identify matched the photo only just, and the page offered it
    /// as a reference photo with Identify's lines.
    reason: Option<String>,
    consent: bool,
}

async fn create(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    let Some(suggestions) = store(&st) else {
        return Ok(not_found());
    };
    let who = web_user(&st, &headers, true)?;
    // Shares the account's identify bucket, so a loop can't fill the disk.
    let key: [u8; 32] = Sha256::digest(format!("google:{}", who.sub).as_bytes()).into();
    st.take(key, Instant::now())
        .map_err(ApiError::rate_limited)?;
    if !who.can_edit() && !suggestions.keeps_photos() {
        return Err(ApiError::forbidden(
            "this server can't keep photos, so it takes lines from crag admins only",
        ));
    }
    // Before reading the upload: either way the photo goes on this disk.
    let dirs = [
        st.captures.as_ref().map(|c| c.dir().to_path_buf()),
        suggestions.photos.clone(),
    ];
    if dirs.iter().flatten().any(|d| !st.storage.room(d)) {
        return Err(ApiError::storage_full());
    }
    let mut mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let mut f = Form::default();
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
            // Only an explicit "true" lets the server keep the photo.
            "consent" => f.consent = t == "true",
            "client_id" => f.capture.client_id = t.to_string(),
            "captured_at_millis" => {
                f.captured_at = Some(t.parse().map_err(|_| {
                    ApiError::bad_request("captured_at_millis is not a whole number")
                })?);
            }
            "request_id" => f.request_id = t.to_string(),
            "answer" => f.answer = t.to_string(),
            "area_uuid" if !t.is_empty() => f.area_uuid = Some(t.to_string()),
            "reason" if !t.is_empty() => f.reason = Some(t.to_string()),
            "lat" => f.capture.lat = Some(number("lat", t, -90.0, 90.0)?),
            "lng" => f.capture.lng = Some(number("lng", t, -180.0, 180.0)?),
            "accuracy_m" => f.capture.accuracy_m = Some(number("accuracy_m", t, 0.0, 1e7)?),
            "heading_deg" => f.capture.heading_deg = Some(number("heading_deg", t, 0.0, 360.0)?),
            "edited" => {
                f.edited = Some(
                    t.split(',')
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .map(str::to_string)
                        .collect(),
                );
            }
            "licence" if !t.is_empty() => f.licence = Some(t.to_string()),
            "methods" => {
                f.methods = crate::desk::line_methods(t)
                    .map_err(|e| ApiError::bad_request(format!("methods: {e}")))?;
            }
            "lines" => {
                f.lines = Some(
                    serde_json::from_str(t)
                        .map_err(|e| ApiError::bad_request(format!("lines: {e}")))?,
                );
            }
            _ => {} // Unknown fields are ignored, so the page can send more later.
        }
    }
    if !f.consent {
        // Nothing is kept, or even looked at, without the climber's yes.
        return Err(ApiError::bad_request(
            "a suggestion keeps the photo, so it needs consent=true",
        ));
    }
    let photo = photo.ok_or_else(|| ApiError::bad_request("no photo part"))?;
    let lines = f.lines.take().unwrap_or_default();
    // Only climbs that are on the photo can have a method.
    let methods: BTreeMap<String, String> = std::mem::take(&mut f.methods)
        .into_iter()
        .filter(|(c, _)| lines.iter().any(|l| &l.climb_uuid == c))
        .collect();
    // Only climbs that are on the photo count as edited.
    let edited: Option<Vec<String>> = f.edited.take().map(|e| {
        e.into_iter()
            .filter(|c| lines.iter().any(|l| &l.climb_uuid == c))
            .collect()
    });
    // Lines the climber drew come with their licence. With no `edited` list
    // (older pages) every line counts as theirs; a new view with only
    // Identify's lines has none.
    let theirs_drawn =
        edited.as_ref().is_none_or(|e| !e.is_empty()) && lines.iter().any(|l| l.points.len() >= 2);
    if theirs_drawn && f.licence.as_deref() != Some(LICENCE_VERSION) {
        return Err(ApiError::bad_request(format!(
            "lines you drew need the licence grant: tick it and send licence={LICENCE_VERSION}"
        )));
    }
    if lines.len() > MAX_LINES || lines.iter().any(|l| l.points.len() > MAX_POINTS) {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_LINES} lines of {MAX_POINTS} points"
        )));
    }
    if !token_ok(&f.request_id, 64) {
        return Err(ApiError::bad_request("request_id is missing or malformed"));
    }
    if !matches!(f.answer.as_str(), "match" | "no_match" | "no_coverage") {
        return Err(ApiError::bad_request(
            "answer must be match, no_match or no_coverage",
        ));
    }
    match f.reason.as_deref() {
        None => {}
        // Only a match can be a new view of a wall Identify knows.
        Some("new_view") if f.answer == "match" => {}
        Some("new_view") => {
            return Err(ApiError::bad_request("reason new_view needs answer match"));
        }
        Some(_) => return Err(ApiError::bad_request("reason must be new_view")),
    }
    if f.area_uuid
        .as_deref()
        .is_some_and(|a| !validate::is_uuid(a))
    {
        return Err(ApiError::bad_request("area_uuid is not a UUID"));
    }
    f.capture.captured_at_millis = f
        .captured_at
        .ok_or_else(|| ApiError::bad_request("no captured_at_millis"))?;
    f.capture.shot_type = Some("wide".into());
    f.capture.targets = targets(&st, f.area_uuid.as_deref(), &lines);
    f.capture
        .check(now_millis())
        .map_err(ApiError::bad_request)?;
    let facts = photo
        .starts_with(&[0xFF, 0xD8, 0xFF])
        .then(|| PhotoFacts::from_bytes(&photo).ok())
        .flatten()
        .ok_or_else(|| ApiError::bad_request("the photo must be a readable JPEG"))?;
    climbid_engine_topo::photo::check_pixels(facts.raw_width, facts.raw_height)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let id = f.capture.id();
    let desk = st.desk.clone().expect("store() checked");

    // Check the lines before anything is written.
    let sidecar_photo = Photo {
        id: id.clone(),
        sha256: Some(facts.sha256.clone()),
        width: facts.width,
        height: facts.height,
        captured_at: Some(folder::rfc3339(
            f.capture.captured_at_millis.div_euclid(1000),
        )),
        gps: facts
            .gps
            .or(f.capture.lat.zip(f.capture.lng).map(|(a, b)| [a, b])),
        area_uuid: f.area_uuid.clone(),
        role: Role::Reference,
    };
    let issues = desk.check_lines(sidecar_photo, &facts, lines.clone());
    if validate::has_errors(&issues) {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(Created {
                id,
                state: "refused",
                issues,
            }),
        )
            .into_response());
    }

    // A crag admin's lines go in at once on their own crags; elsewhere they are
    // a suggestion like anyone's.
    let area = area_of(
        &st,
        f.area_uuid.as_deref(),
        &lines,
        f.capture.lat.zip(f.capture.lng).map(|(a, b)| [a, b]),
    );
    let theirs = in_crags(&st, &who, area.as_deref());
    if !theirs && !suggestions.keeps_photos() {
        return Err(ApiError::forbidden(
            "this server can't keep photos, so it takes lines from this crag's admins only",
        ));
    }
    // Recorded once the photo and its lines are kept, not before.
    let grant = |suggestions: &Suggestions| -> Result<(), ApiError> {
        if theirs_drawn {
            suggestions
                .grant(&id, &who.email, LICENCE_VERSION)
                .map_err(ApiError::internal)?;
        }
        Ok(())
    };
    if theirs {
        let record = origins(&id, &lines, edited.as_deref(), &methods, &who.email, None);
        let issues = apply(&st, f.capture, photo, lines, &who.email).await?;
        grant(suggestions)?;
        record_origins(&st, &record);
        spread_edited(&st, &id, edited);
        eprintln!(
            "suggest {id}: applied by an editor{}",
            if f.reason.is_some() {
                " (new view)"
            } else {
                ""
            }
        );
        return Ok((
            StatusCode::CREATED,
            Json(Created {
                id,
                state: "applied",
                issues,
            }),
        )
            .into_response());
    }
    let s = Suggestion {
        id: id.clone(),
        created_unix: now_unix(),
        suggester: who.email.clone(),
        request_id: f.request_id,
        answer: f.answer,
        area_uuid: f.area_uuid,
        area_name: None,
        width: facts.width,
        height: facts.height,
        lines,
        edited,
        methods,
        reason: f.reason,
        state: "pending".into(),
        decided_unix: None,
        decided_by: None,
        gps: None,
    };
    let created = match suggestions
        .add(&s, &f.capture, &photo)
        .map_err(ApiError::internal)?
    {
        Added::New => true,
        Added::Again => false,
        Added::TooMany => {
            eprintln!("suggest {id}: refused, too many waiting from one account");
            return Err(ApiError::too_many_pending(MAX_PENDING_PER_ACCOUNT));
        }
    };
    grant(suggestions)?;
    eprintln!(
        "suggest {id}: pending review (new: {created}){}",
        if s.reason.is_some() {
            " (new view)"
        } else {
            ""
        }
    );
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(Created {
            id,
            state: "pending",
            issues,
        }),
    )
        .into_response())
}

/// Ids, uuids and codes: short, and nothing that could be a path or markup.
fn token_ok(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}

/// The capture's tags: its wall and the climbs drawn on it, so the desk lists
/// them like any capture's.
fn targets(st: &Server, area: Option<&str>, lines: &[Line]) -> Vec<Target> {
    let pack = st.desk.as_ref().and_then(|d| d.pack());
    let mut out = Vec::new();
    if let Some(a) = area {
        let name = pack
            .and_then(|p| p.areas.get(a))
            .map_or_else(|| a.to_string(), |x| x.name.clone());
        out.push(Target {
            uuid: a.to_string(),
            kind: "area".into(),
            name,
        });
    }
    for l in lines {
        if out.len() >= crate::capture::MAX_TARGETS || l.climb_uuid.len() > 64 {
            continue;
        }
        if out.iter().any(|t| t.uuid == l.climb_uuid) {
            continue;
        }
        let name = pack
            .and_then(|p| p.climbs.get(&l.climb_uuid))
            .map_or_else(|| l.climb_name.clone(), |c| c.name.clone());
        out.push(Target {
            uuid: l.climb_uuid.clone(),
            kind: "climb".into(),
            name: name.chars().take(200).collect(),
        });
    }
    out
}

/// Where the lines on a climber's photo came from: the ones they drew or
/// changed are theirs, the rest Identify's guesses.
fn origins(
    id: &str,
    lines: &[Line],
    edited: Option<&[String]>,
    methods: &BTreeMap<String, String>,
    by: &str,
    approved_by: Option<&str>,
) -> Vec<Origin> {
    let at = folder::now_rfc3339();
    lines
        .iter()
        .filter(|l| l.points.len() >= 2)
        .map(|l| {
            let theirs = edited.is_none_or(|e| e.contains(&l.climb_uuid));
            Origin {
                photo_id: id.to_string(),
                climb_uuid: l.climb_uuid.clone(),
                kind: if theirs { "suggested" } else { "identify" }.into(),
                from_photo: None,
                by: Some(by.to_string()),
                approved_by: approved_by.map(String::from),
                at: at.clone(),
                seq: 0,
                method: Some(if theirs {
                    crate::desk::method_of(methods, &l.climb_uuid)
                } else {
                    "guess".into()
                }),
            }
        })
        .collect()
}

fn record_origins(st: &Server, rows: &[Origin]) {
    if let Some(desk) = &st.desk {
        desk.record_origins(rows);
    }
}

/// Spreads the climbs the climber drew or changed, and only those: the rest are
/// Identify's guesses, which can be off, and must not overwrite other photos.
/// `None` (a suggestion from before edits were recorded) spreads every line.
fn spread_edited(st: &Arc<Server>, id: &str, edited: Option<Vec<String>>) {
    if edited.as_ref().is_some_and(Vec::is_empty) {
        return;
    }
    tokio::spawn(spread(st.clone(), id.to_string(), edited, true));
}

/// Makes the photo a reference photo with these lines: saved like a capture, then
/// its sidecar like a desk save, which swaps it into the live index. The caller
/// then runs [`spread`], so these lines win over older ones for the same climbs.
/// `uploader` is who sent the photo: the climber who suggested it.
async fn apply(
    st: &Server,
    capture: NewCapture,
    photo: Vec<u8>,
    lines: Vec<Line>,
    uploader: &str,
) -> Result<Vec<Issue>, ApiError> {
    let (Some(store), Some(desk)) = (st.captures.clone(), st.desk.clone()) else {
        return Err(ApiError::not_found("suggestions are off"));
    };
    let id = capture.id();
    let saved = tokio::task::spawn_blocking(move || store.save(&capture, &photo))
        .await
        .map_err(ApiError::internal)?;
    match saved {
        Ok(Saved::Created(entry)) => desk.add_photo(entry),
        Ok(Saved::Again(entry)) => {
            if !desk.has_photo(&id) {
                desk.add_photo(entry);
            }
        }
        Err(SaveError::Conflict) => {
            return Err(ApiError::conflict(format!(
                "{id} is already a different photo"
            )));
        }
        Err(SaveError::Internal(e)) => return Err(ApiError::internal(e)),
    }
    if !desk.has_photo(&id) {
        return Err(ApiError::conflict(format!(
            "{id} was deleted on the desk; restore it there"
        )));
    }
    crate::web::record_uploader(&desk, &id, uploader).await?;
    let d = desk.clone();
    let saved = tokio::task::spawn_blocking(move || d.save_lines(&id, lines))
        .await
        .map_err(ApiError::internal)?;
    match saved {
        Ok(Ok(issues)) => Ok(issues),
        Ok(Err(issues)) => Err(ApiError::bad_request(
            issues
                .iter()
                .map(|i| format!("{}: {}", i.at, i.message))
                .collect::<Vec<_>>()
                .join("; "),
        )),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// What [`spread`] did on one reference photo, for one climb.
#[derive(Debug, Clone, PartialEq)]
pub struct Spread {
    pub photo: String,
    pub climb: String,
    /// "redrawn", "set_aside" or "kept" (couldn't be placed, but it was the
    /// photo's only line, and a photo without lines drops out of matching).
    pub what: &'static str,
}

/// Canonical lines: the lines just approved or drawn on photo `id` win (all of
/// them, or just the climbs in `only`). With `set_aside` (lines from Identify)
/// an old line that can't be redrawn is set aside and flagged; without it (desk
/// saves) it is left alone. Each of its climbs
/// is redrawn on every other reference photo that has a line for it, by carrying
/// the new line across the way identify does. Where that can't be done, the old
/// line is set aside and a report tells the crag admins. Earlier versions of
/// every sidecar changed are kept in `.history/`.
pub async fn spread(
    st: Arc<Server>,
    id: String,
    only: Option<Vec<String>>,
    set_aside: bool,
) -> Vec<Spread> {
    let Some(permit) = st.slots.background().await else {
        return vec![];
    };
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        spread_now(&st2, &id, only.as_deref(), set_aside)
    })
    .await;
    match out {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            eprintln!("canonical lines: {e:#}");
            vec![]
        }
        Err(e) => {
            eprintln!("canonical lines: {e}");
            vec![]
        }
    }
}

fn spread_now(
    st: &Server,
    id: &str,
    only: Option<&[String]>,
    set_aside: bool,
) -> Result<Vec<Spread>> {
    use climbid_engine_matcher::canonical::{Carried, carry};
    use climbid_engine_matcher::identify::Reference;
    let (Some(desk), Some(cache)) = (st.desk.as_ref(), st.cache.as_ref()) else {
        return Ok(vec![]);
    };
    let (Some(sidecar), Some(path)) = (desk.sidecar(id), desk.photo_path(id)) else {
        return Ok(vec![]);
    };
    let Some(from) = Reference::load(id, &path, sidecar, cache)? else {
        return Ok(vec![]);
    };
    let approved: Vec<&Line> = from
        .sidecar
        .lines
        .iter()
        .filter(|l| l.points.len() >= 2)
        .filter(|l| only.is_none_or(|o| o.contains(&l.climb_uuid)))
        .collect();
    // Carry the lines onto each other reference photo that has one of these climbs.
    let mut plans: Vec<(String, Vec<(String, Carried)>)> = Vec::new();
    {
        let ix = st.index.read().unwrap_or_else(|e| e.into_inner());
        for r in ix.references.iter().filter(|r| r.id != id) {
            let shared: Vec<&Line> = approved
                .iter()
                .copied()
                .filter(|a| r.sidecar.lines.iter().any(|l| l.climb_uuid == a.climb_uuid))
                .collect();
            if shared.is_empty() {
                continue;
            }
            let carried = carry(&from.features, &r.features, &shared, &st.params);
            plans.push((
                r.id.clone(),
                shared
                    .iter()
                    .map(|l| l.climb_uuid.clone())
                    .zip(carried)
                    .collect(),
            ));
        }
    }
    let mut out = Vec::new();
    let mut origins: Vec<Origin> = Vec::new();
    let origin = |photo: &str, climb: &str, kind: &str| Origin {
        photo_id: photo.to_string(),
        climb_uuid: climb.to_string(),
        kind: kind.into(),
        from_photo: Some(id.to_string()),
        by: None,
        approved_by: None,
        at: folder::now_rfc3339(),
        seq: 0,
        // Only a line that moved has a new method; one that stayed keeps its own.
        method: (kind == "redrawn").then(|| "carried".to_string()),
    };
    for (photo, carried) in plans {
        // An unchecked guess that can't follow stays a guess, not the photo's own line.
        let guessed = desk.guessed_climbs(&photo);
        let mut here: Vec<Origin> = Vec::new();
        let mut mine: Vec<Spread> = Vec::new();
        let drawn = |l: &Line| l.points.len() >= 2;
        let unplaced = |l: &Line| {
            carried
                .iter()
                .any(|(c, x)| *c == l.climb_uuid && *x == Carried::Unplaced)
        };
        // The sidecar as saved now, not as the index last read it, and no other
        // save until these lines are in.
        let saved = desk.update_lines(&photo, |current| {
            let current = current?;
            // Setting every line aside would take the photo out of matching altogether.
            let keep_unplaced = current.lines.iter().filter(|l| drawn(l)).all(unplaced);
            let mut lines = Vec::new();
            for l in current.lines.iter().cloned() {
                let spread = |what| Spread {
                    photo: photo.clone(),
                    climb: l.climb_uuid.clone(),
                    what,
                };
                match carried.iter().find(|(c, _)| *c == l.climb_uuid) {
                    None => lines.push(l),
                    // From the desk: a line that can't follow stays as it is, unflagged.
                    // Photos of one wall from far apart often don't match each other,
                    // and drawing on one shouldn't strip the others.
                    Some((_, Carried::Unplaced)) if !set_aside => {
                        if !guessed.contains(&l.climb_uuid) {
                            here.push(origin(&photo, &l.climb_uuid, "own"));
                        }
                        lines.push(l);
                    }
                    Some((_, Carried::Redrawn(new))) => {
                        here.push(origin(&photo, &l.climb_uuid, "redrawn"));
                        mine.push(spread("redrawn"));
                        lines.push(new.clone());
                    }
                    Some((_, Carried::Unplaced)) if keep_unplaced => {
                        here.push(origin(&photo, &l.climb_uuid, "kept"));
                        mine.push(spread("kept"));
                        lines.push(l);
                    }
                    Some((_, Carried::Unplaced)) => {
                        here.push(origin(&photo, &l.climb_uuid, "set_aside"));
                        mine.push(spread("set_aside"));
                    }
                }
            }
            mine.iter().any(|s| s.what != "kept").then_some(lines)
        });
        match saved {
            Ok(None) if here.is_empty() => continue, // no sidecar any more
            Ok(None) | Ok(Some(Ok(_))) => {}
            Ok(Some(Err(issues))) => {
                eprintln!("canonical lines: {photo} refused: {issues:?}");
                continue;
            }
            Err(e) => {
                eprintln!("canonical lines: {photo}: {e}");
                continue;
            }
        }
        out.append(&mut mine);
        origins.append(&mut here);
        eprintln!("canonical lines from {id}: {photo} updated");
    }
    desk.record_origins(&origins);
    // Tell the crag admins about every line that couldn't follow.
    if let Some(reports) = &st.reports {
        let pack = desk.pack();
        for s in out.iter().filter(|s| s.what != "redrawn") {
            let name = pack
                .and_then(|p| p.climbs.get(&s.climb))
                .map(|c| c.name.clone())
                .or_else(|| {
                    approved
                        .iter()
                        .find(|l| l.climb_uuid == s.climb)
                        .map(|l| l.climb_name.clone())
                })
                .unwrap_or_else(|| s.climb.clone());
            let note = if s.what == "kept" {
                format!(
                    "{name} was corrected on photo {id}, but that line couldn't be carried onto photo {} \
                     (the two photos don't match well enough). Its old line is still in use because it's \
                     that photo's only line. Check it on the desk.",
                    s.photo
                )
            } else {
                format!(
                    "{name} was corrected on photo {id}, but that line couldn't be carried onto photo {} \
                     (the two photos don't match well enough), so its old line there was set aside. \
                     Redraw it on the desk if that photo shows the climb; the old line is in its history.",
                    s.photo
                )
            };
            let r = crate::reports::NewReport {
                reporter: crate::reports::CLIMBID.into(),
                request_id: s.photo.clone(),
                what: if s.what == "kept" {
                    crate::reports::LINE_KEPT
                } else {
                    crate::reports::LINE_SET_ASIDE
                }
                .into(),
                note,
                status: "match".into(),
                area_uuid: desk.sidecar(&s.photo).and_then(|sc| sc.photo.area_uuid),
                climbs: vec![s.climb.clone()],
                ..Default::default()
            };
            if let Err(e) = reports.add(&r, None) {
                eprintln!("canonical lines: report: {e:#}");
            }
        }
    }
    Ok(out)
}

/// Crag admins and super admins. Reads don't need our `Origin`; writes do.
fn editor(st: &Server, headers: &HeaderMap, write: bool) -> Result<crate::auth::Who, ApiError> {
    if write {
        return web_editor(st, headers);
    }
    let who = web_user(st, headers, false)?;
    if who.can_edit() {
        Ok(who)
    } else {
        Err(ApiError::not_allowed())
    }
}

/// The wall a suggestion is for: the one identify named, else the area of a
/// climb drawn on it, else the formation nearest where it was taken.
fn area_of(
    st: &Server,
    area: Option<&str>,
    lines: &[Line],
    gps: Option<[f64; 2]>,
) -> Option<String> {
    let climbs: Vec<&str> = lines.iter().map(|l| l.climb_uuid.as_str()).collect();
    st.desk.as_ref()?.area_for(area, &climbs, gps)
}

/// Whether `who` may change the reference set in `area`.
fn in_crags(st: &Server, who: &crate::auth::Who, area: Option<&str>) -> bool {
    let pack = st.desk.as_ref().and_then(|d| d.pack());
    who.crags().is_some_and(|c| c.allows(pack, area))
}

/// A pending suggestion that `who` may decide: one in their crags.
fn pending_for(
    st: &Server,
    suggestions: &Suggestions,
    who: &crate::auth::Who,
    id: &str,
) -> Result<Pending, ApiError> {
    let p = suggestions
        .pending(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no pending suggestion"))?;
    let area = p.capture.targets.iter().find(|t| t.kind == "area");
    let area = area_of(
        st,
        area.map(|t| t.uuid.as_str()),
        &p.lines,
        p.capture.lat.zip(p.capture.lng).map(|(a, b)| [a, b]),
    );
    if !in_crags(st, who, area.as_deref()) {
        return Err(ApiError::forbidden(
            "this suggestion is for a wall outside your crags",
        ));
    }
    Ok(p)
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    all: bool,
}

#[derive(Serialize)]
struct ListOut {
    suggestions: Vec<Suggestion>,
}

async fn list(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    q: Result<Query<ListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let Some(suggestions) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, false)?;
    let all = q.is_ok_and(|Query(q)| q.all);
    let out = for_crags(&st, suggestions, &who, all).map_err(ApiError::internal)?;
    Ok(no_store(Json(ListOut { suggestions: out }).into_response()))
}

/// The suggestions for walls in `who`'s crags (decided ones too when `all`),
/// newest first, with their wall's name. The review list and the daily digest.
pub(crate) fn for_crags(
    st: &Server,
    suggestions: &Suggestions,
    who: &crate::auth::Who,
    all: bool,
) -> Result<Vec<Suggestion>> {
    let mut out = suggestions.list(all)?;
    out.retain(|s| {
        let area = area_of(st, s.area_uuid.as_deref(), &s.lines, s.gps);
        in_crags(st, who, area.as_deref())
    });
    if let Some(pack) = st.desk.as_ref().and_then(|d| d.pack()) {
        for s in &mut out {
            s.area_name = s
                .area_uuid
                .as_deref()
                .and_then(|a| pack.areas.get(a))
                .map(|a| a.name.clone());
        }
    }
    Ok(out)
}

async fn photo(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(suggestions) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, false)?;
    pending_for(&st, suggestions, &who, &id)?;
    let bytes = suggestions
        .photo(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no pending suggestion with a photo"))?;
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(r)
}

/// An approval in progress. Dropped without [`Claim::keep`] (an error, or the
/// request going away mid-apply), it puts the suggestion back to waiting so it
/// can be approved again.
struct Claim<'a> {
    suggestions: &'a Suggestions,
    id: &'a str,
    done: bool,
}

impl Claim<'_> {
    fn keep(mut self) {
        self.done = true;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.done
            && let Err(e) = self.suggestions.release(self.id)
        {
            eprintln!("suggest {}: releasing the claim: {e:#}", self.id);
        }
    }
}

#[derive(Serialize)]
struct Decided {
    id: String,
    state: &'static str,
}

async fn approve(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(suggestions) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, true)?;
    let pending = pending_for(&st, suggestions, &who, &id)?;
    let by = who.email;
    // Claim it first: a second approve, or a reject, that arrives while this one
    // applies is refused rather than racing it.
    if !suggestions.claim(&id, &by).map_err(ApiError::internal)? {
        return Err(ApiError::conflict(
            "someone else is deciding this suggestion; reload the list",
        ));
    }
    let claim = Claim {
        suggestions,
        id: &id,
        done: false,
    };
    let photo = suggestions
        .photo(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("the suggestion's photo is missing"))?;
    let record = origins(
        &id,
        &pending.lines,
        pending.edited.as_deref(),
        &pending.methods,
        &pending.suggester,
        Some(&by),
    );
    apply(
        &st,
        pending.capture,
        photo,
        pending.lines,
        &pending.suggester,
    )
    .await?;
    if !suggestions.approved(&id, &by).map_err(ApiError::internal)? {
        // Only a restart can take a claim away, and that ends this request too.
        return Err(ApiError::internal(anyhow::anyhow!(
            "suggestion {id} lost its claim while being approved"
        )));
    }
    claim.keep();
    record_origins(&st, &record);
    spread_edited(&st, &id, pending.edited);
    eprintln!("suggest {id}: approved");
    Ok(Json(Decided {
        id,
        state: "approved",
    })
    .into_response())
}

async fn reject(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(suggestions) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, true)?;
    pending_for(&st, suggestions, &who, &id)?;
    if !suggestions
        .reject(&id, &who.email)
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::conflict(
            "someone else is deciding this suggestion; reload the list",
        ));
    }
    eprintln!("suggest {id}: rejected, photo deleted");
    Ok(Json(Decided {
        id,
        state: "rejected",
    })
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggestion(id: &str) -> Suggestion {
        Suggestion {
            id: id.into(),
            created_unix: now_unix(),
            suggester: "friend@example.com".into(),
            request_id: "3f9c2a7e61b04d0c".into(),
            answer: "no_match".into(),
            area_uuid: None,
            area_name: None,
            width: 64,
            height: 48,
            lines: vec![],
            edited: Some(vec![]),
            methods: BTreeMap::new(),
            reason: None,
            state: "pending".into(),
            decided_unix: None,
            decided_by: None,
            gps: None,
        }
    }

    fn capture() -> NewCapture {
        NewCapture {
            client_id: "k3x9q2m7".into(),
            captured_at_millis: 1_764_806_400_000,
            ..Default::default()
        }
    }

    #[test]
    fn an_account_may_have_twenty_waiting_and_a_decision_frees_a_place() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = Suggestions::open(&dir.path().join("s.db"), Some(photos.clone())).unwrap();
        for i in 0..MAX_PENDING_PER_ACCOUNT {
            assert_eq!(
                s.add(&suggestion(&format!("s{i}")), &capture(), b"\xFF\xD8\xFFa")
                    .unwrap(),
                Added::New,
                "{i}"
            );
        }
        assert_eq!(
            s.add(&suggestion("one-more"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::TooMany
        );
        assert!(!photos.join("one-more.jpg").exists(), "nothing written");
        assert_eq!(
            s.list(false).unwrap().len(),
            MAX_PENDING_PER_ACCOUNT as usize
        );
        // A retry of one already waiting isn't a new one, so it's still fine.
        assert_eq!(
            s.add(&suggestion("s0"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::Again
        );
        // Someone else isn't held up.
        let mut theirs = suggestion("theirs");
        theirs.suggester = "other@example.com".into();
        assert_eq!(
            s.add(&theirs, &capture(), b"\xFF\xD8\xFFa").unwrap(),
            Added::New
        );
        // Once one is decided (either way), there's room again.
        assert!(s.reject("s0", "crag@example.com").unwrap());
        assert_eq!(
            s.add(&suggestion("one-more"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
    }

    #[test]
    fn stores_lists_and_deletes_the_photo_once_decided() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = Suggestions::open(&dir.path().join("s.db"), Some(photos.clone())).unwrap();
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::Again
        );
        assert_eq!(
            s.add(&suggestion("b"), &capture(), b"\xFF\xD8\xFFb")
                .unwrap(),
            Added::New
        );
        assert_eq!(s.list(false).unwrap().len(), 2);
        assert_eq!(
            s.photo("a").unwrap().as_deref(),
            Some(&b"\xFF\xD8\xFFa"[..])
        );
        assert!(s.pending("a").unwrap().is_some());

        assert!(s.reject("a", "crag@example.com").unwrap());
        assert!(!s.reject("a", "crag@example.com").unwrap());
        assert!(!s.claim("a", "crag@example.com").unwrap());
        assert!(!s.approved("a", "crag@example.com").unwrap());
        assert!(!photos.join("a.jpg").exists());
        assert_eq!(s.photo("a").unwrap(), None);
        assert!(s.pending("a").unwrap().is_none());
        let open: Vec<_> = s.list(false).unwrap().into_iter().map(|x| x.id).collect();
        assert_eq!(open, vec!["b".to_string()]);
        let all = s.list(true).unwrap();
        let a = all.iter().find(|x| x.id == "a").unwrap();
        assert_eq!(a.state, "rejected");
        assert_eq!(a.decided_by.as_deref(), Some("crag@example.com"));
    }

    #[test]
    fn without_a_keep_folder_nothing_pending_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let s = Suggestions::open(&dir.path().join("s.db"), None).unwrap();
        assert!(!s.keeps_photos());
        assert!(s.add(&suggestion("a"), &capture(), b"x").is_err());
        assert!(s.list(true).unwrap().is_empty());
    }

    #[test]
    fn a_new_view_keeps_its_reason_and_a_database_from_before_reasons_opens() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        // The table as it was once edits were recorded, before reasons.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE suggestions (
                   id TEXT PRIMARY KEY, created_unix INTEGER NOT NULL,
                   suggester TEXT NOT NULL, request_id TEXT NOT NULL, answer TEXT NOT NULL,
                   area_uuid TEXT, capture TEXT NOT NULL, width INTEGER NOT NULL,
                   height INTEGER NOT NULL, lines TEXT NOT NULL, state TEXT NOT NULL,
                   decided_unix INTEGER, decided_by TEXT, edited TEXT);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO suggestions VALUES ('old', 100, 'friend@example.com', 'r1',
                 'match', NULL, ?1, 64, 48, '[]', 'pending', NULL, NULL, '[]')",
                [serde_json::to_string(&capture()).unwrap()],
            )
            .unwrap();
        }
        let s = Suggestions::open(&db, Some(photos.clone())).unwrap();
        let mut offered = suggestion("offered");
        offered.answer = "match".into();
        offered.reason = Some("new_view".into());
        assert_eq!(
            s.add(&offered, &capture(), b"\xFF\xD8\xFFv").unwrap(),
            Added::New
        );
        let reason = |s: &Suggestions, id: &str| {
            s.list(true)
                .unwrap()
                .into_iter()
                .find(|x| x.id == id)
                .unwrap()
                .reason
        };
        assert_eq!(reason(&s, "old"), None);
        assert_eq!(reason(&s, "offered").as_deref(), Some("new_view"));
        // The list says why only when there is a reason.
        let listed = serde_json::to_value(s.list(true).unwrap()).unwrap();
        let by_id = |id: &str| {
            listed
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(by_id("offered")["reason"], "new_view");
        assert!(by_id("old").get("reason").is_none());
        drop(s);
        // Opening again doesn't add the column twice or lose the reason.
        let s = Suggestions::open(&db, Some(photos)).unwrap();
        assert_eq!(reason(&s, "offered").as_deref(), Some("new_view"));
        let columns: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('suggestions') WHERE name = 'reason'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(columns, 1);
    }

    #[test]
    fn a_database_from_before_edits_were_recorded_opens_and_keeps_its_suggestions() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        // The table as the first version made it, with one suggestion waiting
        // and one decided.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE suggestions (
                   id TEXT PRIMARY KEY, created_unix INTEGER NOT NULL,
                   suggester TEXT NOT NULL, request_id TEXT NOT NULL, answer TEXT NOT NULL,
                   area_uuid TEXT, capture TEXT NOT NULL, width INTEGER NOT NULL,
                   height INTEGER NOT NULL, lines TEXT NOT NULL, state TEXT NOT NULL,
                   decided_unix INTEGER, decided_by TEXT);",
            )
            .unwrap();
            let lines = r#"[{"climb_uuid": "local:old-crack", "climb_name": "Old Crack",
                             "points": [[0.2, 0.9], [0.3, 0.2]]}]"#;
            for (id, state, by) in [
                ("old", "pending", None),
                ("done", "approved", Some("crag@example.com")),
            ] {
                conn.execute(
                    "INSERT INTO suggestions VALUES (?1, 100, 'friend@example.com', 'r1',
                     'no_match', NULL, ?2, 64, 48, ?3, ?4, NULL, ?5)",
                    params![
                        id,
                        serde_json::to_string(&capture()).unwrap(),
                        lines,
                        state,
                        by
                    ],
                )
                .unwrap();
            }
        }
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::write(photos.join("old.jpg"), b"\xFF\xD8\xFFo").unwrap();

        let s = Suggestions::open(&db, Some(photos.clone())).unwrap();
        // Old suggestions read back whole, with no record of edits: every line counts.
        let all = s.list(true).unwrap();
        assert_eq!(all.len(), 2);
        for x in &all {
            assert_eq!(x.edited, None, "{}", x.id);
            assert_eq!(x.lines.len(), 1);
            assert_eq!(x.lines[0].climb_name, "Old Crack");
        }
        let old = s.pending("old").unwrap().unwrap();
        assert_eq!(old.edited, None);
        assert_eq!(old.lines.len(), 1);
        assert_eq!(old.suggester, "friend@example.com");
        assert_eq!(
            s.photo("old").unwrap().as_deref(),
            Some(&b"\xFF\xD8\xFFo"[..])
        );
        // New ones record their edits, an empty list included.
        let mut new = suggestion("new");
        new.edited = Some(vec!["local:old-crack".into()]);
        assert_eq!(
            s.add(&new, &capture(), b"\xFF\xD8\xFFn").unwrap(),
            Added::New
        );
        assert_eq!(
            s.add(&suggestion("none"), &capture(), b"\xFF\xD8\xFFe")
                .unwrap(),
            Added::New
        );
        assert_eq!(
            s.pending("new").unwrap().unwrap().edited,
            Some(vec!["local:old-crack".to_string()])
        );
        assert_eq!(s.pending("none").unwrap().unwrap().edited, Some(vec![]));
        // Deciding an old one still works.
        assert!(s.claim("old", "crag@example.com").unwrap());
        assert!(s.approved("old", "crag@example.com").unwrap());
        assert!(!photos.join("old.jpg").exists());
        drop(s);

        // Opening again doesn't add the column twice or lose anything.
        let s = Suggestions::open(&db, Some(photos)).unwrap();
        let mut ids: Vec<String> = s.list(true).unwrap().into_iter().map(|x| x.id).collect();
        ids.sort();
        assert_eq!(ids, ["done", "new", "none", "old"]);
        let columns: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('suggestions') WHERE name = 'edited'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(columns, 1);
    }

    #[test]
    fn a_claimed_suggestion_cant_be_claimed_or_rejected_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("p");
        let s = Suggestions::open(&dir.path().join("s.db"), Some(photos.clone())).unwrap();
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );

        // Approval without a claim records nothing.
        assert!(!s.approved("a", "one@example.com").unwrap());
        assert!(s.claim("a", "one@example.com").unwrap());
        // A second admin can neither claim nor reject it now...
        assert!(!s.claim("a", "two@example.com").unwrap());
        assert!(!s.reject("a", "two@example.com").unwrap());
        // ...but the photo and lines stay readable while it is applied,
        assert!(s.photo("a").unwrap().is_some());
        assert!(s.pending("a").unwrap().is_some());
        // and it drops out of the waiting list.
        assert!(s.list(false).unwrap().is_empty());
        assert_eq!(s.list(true).unwrap()[0].state, "applying");

        // Applying failed: back to waiting, photo kept, anyone may decide.
        assert!(s.release("a").unwrap());
        assert!(!s.release("a").unwrap());
        let waiting = s.list(false).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].decided_by, None);
        assert!(photos.join("a.jpg").is_file());
        assert!(!s.approved("a", "one@example.com").unwrap());

        // Claimed again and approved: the photo moves out, nothing more to decide.
        assert!(s.claim("a", "two@example.com").unwrap());
        assert!(s.approved("a", "two@example.com").unwrap());
        assert!(!s.approved("a", "two@example.com").unwrap());
        assert!(!s.release("a").unwrap());
        assert!(!s.reject("a", "one@example.com").unwrap());
        assert!(!photos.join("a.jpg").exists());
        let a = &s.list(true).unwrap()[0];
        assert_eq!(a.state, "approved");
        assert_eq!(a.decided_by.as_deref(), Some("two@example.com"));
    }

    #[test]
    fn a_claim_left_by_a_restart_is_waiting_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        let s = Suggestions::open(&db, Some(photos.clone())).unwrap();
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
        assert_eq!(
            s.add(&suggestion("b"), &capture(), b"\xFF\xD8\xFFb")
                .unwrap(),
            Added::New
        );
        assert!(s.claim("a", "one@example.com").unwrap());
        assert!(s.reject("b", "one@example.com").unwrap());
        drop(s);

        let s = Suggestions::open(&db, Some(photos)).unwrap();
        let all = s.list(true).unwrap();
        let state = |id: &str| all.iter().find(|x| x.id == id).unwrap().state.clone();
        assert_eq!(state("a"), "pending");
        assert_eq!(state("b"), "rejected", "decided ones stay decided");
        assert_eq!(all.iter().find(|x| x.id == "a").unwrap().decided_by, None);
        assert!(s.claim("a", "two@example.com").unwrap());
    }

    #[test]
    fn dropping_a_claim_without_keeping_it_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let s = Suggestions::open(&dir.path().join("s.db"), Some(dir.path().join("p"))).unwrap();
        assert_eq!(
            s.add(&suggestion("a"), &capture(), b"\xFF\xD8\xFFa")
                .unwrap(),
            Added::New
        );
        assert_eq!(
            s.add(&suggestion("b"), &capture(), b"\xFF\xD8\xFFb")
                .unwrap(),
            Added::New
        );

        assert!(s.claim("a", "one@example.com").unwrap());
        drop(Claim {
            suggestions: &s,
            id: "a",
            done: false,
        });
        assert!(s.claim("a", "two@example.com").unwrap(), "released on drop");

        assert!(s.claim("b", "one@example.com").unwrap());
        assert!(s.approved("b", "one@example.com").unwrap());
        Claim {
            suggestions: &s,
            id: "b",
            done: false,
        }
        .keep();
        assert_eq!(
            s.list(true)
                .unwrap()
                .iter()
                .find(|x| x.id == "b")
                .unwrap()
                .state,
            "approved"
        );
    }

    #[test]
    fn deleting_my_data_drops_grants_for_waiting_photos_and_unnames_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let s = Suggestions::open(&dir.path().join("s.db"), Some(dir.path().join("p"))).unwrap();
        for id in ["a", "b"] {
            assert_eq!(
                s.add(&suggestion(id), &capture(), b"\xFF\xD8\xFFa")
                    .unwrap(),
                Added::New
            );
            s.grant(id, "friend@example.com", LICENCE_VERSION).unwrap();
        }
        // A second grant for the same photo by the same person is the same grant.
        s.grant("a", "friend@example.com", LICENCE_VERSION).unwrap();
        // Someone else's grant on the same photo is theirs to keep.
        s.grant("a", "other@example.com", LICENCE_VERSION).unwrap();
        assert!(s.claim("b", "crag@example.com").unwrap());
        assert!(s.approved("b", "crag@example.com").unwrap());

        assert_eq!(s.forget("friend@example.com").unwrap(), 1);
        let pair = |e: &str| (e.to_string(), LICENCE_VERSION.to_string());
        assert_eq!(s.grants("a").unwrap(), vec![pair("other@example.com")]);
        // The approved photo's lines are in use, so the grant stays, unnamed.
        assert_eq!(
            s.grants("b").unwrap(),
            vec![pair(crate::auth::DELETED_ACCOUNT)]
        );
    }

    #[test]
    fn line_methods_wait_with_the_suggestion_and_old_rows_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let photos = dir.path().join("p");
        // The table as it was before methods (edited and reason, no methods).
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE suggestions (
                   id TEXT PRIMARY KEY, created_unix INTEGER NOT NULL,
                   suggester TEXT NOT NULL, request_id TEXT NOT NULL, answer TEXT NOT NULL,
                   area_uuid TEXT, capture TEXT NOT NULL, width INTEGER NOT NULL,
                   height INTEGER NOT NULL, lines TEXT NOT NULL, state TEXT NOT NULL,
                   decided_unix INTEGER, decided_by TEXT, edited TEXT, reason TEXT);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO suggestions VALUES ('old', 100, 'friend@example.com', 'r1',
                 'match', NULL, ?1, 64, 48, '[]', 'pending', NULL, NULL, '[]', NULL)",
                [serde_json::to_string(&capture()).unwrap()],
            )
            .unwrap();
        }
        let s = Suggestions::open(&db, Some(photos.clone())).unwrap();
        let mut with = suggestion("with");
        with.methods = [("local:left-crack".to_string(), "snapped".to_string())].into();
        s.add(&with, &capture(), b"\xFF\xD8\xFFm").unwrap();
        s.add(&suggestion("without"), &capture(), b"\xFF\xD8\xFFn")
            .unwrap();
        assert_eq!(s.pending("with").unwrap().unwrap().methods, with.methods);
        assert!(s.pending("without").unwrap().unwrap().methods.is_empty());
        assert!(s.pending("old").unwrap().unwrap().methods.is_empty());
        let listed = serde_json::to_value(s.list(true).unwrap()).unwrap();
        let by_id = |id: &str| {
            listed
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(
            by_id("with")["methods"],
            serde_json::json!({"local:left-crack": "snapped"})
        );
        assert!(by_id("without").get("methods").is_none());
        assert!(by_id("old").get("methods").is_none());
        // Stored as NULL, not "{}", when there are none.
        let raw: Option<String> = s
            .conn()
            .query_row(
                "SELECT methods FROM suggestions WHERE id = 'without'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw, None);
        drop(s);
        // Opening again doesn't add the column twice.
        let s = Suggestions::open(&db, Some(photos)).unwrap();
        assert_eq!(s.pending("with").unwrap().unwrap().methods, with.methods);
    }
}
