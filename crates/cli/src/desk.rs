//! `climbid-engine desk`: a local web server for drawing route lines on reference photos.
//!
//! All reading, checking and writing of sidecars happens here. The page in
//! `web/` only handles pointer input and draws the overlay.

use anyhow::{Context, Result};
use axum::extract::{Path as UrlPath, Query, State as AxState};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use climbid_engine_topo::folder::{self, Folder, PhotoEntry};
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::{Climb, Pack, sort_left_to_right};
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::validate::{self, Issue, Level};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

const INDEX_HTML: &str = include_str!("../web/index.html");
const DESK_JS: &str = include_str!("../web/desk.js");
const DESK_CSS: &str = include_str!("../web/desk.css");

/// Called after each successful save with the photo's id, its file and the saved
/// sidecar. The server uses it to swap the reference into the live index.
pub type SaveHook = Arc<dyn Fn(String, PathBuf, Sidecar) + Send + Sync>;

/// Where earlier versions of each sidecar go, inside the annotations folder.
pub const HISTORY_DIR: &str = ".history";

pub struct State {
    /// The photos. Web capture adds to it while serving.
    folder: RwLock<Folder>,
    annotations: PathBuf,
    pack: Option<Pack>,
    /// Photo facts by id. Reading one hashes a 5 MB file, so keep them.
    facts: Mutex<HashMap<String, PhotoFacts>>,
    /// Keep the previous version of a sidecar in `.history/` before overwriting it.
    keep_history: bool,
    on_save: Option<SaveHook>,
}

impl State {
    pub fn load(photos: &Path, annotations: &Path, pack: Option<&Path>) -> Result<Self> {
        Self::from_folder(Folder::open(photos)?, annotations, pack)
    }

    /// Like [`State::load`], over an already opened (possibly merged) folder.
    pub fn from_folder(
        mut folder: Folder,
        annotations: &Path,
        pack: Option<&Path>,
    ) -> Result<Self> {
        let pack = pack.map(Pack::open).transpose()?;
        if let Some(pack) = &pack {
            fill_missing_areas(&mut folder, pack);
        }
        std::fs::create_dir_all(annotations)
            .with_context(|| format!("creating {}", annotations.display()))?;
        Ok(Self {
            folder: RwLock::new(folder),
            annotations: annotations.to_path_buf(),
            pack,
            facts: Mutex::default(),
            keep_history: false,
            on_save: None,
        })
    }

    /// Keeps each sidecar's previous version in `<annotations>/.history/` on save.
    pub fn with_history(mut self) -> Self {
        self.keep_history = true;
        self
    }

    pub fn with_on_save(mut self, hook: SaveHook) -> Self {
        self.on_save = Some(hook);
        self
    }

    pub fn photo_count(&self) -> usize {
        self.folder().photos.len()
    }

    fn folder(&self) -> std::sync::RwLockReadGuard<'_, Folder> {
        self.folder.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a newly captured photo, so the desk lists it straight away. The pack
    /// fills in its area from its climbs when it has none.
    pub fn add_photo(&self, mut entry: PhotoEntry) {
        if entry.area.is_none()
            && let Some(pack) = &self.pack
        {
            entry.area = entry
                .tagged_climbs
                .iter()
                .filter_map(|t| pack.climbs.get(&t.uuid))
                .find_map(|c| pack.areas.get(&c.area_uuid))
                .map(|a| folder::Tag {
                    uuid: a.uuid.clone(),
                    name: a.name.clone(),
                });
        }
        let mut f = self.folder.write().unwrap_or_else(|e| e.into_inner());
        f.photos.insert(entry.id.clone(), entry);
    }

    /// Whether a photo with this id is known.
    pub fn has_photo(&self, id: &str) -> bool {
        self.folder().photos.contains_key(id)
    }

    pub fn has_pack(&self) -> bool {
        self.pack.is_some()
    }

    /// The climbid-data pack, when the server was started with one.
    pub fn pack(&self) -> Option<&Pack> {
        self.pack.as_ref()
    }

