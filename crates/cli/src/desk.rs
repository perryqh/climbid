//! `crag-sight desk`: a local web server for drawing route lines on reference photos.
//!
//! All reading, checking and writing of sidecars happens here. The page in
//! `web/` only handles pointer input and draws the overlay.

use anyhow::{Context, Result};
use axum::extract::{Path as UrlPath, Query, State as AxState};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use crag_sight_topo::folder::{self, Folder, PhotoEntry};
use crag_sight_topo::format::Sidecar;
use crag_sight_topo::pack::{Climb, Pack, sort_left_to_right};
use crag_sight_topo::photo::PhotoFacts;
use crag_sight_topo::validate::{self, Issue, Level};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const INDEX_HTML: &str = include_str!("../web/index.html");
const DESK_JS: &str = include_str!("../web/desk.js");
const DESK_CSS: &str = include_str!("../web/desk.css");

pub struct State {
    folder: Folder,
    annotations: PathBuf,
    pack: Option<Pack>,
    /// Photo facts by id. Reading one hashes a 5 MB file, so keep them.
    facts: Mutex<HashMap<String, PhotoFacts>>,
}

impl State {
    pub fn load(photos: &Path, annotations: &Path, pack: Option<&Path>) -> Result<Self> {
        let mut folder = Folder::open(photos)?;
        let pack = pack.map(Pack::open).transpose()?;
        if let Some(pack) = &pack {
            fill_missing_areas(&mut folder, pack);
        }
        std::fs::create_dir_all(annotations)
            .with_context(|| format!("creating {}", annotations.display()))?;
        Ok(Self {
            folder,
            annotations: annotations.to_path_buf(),
            pack,
            facts: Mutex::default(),
        })
    }

    fn entry(&self, id: &str) -> Result<&PhotoEntry, ApiError> {
        self.folder
            .photos
            .get(id)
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
    let n = state.folder.photos.len();
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .with_context(|| format!("listening on {host}:{port}"))?;
    println!(
        "crag-sight desk: {n} photos from {}, sidecars in {}{}",
        state.folder.root.display(),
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

pub fn app(state: Arc<State>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    INDEX_HTML,
                )
            }),
        )
        .route(
            "/desk.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], DESK_JS) }),
        )
        .route(
            "/desk.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], DESK_CSS) }),
        )
        .route("/api/photos", get(list_photos))
        .route("/api/photos/{id}/image", get(photo_image))
        .route(
            "/api/photos/{id}/annotation",
            get(get_annotation).put(put_annotation),
        )
        .route("/api/photos/{id}/climbs", get(photo_climbs))
        .route("/api/climbs", get(search_climbs))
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
    let rows = st
        .folder
        .photos
        .values()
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
    let entry = st.entry(&id)?;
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
    let entry = st.entry(&id)?;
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
    let entry = st.entry(&id)?;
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
    folder::write_atomic(&path, &sidecar.to_json_pretty()).map_err(ApiError::internal)?;
    Ok((
        StatusCode::OK,
        Json(SaveOut {
            saved: true,
            issues,
            sidecar: Some(sidecar),
        }),
    ))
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

#[derive(Serialize)]
struct PhotoClimbs {
    area_name: Option<String>,
    /// Climbs Edit Mode tagged on this photo, left to right where OpenBeta knows the order.
    tagged: Vec<ClimbOut>,
    /// Other climbs in the photo's area (needs --pack).
    area: Vec<ClimbOut>,
}

async fn photo_climbs(
    AxState(st): Shared,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<PhotoClimbs>, ApiError> {
    let entry = st.entry(&id)?;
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
    let seen: HashSet<String> = tagged.iter().map(|c| c.uuid.clone()).collect();
    let area = match (&st.pack, &entry.area) {
        (Some(pack), Some(a)) => pack
            .climbs_within(&a.uuid)
            .into_iter()
            .filter(|c| !seen.contains(&c.uuid))
            .map(ClimbOut::from)
            .collect(),
        _ => vec![],
    };
    Ok(Json(PhotoClimbs {
        area_name: entry.area.as_ref().map(|a| a.name.clone()),
        tagged,
        area,
    }))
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
    for t in st.folder.photos.values().flat_map(|p| &p.tagged_climbs) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use crag_sight_topo::pack::testing as pk;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        app: Router,
        annotations: PathBuf,
    }

    /// A field dump with one sideways photo (orientation 6) tagged with two Flatiron climbs.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("field");
        std::fs::create_dir_all(photos.join("files/photos")).unwrap();
        std::fs::write(
            photos.join("files/photos/flat_1.jpg"),
            crag_sight_topo::photo::testing::jpeg(40, 30, Some(6)),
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
        let state = State::load(&photos, &annotations, Some(&pack)).unwrap();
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
        assert_eq!(c["area"], serde_json::json!([]));
        let (_, s) = call(&f.app, "GET", "/api/climbs?q=pedestal", None).await;
        assert_eq!(s[0]["name"], "Pedestal Route");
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
}
