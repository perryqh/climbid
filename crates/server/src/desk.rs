//! `climbid-engine desk`: a local web server for drawing route lines on reference photos.
//!
//! All reading, checking and writing of sidecars happens here. The page in
//! `web/` only handles pointer input and draws the overlay.

use crate::auth::Crags;
use anyhow::{Context, Result};
use axum::Extension;
use axum::extract::{Path as UrlPath, Query, State as AxState};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use climbid_engine_topo::folder::{self, Folder, PhotoEntry};
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::{Climb, Pack, sort_left_to_right};
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::validate::{self, Issue, Level};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

pub const INDEX_HTML: &str = include_str!("../web/index.html");
pub const DESK_JS: &str = include_str!("../web/desk.js");
pub const DESK_CSS: &str = include_str!("../web/desk.css");

/// Called after each successful save with the photo's id, its file and the saved
/// sidecar. The server uses it to swap the reference into the live index.
pub type SaveHook = Arc<dyn Fn(String, PathBuf, Sidecar) + Send + Sync>;

/// Called after a photo is deleted, with its id. The server uses it to drop the
/// reference from the live index.
pub type RemoveHook = Arc<dyn Fn(String) + Send + Sync>;

/// Called after a save on the desk itself changed lines, with the photo's id and
/// the climbs whose lines changed. The server uses it to redraw those climbs on
/// the wall's other reference photos (canonical lines).
pub type EditHook = Arc<dyn Fn(String, Vec<String>) + Send + Sync>;

/// Where earlier versions of each sidecar go, inside the annotations folder.
pub const HISTORY_DIR: &str = ".history";

/// Where deleted photos' records (and their sidecars) go, inside the annotations
/// folder: `<id>.json`. The photo file itself stays where it is, so a delete can
/// be undone with every line intact. Inside a dot folder, so `check`, `seed.sh`
/// and the other readers of `<annotations>/*.json` never take it for a sidecar.
pub const TRASH_DIR: &str = ".desk/trash";

/// Display names given on the desk, by photo id, inside the annotations folder.
pub const NAMES_FILE: &str = ".desk/names.json";

/// Areas set on the desk, by photo id, inside the annotations folder. They win
/// over the area a photo was tagged with or that was worked out for it.
pub const AREAS_FILE: &str = ".desk/areas.json";

/// The longest display name, in characters.
pub const MAX_NAME_CHARS: usize = 80;

/// Who made a change, when the desk is behind sign-in. The server's guard sets it.
#[derive(Clone, Debug)]
pub struct Actor(pub String);

/// Which photos the signed-in editor may see and change, by their area. The
/// server's guard sets it; without it (the local desk) every photo is open.
#[derive(Clone, Debug)]
pub struct Scope(pub Crags);

fn crags(scope: Option<Extension<Scope>>) -> Crags {
    scope.map_or(Crags::All, |Extension(Scope(c))| c)
}

/// How a photo's area was found, for the desk to show.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AreaFrom {
    /// Tagged with it when the photo was taken.
    Tagged,
    /// The area of a climb tagged on it.
    Climbs,
    /// The area of a climb drawn on it.
    Lines,
    /// The formation nearest where the photo was taken.
    Gps,
    /// Set on the desk.
    Desk,
}

/// Photo areas: what was worked out for each photo, and what the desk set.
#[derive(Default)]
struct AreaBook {
    /// Worked out from tags, climbs, lines or GPS, by photo id.
    found: HashMap<String, (folder::Tag, AreaFrom)>,
    /// Set on the desk, by photo id, as saved in [`AREAS_FILE`].
    set: BTreeMap<String, String>,
}