    fn entry(&self, id: &str) -> Result<PhotoEntry, ApiError> {
        self.folder()
            .photos
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::not_found(format!("no photo {id}")))
    }

    fn facts(&self, entry: &PhotoEntry) -> Result<PhotoFacts, ApiError> {
        if let Some(f) = self.facts.lock().unwrap().get(&entry.id) {
            return Ok(f.clone());
        }
        let f = PhotoFacts::read(&entry.path).map_err(ApiError::internal)?;
        self.facts
            .lock()
            .unwrap()
            .insert(entry.id.clone(), f.clone());
        Ok(f)
    }

    fn read_sidecar(&self, id: &str) -> Result<Option<Sidecar>, String> {
        let path = folder::sidecar_path(&self.annotations, id);
        match std::fs::read_to_string(&path) {
            Ok(text) => Sidecar::from_json(&text)
                .map(Some)
                .map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Many Edit Mode photos are tagged with climbs but no area. Use the area of
/// the first tagged climb the pack knows.
fn fill_missing_areas(folder: &mut Folder, pack: &Pack) {
    for entry in folder.photos.values_mut().filter(|e| e.area.is_none()) {
        let area = entry
            .tagged_climbs
            .iter()
            .filter_map(|t| pack.climbs.get(&t.uuid))
            .find_map(|c| pack.areas.get(&c.area_uuid));
        entry.area = area.map(|a| folder::Tag {
            uuid: a.uuid.clone(),
            name: a.name.clone(),
        });
    }
}

pub async fn serve(state: State, host: &str, port: u16) -> Result<()> {
    let n = state.photo_count();
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .with_context(|| format!("listening on {host}:{port}"))?;
    println!(
        "climbid-engine desk: {n} photos from {}, sidecars in {}{}",
        state.folder().root.display(),
        state.annotations.display(),
        if state.pack.is_some() {
            ""
        } else {
            " (no --pack: climb list limited to Edit Mode tags)"
        }
    );
    println!(
        "open http://{}:{port}/",
        if host == "0.0.0.0" { "localhost" } else { host }
    );
    axum::serve(listener, app(Arc::new(state))).await?;
    Ok(())
}

/// The desk's routes at `/`, for the local `desk` command.
pub fn app<S: Clone + Send + Sync + 'static>(state: Arc<State>) -> Router<S> {
    app_at(state, "")
}

/// The desk's routes under `prefix` (e.g. `/desk`, page at `/desk/`). The page
/// uses relative paths, so it works wherever it's mounted.
pub fn app_at<S: Clone + Send + Sync + 'static>(state: Arc<State>, prefix: &str) -> Router<S> {
    let at = |p: &str| format!("{prefix}{p}");
    Router::new()
        .route(
            &at("/"),
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    INDEX_HTML,
                )
            }),
        )
        .route(
            &at("/desk.js"),
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], DESK_JS) }),
        )
        .route(
            &at("/desk.css"),
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], DESK_CSS) }),
        )
        .route(&at("/api/photos"), get(list_photos))
        .route(&at("/api/photos/{id}/image"), get(photo_image))
        .route(
            &at("/api/photos/{id}/annotation"),
            get(get_annotation).put(put_annotation),
        )
        .route(&at("/api/photos/{id}/climbs"), get(photo_climbs))
        .route(&at("/api/climbs"), get(search_climbs))
        .route(&at("/api/climbs/all"), get(all_climbs))
        .with_state(state)
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn not_found(m: String) -> Self {
        Self(StatusCode::NOT_FOUND, m)
    }
    fn internal(e: impl std::fmt::Display) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

type Shared = AxState<Arc<State>>;

#[derive(Serialize)]
struct PhotoRow {
    #[serde(flatten)]
    entry: PhotoEntry,
    /// "none" (no sidecar), "ok", "warnings" or "invalid".
    status: &'static str,
    lines: usize,
}