/// A deleted photo's record in [`TRASH_DIR`].
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Trashed {
    id: String,
    deleted_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted_by: Option<String>,
    /// The sidecar as it was, byte for byte, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidecar: Option<String>,
}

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
    on_remove: Option<RemoveHook>,
    /// Set once the server around this desk exists.
    on_edit: Mutex<Option<EditHook>>,
    /// Deleted photos, by id: off the list and out of matching, kept for a restore.
    trash: RwLock<BTreeMap<String, (PhotoEntry, Trashed)>>,
    /// Display names by id, as saved in [`NAMES_FILE`].
    names: RwLock<BTreeMap<String, String>>,
    /// Where each photo's area came from. Each entry's `area` is the result.
    areas: RwLock<AreaBook>,
    /// One sidecar, name or delete change at a time, so a save can't bring back a
    /// sidecar that a delete has just moved away.
    writes: Mutex<()>,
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
        std::fs::create_dir_all(annotations)
            .with_context(|| format!("creating {}", annotations.display()))?;
        let mut book = AreaBook {
            set: read_areas(annotations)?,
            ..Default::default()
        };
        for entry in folder.photos.values_mut() {
            let sidecar = read_sidecar_at(annotations, &entry.id).ok().flatten();
            book.place(entry, pack.as_ref(), sidecar.as_ref());
        }
        let mut trash = BTreeMap::new();
        for t in read_trash(annotations)? {
            if let Some(entry) = folder.photos.remove(&t.id) {
                trash.insert(t.id.clone(), (entry, t));
            }
        }
        Ok(Self {
            folder: RwLock::new(folder),
            annotations: annotations.to_path_buf(),
            pack,
            facts: Mutex::default(),
            keep_history: false,
            on_save: None,
            on_remove: None,
            trash: RwLock::new(trash),
            names: RwLock::new(read_names(annotations)?),
            areas: RwLock::new(book),
            writes: Mutex::default(),
            on_edit: Mutex::default(),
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

    /// Sets (or replaces) the hook for lines changed by a desk save.
    pub fn set_on_edit(&self, hook: EditHook) {
        *self.on_edit.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn with_on_remove(mut self, hook: RemoveHook) -> Self {
        self.on_remove = Some(hook);
        self
    }

    pub fn photo_count(&self) -> usize {
        self.folder().photos.len()
    }

    fn folder(&self) -> std::sync::RwLockReadGuard<'_, Folder> {
        self.folder.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a newly captured photo, so the desk lists it straight away. With no
    /// area of its own, the pack finds one from its climbs or where it was taken.
    pub fn add_photo(&self, mut entry: PhotoEntry) {
        // A retried upload of a photo someone has since deleted stays deleted.
        if self.is_deleted(&entry.id) {
            return;
        }
        let sidecar = self.read_sidecar(&entry.id).ok().flatten();
        self.areas_mut()
            .place(&mut entry, self.pack.as_ref(), sidecar.as_ref());
        let mut f = self.folder.write().unwrap_or_else(|e| e.into_inner());
        f.photos.insert(entry.id.clone(), entry);
    }

    /// Whether a photo with this id is on the desk.
    pub fn has_photo(&self, id: &str) -> bool {
        self.folder().photos.contains_key(id)
    }

    /// Whether a photo with this id is in the trash.
    pub fn is_deleted(&self, id: &str) -> bool {
        self.trash
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(id)
    }

    fn areas_mut(&self) -> std::sync::RwLockWriteGuard<'_, AreaBook> {
        self.areas.write().unwrap_or_else(|e| e.into_inner())
    }

    fn area_from(&self, id: &str) -> Option<AreaFrom> {
        let b = self.areas.read().unwrap_or_else(|e| e.into_inner());
        if b.set.contains_key(id) {
            return Some(AreaFrom::Desk);
        }
        b.found.get(id).map(|(_, f)| *f)
    }

    /// The area of something not on the desk yet (a capture, a suggestion): the
    /// one it was tagged with, else a tagged or drawn climb's, else the
    /// formation nearest `gps`.
    pub fn area_for(
        &self,
        area: Option<&str>,
        climbs: &[&str],
        gps: Option<[f64; 2]>,
    ) -> Option<String> {
        if let Some(a) = area {
            return Some(a.to_string());
        }
        let pack = self.pack.as_ref()?;
        climbs
            .iter()
            .find_map(|c| pack.climbs.get(*c))
            .map(|c| c.area_uuid.clone())
            .or_else(|| nearest_area(pack, gps?))
    }

    /// The photo, if `crags` covers it. A photo outside them is refused, not
    /// hidden: the desk only lists the ones inside.
    fn entry_in(&self, id: &str, crags: &Crags) -> Result<PhotoEntry, ApiError> {
        let entry = self.entry(id)?;
        self.check_area(&entry, crags)?;
        Ok(entry)
    }

    fn check_area(&self, entry: &PhotoEntry, crags: &Crags) -> Result<(), ApiError> {
        let area = entry.area.as_ref().map(|a| a.uuid.as_str());
        if crags.allows(self.pack.as_ref(), area) {
            return Ok(());
        }
        Err(ApiError::forbidden(match &entry.area {
            Some(a) => format!(
                "{} is in {}, which isn't one of your crags",
                entry.id, a.name
            ),
            None => format!("{} has no area yet; a super admin can set one", entry.id),
        }))
    }

    fn lock_writes(&self) -> std::sync::MutexGuard<'_, ()> {
        self.writes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn name(&self, id: &str) -> Option<String> {
        self.names
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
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
        read_sidecar_at(&self.annotations, id)
    }
}

fn read_sidecar_at(annotations: &Path, id: &str) -> Result<Option<Sidecar>, String> {
    let path = folder::sidecar_path(annotations, id);
    match std::fs::read_to_string(&path) {
        Ok(text) => Sidecar::from_json(&text)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn area_tag(pack: Option<&Pack>, uuid: &str) -> folder::Tag {
    folder::Tag {
        uuid: uuid.to_string(),
        name: pack
            .and_then(|p| p.areas.get(uuid))
            .map_or_else(|| uuid.to_string(), |a| a.name.clone()),
    }
}

impl AreaBook {
    /// Works out `entry`'s area and sets it: the area set on the desk, else the
    /// one it was tagged with, else (with a pack) the area of its first known
    /// tagged climb, then of its first known drawn climb, then the formation
    /// nearest where it was taken (within [`NEAREST_AREA_M`]). Many Edit Mode
    /// photos are tagged with climbs but no area.
    fn place(&mut self, entry: &mut PhotoEntry, pack: Option<&Pack>, sidecar: Option<&Sidecar>) {
        let found = match (self.found.get(&entry.id), &entry.area) {
            // Placed before: keep what was found then, not what the desk set since.
            (Some(f), _) => Some(f.clone()),
            (None, Some(a)) => Some((a.clone(), AreaFrom::Tagged)),
            (None, None) => pack.and_then(|p| infer_area(p, entry, sidecar)),
        };
        match &found {
            Some(f) => self.found.insert(entry.id.clone(), f.clone()),
            None => self.found.remove(&entry.id),
        };
        entry.area = match self.set.get(&entry.id) {
            Some(uuid) => Some(area_tag(pack, uuid)),
            None => found.map(|(t, _)| t),
        };
    }
}

fn infer_area(
    pack: &Pack,
    entry: &PhotoEntry,
    sidecar: Option<&Sidecar>,
) -> Option<(folder::Tag, AreaFrom)> {
    let of_climb = |uuid: &str| pack.climbs.get(uuid).map(|c| c.area_uuid.clone());
    let gps = entry
        .capture
        .as_ref()
        .and_then(|c| c.lat.zip(c.lng))
        .map(|(a, b)| [a, b])
        .or_else(|| sidecar.and_then(|s| s.photo.gps));
    let (uuid, from) = entry
        .tagged_climbs
        .iter()
        .find_map(|t| of_climb(&t.uuid))
        .map(|a| (a, AreaFrom::Climbs))
        .or_else(|| {
            sidecar?
                .lines
                .iter()
                .find_map(|l| of_climb(&l.climb_uuid))
                .map(|a| (a, AreaFrom::Lines))
        })
        .or_else(|| nearest_area(pack, gps?).map(|a| (a, AreaFrom::Gps)))?;
    Some((area_tag(Some(pack), &uuid), from))
}

fn read_areas(annotations: &Path) -> Result<BTreeMap<String, String>> {
    let path = annotations.join(AREAS_FILE);
    match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The records in `<annotations>/.trash/`, sorted by id.
fn read_trash(annotations: &Path) -> Result<Vec<Trashed>> {
    let dir = annotations.join(TRASH_DIR);
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
    };
    for e in entries {
        let path = e?.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let t: Trashed =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        out.push(t);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn trash_path(annotations: &Path, id: &str) -> PathBuf {
    annotations.join(TRASH_DIR).join(format!("{id}.json"))
}

/// Ids of the photos deleted on the desk. The server leaves them out of the
/// index it builds at start-up.
pub fn deleted_ids(annotations: &Path) -> Result<HashSet<String>> {
    Ok(read_trash(annotations)?.into_iter().map(|t| t.id).collect())
}

fn read_names(annotations: &Path) -> Result<BTreeMap<String, String>> {
    let path = annotations.join(NAMES_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// A display name as typed, trimmed. Empty means no name. Too long or with
/// control characters is refused.
fn clean_name(raw: &str) -> Result<Option<String>, String> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Ok(None);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("a name has at most {MAX_NAME_CHARS} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("a name can't have control characters".into());
    }
    Ok(Some(name))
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
        .route(&at("/api/photos/{id}/name"), put(put_name))
        .route(&at("/api/photos/{id}/area"), put(put_area))
        .route(&at("/api/areas"), get(list_areas))
        .route(&at("/api/photos/{id}"), axum::routing::delete(delete_photo))
        .route(&at("/api/trash"), get(list_trash))
        .route(&at("/api/trash/{id}/restore"), post(restore_photo))
        .route(&at("/api/climbs"), get(search_climbs))
        .route(&at("/api/climbs/all"), get(all_climbs))
        .with_state(state)
}

pub struct ApiError(StatusCode, String);

impl ApiError {
    fn not_found(m: String) -> Self {
        Self(StatusCode::NOT_FOUND, m)
    }
    fn forbidden(m: String) -> Self {
        Self(StatusCode::FORBIDDEN, m)
    }
    fn unprocessable(m: impl Into<String>) -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, m.into())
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
    /// The name given on the desk, if any.
    name: Option<String>,
    /// How its area was found, when it has one.
    area_from: Option<AreaFrom>,
    /// "none" (no sidecar), "ok", "warnings" or "invalid".
    status: &'static str,
    lines: usize,
}

/// The photos in the editor's crags.
async fn list_photos(AxState(st): Shared, scope: Option<Extension<Scope>>) -> Json<Vec<PhotoRow>> {
    let crags = crags(scope);
    let photos: Vec<PhotoEntry> = st
        .folder()
        .photos
        .values()
        .filter(|e| st.check_area(e, &crags).is_ok())
        .cloned()
        .collect();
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
                name: st.name(&entry.id),
                area_from: entry.area.as_ref().and(st.area_from(&entry.id)),
                status,
                lines,
            }
        })
        .collect();
    Json(rows)
}

async fn photo_image(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    let entry = &st.entry_in(&id, &crags(scope))?;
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
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<AnnotationOut>, ApiError> {
    let entry = &st.entry_in(&id, &crags(scope))?;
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
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<(StatusCode, Json<SaveOut>), ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let sidecar = match Sidecar::from_json(&body) {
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
    let before = st.read_sidecar(&id).ok().flatten();
    match st.save_sidecar(&id, sidecar) {
        Ok(Ok((sidecar, issues))) => {
            let changed = changed_climbs(before.as_ref(), &sidecar);
            let hook = st.on_edit.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(hook) = hook
                && !changed.is_empty()
            {
                hook(id.clone(), changed);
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
        Ok(Err(issues)) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(SaveOut {
                saved: false,
                issues,
                sidecar: None,
            }),
        )),
        Err(e) => Err(e),
    }
}

/// Climbs drawn (two points or more) in `after` whose line is new or moved since
/// `before`. A name, note or start/end change alone doesn't count.
fn changed_climbs(before: Option<&Sidecar>, after: &Sidecar) -> Vec<String> {
    after
        .lines
        .iter()
        .filter(|l| l.points.len() >= 2)
        .filter(|l| {
            !before.is_some_and(|b| {
                b.lines.iter().any(|o| {
                    o.climb_uuid == l.climb_uuid && o.points == l.points && o.hidden == l.hidden
                })
            })
        })
        .map(|l| l.climb_uuid.clone())
        .collect()
}

impl State {
    /// Checks and saves `sidecar` for photo `id`, as a desk save does: stamps the
    /// photo's hash and the time, keeps the previous version, and tells the live
    /// index. `Ok(Err(issues))`: refused, nothing written.
    #[allow(clippy::type_complexity)]
    fn save_sidecar(
        &self,
        id: &str,
        mut sidecar: Sidecar,
    ) -> Result<Result<(Sidecar, Vec<Issue>), Vec<Issue>>, ApiError> {
        let entry = &self.entry(id)?;
        let facts = self.facts(entry)?;
        sidecar.photo.sha256 = Some(facts.sha256.clone());
        sidecar.updated_at = folder::now_rfc3339();
        // The desk's area for the photo is the one its sidecar carries.
        if let Some(a) = &entry.area {
            sidecar.photo.area_uuid = Some(a.uuid.clone());
        }
        let ctx = validate::Context {
            file_stem: Some(id),
            photo: Some(&facts),
            pack: self.pack.as_ref(),
        };
        let issues = validate::validate(&sidecar, &ctx);
        if validate::has_errors(&issues) {
            return Ok(Err(issues));
        }
        let path = folder::sidecar_path(&self.annotations, id);
        let _w = self.lock_writes();
        // Deleted while this save was being checked: don't bring its sidecar back.
        self.entry(id)?;
        if self.keep_history {
            keep_previous(&self.annotations, id, &path).map_err(ApiError::internal)?;
        }
        folder::write_atomic(&path, &sidecar.to_json_pretty()).map_err(ApiError::internal)?;
        // A photo with no area may get one from the climbs just drawn on it.
        if entry.area.is_none()
            && let Some(pack) = &self.pack
            && let Some((tag, from)) = infer_area(pack, entry, Some(&sidecar))
        {
            self.areas_mut()
                .found
                .insert(id.to_string(), (tag.clone(), from));
            if let Some(e) = self
                .folder
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .photos
                .get_mut(id)
            {
                e.area = Some(tag.clone());
            }
            sidecar.photo.area_uuid = Some(tag.uuid);
            folder::write_atomic(&path, &sidecar.to_json_pretty()).map_err(ApiError::internal)?;
        }
        if let Some(hook) = &self.on_save {
            hook(id.to_string(), entry.path.clone(), sidecar.clone());
        }
        Ok(Ok((sidecar, issues)))
    }

    /// Saves lines for a photo from outside the desk (an approved or admin
    /// suggestion): the photo's own template with these `lines`. `Ok(Err(issues))`
    /// when they don't pass the checks; nothing is written then.
    pub fn save_lines(
        &self,
        id: &str,
        lines: Vec<climbid_engine_topo::format::Line>,
    ) -> Result<Result<Vec<Issue>, Vec<Issue>>, String> {
        let entry = self.entry(id).map_err(|e| e.1)?;
        let facts = self.facts(&entry).map_err(|e| e.1)?;
        let mut sidecar = match self.read_sidecar(id) {
            Ok(Some(s)) => s,
            _ => folder::template(&entry, &facts),
        };
        sidecar.lines = lines;
        match self.save_sidecar(id, sidecar) {
            Ok(Ok((_, issues))) => Ok(Ok(issues)),
            Ok(Err(issues)) => Ok(Err(issues)),
            Err(e) => Err(e.1),
        }
    }

    /// The saved sidecar of photo `id`, if it has a readable one.
    pub fn sidecar(&self, id: &str) -> Option<Sidecar> {
        self.read_sidecar(id).ok().flatten()
    }

    /// The file of photo `id`, while it's on the desk.
    pub fn photo_path(&self, id: &str) -> Option<PathBuf> {
        self.folder().photos.get(id).map(|e| e.path.clone())
    }

    /// Checks `lines` as a sidecar for a photo that isn't on the desk yet.
    pub fn check_lines(
        &self,
        photo: climbid_engine_topo::format::Photo,
        facts: &PhotoFacts,
        lines: Vec<climbid_engine_topo::format::Line>,
    ) -> Vec<Issue> {
        let id = photo.id.clone();
        let mut s = Sidecar::new(photo, folder::now_rfc3339());
        s.lines = lines;
        let ctx = validate::Context {
            file_stem: Some(&id),
            photo: Some(facts),
            pack: self.pack.as_ref(),
        };
        validate::validate(&s, &ctx)
    }

    /// The climb lists for a photo that isn't on the desk: the climbs already on
    /// it, then by formation, as `GET api/photos/{id}/climbs` gives them. With no
    /// `area`, the formation nearest `gps` (within [`NEAREST_AREA_M`]) stands in.
    pub fn climbs_for(
        &self,
        area: Option<&str>,
        gps: Option<[f64; 2]>,
        on_photo: &[String],
    ) -> PhotoClimbs {
        let Some(pack) = &self.pack else {
            return PhotoClimbs {
                area_name: None,
                tagged: vec![],
                areas: vec![],
            };
        };
        let area = area
            .filter(|a| pack.areas.contains_key(*a))
            .map(str::to_string)
            .or_else(|| nearest_area(pack, gps?));
        let mut tagged: Vec<&Climb> = on_photo.iter().filter_map(|u| pack.climbs.get(u)).collect();
        sort_left_to_right(&mut tagged);
        let tagged: Vec<ClimbOut> = tagged.into_iter().map(ClimbOut::from).collect();
        let areas = groups(pack, area.as_deref(), gps, on_photo, &tagged);
        PhotoClimbs {
            area_name: area
                .as_deref()
                .and_then(|a| pack.areas.get(a))
                .map(|a| a.name.clone()),
            tagged,
            areas,
        }
    }

    /// Climbs by name, as the desk's search gives them. Empty with no pack.
    pub fn search(&self, q: &str) -> Vec<ClimbOut> {
        self.pack
            .as_ref()
            .map(|p| p.search(q, 30).into_iter().map(ClimbOut::from).collect())
            .unwrap_or_default()
    }
}

/// How far from a photo a formation can be and still be offered as its own.
pub const NEAREST_AREA_M: f64 = 400.0;

/// The formation holding climbs whose position is nearest `gps`, within [`NEAREST_AREA_M`].
fn nearest_area(pack: &Pack, gps: [f64; 2]) -> Option<String> {
    pack.areas
        .values()
        .filter_map(|a| {
            let d = climbid_engine_topo::pack::metres(gps, [a.lat?, a.lng?]);
            (d <= NEAREST_AREA_M).then_some((a, d))
        })
        .filter(|(a, _)| pack.climbs.values().any(|c| c.area_uuid == a.uuid))
        .min_by(|x, y| x.1.total_cmp(&y.1).then(x.0.uuid.cmp(&y.0.uuid)))
        .map(|(a, _)| a.uuid.clone())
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

#[derive(Deserialize)]
struct NameIn {
    /// The new name; empty or missing clears it.
    #[serde(default)]
    name: Option<String>,
}

#[derive(Serialize)]
struct NameOut {
    id: String,
    name: Option<String>,
}

/// Gives a photo a display name for the desk list, or clears it. The photo's
/// id, file and sidecar don't change, so matching and lines are untouched.
async fn put_name(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<NameOut>, ApiError> {
    let input: NameIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let name = clean_name(input.name.as_deref().unwrap_or("")).map_err(ApiError::unprocessable)?;
    let _w = st.lock_writes();
    st.entry_in(&id, &crags(scope))?;
    let mut names = st.names.write().unwrap_or_else(|e| e.into_inner());
    let mut next = names.clone();
    match &name {
        Some(n) => next.insert(id.clone(), n.clone()),
        None => next.remove(&id),
    };
    let text = serde_json::to_string_pretty(&next).map_err(ApiError::internal)?;
    folder::write_atomic(&st.annotations.join(NAMES_FILE), &text).map_err(ApiError::internal)?;
    *names = next;
    Ok(Json(NameOut { id, name }))
}

#[derive(Serialize)]
struct DeleteOut {
    id: String,
    deleted_at: String,
}

/// Moves a photo to the trash: off the desk and out of matching straight away.
/// Its sidecar moves into the trash record and the photo file stays put, so
/// [`restore_photo`] brings it all back.
async fn delete_photo(
    AxState(st): Shared,
    actor: Option<Extension<Actor>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<DeleteOut>, ApiError> {
    let _w = st.lock_writes();
    let entry = st.entry_in(&id, &crags(scope))?;
    let sidecar_path = folder::sidecar_path(&st.annotations, &id);
    let sidecar = match std::fs::read_to_string(&sidecar_path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(ApiError::internal(e)),
    };
    let record = Trashed {
        id: id.clone(),
        deleted_at: folder::now_rfc3339(),
        deleted_by: actor.map(|Extension(Actor(who))| who),
        sidecar,
    };
    // The record (with the sidecar in it) lands first, then the sidecar goes.
    let text = serde_json::to_string_pretty(&record).map_err(ApiError::internal)?;
    folder::write_atomic(&trash_path(&st.annotations, &id), &text).map_err(ApiError::internal)?;
    if record.sidecar.is_some() {
        std::fs::remove_file(&sidecar_path).map_err(ApiError::internal)?;
    }
    st.folder
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .photos
        .remove(&id);
    let deleted_at = record.deleted_at.clone();
    st.trash
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), (entry, record));
    if let Some(hook) = &st.on_remove {
        hook(id.clone());
    }
    eprintln!("desk: deleted {id}");
    Ok(Json(DeleteOut { id, deleted_at }))
}

#[derive(Serialize)]
struct TrashRow {
    #[serde(flatten)]
    entry: PhotoEntry,
    name: Option<String>,
    deleted_at: String,
    deleted_by: Option<String>,
    /// Lines in the kept sidecar.
    lines: usize,
}

/// Deleted photos in the editor's crags, most recently deleted first.
async fn list_trash(AxState(st): Shared, scope: Option<Extension<Scope>>) -> Json<Vec<TrashRow>> {
    let crags = crags(scope);
    let mut rows: Vec<TrashRow> = st
        .trash
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|(entry, _)| st.check_area(entry, &crags).is_ok())
        .map(|(entry, t)| TrashRow {
            entry: entry.clone(),
            name: st.name(&entry.id),
            deleted_at: t.deleted_at.clone(),
            deleted_by: t.deleted_by.clone(),
            lines: t
                .sidecar
                .as_deref()
                .and_then(|s| Sidecar::from_json(s).ok())
                .map_or(0, |s| s.lines.len()),
        })
        .collect();
    rows.sort_by(|a, b| {
        b.deleted_at
            .cmp(&a.deleted_at)
            .then_with(|| a.entry.id.cmp(&b.entry.id))
    });
    Json(rows)
}

/// Brings a deleted photo back to the desk with its sidecar, and back into
/// matching if it has lines.
async fn restore_photo(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<NameOut>, ApiError> {
    let _w = st.lock_writes();
    let Some((entry, record)) = st
        .trash
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
    else {
        return Err(ApiError::not_found(format!("no deleted photo {id}")));
    };
    st.check_area(&entry, &crags(scope))?;
    let sidecar_path = folder::sidecar_path(&st.annotations, &id);
    if let Some(text) = &record.sidecar {
        folder::write_atomic(&sidecar_path, text).map_err(ApiError::internal)?;
    }
    std::fs::remove_file(trash_path(&st.annotations, &id)).map_err(ApiError::internal)?;
    st.trash
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    st.folder
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .photos
        .insert(id.clone(), entry.clone());
    if let (Some(hook), Some(Ok(sidecar))) = (
        &st.on_save,
        record.sidecar.as_deref().map(Sidecar::from_json),
    ) {
        hook(id.clone(), entry.path.clone(), sidecar);
    }
    eprintln!("desk: restored {id}");
    Ok(Json(NameOut {
        name: st.name(&id),
        id,
    }))
}

#[derive(Deserialize)]
struct AreaIn {
    /// An OpenBeta area uuid; null or missing goes back to the area worked out
    /// for the photo.
    #[serde(default)]
    area_uuid: Option<String>,
}

#[derive(Serialize)]
struct AreaOut {
    id: String,
    area: Option<folder::Tag>,
    area_from: Option<AreaFrom>,
}

/// Sets the area a photo is in (needs the pack), or with `null` goes back to the
/// one worked out for it. A crag admin can only move a photo between their own
/// crags. The sidecar, if any, is saved again with the new `area_uuid` (keeping
/// its previous version), so identify names the new wall.
async fn put_area(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<AreaOut>, ApiError> {
    let input: AreaIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let crags = crags(scope);
    let Some(pack) = &st.pack else {
        return Err(ApiError::unprocessable(
            "areas come from the pack, and this desk has none",
        ));
    };
    let area = match input.area_uuid.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(a) if pack.areas.contains_key(a) => Some(a.to_string()),
        Some(a) => return Err(ApiError::unprocessable(format!("no area {a} in the pack"))),
    };
    {
        let _w = st.lock_writes();
        let mut entry = st.entry_in(&id, &crags)?;
        let mut next = st
            .areas
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .set
            .clone();
        match &area {
            Some(a) => next.insert(id.clone(), a.clone()),
            None => next.remove(&id),
        };
        let mut book = st.areas_mut();
        let found = book.found.get(&id).map(|(t, _)| t.clone());
        entry.area = match &area {
            Some(a) => Some(area_tag(Some(pack), a)),
            None => found,
        };
        // Where it lands must be theirs too.
        st.check_area(&entry, &crags)?;
        let text = serde_json::to_string_pretty(&next).map_err(ApiError::internal)?;
        folder::write_atomic(&st.annotations.join(AREAS_FILE), &text)
            .map_err(ApiError::internal)?;
        book.set = next;
        drop(book);
        st.folder
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .photos
            .insert(id.clone(), entry);
    }
    if let Ok(Some(sidecar)) = st.read_sidecar(&id) {
        match st.save_sidecar(&id, sidecar)? {
            Ok(_) => {}
            Err(issues) => eprintln!("desk: {id} area set, sidecar not saved: {issues:?}"),
        }
    }
    let entry = st.entry(&id)?;
    eprintln!("desk: area of {id} set");
    Ok(Json(AreaOut {
        area_from: entry.area.as_ref().and(st.area_from(&id)),
        area: entry.area,
        id,
    }))
}

/// An area a photo can be put in, for the desk's and the people page's pickers.
#[derive(Serialize, Debug, PartialEq)]
pub struct AreaChoice {
    pub uuid: String,
    pub name: String,
    /// Its name with every area above it, top first: "East Bluff › 4. Flatiron".
    pub path: String,
}

/// Every area that holds climbs (itself or below), by path; with `crags`, only
/// the ones inside them.
pub fn area_choices(pack: &Pack, crags: &Crags) -> Vec<AreaChoice> {
    let with_climbs: HashSet<&str> = pack
        .climbs
        .values()
        .flat_map(|c| {
            let mut up = Vec::new();
            let mut cur = Some(c.area_uuid.as_str());
            while let Some(a) = cur {
                if up.len() > 64 || up.contains(&a) {
                    break;
                }
                up.push(a);
                cur = pack.areas.get(a).and_then(|x| x.parent_uuid.as_deref());
            }
            up
        })
        .collect();
    let mut out: Vec<AreaChoice> = pack
        .areas
        .values()
        .filter(|a| with_climbs.contains(a.uuid.as_str()))
        .filter(|a| crags.allows(Some(pack), Some(&a.uuid)))
        .map(|a| {
            let mut names = vec![a.name.clone()];
            let mut cur = a.parent_uuid.as_deref();
            while let Some(p) = cur.and_then(|u| pack.areas.get(u)) {
                if names.len() > 64 {
                    break;
                }
                names.push(p.name.clone());
                cur = p.parent_uuid.as_deref();
            }
            names.reverse();
            AreaChoice {
                uuid: a.uuid.clone(),
                name: a.name.clone(),
                path: names.join(" › "),
            }
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.uuid.cmp(&b.uuid)));
    out
}

/// The areas this editor can put a photo in.
async fn list_areas(AxState(st): Shared, scope: Option<Extension<Scope>>) -> Json<Vec<AreaChoice>> {
    Json(match &st.pack {
        Some(pack) => area_choices(pack, &crags(scope)),
        None => vec![],
    })
}

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct ClimbOut {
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
pub struct PhotoClimbs {
    area_name: Option<String>,
    /// Climbs Edit Mode tagged on this photo, left to right where OpenBeta knows the order.
    tagged: Vec<ClimbOut>,
    /// Other climbs, by formation: the photo's area, formations that already have a
    /// tagged or drawn climb, then the nearest neighbours (needs --pack). At Devil's
    /// Lake one photo often spans several formations.
    areas: Vec<AreaClimbs>,
}

#[derive(Serialize, Debug)]
pub struct AreaClimbs {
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
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<PhotoClimbs>, ApiError> {
    let entry = &st.entry_in(&id, &crags(scope))?;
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
    // Formations of climbs already tagged or drawn on this photo.
    let drawn: Vec<String> = st
        .read_sidecar(&entry.id)
        .ok()
        .flatten()
        .map(|s| s.lines.into_iter().map(|l| l.climb_uuid).collect())
        .unwrap_or_default();
    let gps = if entry.area.is_some() {
        st.facts(entry).ok().and_then(|f| f.gps)
    } else {
        None
    };
    groups(
        pack,
        entry.area.as_ref().map(|a| a.uuid.as_str()),
        gps,
        &drawn,
        tagged,
    )
}

/// The climb groups: the photo's `area`, formations of the `drawn` and `tagged`
/// climbs, then `area`'s nearest neighbours (from `gps` when known).
fn groups(
    pack: &Pack,
    area: Option<&str>,
    gps: Option<[f64; 2]>,
    drawn: &[String],
    tagged: &[ClimbOut],
) -> Vec<AreaClimbs> {
    let mut order: Vec<(String, &'static str, Option<f64>)> = Vec::new();
    let mut push = |uuid: &str, reason, d| {
        if pack.areas.contains_key(uuid) && !order.iter().any(|(u, _, _)| u == uuid) {
            order.push((uuid.to_string(), reason, d));
        }
    };
    if let Some(a) = area {
        push(a, "photo", None);
    }
    for uuid in tagged.iter().map(|c| &c.uuid).chain(drawn) {
        if let Some(c) = pack.climbs.get(uuid) {
            push(&c.area_uuid, "used", None);
        }
    }
    if let Some(a) = area {
        for (n, d) in pack.neighbours(a, gps, NEIGHBOURS) {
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

    fn name_body(name: &str) -> Option<String> {
        Some(serde_json::json!({ "name": name }).to_string())
    }

    #[tokio::test]
    async fn names_are_trimmed_checked_and_cleared() {
        let f = fixture();
        let long = "x".repeat(MAX_NAME_CHARS + 1);
        let refused = [
            name_body(&long),
            name_body("bad\u{7}bell"),
            Some("{not json".into()),
            Some(r#"{"name": 7}"#.into()),
        ];
        for body in refused {
            let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/name", body.clone()).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
        }
        assert!(!f.annotations.join(NAMES_FILE).exists(), "nothing written");
        let (s, _) = call(&f.app, "PUT", "/api/photos/nope/name", name_body("A")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        let exact = "é".repeat(MAX_NAME_CHARS);
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/name", name_body(&exact)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/name",
            name_body("  Big\tFlat  Iron "),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            out,
            serde_json::json!({ "id": "flat_1", "name": "Big Flat Iron" })
        );
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["name"], "Big Flat Iron");
        // Blank, or no name at all, clears it.
        for body in [name_body("   "), Some("{}".into())] {
            let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/name", body).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(out["name"], serde_json::Value::Null);
        }
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["name"], serde_json::Value::Null);
        assert_eq!(
            std::fs::read_to_string(f.annotations.join(NAMES_FILE)).unwrap(),
            "{}"
        );
    }

    #[tokio::test]
    async fn delete_and_restore_keep_the_name_and_call_the_hooks() {
        let saved = Arc::new(Mutex::new(Vec::<String>::new()));
        let removed = Arc::new(Mutex::new(Vec::<String>::new()));
        let (s2, r2) = (saved.clone(), removed.clone());
        let f = fixture_with(move |s| {
            s.with_on_save(Arc::new(move |id, _, _| s2.lock().unwrap().push(id)))
                .with_on_remove(Arc::new(move |id| r2.lock().unwrap().push(id)))
        });
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sc = a["sidecar"].clone();
        sc["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
            "points": [[0.2, 0.9], [0.3, 0.5], [0.35, 0.1]]
        }]);
        let (s, _) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sc.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/name",
            name_body("Flatiron face"),
        )
        .await;

        let (s, out) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(*removed.lock().unwrap(), ["flat_1"]);
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list, serde_json::json!([]));
        let (_, trash) = call(&f.app, "GET", "/api/trash", None).await;
        assert_eq!(trash[0]["name"], "Flatiron face");
        assert_eq!(trash[0]["lines"], 1);
        // No sign-in on the local desk, so nobody to record.
        assert!(trash[0].get("deleted_by").is_none_or(|v| v.is_null()));
        // Renaming a deleted photo is refused.
        let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/name", name_body("X")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        let (s, out) = call(&f.app, "POST", "/api/trash/flat_1/restore", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            out,
            serde_json::json!({ "id": "flat_1", "name": "Flatiron face" })
        );
        assert_eq!(
            *saved.lock().unwrap(),
            ["flat_1", "flat_1"],
            "a save, then the restore"
        );
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["name"], "Flatiron face");
        assert_eq!(list[0]["lines"], 1);
        assert!(!f.annotations.join(TRASH_DIR).join("flat_1.json").exists());
        // Names and the trash stay out of the sidecar folder's own *.json files.
        let reports = climbid_engine_topo::check::check_folder(&f.annotations, None, None).unwrap();
        let files: Vec<_> = reports.iter().map(|r| r.file.as_str()).collect();
        assert_eq!(files, ["flat_1.json"]);
    }

    #[tokio::test]
    async fn a_photo_with_no_lines_deletes_and_restores_without_a_sidecar() {
        let saved = Arc::new(Mutex::new(0));
        let s2 = saved.clone();
        let f = fixture_with(move |s| {
            s.with_on_save(Arc::new(move |_, _, _| *s2.lock().unwrap() += 1))
        });
        let (s, _) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
        assert_eq!(s, StatusCode::OK);
        let (_, trash) = call(&f.app, "GET", "/api/trash", None).await;
        assert_eq!(trash[0]["lines"], 0);
        let (s, _) = call(&f.app, "POST", "/api/trash/flat_1/restore", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!f.annotations.join("flat_1.json").exists());
        assert_eq!(*saved.lock().unwrap(), 0, "nothing for the index to load");
        let (s, _) = call(&f.app, "POST", "/api/trash/../restore", None).await;
        assert_ne!(s, StatusCode::OK);
        let (s, _) = call(&f.app, "DELETE", "/api/photos/nope", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_trash_record_for_a_photo_that_is_gone_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        let annotations = dir.path().join("annotations");
        std::fs::create_dir_all(annotations.join(TRASH_DIR)).unwrap();
        std::fs::write(
            annotations.join(TRASH_DIR).join("ghost.json"),
            r#"{"id": "ghost", "deleted_at": "2026-12-04T15:00:00Z"}"#,
        )
        .unwrap();
        let st = State::load(&photos, &annotations, None).unwrap();
        assert!(!st.is_deleted("ghost"));
        assert!(deleted_ids(&annotations).unwrap().contains("ghost"));
        // A broken record stops the start rather than quietly bringing a photo back.
        std::fs::write(annotations.join(TRASH_DIR).join("bad.json"), "{oops").unwrap();
        assert!(State::load(&photos, &annotations, None).is_err());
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
            "/desk/api/trash",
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

    // ---- Photo areas and crag admins' crags ----

    /// Five photos over the test pack: tagged with a wall, tagged with a climb
    /// (East Bluff's Pedestal), tagged with a West Bluff climb, untagged but taken
    /// at the Pedestal (its sidecar has the GPS), and one with nothing at all.
    struct Crag {
        dir: tempfile::TempDir,
        photos: PathBuf,
        annotations: PathBuf,
        pack: PathBuf,
        st: Arc<State>,
    }

    fn crag() -> Crag {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("field");
        std::fs::create_dir_all(photos.join("files/photos")).unwrap();
        for id in ["flat_1", "ped_1", "west_1", "gps_1", "none_1"] {
            std::fs::write(
                photos.join(format!("files/photos/{id}.jpg")),
                climbid_engine_topo::photo::testing::jpeg(40, 30, None),
            )
            .unwrap();
        }
        let p = |id: &str, targets: &str| {
            format!(r#"{{"localPath": "files/photos/{id}.jpg", "targets": [{targets}]}}"#)
        };
        let inv = format!(
            r#"{{"photos": [{}, {}, {}, {}, {}]}}"#,
            p(
                "flat_1",
                &format!(
                    r#"{{"uuid": "{}", "type": "area", "name": "4. Flatiron"}}"#,
                    pk::FLATIRON
                )
            ),
            p(
                "ped_1",
                &format!(
                    r#"{{"uuid": "{}", "type": "climb", "name": "Pedestal Route"}}"#,
                    pk::PEDESTAL_CLIMB
                )
            ),
            p(
                "west_1",
                &format!(
                    r#"{{"uuid": "{}", "type": "climb", "name": "Other Side"}}"#,
                    pk::WEST_CLIMB
                )
            ),
            p("gps_1", ""),
            p("none_1", ""),
        );
        std::fs::write(photos.join("inventory.json"), inv).unwrap();
        let annotations = dir.path().join("annotations");
        std::fs::create_dir_all(&annotations).unwrap();
        std::fs::write(
            annotations.join("gps_1.json"),
            r#"{"schema": "climbid-engine/topo@1",
                "photo": {"id": "gps_1", "width": 40, "height": 30, "gps": [43.41372, -89.71205]},
                "lines": [], "updated_at": "2026-12-04T00:00:00Z"}"#,
        )
        .unwrap();
        let pack = dir.path().join("pack.db");
        pk::write(&pack);
        let st = Arc::new(
            State::load(&photos, &annotations, Some(&pack))
                .unwrap()
                .with_history(),
        );
        Crag {
            dir,
            photos,
            annotations,
            pack,
            st,
        }
    }

    /// The desk as a crag admin with these crags sees it.
    fn as_crag_admin(c: &Crag, crags: &[&str]) -> Router {
        app(c.st.clone()).layer(Extension(Scope(Crags::Within(
            crags.iter().map(|a| a.to_string()).collect(),
        ))))
    }

    fn areas_by_id(
        list: &serde_json::Value,
    ) -> BTreeMap<String, (serde_json::Value, serde_json::Value)> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p["id"].as_str().unwrap().to_string(),
                    (p["area"]["uuid"].clone(), p["area_from"].clone()),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_photos_area_comes_from_its_tag_climbs_lines_or_gps() {
        let c = crag();
        let (s, list) = call(&app(c.st.clone()), "GET", "/api/photos", None).await;
        assert_eq!(s, StatusCode::OK);
        let j = |v: &str| serde_json::json!(v);
        let null = serde_json::Value::Null;
        assert_eq!(
            areas_by_id(&list),
            BTreeMap::from([
                ("flat_1".into(), (j(pk::FLATIRON), j("tagged"))),
                ("ped_1".into(), (j(pk::PEDESTAL), j("climbs"))),
                ("west_1".into(), (j(pk::WEST_BLUFF), j("climbs"))),
                ("gps_1".into(), (j(pk::PEDESTAL), j("gps"))),
                ("none_1".into(), (null.clone(), null)),
            ])
        );
        // Lines drawn on a photo with no area give it one, and its sidecar says so.
        let app = app(c.st.clone());
        let (_, a) = call(&app, "GET", "/api/photos/none_1/annotation", None).await;
        let mut sc = a["sidecar"].clone();
        sc["lines"] = serde_json::json!([{"climb_uuid": pk::FAR_CLIMB, "climb_name": "Far Away",
                                          "points": [[0.2, 0.9], [0.3, 0.2]]}]);
        let (s, out) = call(
            &app,
            "PUT",
            "/api/photos/none_1/annotation",
            Some(sc.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let (_, list) = call(&app, "GET", "/api/photos", None).await;
        assert_eq!(areas_by_id(&list)["none_1"], (j(pk::FAR_WALL), j("lines")));
        let saved = Sidecar::from_json(
            &std::fs::read_to_string(c.annotations.join("none_1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.photo.area_uuid.as_deref(), Some(pk::FAR_WALL));
    }

    #[tokio::test]
    async fn a_crag_admin_sees_and_changes_only_photos_in_their_crags() {
        let c = crag();
        // East Bluff holds the Flatiron and the Pedestal, not West Bluff.
        let east = as_crag_admin(&c, &[pk::PARK]);
        let (s, list) = call(&east, "GET", "/api/photos", None).await;
        assert_eq!(s, StatusCode::OK);
        let ids: Vec<String> = areas_by_id(&list).into_keys().collect();
        assert_eq!(ids, ["flat_1", "gps_1", "ped_1"]);
        for (id, why) in [
            ("west_1", "isn't one of your crags"),
            ("none_1", "has no area yet"),
        ] {
            for (method, uri, body) in [
                ("GET", format!("/api/photos/{id}/annotation"), None),
                ("GET", format!("/api/photos/{id}/image"), None),
                ("GET", format!("/api/photos/{id}/climbs"), None),
                (
                    "PUT",
                    format!("/api/photos/{id}/annotation"),
                    Some("{}".to_string()),
                ),
                (
                    "PUT",
                    format!("/api/photos/{id}/name"),
                    Some(r#"{"name": "Mine now"}"#.into()),
                ),
                (
                    "PUT",
                    format!("/api/photos/{id}/area"),
                    Some(format!(r#"{{"area_uuid": "{}"}}"#, pk::FLATIRON)),
                ),
                ("DELETE", format!("/api/photos/{id}"), None),
            ] {
                let (s, out) = call(&east, method, &uri, body).await;
                assert_eq!(s, StatusCode::FORBIDDEN, "{method} {uri}: {out}");
                assert!(out["error"].as_str().unwrap().contains(why), "{out}");
            }
        }
        // Nothing was written for them.
        assert!(!c.annotations.join("west_1.json").exists());
        assert!(!c.annotations.join(NAMES_FILE).exists());
        assert!(!c.annotations.join(AREAS_FILE).exists());
        let (_, list) = call(&app(c.st.clone()), "GET", "/api/photos", None).await;
        assert_eq!(areas_by_id(&list).len(), 5, "nothing deleted");

        // Their own photos they can name, delete and restore.
        let (s, _) = call(
            &east,
            "PUT",
            "/api/photos/ped_1/name",
            Some(r#"{"name": "Pedestal left"}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = call(&east, "DELETE", "/api/photos/ped_1", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = call(&east, "POST", "/api/trash/ped_1/restore", None).await;
        assert_eq!(s, StatusCode::OK);

        // Someone else's deleted photo isn't in their trash, and they can't restore it.
        let (s, _) = call(&app(c.st.clone()), "DELETE", "/api/photos/west_1", None).await;
        assert_eq!(s, StatusCode::OK);
        let (_, trash) = call(&east, "GET", "/api/trash", None).await;
        assert_eq!(trash, serde_json::json!([]));
        let (s, _) = call(&east, "POST", "/api/trash/west_1/restore", None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (_, trash) = call(&app(c.st.clone()), "GET", "/api/trash", None).await;
        assert_eq!(trash[0]["id"], "west_1");

        // The wall picker offers their crags only; the local desk offers all.
        let (_, areas) = call(&east, "GET", "/api/areas", None).await;
        let paths: Vec<&str> = areas
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            [
                "East Bluff",
                "East Bluff › 05: Pedestal Buttress",
                "East Bluff › 12: Far Wall",
                "East Bluff › 4. Flatiron"
            ],
            "walls without climbs (Empty Wall) aren't offered"
        );
        let (_, all) = call(&app(c.st.clone()), "GET", "/api/areas", None).await;
        assert!(
            all.as_array()
                .unwrap()
                .iter()
                .any(|a| a["name"] == "West Bluff")
        );
        // No crags at all: nothing to see.
        let nobody = as_crag_admin(&c, &[]);
        let (_, list) = call(&nobody, "GET", "/api/photos", None).await;
        assert_eq!(list, serde_json::json!([]));
        let (_, areas) = call(&nobody, "GET", "/api/areas", None).await;
        assert_eq!(areas, serde_json::json!([]));
    }

    #[tokio::test]
    async fn a_photos_wall_can_be_set_within_their_crags_and_is_kept() {
        let c = crag();
        let mine = as_crag_admin(&c, &[pk::FLATIRON, pk::PEDESTAL]);
        let area = |uuid: &str| Some(format!(r#"{{"area_uuid": "{uuid}"}}"#));
        // ped_1 gets a line first, so its sidecar has to follow the move.
        let (_, a) = call(&mine, "GET", "/api/photos/ped_1/annotation", None).await;
        let mut sc = a["sidecar"].clone();
        assert_eq!(sc["photo"]["area_uuid"], pk::PEDESTAL);
        sc["lines"] = serde_json::json!([{"climb_uuid": pk::PEDESTAL_CLIMB, "climb_name": "Pedestal Route",
                                          "points": [[0.2, 0.9], [0.3, 0.2]]}]);
        let (s, out) = call(
            &mine,
            "PUT",
            "/api/photos/ped_1/annotation",
            Some(sc.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");

        // Out of their crags, or not an area at all: refused, nothing changes.
        let (s, _) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::FAR_WALL)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::PARK)).await;
        assert_eq!(
            s,
            StatusCode::FORBIDDEN,
            "the crag above their walls isn't theirs"
        );
        let (s, _) = call(
            &mine,
            "PUT",
            "/api/photos/ped_1/area",
            area("00000000-0000-4000-8000-00000000dead"),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _) = call(
            &mine,
            "PUT",
            "/api/photos/ped_1/area",
            Some(r#"{"area_uuid": 7}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!c.annotations.join(AREAS_FILE).exists());

        // Between their walls: done, the sidecar follows, its old version is kept.
        let (s, out) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::FLATIRON)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["area"]["name"], "4. Flatiron");
        assert_eq!(out["area_from"], "desk");
        let saved = |id: &str| {
            Sidecar::from_json(
                &std::fs::read_to_string(c.annotations.join(format!("{id}.json"))).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            saved("ped_1").photo.area_uuid.as_deref(),
            Some(pk::FLATIRON)
        );
        assert_eq!(saved("ped_1").lines.len(), 1, "lines untouched");
        assert!(
            std::fs::read_dir(c.annotations.join(HISTORY_DIR))
                .unwrap()
                .count()
                >= 1
        );
        // A later desk save can't put the old area back.
        let (s, _) = call(
            &mine,
            "PUT",
            "/api/photos/ped_1/annotation",
            Some(sc.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            saved("ped_1").photo.area_uuid.as_deref(),
            Some(pk::FLATIRON)
        );

        // It survives a restart.
        let again = State::load(&c.photos, &c.annotations, Some(&c.pack)).unwrap();
        let (_, list) = call(&app(Arc::new(again)), "GET", "/api/photos", None).await;
        assert_eq!(
            areas_by_id(&list)["ped_1"],
            (serde_json::json!(pk::FLATIRON), serde_json::json!("desk"))
        );

        // Clearing it goes back to the area worked out from its climbs.
        let (s, out) = call(
            &mine,
            "PUT",
            "/api/photos/ped_1/area",
            Some(r#"{"area_uuid": null}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["area"]["uuid"], pk::PEDESTAL);
        assert_eq!(out["area_from"], "climbs");
        assert_eq!(
            saved("ped_1").photo.area_uuid.as_deref(),
            Some(pk::PEDESTAL)
        );
        let kept: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(c.annotations.join(AREAS_FILE)).unwrap())
                .unwrap();
        assert!(kept.is_empty());

        // A super admin (no scope) can give a photo with no area its wall.
        let (s, _) = call(
            &app(c.st.clone()),
            "PUT",
            "/api/photos/none_1/area",
            area(pk::WEST_BLUFF),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let _ = &c.dir;
    }

    #[tokio::test]
    async fn without_a_pack_a_photos_wall_cant_be_set() {
        let f = fixture();
        let st = State::load(&f._dir.path().join("field"), &f.annotations, None).unwrap();
        let (s, out) = call(
            &app(Arc::new(st)),
            "PUT",
            "/api/photos/flat_1/area",
            Some(format!(r#"{{"area_uuid": "{}"}}"#, pk::FLATIRON)),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    }
}