async fn list_photos(AxState(st): Shared) -> Json<Vec<PhotoRow>> {
    let photos: Vec<PhotoEntry> = st.folder().photos.values().cloned().collect();
    let rows = photos
        .iter()
        .map(|entry| {
            let (status, lines) = match st.read_sidecar(&entry.id) {
                Ok(None) => ("none", 0),
                Err(_) => ("invalid", 0),
                Ok(Some(s)) => {
                    let ctx = validate::Context {
                        file_stem: Some(&entry.id),
                        photo: None,
                        pack: st.pack.as_ref(),
                    };
                    let issues = validate::validate(&s, &ctx);
                    let status = if validate::has_errors(&issues) {
                        "invalid"
                    } else if issues.is_empty() {
                        "ok"
                    } else {
                        "warnings"
                    };
                    (status, s.lines.len())
                }
            };
            PhotoRow {
                entry: entry.clone(),
                status,
                lines,
            }
        })
        .collect();
    Json(rows)
}

async fn photo_image(
    AxState(st): Shared,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    let entry = &st.entry(&id)?;
    let bytes = tokio::fs::read(&entry.path)
        .await
        .map_err(ApiError::internal)?;
    // Browsers apply the EXIF orientation when they draw an <img>, so the page sees the upright photo.
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "max-age=3600"),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Serialize)]
struct AnnotationOut {
    sidecar: Sidecar,
    /// False when no sidecar exists yet and this is a fresh template.
    saved: bool,
    issues: Vec<Issue>,
}

async fn get_annotation(
    AxState(st): Shared,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<AnnotationOut>, ApiError> {
    let entry = &st.entry(&id)?;
    let facts = st.facts(entry)?;
    match st.read_sidecar(&id) {
        Ok(Some(sidecar)) => {
            let ctx = validate::Context {
                file_stem: Some(&id),
                photo: Some(&facts),
                pack: st.pack.as_ref(),
            };
            let issues = validate::validate(&sidecar, &ctx);
            Ok(Json(AnnotationOut {
                sidecar,
                saved: true,
                issues,
            }))
        }
        Ok(None) => Ok(Json(AnnotationOut {
            sidecar: folder::template(entry, &facts),
            saved: false,
            issues: vec![],
        })),
        Err(e) => Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("existing sidecar can't be read: {e}"),
        )),
    }
}

#[derive(Serialize)]
struct SaveOut {
    saved: bool,
    issues: Vec<Issue>,
    sidecar: Option<Sidecar>,
}

async fn put_annotation(
    AxState(st): Shared,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<(StatusCode, Json<SaveOut>), ApiError> {
    let entry = &st.entry(&id)?;
    let mut sidecar = match Sidecar::from_json(&body) {
        Ok(s) => s,
        Err(e) => {
            let issue = Issue {
                level: Level::Error,
                at: "(body)".into(),
                message: e.to_string(),
            };
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(SaveOut {
                    saved: false,
                    issues: vec![issue],
                    sidecar: None,
                }),
            ));
        }
    };
    let facts = st.facts(entry)?;
    sidecar.photo.sha256 = Some(facts.sha256.clone());
    sidecar.updated_at = folder::now_rfc3339();
    let ctx = validate::Context {
        file_stem: Some(&id),
        photo: Some(&facts),
        pack: st.pack.as_ref(),
    };
    let issues = validate::validate(&sidecar, &ctx);
    if validate::has_errors(&issues) {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(SaveOut {
                saved: false,
                issues,
                sidecar: None,
            }),
        ));
    }
    let path = folder::sidecar_path(&st.annotations, &id);
    if st.keep_history {
        keep_previous(&st.annotations, &id, &path).map_err(ApiError::internal)?;
    }
    folder::write_atomic(&path, &sidecar.to_json_pretty()).map_err(ApiError::internal)?;
    if let Some(hook) = &st.on_save {
        hook(id.clone(), entry.path.clone(), sidecar.clone());
    }
    Ok((
        StatusCode::OK,
        Json(SaveOut {
            saved: true,
            issues,
            sidecar: Some(sidecar),
        }),
    ))
}

/// Copies the current sidecar (if any) to `.history/<id>.<UTC time>.json`.
fn keep_previous(annotations: &Path, id: &str, path: &Path) -> Result<()> {
    let Ok(old) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let dir = annotations.join(HISTORY_DIR);
    std::fs::create_dir_all(&dir)?;
    let stamp: String = folder::now_rfc3339()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let mut target = dir.join(format!("{id}.{stamp}.json"));
    let mut n = 1;
    while target.exists() {
        target = dir.join(format!("{id}.{stamp}-{n}.json"));
        n += 1;
    }
    folder::write_atomic(&target, &old)
}

#[derive(Serialize, Clone, PartialEq, Debug)]
struct ClimbOut {
    uuid: String,
    name: String,
    grade: Option<String>,
    left_right_index: Option<i64>,
}

impl From<&Climb> for ClimbOut {
    fn from(c: &Climb) -> Self {
        Self {
            uuid: c.uuid.clone(),
            name: c.name.clone(),
            grade: c.grade.clone(),
            left_right_index: c.left_right_index,
        }
    }
}

/// How many neighbouring formations to offer besides the photo's own.
const NEIGHBOURS: usize = 8;

#[derive(Serialize)]
struct PhotoClimbs {
    area_name: Option<String>,
    /// Climbs Edit Mode tagged on this photo, left to right where OpenBeta knows the order.
    tagged: Vec<ClimbOut>,
    /// Other climbs, by formation: the photo's area, formations that already have a
    /// tagged or drawn climb, then the nearest neighbours (needs --pack). At Devil's
    /// Lake one photo often spans several formations.
    areas: Vec<AreaClimbs>,
}

#[derive(Serialize, Debug)]
struct AreaClimbs {
    uuid: String,
    name: String,
    /// Why it is listed: "photo", "used" (holds a tagged or drawn climb) or "nearby".
    reason: &'static str,
    /// Metres from the photo's GPS (or from the photo's area), where both are known.
    distance_m: Option<f64>,
    climbs: Vec<ClimbOut>,
}

async fn photo_climbs(
    AxState(st): Shared,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<PhotoClimbs>, ApiError> {
    let entry = &st.entry(&id)?;
    let mut tagged: Vec<ClimbOut> = match &st.pack {
        Some(pack) => {
            let mut known: Vec<&Climb> = entry
                .tagged_climbs
                .iter()
                .filter_map(|t| pack.climbs.get(&t.uuid))
                .collect();
            sort_left_to_right(&mut known);
            known.into_iter().map(ClimbOut::from).collect()
        }
        None => vec![],
    };
    // Tags the pack doesn't know (or no pack at all) keep their Edit Mode name, in tag order.
    for t in &entry.tagged_climbs {
        if !tagged.iter().any(|c| c.uuid == t.uuid) {
            tagged.push(ClimbOut {
                uuid: t.uuid.clone(),
                name: t.name.clone(),
                grade: None,
                left_right_index: None,
            });
        }
    }
    let areas = match &st.pack {
        Some(pack) => area_groups(&st, pack, entry, &tagged),
        None => vec![],
    };
    Ok(Json(PhotoClimbs {
        area_name: entry.area.as_ref().map(|a| a.name.clone()),
        tagged,
        areas,
    }))
}

fn area_groups(
    st: &State,
    pack: &Pack,
    entry: &PhotoEntry,
    tagged: &[ClimbOut],
) -> Vec<AreaClimbs> {
    let mut order: Vec<(String, &'static str, Option<f64>)> = Vec::new();
    let mut push = |uuid: &str, reason, d| {
        if pack.areas.contains_key(uuid) && !order.iter().any(|(u, _, _)| u == uuid) {
            order.push((uuid.to_string(), reason, d));
        }
    };
    if let Some(a) = &entry.area {
        push(&a.uuid, "photo", None);
    }
    // Formations of climbs already tagged or drawn on this photo.
    let drawn: Vec<String> = st
        .read_sidecar(&entry.id)
        .ok()
        .flatten()
        .map(|s| s.lines.into_iter().map(|l| l.climb_uuid).collect())
        .unwrap_or_default();
    for uuid in tagged.iter().map(|c| &c.uuid).chain(&drawn) {
        if let Some(c) = pack.climbs.get(uuid) {
            push(&c.area_uuid, "used", None);
        }
    }
    if let Some(a) = &entry.area {
        let gps = st.facts(entry).ok().and_then(|f| f.gps);
        for (n, d) in pack.neighbours(&a.uuid, gps, NEIGHBOURS) {
            push(&n.uuid, "nearby", d);
        }
    }
    // A climb shows once: in the tag list, or else under the first group that holds it.
    let mut seen: HashSet<String> = tagged.iter().map(|c| c.uuid.clone()).collect();
    order
        .into_iter()
        .filter_map(|(uuid, reason, distance_m)| {
            let climbs: Vec<ClimbOut> = pack
                .climbs_within(&uuid)
                .into_iter()
                .filter(|c| seen.insert(c.uuid.clone()))
                .map(ClimbOut::from)
                .collect();
            // The photo's own area stays even when every climb in it is already tagged.
            (reason == "photo" || !climbs.is_empty()).then(|| AreaClimbs {
                name: pack.areas[&uuid].name.clone(),
                uuid,
                reason,
                distance_m: distance_m.map(|d| d.round()),
                climbs,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

async fn search_climbs(AxState(st): Shared, Query(q): Query<SearchQuery>) -> Json<Vec<ClimbOut>> {
    if let Some(pack) = &st.pack {
        return Json(
            pack.search(&q.q, 30)
                .into_iter()
                .map(ClimbOut::from)
                .collect(),
        );
    }
    // No pack: search the climbs tagged anywhere in the folder.
    let needle = q.q.trim().to_lowercase();
    let mut out: Vec<ClimbOut> = Vec::new();
    if needle.is_empty() {
        return Json(out);
    }
    let tags: Vec<folder::Tag> = st
        .folder()
        .photos
        .values()
        .flat_map(|p| p.tagged_climbs.clone())
        .collect();
    for t in &tags {
        if t.name.to_lowercase().contains(&needle) && !out.iter().any(|c| c.uuid == t.uuid) {
            out.push(ClimbOut {
                uuid: t.uuid.clone(),
                name: t.name.clone(),
                grade: None,
                left_right_index: None,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.truncate(30);
    Json(out)
}

/// One climb in [`AllClimbs`]: what the capture page shows, plus its area so
/// the page can list the climbs of walls near the phone.
#[derive(Serialize)]
struct ListedClimb {
    #[serde(flatten)]
    climb: ClimbOut,
    area_uuid: Option<String>,
}

/// Every climb and area the capture page can tag, so it can search and list
/// nearby walls with no signal.
#[derive(Serialize)]
struct AllClimbs {
    climbs: Vec<ListedClimb>,
    areas: Vec<climbid_engine_topo::pack::Area>,
}

/// Climbs by name; areas with no pack are empty and climbs are the ones
/// already tagged somewhere in the folder.
async fn all_climbs(AxState(st): Shared) -> Json<AllClimbs> {
    let (mut climbs, mut areas) = match &st.pack {
        Some(pack) => (
            pack.climbs
                .values()
                .map(|c| ListedClimb {
                    climb: ClimbOut::from(c),
                    area_uuid: Some(c.area_uuid.clone()),
                })
                .collect(),
            pack.areas.values().cloned().collect(),
        ),
        None => {
            let mut v: Vec<ListedClimb> = Vec::new();
            for p in st.folder().photos.values() {
                for t in &p.tagged_climbs {
                    if !v.iter().any(|c| c.climb.uuid == t.uuid) {
                        v.push(ListedClimb {
                            climb: ClimbOut {
                                uuid: t.uuid.clone(),
                                name: t.name.clone(),
                                grade: None,
                                left_right_index: None,
                            },
                            area_uuid: None,
                        });
                    }
                }
            }
            (v, Vec::new())
        }
    };
    climbs.sort_by(|a, b| {
        (a.climb.name.as_str(), a.climb.uuid.as_str())
            .cmp(&(b.climb.name.as_str(), b.climb.uuid.as_str()))
    });
    areas.sort_by(|a, b| a.uuid.cmp(&b.uuid));
    Json(AllClimbs { climbs, areas })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_topo::pack::testing as pk;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        app: Router,
        annotations: PathBuf,
    }

    /// A field dump with one sideways photo (orientation 6) tagged with two Flatiron climbs.
    fn fixture() -> Fixture {
        fixture_with(|s| s)
    }

    fn fixture_with(setup: impl FnOnce(State) -> State) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("field");
        std::fs::create_dir_all(photos.join("files/photos")).unwrap();
        std::fs::write(
            photos.join("files/photos/flat_1.jpg"),
            climbid_engine_topo::photo::testing::jpeg(40, 30, Some(6)),
        )
        .unwrap();
        std::fs::write(
            photos.join("inventory.json"),
            format!(
                r#"{{"photos": [{{"localPath": "files/photos/flat_1.jpg", "capturedAt": "2026-12-02T16:19:23Z",
                     "targets": [{{"uuid": "{}", "type": "area", "name": "4. Flatiron"}},
                                 {{"uuid": "{}", "type": "climb", "name": "Big Flat Iron"}},
                                 {{"uuid": "{}", "type": "climb", "name": "The Flatiron"}}]}}]}}"#,
                pk::FLATIRON,
                pk::BIG_FLAT_IRON,
                pk::THE_FLATIRON
            ),
        )
        .unwrap();
        let pack = dir.path().join("pack.db");
        pk::write(&pack);
        let annotations = dir.path().join("annotations");
        let state = setup(State::load(&photos, &annotations, Some(&pack)).unwrap());
        Fixture {
            app: app(Arc::new(state)),
            annotations,
            _dir: dir,
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<String>,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(body.map(Body::from).unwrap_or_default())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    #[tokio::test]
    async fn template_is_upright_and_save_round_trips() {
        let f = fixture();
        let (s, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(list[0]["id"], "flat_1");
        assert_eq!(list[0]["status"], "none");

        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        assert_eq!(a["saved"], false);
        assert_eq!(
            (
                a["sidecar"]["photo"]["width"].as_u64(),
                a["sidecar"]["photo"]["height"].as_u64()
            ),
            (Some(30), Some(40))
        );
        assert_eq!(a["sidecar"]["photo"]["area_uuid"], pk::FLATIRON);

        let mut sidecar = a["sidecar"].clone();
        sidecar["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
            "points": [[0.4, 0.9], [0.45, 0.3]], "markers": [{"kind": "anchor", "at": [0.45, 0.3]}]
        }]);
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sidecar.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["issues"], serde_json::json!([]));
        let written = std::fs::read_to_string(f.annotations.join("flat_1.json")).unwrap();
        assert!(written.contains("Big Flat Iron"));

        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(
            (list[0]["status"].as_str(), list[0]["lines"].as_u64()),
            (Some("ok"), Some(1))
        );
    }

    #[tokio::test]
    async fn invalid_save_is_refused_and_nothing_written() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sidecar = a["sidecar"].clone();
        sidecar["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.4, 1.5], [0.45, 0.3]]
        }]);
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sidecar.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(out["issues"][0]["at"], "lines[0].points[0]");
        assert!(!f.annotations.join("flat_1.json").exists());

        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some("{".into()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(out["issues"][0]["at"], "(body)");
    }

    #[tokio::test]
    async fn climb_list_puts_tagged_first_left_to_right() {
        let f = fixture();
        let (_, c) = call(&f.app, "GET", "/api/photos/flat_1/climbs", None).await;
        let names: Vec<&str> = c["tagged"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["The Flatiron", "Big Flat Iron"]);
        // The photo's own formation (all of it tagged already), then its neighbours,
        // nearest first, with their climbs. Another crag's climbs are not offered.
        let groups: Vec<(&str, &str, usize)> = c["areas"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                (
                    g["name"].as_str().unwrap(),
                    g["reason"].as_str().unwrap(),
                    g["climbs"].as_array().unwrap().len(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                ("4. Flatiron", "photo", 0),
                ("05: Pedestal Buttress", "nearby", 1),
                ("12: Far Wall", "nearby", 1)
            ]
        );
        assert!(c["areas"][1]["distance_m"].as_f64().unwrap() < 40.0);
        let (_, s) = call(&f.app, "GET", "/api/climbs?q=pedestal", None).await;
        assert_eq!(s[0]["name"], "Pedestal Route");
        // The whole list, for searching on the phone with no signal.
        let (_, all) = call(&f.app, "GET", "/api/climbs/all", None).await;
        let names: Vec<&str> = all["climbs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"Pedestal Route"), "{names:?}");
        assert!(names.windows(2).all(|w| w[0] <= w[1]), "sorted by name");
        // Each climb names its area, and that area is in the list with its place.
        let pedestal = all["climbs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "Pedestal Route")
            .unwrap();
        let area = all["areas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == pedestal["area_uuid"])
            .expect("the climb's area is listed");
        assert!(area["name"].is_string() && area.get("lat").is_some());
    }

    #[tokio::test]
    async fn unknown_photo_is_404_and_page_is_served() {
        let f = fixture();
        let (s, _) = call(&f.app, "GET", "/api/photos/nope/annotation", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let res = f
            .app
            .clone()
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    async fn save_one_line(f: &Fixture, name: &str) -> (StatusCode, serde_json::Value) {
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sidecar = a["sidecar"].clone();
        sidecar["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": name,
            "points": [[0.4, 0.9], [0.45, 0.3]]
        }]);
        call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sidecar.to_string()),
        )
        .await
    }

    fn history(f: &Fixture) -> Vec<String> {
        let dir = f.annotations.join(HISTORY_DIR);
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .map(|e| std::fs::read_to_string(e.path()).unwrap())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[tokio::test]
    async fn without_history_nothing_extra_is_written() {
        let f = fixture();
        save_one_line(&f, "Big Flat Iron").await;
        save_one_line(&f, "Big Flat Iron").await;
        assert!(!f.annotations.join(HISTORY_DIR).exists());
    }

    #[tokio::test]
    async fn with_history_each_save_keeps_the_previous_version() {
        let f = fixture_with(State::with_history);
        // The first save has nothing to keep.
        let (s, _) = save_one_line(&f, "First Name").await;
        assert_eq!(s, StatusCode::OK);
        assert!(history(&f).is_empty());
        save_one_line(&f, "Second Name").await;
        save_one_line(&f, "Third Name").await;
        let h = history(&f);
        assert_eq!(
            h.len(),
            2,
            "two earlier versions kept, even within one second"
        );
        assert!(h.iter().any(|t| t.contains("First Name")));
        assert!(h.iter().any(|t| t.contains("Second Name")));
        let now = std::fs::read_to_string(f.annotations.join("flat_1.json")).unwrap();
        assert!(now.contains("Third Name"));
        // History files are not sidecars the photo list or checker should see.
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn save_hook_runs_after_a_good_save_only() {
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let s2 = seen.clone();
        let f = fixture_with(move |st| {
            st.with_on_save(Arc::new(move |id, path, sidecar| {
                assert!(path.exists());
                s2.lock()
                    .unwrap()
                    .push((id, sidecar.lines[0].climb_name.clone()));
            }))
        });
        let (s, _) = save_one_line(&f, "Big Flat Iron").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("flat_1".to_string(), "Big Flat Iron".to_string())]
        );
        // A refused save doesn't call it.
        let (s, _) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some("{not json".into()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn mounts_under_a_prefix_and_the_page_uses_relative_paths() {
        let f = fixture();
        let st = State::load(&f._dir.path().join("field"), &f.annotations, None).unwrap();
        let app: Router = app_at(Arc::new(st), "/desk");
        for uri in [
            "/desk/",
            "/desk/desk.js",
            "/desk/desk.css",
            "/desk/api/photos",
        ] {
            let res = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{uri}");
        }
        let res = app
            .clone()
            .oneshot(Request::get("/api/photos").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        // Absolute paths would escape the prefix.
        for needle in ["\"/api/", "'/api/", "`/api/", "src=\"/", "href=\"/"] {
            assert!(!DESK_JS.contains(needle), "desk.js has {needle}");
            assert!(!INDEX_HTML.contains(needle), "index.html has {needle}");
        }
    }
}
